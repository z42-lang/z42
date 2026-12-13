use super::*;

#[test]
fn last_child_can_finish_before_join_slot_is_published() {
    let scopes = ScopeRegistry::default();
    scopes.insert(1, false, 2, false);
    assert!(scopes.attach_child(1, 3));
    assert_eq!(scopes.begin_join(1, || 4), Some(4));
    assert!(!scopes.attach_child(1, 5));
    assert!(!scopes.drained(1));
    let actions = scopes.settle(1, 3, None).unwrap();
    assert_eq!(actions.wake, Some(4));
    assert_eq!(actions.cancel, None);
    assert!(scopes.drained(1));
    assert_eq!(scopes.begin_join(1, || panic!("no slot needed")), None);
    assert!(scopes.take(1).unwrap().join_wait_slot.is_none());
    assert_eq!(scopes.diagnostic_len(), Some(0));
}

#[test]
fn only_the_first_unsupervised_fault_requests_cancellation() {
    let heap = Heap::new(Default::default());
    let before = heap.stats().roots_pinned;
    for (supervise, canceled, expected) in [(false, false, Some(2)), (true, false, None), (false, true, None)] {
        let scopes = ScopeRegistry::default();
        scopes.insert(1, supervise, 2, canceled);
        assert!(scopes.attach_child(1, 3));
        assert!(scopes.attach_child(1, 4));
        let first = scopes.settle(1, 3, Some(heap.pin_persistent_root(Value::I64(3)))).unwrap();
        assert_eq!(first.cancel, expected);
        assert_eq!(first.wake, None);
        assert_eq!(scopes.begin_join(1, || 5), Some(5));
        let last = scopes.settle(1, 4, Some(heap.pin_persistent_root(Value::I64(4)))).unwrap();
        assert_eq!(last.cancel, None);
        assert_eq!(last.wake, Some(5));
        assert_eq!(scopes.cleanup_errors(1), 1);
        let record = scopes.take(1).unwrap();
        assert_eq!(record.faulted_children.len(), 2);
        for (_, root) in record.faulted_children {
            heap.unpin_root(root);
        }
        assert_eq!(heap.stats().roots_pinned, before);
    }
}

#[test]
fn fault_after_scope_removal_releases_its_root() {
    let heap = Heap::new(Default::default());
    let before = heap.stats().roots_pinned;
    let rt = TaskRuntime::new();
    rt.scopes.insert(1, false, 2, false);
    drop(rt.scopes.take(1).unwrap());
    rt.on_scope_child_settled(&heap, 1, 3, TASK_FAULTED, Value::I64(7));
    assert_eq!(heap.stats().roots_pinned, before);
}
