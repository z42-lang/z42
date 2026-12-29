//! Unit tests for `JitFrame` per-thread contiguous `RegSlab` allocation and chunk stacking.

use super::*;
use z42_abi::types::AbiValue;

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
fn jit_frame_uses_inline_for_tiny_and_bumps_slab_for_wider_frames() {
    let mut slab = MockSlab::new(64);
    let access = slab.access();
    // Inline frame (<= INLINE_JIT_REG_CAP) stays inline without touching the slab cursor.
    JitFrame::with_values(
        || Some(access),
        3,
        &[AbiValue::from_i64(42)],
        0,
        AbiOpaqueSpan::EMPTY,
        |f| {
            assert_eq!(f.regs.len, 4);
            let slice = unsafe { frame_regs(f) };
            assert_eq!(
                slice,
                &[AbiValue::from_i64(42), AbiValue::NULL, AbiValue::NULL, AbiValue::NULL]
            );
        },
    );
    assert_eq!(slab.hdr.len, 0);

    // Wider frames (> INLINE_JIT_REG_CAP) bump contiguously in the thread RegSlab.
    let wide1_max = INLINE_JIT_REG_CAP + 3;
    let wide1_len = wide1_max + 1;
    let wide2_max = INLINE_JIT_REG_CAP + 1;
    let ptr1 = JitFrame::with_values(
        || Some(access),
        wide1_max,
        &[AbiValue::from_i64(42)],
        0,
        AbiOpaqueSpan::EMPTY,
        |f1| {
            assert_eq!(f1.regs.len, wide1_len);
            let slice = unsafe { frame_regs(f1) };
            assert_eq!(slice[0], AbiValue::from_i64(42));
            assert!(slice[1..].iter().all(|&v| v == AbiValue::NULL));
            // Nested wide call bumps directly after f1 in the same slab.
            JitFrame::with_values(
                || Some(access),
                wide2_max,
                &[AbiValue::from_i64(7)],
                0,
                AbiOpaqueSpan::EMPTY,
                |f2| {
                    assert_eq!(f2.regs.ptr, unsafe { f1.regs.ptr.add(wide1_len) });
                    let s2 = unsafe { frame_regs(f2) };
                    assert_eq!(s2[0], AbiValue::from_i64(7));
                    assert!(s2[1..].iter().all(|&v| v == AbiValue::NULL));
                },
            );
            f1.regs.ptr
        },
    );
    assert_eq!(slab.hdr.len, 0);

    // Next wide call reuses the exact same slab address with zero allocations.
    JitFrame::with_values(|| Some(access), wide1_max, &[AbiValue::from_i64(99)], 0, AbiOpaqueSpan::EMPTY, |f3| {
        assert_eq!(f3.regs.ptr, ptr1);
        let slice = unsafe { frame_regs(f3) };
        assert_eq!(slice[0], AbiValue::from_i64(99));
        assert!(slice[1..].iter().all(|&v| v == AbiValue::NULL));
    });
    assert_eq!(slab.hdr.len, 0);
}

#[test]
fn jit_frame_stacks_and_pops_overflow_chunks_for_large_frames() {
    let mut slab = MockSlab::new(0);
    let access = slab.access();
    let outer_max = INLINE_JIT_REG_CAP + 1;
    let large_max = INLINE_JIT_REG_CAP + 15;
    JitFrame::with_values(
        || Some(access),
        outer_max,
        &[AbiValue::from_i64(1)],
        0,
        AbiOpaqueSpan::EMPTY,
        |outer| {
            let outer_ptr = outer.regs.ptr;
            JitFrame::with_values(
                || Some(access),
                large_max,
                &[AbiValue::from_i64(42)],
                0,
                AbiOpaqueSpan::EMPTY,
                |inner| {
                    assert_eq!(inner.regs.len, large_max + 1);
                    let slice = unsafe { frame_regs(inner) };
                    assert_eq!(slice[0], AbiValue::from_i64(42));
                    assert!(slice[1..].iter().all(|&v| v == AbiValue::NULL));
                },
            );
            // Outer pointer and data stay pinned and intact across overflow chunk push/pop.
            assert_eq!(outer.regs.ptr, outer_ptr);
            assert_eq!(unsafe { frame_regs(outer)[0] }, AbiValue::from_i64(1));
        },
    );
    assert_eq!(slab.hdr.len, 0);
    assert_eq!(slab.push_count, 2, "base chunk init + 1 overflow chunk");
    assert_eq!(slab.pop_count, 1, "overflow chunk popped, base chunk stays hot");
}

#[test]
fn jit_frame_prepare_handles_values_registers_and_receiver() {
    let mut slab = MockSlab::new(16);
    let access = slab.access();
    let vals = [AbiValue::from_i64(10), AbiValue::from_i64(20), AbiValue::from_i64(30)];
    let idx = [2u32, 0u32];

    for max_reg in [3usize, 28] {
        let args_reg = AbiCallArgs::registers(vals.as_ptr(), vals.len(), idx.as_ptr(), idx.len());
        unsafe {
            JitFrame::with_prepared(|| Some(access), max_reg, &args_reg, AbiOpaqueSpan::EMPTY, |f| {
                let slice = frame_regs(f);
                assert_eq!(slice.len(), max_reg + 1);
                assert_eq!(slice[0], AbiValue::from_i64(30));
                assert_eq!(slice[1], AbiValue::from_i64(10));
                assert!(slice[2..].iter().all(|&v| v == AbiValue::NULL));
            })
        }
        .unwrap();
        assert_eq!(slab.hdr.len, 0);

        let args_recv = AbiCallArgs::receiver(
            AbiValue::from_i64(77),
            vals.as_ptr(),
            vals.len(),
            idx.as_ptr(),
            idx.len(),
        );
        unsafe {
            JitFrame::with_prepared(|| Some(access), max_reg, &args_recv, AbiOpaqueSpan::EMPTY, |f2| {
                let slice = frame_regs(f2);
                assert_eq!(slice.len(), max_reg + 1);
                assert_eq!(slice[0], AbiValue::from_i64(77));
                assert_eq!(slice[1], AbiValue::from_i64(30));
                assert_eq!(slice[2], AbiValue::from_i64(10));
                assert!(slice[3..].iter().all(|&v| v == AbiValue::NULL));
            })
        }
        .unwrap();
        assert_eq!(slab.hdr.len, 0);

        let bad_idx = [99u32];
        let bad = AbiCallArgs::registers(vals.as_ptr(), vals.len(), bad_idx.as_ptr(), bad_idx.len());
        assert!(unsafe { JitFrame::with_prepared(|| Some(access), max_reg, &bad, AbiOpaqueSpan::EMPTY, |_| ()) }.is_err());
        assert_eq!(slab.hdr.len, 0);
    }
}

#[test]
fn fn_code_slot_patches_bound_ics_on_tier2_upgrade() {
    use core::sync::atomic::{AtomicPtr, Ordering};

    let t1_byte = 0x11u8;
    let t2_byte = 0x22u8;
    let t1_ptr = core::ptr::from_ref(&t1_byte);
    let t2_ptr = core::ptr::from_ref(&t2_byte);

    let slot = FnCodeSlot::new(t1_ptr, 1);
    assert_eq!(slot.tier(), 1);
    assert_eq!(slot.code_ptr(), t1_ptr);

    let ic_a = AtomicPtr::<u8>::new(core::ptr::null_mut());
    let ic_b = AtomicPtr::<u8>::new(core::ptr::null_mut());
    slot.bind_ic_code_ptr(&ic_a);
    slot.bind_ic_code_ptr(&ic_a); // duplicate registration is deduplicated
    slot.bind_ic_code_ptr(&ic_b);
    assert_eq!(ic_a.load(Ordering::Acquire).cast_const(), t1_ptr);
    assert_eq!(ic_b.load(Ordering::Acquire).cast_const(), t1_ptr);

    unsafe { slot.upgrade_tier2(t2_ptr) };
    assert_eq!(slot.tier(), 2);
    assert_eq!(slot.code_ptr(), t2_ptr);
    assert_eq!(ic_a.load(Ordering::Acquire).cast_const(), t2_ptr);
    assert_eq!(ic_b.load(Ordering::Acquire).cast_const(), t2_ptr);

    // Binding after Tier-2 promotion publishes `t2_ptr` directly without retaining patch entries.
    let ic_c = AtomicPtr::<u8>::new(core::ptr::null_mut());
    slot.bind_ic_code_ptr(&ic_c);
    assert_eq!(ic_c.load(Ordering::Acquire).cast_const(), t2_ptr);
}

