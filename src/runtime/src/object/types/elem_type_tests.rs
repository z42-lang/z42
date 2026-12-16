use super::*;

#[test]
fn intern_is_idempotent_and_thin() {
    let a = ElemType::intern("geometry.Point");
    let b = ElemType::intern(&String::from("geometry.Point"));
    assert!(std::ptr::eq(a.as_raw(), b.as_raw()), "same name ⇒ same entry");
    assert_eq!(&*a, "geometry.Point");
    assert_eq!(a.kind(), ElemKind::Mixed);
    assert_eq!(ElemType::intern("int").kind(), ElemKind::I32);
    assert_eq!(ElemType::byte().kind(), ElemKind::Bytes);
    assert_eq!(&*ElemType::empty(), "");
    assert_eq!(std::mem::size_of::<ElemType>(), 8);
    // SAFETY: round-trips a pointer obtained from `as_raw`.
    let c = unsafe { ElemType::from_raw(a.as_raw()) };
    assert_eq!(c, a);
}
