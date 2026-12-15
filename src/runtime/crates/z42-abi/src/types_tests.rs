use super::*;

#[test]
fn abi_value_and_invocation_layouts_are_fixed() {
    assert_eq!(core::mem::size_of::<AbiValue>(), 16);
    assert_eq!(core::mem::align_of::<AbiValue>(), 8);
    assert_eq!(core::mem::offset_of!(AbiValue, tag), 0);
    assert_eq!(core::mem::offset_of!(AbiValue, payload), 8);

    assert_eq!(AbiValue::NULL.tag, value_tag::NULL);
    assert!(AbiValue::NULL.is_null());
    assert_eq!(AbiValue::from_i64(-42).as_i64(), Some(-42));
    assert_eq!(AbiValue::from_f64(3.5).as_f64(), Some(3.5));
    assert_eq!(AbiValue::from_bool(true).as_bool(), Some(true));
    assert_eq!(AbiValue::from_bool(false).as_bool(), Some(false));
    assert_eq!(AbiValue::from_char('λ').as_char(), Some('λ'));
    assert!(!AbiValue::from_i64(1).is_heap_ref());
    assert!(AbiValue { tag: value_tag::OBJECT, _pad: [0; 7], payload: 0 }.is_heap_ref());

    let s = AbiStr::from_str("hello");
    assert_eq!(unsafe { s.as_str() }, "hello");
    assert_eq!(unsafe { s.try_as_str() }, Some("hello"));
    assert_eq!(unsafe { AbiStr::EMPTY.try_as_str() }, Some(""));
    assert!(unsafe { (AbiStr { ptr: core::ptr::null(), len: 3 }).try_as_str() }.is_none());

    let regs = [10u32, 20, 30];
    assert_eq!(unsafe { AbiU32Span::from_slice(&regs).as_slice() }, &[10, 20, 30]);
    let path = [1u16, 2];
    assert_eq!(unsafe { AbiU16Span::from_slice(&path).as_slice() }, &[1, 2]);

    assert_eq!(AbiExecOutcome::VOID.kind, AbiOutcomeKind::ReturnedVoid);
    assert_eq!(AbiExecOutcome::returned(AbiValue::from_i64(7)).value.as_i64(), Some(7));
    assert_eq!(AbiExecOutcome::thrown(AbiValue::NULL).kind, AbiOutcomeKind::Thrown);
}
