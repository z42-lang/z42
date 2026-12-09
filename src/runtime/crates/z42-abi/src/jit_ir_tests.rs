use super::*;

#[test]
fn jit_ir_layout_and_helpers() {
    assert_eq!(core::mem::offset_of!(JitFunctionIr, abi_version), 0);
    assert_eq!(core::mem::offset_of!(JitFunctionIr, struct_size), 4);
    assert!(JitIrType::I32.is_integer());
    assert!(JitIrType::U64.is_integer());
    assert!(!JitIrType::F64.is_integer());
    assert!(!JitIrType::Str.is_integer());

    let s = JitByteSpan::from_str("Main.Run");
    assert_eq!(unsafe { s.as_str() }, "Main.Run");
    assert_eq!(unsafe { JitByteSpan::EMPTY.as_str() }, "");

    let regs = [1u32, 2, 3];
    assert_eq!(unsafe { JitRegSpan::from_slice(&regs).as_slice() }, &[1, 2, 3]);
    assert_eq!(unsafe { JitRegSpan::EMPTY.as_slice() }, &[] as &[u32]);

    assert_eq!(JitInsn::Add { dst: 7, a: 1, b: 2 }.written_reg(), Some(7));
    assert_eq!(JitInsn::ArraySet { arr: 0, idx: 1, val: 2 }.written_reg(), None);
    assert_eq!(JitInsn::StructCopyDynamic { dst: 3, src: 4 }.written_reg(), Some(3));
}
