use super::*;

#[test]
fn last_child_can_finish_before_join_slot_is_published() {
    let scopes = ScopeRegistry::default();
    scopes.insert(1, false, 2, false);
    assert!(scopes.attach_child(1));
    assert_eq!(scopes.begin_join(1, || 4), Some(4));
    assert!(!scopes.attach_child(1));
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
        assert!(scopes.attach_child(1));
        assert!(scopes.attach_child(1));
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

#[test]
fn harvested_faults_keep_original_pins_until_drop() {
    let heap = Heap::new(Default::default());
    let value = heap.alloc_array(vec![Value::I64(7)]);
    let weak = heap.make_weak(&value).unwrap();
    let root = heap.pin_persistent_root(value);
    let other = heap.pin_persistent_root(Value::Null);
    let faults = HarvestedFaults { heap: &heap, entries: vec![(1, root), (2, other)] };
    heap.collect_full();
    assert!(heap.upgrade_weak(&weak).is_some());
    assert!(heap.read_root(root).is_some());
    drop(faults);
    assert!(heap.read_root(root).is_none());
    assert!(heap.read_root(other).is_none());
    heap.collect_full();
    assert!(heap.upgrade_weak(&weak).is_none());
}

#[test]
fn scope_harvest_preserves_order_and_releases_faults_once() {
    let heap = Heap::new(Default::default());
    let rt = TaskRuntime::new();
    rt.scopes.insert(1, true, 0, false);
    let before = heap.stats().roots_pinned;
    for _ in [3, 4] {
        assert!(rt.scopes.attach_child(1));
    }
    for id in [4, 3] {
        rt.on_scope_child_settled(&heap, 1, id, TASK_FAULTED, Value::I64(id as i64));
    }
    assert_eq!(heap.stats().roots_pinned, before + 2);
    let Value::Array(result) = rt.scope_harvest_faults(&heap, 1) else {
        panic!("missing fault array");
    };
    assert_eq!(result.borrow().iter_boxed().collect::<Vec<_>>(), [Value::I64(4), Value::I64(3)]);
    assert_eq!(heap.stats().roots_pinned, before);
    assert_eq!(rt.scope_harvest_faults(&heap, 1), Value::Null);
}

#[test]
fn open_scope_reclaims_completed_and_canceled_task_records_immediately() {
    use super::super::types::{TaskEntry, TaskRecord, TASK_CANCELED, TASK_COMPLETED, TASK_EXECUTING};
    use smallvec::SmallVec;

    let ctx = crate::vm::VmContext::new();
    let heap = ctx.heap();
    let rt = TaskRuntime::new();
    let scope_id = rt.scope_new(ctx.exec(), true) as u64;

    for i in 0..5_000u64 {
        let tid = rt.alloc_id_for(ctx.exec());
        assert!(rt.scopes.attach_child(scope_id));
        rt.tasks.insert(
            tid,
            TaskRecord {
                scope_id,
                cancel_node_id: 0,
                active_cancel_node_id: 0,
                deadline_ns: 0,
                status: TASK_EXECUTING,
                completion_order: 0,
                detached: false,
                exception_observed: false,
                handle_collected: i % 2 == 0,
                cancel_requested: false,
                completing: false,
                task_obj_root: None,
                entry: TaskEntry::None,
                waiters: SmallVec::new(),
                streams: Vec::new(),
            },
        );
        let status = if i % 3 == 0 { TASK_CANCELED } else { TASK_COMPLETED };
        let claim = rt.tasks.claim(tid, false).unwrap();
        let pubd = claim.publish(status).unwrap();
        assert_eq!(pubd.scope_id, scope_id);
        rt.on_scope_child_settled(heap, scope_id, tid, status, Value::Null);
        if i % 2 != 0 {
            rt.tasks.handle_collected(tid);
        }
    }

    // While the scope is still open and active, zero completed/canceled TaskRecords leak.
    assert_eq!(rt.scopes.diagnostic_len(), Some(1));
    assert_eq!(rt.tasks.diagnostic_len(), Some(0));

    // A faulted child with a collected handle IS retained until scope_harvest_faults reads exception_observed.
    let fault_tid = rt.alloc_id_for(ctx.exec());
    assert!(rt.scopes.attach_child(scope_id));
    rt.tasks.insert(
        fault_tid,
        TaskRecord {
            scope_id,
            cancel_node_id: 0,
            active_cancel_node_id: 0,
            deadline_ns: 0,
            status: TASK_EXECUTING,
            completion_order: 0,
            detached: false,
            exception_observed: false,
            handle_collected: false,
            cancel_requested: false,
            completing: false,
            task_obj_root: None,
            entry: TaskEntry::None,
            waiters: SmallVec::new(),
            streams: Vec::new(),
        },
    );
    let claim = rt.tasks.claim(fault_tid, false).unwrap();
    let _ = claim.publish(TASK_FAULTED).unwrap();
    rt.on_scope_child_settled(heap, scope_id, fault_tid, TASK_FAULTED, Value::I64(99));
    rt.tasks.handle_collected(fault_tid);
    assert_eq!(rt.tasks.diagnostic_len(), Some(1));

    let Value::Array(faults) = rt.scope_harvest_faults(heap, scope_id) else {
        panic!("expected fault array");
    };
    assert_eq!(faults.borrow().len(), 1);
    assert_eq!(rt.tasks.diagnostic_len(), Some(0));
    assert_eq!(rt.scopes.diagnostic_len(), Some(0));
}
