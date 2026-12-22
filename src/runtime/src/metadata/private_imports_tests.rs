use super::*;

#[test]
fn direct_receiver_guard_keeps_only_successful_type_ids_until_trim() {
    let mut imports = PrivateImports::default();
    imports.calls.insert("Counter.Read".into(), Some(LinkedMethod {
        dependency: 0, row: 0, receiver: ReceiverGuard::new(),
    }));
    let guard = &imports.calls["Counter.Read"].as_ref().unwrap().receiver;
    assert!(!guard.accepts(TypeId::UNRESOLVED, || panic!("unresolved")));
    assert!(guard.accepts(TypeId(0), || true));
    assert!(!guard.accepts(TypeId(1), || false));
    assert!(guard.accepts(TypeId(0), || panic!("lost previous validated receiver")));
    assert!(guard.accepts(TypeId(1), || true));
    assert!(!guard.accepts(TypeId(0), || false));
    imports.clear_receivers();
    assert!(!guard.accepts(TypeId(1), || false));
}
