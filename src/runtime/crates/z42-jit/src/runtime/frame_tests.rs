//! Unit tests for `JitFrame` inline stack storage and TLS pool recycling on large frames.

use super::*;
use z42_abi::types::AbiValue;

#[test]
fn jit_frame_uses_inline_storage_for_small_frames() {
    JitFrame::with_values(3, &[AbiValue::from_i64(42)], 0, AbiOpaqueSpan::EMPTY, |f| {
        assert_eq!(f.native.regs.len, 4);
        assert!(f.heap_regs.is_empty());
        assert_eq!(
            f.native.regs.ptr,
            f.inline_regs.as_ptr().cast::<AbiValue>() as *mut AbiValue,
            "small frames must pin native.regs to inline stack storage"
        );
        let slice = unsafe { frame_regs(&f.native) };
        assert_eq!(
            slice,
            &[AbiValue::from_i64(42), AbiValue::NULL, AbiValue::NULL, AbiValue::NULL]
        );
    });
}

#[test]
fn jit_frame_recycles_heap_buffer_for_large_frames() {
    let large_max = INLINE_JIT_REG_CAP + 8;
    let ptr1 = JitFrame::with_values(
        large_max,
        &[AbiValue::from_i64(42)],
        0,
        AbiOpaqueSpan::EMPTY,
        |f1| {
            assert_eq!(f1.native.regs.len, large_max + 1);
            assert!(!f1.heap_regs.is_empty());
            let slice = unsafe { frame_regs(&f1.native) };
            assert_eq!(slice[0], AbiValue::from_i64(42));
            assert!(slice[1..].iter().all(|&v| v == AbiValue::NULL));
            f1.native.regs.ptr
        },
    );

    JitFrame::with_values(
        large_max,
        &[AbiValue::from_i64(99)],
        0,
        AbiOpaqueSpan::EMPTY,
        |f2| {
            assert_eq!(
                f2.native.regs.ptr, ptr1,
                "recycled heap buffer must be reused from TLS pool"
            );
            let slice = unsafe { frame_regs(&f2.native) };
            assert_eq!(slice[0], AbiValue::from_i64(99));
            assert!(slice[1..].iter().all(|&v| v == AbiValue::NULL));
        },
    );

    JitFrame::with_values(large_max, &[], 0, AbiOpaqueSpan::EMPTY, |f3| {
        assert_eq!(f3.native.regs.ptr, ptr1);
        let slice = unsafe { frame_regs(&f3.native) };
        assert!(
            slice.iter().all(|&v| v == AbiValue::NULL),
            "reused buffer must be zeroed to NULL"
        );
    });
}

#[test]
fn jit_frame_prepare_handles_values_registers_and_receiver() {
    let vals = [AbiValue::from_i64(10), AbiValue::from_i64(20), AbiValue::from_i64(30)];
    let idx = [2u32, 0u32];

    for max_reg in [3usize, INLINE_JIT_REG_CAP + 4] {
        let args_reg = AbiCallArgs::registers(vals.as_ptr(), vals.len(), idx.as_ptr(), idx.len());
        unsafe {
            JitFrame::with_prepared(max_reg, &args_reg, AbiOpaqueSpan::EMPTY, |f| {
                let slice = frame_regs(&f.native);
                assert_eq!(slice.len(), max_reg + 1);
                assert_eq!(slice[0], AbiValue::from_i64(30));
                assert_eq!(slice[1], AbiValue::from_i64(10));
                assert!(slice[2..].iter().all(|&v| v == AbiValue::NULL));
            })
        }
        .unwrap();

        let args_recv = AbiCallArgs::receiver(
            AbiValue::from_i64(77),
            vals.as_ptr(),
            vals.len(),
            idx.as_ptr(),
            idx.len(),
        );
        unsafe {
            JitFrame::with_prepared(max_reg, &args_recv, AbiOpaqueSpan::EMPTY, |f2| {
                let slice = frame_regs(&f2.native);
                assert_eq!(slice.len(), max_reg + 1);
                assert_eq!(slice[0], AbiValue::from_i64(77));
                assert_eq!(slice[1], AbiValue::from_i64(30));
                assert_eq!(slice[2], AbiValue::from_i64(10));
                assert!(slice[3..].iter().all(|&v| v == AbiValue::NULL));
            })
        }
        .unwrap();

        let bad_idx = [99u32];
        let bad = AbiCallArgs::registers(vals.as_ptr(), vals.len(), bad_idx.as_ptr(), bad_idx.len());
        assert!(unsafe { JitFrame::with_prepared(max_reg, &bad, AbiOpaqueSpan::EMPTY, |_| ()) }.is_err());
    }
}
