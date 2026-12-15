//! Unit tests for `JitFrame` register pooling and recycling on return, throw, and drop.

use super::*;
use z42_abi::types::AbiValue;

#[test]
fn jit_frame_recycles_register_buffer_on_recycle_and_drop() {
    // Warm & drain TLS pool with a known buffer, then verify reuse across recycle and drop.
    let f1 = JitFrame::from_values(3, &[AbiValue::from_i64(42)]);
    let ptr1 = f1.0.regs.ptr;
    assert_eq!(f1.0.regs.len, 4);
    let slice1 = unsafe { frame_regs(&f1.0) };
    assert_eq!(
        slice1,
        &[AbiValue::from_i64(42), AbiValue::NULL, AbiValue::NULL, AbiValue::NULL]
    );
    f1.recycle();

    let f2 = JitFrame::from_values(3, &[AbiValue::from_i64(99)]);
    assert_eq!(f2.0.regs.ptr, ptr1, "recycled buffer must be reused from TLS pool");
    let slice2 = unsafe { frame_regs(&f2.0) };
    assert_eq!(
        slice2,
        &[AbiValue::from_i64(99), AbiValue::NULL, AbiValue::NULL, AbiValue::NULL]
    );
    drop(f2);

    let f3 = JitFrame::from_values(3, &[]);
    assert_eq!(f3.0.regs.ptr, ptr1, "Drop must also return buffer to TLS pool");
    let slice3 = unsafe { frame_regs(&f3.0) };
    assert_eq!(slice3, &[AbiValue::NULL; 4], "reused buffer must be zeroed to NULL");
    f3.recycle();
}

#[test]
fn jit_frame_prepare_handles_values_registers_and_receiver() {
    let vals = [AbiValue::from_i64(10), AbiValue::from_i64(20), AbiValue::from_i64(30)];
    let idx = [2u32, 0u32];

    let args_reg = AbiCallArgs::registers(vals.as_ptr(), vals.len(), idx.as_ptr(), idx.len());
    let f = unsafe { JitFrame::prepare(3, &args_reg) }.unwrap();
    assert_eq!(
        unsafe { frame_regs(&f.0) },
        &[AbiValue::from_i64(30), AbiValue::from_i64(10), AbiValue::NULL, AbiValue::NULL]
    );
    f.recycle();

    let args_recv = AbiCallArgs::receiver(
        AbiValue::from_i64(77),
        vals.as_ptr(),
        vals.len(),
        idx.as_ptr(),
        idx.len(),
    );
    let f2 = unsafe { JitFrame::prepare(3, &args_recv) }.unwrap();
    assert_eq!(
        unsafe { frame_regs(&f2.0) },
        &[
            AbiValue::from_i64(77),
            AbiValue::from_i64(30),
            AbiValue::from_i64(10),
            AbiValue::NULL,
        ]
    );
    f2.recycle();

    let bad_idx = [99u32];
    let bad = AbiCallArgs::registers(vals.as_ptr(), vals.len(), bad_idx.as_ptr(), bad_idx.len());
    assert!(unsafe { JitFrame::prepare(2, &bad) }.is_err());
}
