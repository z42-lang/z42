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
