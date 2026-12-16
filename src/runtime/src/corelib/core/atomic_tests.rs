use super::typed;
use crate::object::Value;
use crate::vm::VmContext;

#[test]
fn atomic_ops_round_trip_and_reject_invalid_handles() {
    let ctx = VmContext::new();
    let h = typed::atomic_new(&ctx, 10);
    assert_eq!(typed::atomic_load(&h).unwrap(), 10);
    assert_eq!(typed::atomic_fetch_add(&h, 5).unwrap(), 10);
    assert_eq!(typed::atomic_load(&h).unwrap(), 15);
    assert_eq!(typed::atomic_compare_exchange(&h, 99, 20).unwrap(), 15);
    assert_eq!(typed::atomic_compare_exchange(&h, 15, 20).unwrap(), 15);
    assert_eq!(typed::atomic_load(&h).unwrap(), 20);
    assert_eq!(typed::atomic_exchange(&h, 42).unwrap(), 20);
    typed::atomic_store(&h, -7).unwrap();
    assert_eq!(typed::atomic_load(&h).unwrap(), -7);
    assert!(typed::atomic_load(&Value::Null).is_err());
    assert!(typed::atomic_load(&Value::I64(1)).is_err());
}
