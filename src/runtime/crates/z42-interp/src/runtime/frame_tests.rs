use super::*;

struct MockSlab {
    hdr: AbiRegBuffer,
    active: Option<Box<[AbiValue]>>,
    saved: Vec<(Box<[AbiValue]>, AbiRegBuffer)>,
    push_count: usize,
    pop_count: usize,
}

impl MockSlab {
    fn new(cap: usize) -> Box<Self> {
        let mut s = Box::new(Self {
            hdr: AbiRegBuffer::EMPTY,
            active: None,
            saved: Vec::new(),
            push_count: 0,
            pop_count: 0,
        });
        if cap > 0 {
            let mut buf = vec![AbiValue::NULL; cap].into_boxed_slice();
            s.hdr = AbiRegBuffer {
                ptr: buf.as_mut_ptr(),
                len: 0,
                cap,
            };
            s.active = Some(buf);
        }
        s
    }

    fn access(self: &mut Box<Self>) -> RegSlabAccess {
        let raw = (&mut **self) as *mut Self;
        RegSlabAccess {
            slab_ptr: unsafe { core::ptr::addr_of_mut!((*raw).hdr) },
            thread: raw.cast(),
            push_chunk: Self::push_chunk,
            pop_chunk: Self::pop_chunk,
        }
    }

    unsafe extern "C" fn push_chunk(thread: ThreadHandle, min_slots: usize) -> u8 {
        let s = unsafe { &mut *thread.cast::<Self>().cast_mut() };
        s.push_count += 1;
        let cap = min_slots.max(16);
        let mut buf = vec![AbiValue::NULL; cap].into_boxed_slice();
        let new_hdr = AbiRegBuffer {
            ptr: buf.as_mut_ptr(),
            len: 0,
            cap,
        };
        let pushed = if let Some(prev) = s.active.replace(buf) {
            s.saved.push((prev, s.hdr));
            1u8
        } else {
            0u8
        };
        s.hdr = new_hdr;
        pushed
    }

    unsafe extern "C" fn pop_chunk(thread: ThreadHandle) {
        let s = unsafe { &mut *thread.cast::<Self>().cast_mut() };
        s.pop_count += 1;
        let (prev, hdr) = s.saved.pop().expect("saved chunk");
        s.active = Some(prev);
        s.hdr = hdr;
    }
}

#[test]
fn inline_and_slab_frames_grow_and_spill_seamlessly() {
    let mut slab = MockSlab::new(36);
    let access = slab.access();
    // Inline frame (<= INLINE_REG_CAP) stays inline and spills past INLINE_REG_CAP.
    {
        let mut frame = InterpFrame::from_values(
            || Some(access),
            &[AbiValue::from_i64(11), AbiValue::from_i64(22)],
            4,
            AbiOpaqueSpan::EMPTY,
        );
        frame.sync_native_regs();
        assert!(frame.uses_inline());
        assert_eq!(slab.hdr.len, 0, "inline frame does not touch slab cursor");
        frame.set(14, AbiValue::from_i64(66));
        assert!(frame.uses_inline());
        assert_eq!(frame.get(14).ok().map(|v| v.payload), Some(66));
        let spill_idx = (INLINE_REG_CAP + 4) as u32;
        frame.set(spill_idx, AbiValue::from_i64(122));
        assert!(!frame.uses_inline());
        assert_eq!(frame.get(0).ok().map(|v| v.payload), Some(11));
        assert_eq!(frame.get(spill_idx).ok().map(|v| v.payload), Some(122));
    }
    // Larger frame (> INLINE_REG_CAP) uses RegSlab, grows in-place, then spills past chunk cap.
    {
        let wide_len = (INLINE_REG_CAP + 2) as u32;
        let grow_idx = wide_len + 2;
        let overflow_idx = 40u32;
        let mut frame = InterpFrame::from_values(
            || Some(access),
            &[AbiValue::from_i64(11), AbiValue::from_i64(22)],
            wide_len,
            AbiOpaqueSpan::EMPTY,
        );
        frame.sync_native_regs();
        assert!(frame.uses_slab());
        assert_eq!(slab.hdr.len, wide_len as usize);
        frame.set(grow_idx, AbiValue::from_i64(99));
        assert!(frame.uses_slab());
        assert_eq!(frame.regs().len(), grow_idx as usize + 1);
        assert_eq!(frame.get(grow_idx).ok().map(|v| v.payload), Some(99));

        frame.set(overflow_idx, AbiValue::from_i64(777));
        assert!(!frame.uses_slab());
        assert_eq!(frame.regs().len(), overflow_idx as usize + 1);
        assert_eq!(frame.get(0).ok().map(|v| v.payload), Some(11));
        assert_eq!(frame.get(grow_idx).ok().map(|v| v.payload), Some(99));
        assert_eq!(frame.get(overflow_idx).ok().map(|v| v.payload), Some(777));
    }
    assert_eq!(slab.hdr.len, 0, "dropping frame rewinds slab cursor");
}

#[test]
fn inline_and_slab_frames_from_receiver_regs_expose_ref_arg() {
    let mut slab = MockSlab::new(40);
    let access = slab.access();
    let caller_regs = [
        AbiValue::from_i64(7),
        AbiValue {
            tag: z42_abi::types::value_tag::REF,
            _pad: [0; 7],
            payload: 0x1234,
        },
    ];
    let indices = [0, 1];
    let args = AbiCallArgs::receiver(
        AbiValue::from_i64(99),
        caller_regs.as_ptr(),
        caller_regs.len(),
        indices.as_ptr(),
        indices.len(),
    );
    for (max_reg, expect_slab) in [(4u32, false), ((INLINE_REG_CAP + 4) as u32, true)] {
        unsafe {
            InterpFrame::with_call_args(|| Some(access), &args, max_reg, AbiOpaqueSpan::EMPTY, |frame| {
                frame.sync_native_regs();
                assert_eq!(frame.uses_slab(), expect_slab);
                assert_eq!(frame.uses_inline(), !expect_slab);
                assert_eq!(frame.regs().len(), max_reg as usize);
                assert_eq!(frame.regs()[0].payload, 99);
                assert_eq!(frame.regs()[1].payload, 7);
                assert_eq!(frame.regs()[2].tag, z42_abi::types::value_tag::REF);
                assert_eq!(frame.regs()[2].payload, 0x1234);
                assert_eq!(frame.regs()[3].tag, AbiValue::NULL.tag);
            })
        }
        .expect("frame");
        assert_eq!(slab.hdr.len, 0);
    }
}

#[test]
fn register_calls_preserve_order_and_stack_overflow_chunks_cleanly() {
    let mut slab = MockSlab::new(0);
    let access = slab.access();
    let caller = [AbiValue::from_i64(7), AbiValue::from_i64(9)];
    for size in [0usize, INLINE_REG_CAP, INLINE_REG_CAP + 4, 32] {
        for receiver in [None, Some(AbiValue::from_i64(42))] {
            let first = usize::from(receiver.is_some());
            let result = InterpFrame::with_regs(
                || Some(access),
                receiver,
                &caller,
                &[1, 0, 1],
                size as u32,
                AbiOpaqueSpan::EMPTY,
                |frame| {
                    frame.sync_native_regs();
                    let expect_inline = size.max(first + 3) <= INLINE_REG_CAP;
                    assert_eq!(frame.uses_inline(), expect_inline);
                    assert_eq!(frame.uses_slab(), !expect_inline);
                    let regs = frame.regs();
                    assert_eq!(regs.len(), size.max(first + 3));
                    if first != 0 {
                        assert_eq!(regs[0].payload, 42);
                    }
                    assert_eq!(regs[first].payload, 9);
                    assert_eq!(regs[first + 1].payload, 7);
                    assert!(regs[first + 3..]
                        .iter()
                        .all(|v| v.tag == AbiValue::NULL.tag));
                    regs[first + 2].payload
                },
            );
            assert_eq!(result, Ok(9));
        }
    }
    assert_eq!(slab.hdr.len, 0);
    assert!(slab.push_count >= 2, "base init + overflow chunk triggered");
    assert_eq!(slab.pop_count, slab.push_count - 1, "overflow chunks popped, base stays hot");
}

#[test]
fn invalid_argument_skips_execution_and_rewinds_slab() {
    let mut slab = MockSlab::new(16);
    let access = slab.access();
    let caller = [AbiValue::from_i64(7)];
    for size in [2u32, 12, 32] {
        let error = InterpFrame::with_regs(
            || Some(access),
            None,
            &caller,
            &[0, 5],
            size,
            AbiOpaqueSpan::EMPTY,
            |_| panic!("partially initialized frame was exposed"),
        );
        assert_eq!(error.unwrap_err(), "undefined register %5");
        assert_eq!(slab.hdr.len, 0, "slab rewound after failed argument bind");
    }
}

#[test]
fn enter_nested_pushes_inline_and_falls_back_at_bounds() {
    use core::sync::atomic::{AtomicUsize, Ordering};
    use z42_rs::engine::services::{AbiFrameStack, AbiVmFrame, ABI_FRAME_REGS_TAG};

    #[repr(C)]
    struct MockThread {
        stack_limit: usize,
        frame_stack: AbiFrameStack,
        enter_hits: AtomicUsize,
        pop_hits: AtomicUsize,
    }

    unsafe extern "C" fn mock_enter(
        thread: ThreadHandle,
        _func: FuncHandle,
        _regs_buf: *const AbiRegBuffer,
        _caller_pc: u32,
        _out_dbg_depth: *mut usize,
    ) -> u8 {
        let t = unsafe { &*thread.cast::<MockThread>() };
        t.enter_hits.fetch_add(1, Ordering::Relaxed);
        0
    }
    unsafe extern "C" fn mock_pop(thread: ThreadHandle) {
        let t = unsafe { &*thread.cast::<MockThread>() };
        t.pop_hits.fetch_add(1, Ordering::Relaxed);
    }
    unsafe extern "C" fn mock_dbg_leave(_thread: ThreadHandle, _depth: usize) {}

    let mut slots = [AbiVmFrame {
        func: core::ptr::null(),
        regs: core::ptr::null(),
        pc: u32::MAX,
        arena_seq: 7,
        stack_obj_base: 1,
        stack_arr_base: 2,
        struct_base: 3,
        transient_base: 4,
    }; 2];

    let mut mock = MockThread {
        stack_limit: 0,
        frame_stack: AbiFrameStack {
            ptr: slots.as_mut_ptr(),
            len: 1,
            cap: 2,
            depth: AtomicUsize::new(1),
            stack_obj_base: 11,
            stack_arr_base: 22,
            struct_base: 33,
            transient_base: 44,
            arena_seq: 9,
            _pad: 0,
        },
        enter_hits: AtomicUsize::new(0),
        pop_hits: AtomicUsize::new(0),
    };

    let thread: ThreadHandle = core::ptr::from_mut(&mut mock).cast();
    let frame_stack_ptr = core::ptr::addr_of_mut!(mock.frame_stack);
    let limit_off = core::mem::offset_of!(MockThread, stack_limit) as i32;
    let func: FuncHandle = 0x1234usize as FuncHandle;

    // 1. Happy path: nested push & arena-clean pop avoid FFI completely.
    let mut frame = InterpFrame::from_values(|| None, &[], 2, AbiOpaqueSpan::EMPTY);
    {
        let guard = unsafe {
            FrameGuard::enter_nested_raw(
                mock_enter,
                mock_pop,
                mock_dbg_leave,
                frame_stack_ptr,
                limit_off,
                thread,
                func,
                &mut frame,
                55,
            )
        }
        .expect("inline nested enter");
        assert!(!guard.dbg_active);
        assert_eq!(mock.enter_hits.load(Ordering::Relaxed), 0);
        assert_eq!(mock.frame_stack.len, 2);
        assert_eq!(mock.frame_stack.depth.load(Ordering::Relaxed), 2);
        assert_eq!(slots[0].pc, 55);
        assert_eq!(slots[1].func, func);
        assert_eq!(slots[1].pc, u32::MAX);
        assert_eq!(slots[1].arena_seq, 9);
        assert_eq!(slots[1].stack_obj_base, 11);
        assert_ne!(slots[1].regs.addr() & ABI_FRAME_REGS_TAG, 0);
    }
    assert_eq!(mock.pop_hits.load(Ordering::Relaxed), 0);
    assert_eq!(mock.frame_stack.len, 1);
    assert_eq!(mock.frame_stack.depth.load(Ordering::Relaxed), 1);
    assert_eq!(slots[0].pc, PC_UNSET, "parent frame pc must reset on nested FrameGuard drop");

    // 2. Stack limit exceeded must delegate to enter_interp_frame.
    mock.stack_limit = usize::MAX;
    {
        let _guard = unsafe {
            FrameGuard::enter_nested_raw(
                mock_enter,
                mock_pop,
                mock_dbg_leave,
                frame_stack_ptr,
                limit_off,
                thread,
                func,
                &mut frame,
                77,
            )
        }
        .expect("fallback enter");
        assert_eq!(mock.enter_hits.load(Ordering::Relaxed), 1);
    }
    mock.stack_limit = 0;

    // 3. Full stack (len == cap) must delegate to enter_interp_frame.
    mock.frame_stack.len = 2;
    {
        let _guard = unsafe {
            FrameGuard::enter_nested_raw(
                mock_enter,
                mock_pop,
                mock_dbg_leave,
                frame_stack_ptr,
                limit_off,
                thread,
                func,
                &mut frame,
                88,
            )
        }
        .expect("cap fallback enter");
        assert_eq!(mock.enter_hits.load(Ordering::Relaxed), 2);
    }
}

#[test]
fn forwarded_prefix_and_heap_fallback_leave_a_null_tail() {
    let args = [
        AbiValue::from_i64(1),
        AbiValue::from_i64(2),
        AbiValue::from_i64(3),
    ];
    for need in [5, INLINE_REG_CAP + 1] {
        for count in [2, 3] {
            InterpFrame::with_regs(
                || None,
                Some(AbiValue::from_i64(9)),
                &args,
                &[0, 1, 2][..count],
                need as u32,
                AbiOpaqueSpan::EMPTY,
                |frame| {
                    frame.sync_native_regs();
                    let regs = frame.regs();
                    assert_eq!(regs[0].payload, 9);
                    for i in 0..count {
                        assert_eq!(regs[i + 1].payload, args[i].payload);
                    }
                    assert!(regs[count + 1..]
                        .iter()
                        .all(|r| r.tag == AbiValue::NULL.tag));
                },
            )
            .unwrap();
        }
    }
}

#[test]
fn with_regs_checked_tracks_ref_tag_and_arbitrary_arg_indices() {
    use z42_abi::types::value_tag;
    let ref_val = AbiValue {
        tag: value_tag::REF,
        _pad: [0; 7],
        payload: 42,
    };
    let caller = [
        AbiValue::from_i64(10),
        AbiValue::from_i64(20),
        ref_val,
        AbiValue::from_i64(40),
        AbiValue::from_i64(50),
    ];

    for need in [6u32, (INLINE_REG_CAP + 2) as u32] {
        // 0..=4 non-prefix scalar args -> has_ref == false
        for idxs in [&[][..], &[3], &[4, 1], &[3, 0, 4], &[4, 3, 1, 0]] {
            InterpFrame::with_regs_checked(
                || None,
                None,
                &caller,
                idxs,
                need,
                AbiOpaqueSpan::EMPTY,
                |frame, has_ref| {
                    assert!(!has_ref, "expected no REF for {idxs:?} (need={need})");
                    frame.sync_native_regs();
                    let regs = frame.regs();
                    for (slot, &ci) in idxs.iter().enumerate() {
                        assert_eq!(regs[slot].payload, caller[ci as usize].payload);
                    }
                    assert!(regs[idxs.len()..].iter().all(|v| v.tag == value_tag::NULL));
                },
            )
            .unwrap();
        }

        // REF arg in 1-, 2-, 3-, 4-arg paths and in receiver -> has_ref == true
        for (recv, idxs) in [
            (Some(ref_val), &[][..]),
            (None, &[2][..]),
            (None, &[0, 2][..]),
            (None, &[0, 1, 2][..]),
            (None, &[0, 1, 3, 2][..]),
            (Some(AbiValue::from_i64(7)), &[3, 2][..]),
        ] {
            InterpFrame::with_regs_checked(
                || None,
                recv,
                &caller,
                idxs,
                need,
                AbiOpaqueSpan::EMPTY,
                |_frame, has_ref| {
                    assert!(has_ref, "expected REF detected for recv={recv:?}, idxs={idxs:?}");
                },
            )
            .unwrap();
        }

        // Out-of-bounds index still errors cleanly
        let err = InterpFrame::with_regs_checked(
            || None,
            None,
            &caller,
            &[1, 9],
            need,
            AbiOpaqueSpan::EMPTY,
            |_, _| panic!("should not invoke body on OOB reg"),
        );
        assert_eq!(err.unwrap_err(), "undefined register %9");
    }
}

#[test]
fn with_regs_checked_slab_in_place_and_error_unwind() {
    use z42_abi::types::value_tag;
    let mut slab = MockSlab::new(INLINE_REG_CAP + 16);
    let access = slab.access();
    let wide = (INLINE_REG_CAP + 3) as u32;
    let caller = [
        AbiValue::from_i64(11),
        AbiValue::from_i64(22),
        AbiValue::from_i64(33),
    ];

    InterpFrame::with_regs_checked(
        || Some(access),
        Some(AbiValue::from_i64(99)),
        &caller,
        &[2, 0],
        wide,
        AbiOpaqueSpan::EMPTY,
        |frame, has_ref| {
            assert!(!has_ref);
            assert!(frame.uses_slab());
            assert_eq!(frame.inherited_sp, 0);
            assert_eq!(slab.hdr.len, wide as usize);
            let regs = frame.regs();
            assert_eq!(regs.len(), wide as usize);
            assert_eq!(regs[0].payload, 99);
            assert_eq!(regs[1].payload, 33);
            assert_eq!(regs[2].payload, 11);
            assert!(regs[3..].iter().all(|v| v.tag == value_tag::NULL));
        },
    )
    .unwrap();
    assert_eq!(slab.hdr.len, 0, "slab cursor rewinds on normal drop");

    let err = InterpFrame::with_regs_checked(
        || Some(access),
        None,
        &caller,
        &[0, 99],
        wide,
        AbiOpaqueSpan::EMPTY,
        |_, _| panic!("must not execute on OOB reg"),
    );
    assert_eq!(err.unwrap_err(), "undefined register %99");
    assert_eq!(slab.hdr.len, 0, "slab cursor rewinds on error unwind");
}

