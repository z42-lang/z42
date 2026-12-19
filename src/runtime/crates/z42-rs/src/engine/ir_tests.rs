use super::*;

#[test]
fn ir_layout_and_helpers() {
    assert_eq!(core::mem::offset_of!(IrFunction, abi_version), 0);
    assert_eq!(core::mem::offset_of!(IrFunction, struct_size), 4);
    assert!(core::mem::size_of::<IrInsn>() <= 32, "IrInsn must fit in 32 bytes");
    assert!(IrType::I32.is_integer());
    assert!(IrType::U64.is_integer());
    assert!(!IrType::F64.is_integer());
    assert!(!IrType::Str.is_integer());

    let s = AbiStr::from_str("Main.Run");
    assert_eq!(unsafe { s.as_str() }, "Main.Run");
    assert_eq!(unsafe { AbiStr::EMPTY.as_str() }, "");

    let regs = [1u32, 2, 3];
    assert_eq!(unsafe { AbiU32Span::from_slice(&regs).as_slice() }, &[1, 2, 3]);
    assert_eq!(unsafe { AbiU32Span::EMPTY.as_slice() }, &[] as &[u32]);

    assert_eq!(IrInsn::Add { dst: 7, a: 1, b: 2 }.written_reg(), Some(7));
    assert_eq!(IrInsn::ArraySet { arr: 0, idx: 1, val: 2 }.written_reg(), None);
    assert_eq!(IrInsn::StructCopyDynamic { dst: 3, src: 4 }.written_reg(), Some(3));
    assert_eq!(IrInsn::LoadLocalAddr { dst: 5, slot: 1 }.written_reg(), Some(5));
    assert_eq!(IrInsn::UnpinPtr { view: 2 }.written_reg(), None);
}
