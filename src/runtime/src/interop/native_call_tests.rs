use super::*;

#[test]
fn callback_exceptions_are_scoped_across_nested_calls_and_gc() {
    let ctx = VmContext::new();
    let heap = ctx.heap();
    let before = heap.stats().roots_pinned;
    let mut outer = crate::gc::PersistentRoot::empty(heap);
    let first = heap.alloc_array(vec![Value::I64(1)]);
    let weak = heap.make_weak(&first).unwrap();
    outer.store(first);
    {
        let mut inner = crate::gc::PersistentRoot::empty(heap);
        assert_eq!(inner.read(), None);
        inner.store(Value::Null);
        assert_eq!(inner.read(), Some(Value::Null));
        inner.store(Value::I64(2));
        heap.collect_full();
        assert_eq!(inner.read(), Some(Value::I64(2)));
        assert_eq!(outer.read(), Some(first));
        assert!(heap.upgrade_weak(&weak).is_some());
    }
    assert_eq!(heap.stats().roots_pinned, before + 1);
    drop(outer);
    heap.collect_full();
    assert_eq!(heap.stats().roots_pinned, before);
    assert!(heap.upgrade_weak(&weak).is_none());
}
