use super::super::{
    TaskRuntime, timer::{TimerAction, TimerTarget},
    types::{WaitKind, WaitSlot, WAIT_CANCELED, WAIT_TIMEOUT, WAIT_WAITING},
};

#[test]
fn cancel_node_dag_cascades_downward_and_fires_callbacks_lifo_without_affecting_ancestors() {
    let rt = TaskRuntime::new();
    let root = rt.new_cancel_node(0);
    let child_a = rt.new_cancel_node(root);
    let child_b = rt.new_cancel_node(root);
    let external_src = rt.new_cancel_node(0);
    let bound = rt.new_cancel_node(child_a);
    rt.link_cancel_child(external_src, bound);

    assert!(rt.cancellation.register_callback(bound, 11));
    assert!(rt.cancellation.register_callback(bound, 22));

    // Canceling `external_src` cancels `bound`, leaves `root`, `child_a`, `child_b` untouched!
    let fired = rt.cancel_node_cascade(external_src);
    assert_eq!(fired, vec![22, 11]);
    assert_eq!(rt.pop_fired_callback(), 22);
    assert_eq!(rt.pop_fired_callback(), 11);
    assert_eq!(rt.pop_fired_callback(), 0);
    assert!(rt.cancellation.is_canceled(external_src));
    assert!(rt.cancellation.is_canceled(bound));
    assert!(!rt.cancellation.is_canceled(root));
    assert!(!rt.cancellation.is_canceled(child_a));
    assert!(!rt.cancellation.is_canceled(child_b));

    // Cascading `root` now cancels `child_a` and `child_b`.
    rt.cancel_node_cascade(root);
    assert!(rt.cancellation.is_canceled(root));
    assert!(rt.cancellation.is_canceled(child_a));
    assert!(rt.cancellation.is_canceled(child_b));
}

#[test]
fn releasing_finished_tasks_and_scopes_reclaims_their_cancel_nodes() {
    let rt = TaskRuntime::new();
    for _ in 0..4 {
        let scope = rt.new_cancel_node(0);
        let tasks: Vec<_> = (0..1024).map(|_| rt.new_cancel_node(scope)).collect();
        for task in tasks {
            rt.cancellation.release_owner(task);
        }
        assert_eq!(rt.cancellation.nodes.with(scope, |node| node.children.len()), Some(0));
        rt.cancellation.release_owner(scope);
        assert_eq!(rt.cancellation.diagnostic_len(), Some(0));
    }
}

#[test]
fn a_retired_branch_delivers_its_remaining_callback_before_reclamation() {
    let rt = TaskRuntime::new();
    let parent = rt.new_cancel_node(0);
    let child = rt.new_cancel_node(parent);
    assert!(rt.cancellation.register_callback(child, 11));

    rt.cancellation.release_owner(child);
    rt.cancellation.release_owner(parent);

    assert_eq!(rt.cancel_node_cascade(parent), vec![11]);
    assert_eq!(rt.pop_fired_callback(), 11);
    assert_eq!(rt.cancellation.diagnostic_len(), Some(0));
}

#[test]
fn a_retired_node_keeps_its_wait_slot_binding_until_the_wait_exits() {
    let rt = TaskRuntime::new();
    let node = rt.new_cancel_node(0);
    assert!(rt.cancellation.bind_wait(node, 22));
    rt.cancellation.release_owner(node);
    assert_eq!(rt.cancellation.nodes.with(node, |node| node.bound_wait_slots.len()), Some(1));

    rt.cancellation.unbind_wait(node, 22);
    assert_eq!(rt.cancellation.diagnostic_len(), Some(0));
}

#[derive(Debug, Default, PartialEq, Eq)]
struct CancelSnapshot {
    active: usize,
    retired_exported: usize,
    retired_other: usize,
    wait_bindings: usize,
    callbacks: usize,
}

// Inspect only a quiescent runtime. Return false to avoid copying a potentially
// large list of node IDs into the observation itself.
fn cancel_snapshot(rt: &TaskRuntime) -> CancelSnapshot {
    let mut snapshot = CancelSnapshot::default();
    let _ = rt.cancellation.nodes.collect_ids(|node| {
        if !node.owner_released {
            snapshot.active += 1;
        } else if node.token_exports != 0 {
            snapshot.retired_exported += 1;
        } else {
            snapshot.retired_other += 1;
        }
        snapshot.wait_bindings += node.bound_wait_slots.len();
        snapshot.callbacks += node.callback_ids.len();
        false
    });
    snapshot
}

#[test]
fn cancel_snapshot_distinguishes_exported_tokens_from_transient_bindings() {
    let rt = TaskRuntime::new();
    let scope = rt.new_cancel_node(0);
    let saved = rt.new_cancel_node(scope);
    rt.cancellation.export_token(saved);
    rt.cancellation.release_owner(saved);

    for _ in 0..1000 {
        let task = rt.new_cancel_node(scope);
        assert!(!rt.cancellation.is_canceled(task));
        assert!(rt.cancellation.register_callback(task, 11));
        assert!(rt.cancellation.bind_wait(task, 22));
        rt.cancellation.release_owner(task);
        rt.cancellation.unregister_callback(task, 11);
        rt.cancellation.unbind_wait(task, 22);
    }
    assert_eq!(cancel_snapshot(&rt), CancelSnapshot {
        active: 1,
        retired_exported: 1,
        ..CancelSnapshot::default()
    });

    // The scope must still deliver cancellation to the completed task's token.
    assert!(rt.cancel_node_cascade(scope).is_empty());
    rt.cancellation.release_owner(scope);
    assert!(rt.cancellation.is_canceled(saved));
    let bound = rt.new_cancel_node(0);
    rt.link_cancel_child(saved, bound);
    assert!(rt.cancellation.is_canceled(bound));
    rt.cancellation.unlink(saved, bound);
    rt.cancellation.release_owner(bound);
    let snapshot = cancel_snapshot(&rt);
    assert_eq!(snapshot.active, 0);
    assert_eq!(snapshot.retired_exported, 1);
    assert_eq!(snapshot.callbacks, 0);
    assert_eq!(snapshot.wait_bindings, 0);
}

#[test]
fn export_reachability_bounds_retired_nodes_by_live_copies() {
    let rt = TaskRuntime::new();
    let mut ring = [0u64; 100];
    let mut dropped = Vec::new();
    for batch in 1..=5 {
        let scope = rt.new_cancel_node(0);
        for i in 0..1000 {
            let task = rt.new_cancel_node(scope);
            rt.cancellation.export_token(task);
            let index = i % ring.len();
            if ring[index] != 0 {
                dropped.push(ring[index]);
            }
            ring[index] = task;
            rt.cancellation.release_owner(task);
        }
        rt.cancellation.release_owner(scope);
        let before = cancel_snapshot(&rt);
        assert_eq!(before.retired_exported, 1000 + if batch == 1 { 0 } else { ring.len() });
        for id in dropped.drain(..) { rt.cancellation.release_export(id); }
        let after = cancel_snapshot(&rt);
        assert_eq!(after, CancelSnapshot {
            retired_exported: ring.len(),
            retired_other: 1, // current scope is still the tokens' parent
            ..CancelSnapshot::default()
        });
        eprintln!(
            "batch={batch} inline_node_bytes={} retired_before={} retired_after={}",
            std::mem::size_of::<super::CancelNode>(),
            before.retired_exported + before.retired_other,
            after.retired_exported + after.retired_other,
        );
    }
    for id in ring { rt.cancellation.release_export(id); }
    assert_eq!(cancel_snapshot(&rt), CancelSnapshot::default());
}

#[test]
fn export_reachability_preserves_parent_cancellation_and_cross_thread_binding() {
    let rt = TaskRuntime::new();
    let parent = rt.new_cancel_node(0);
    let token = rt.new_cancel_node(parent);
    rt.cancellation.export_token(token);
    rt.cancellation.release_owner(token);
    let copy = token;
    let bound = rt.new_cancel_node(0);
    std::thread::scope(|threads| {
        let runtime = &rt;
        threads.spawn(move || runtime.link_cancel_child(copy, bound));
    });
    // Even if all token copies die during the binding, its secondary edge
    // must still propagate a later cancellation from the primary parent.
    rt.cancellation.release_export(token);
    assert!(!rt.cancellation.is_canceled(bound));
    rt.cancel_node_cascade(parent);
    assert!(rt.cancellation.is_canceled(bound));
    rt.cancellation.unlink(token, bound);
    rt.cancellation.unlink(token, bound);
    rt.cancellation.release_owner(bound);
    rt.cancellation.release_owner(parent);
    assert_eq!(cancel_snapshot(&rt), CancelSnapshot::default());
}

#[test]
fn export_reachability_defers_reclamation_until_wait_and_callback_exit() {
    let rt = TaskRuntime::new();
    let token = rt.new_cancel_node(0);
    rt.cancellation.export_token(token);
    let slot = rt.alloc_id();
    rt.wait_slots.insert(slot, WaitSlot::new(0, WaitKind::Delay, token));
    assert!(rt.cancellation.bind_wait(token, slot));
    assert!(rt.cancellation.register_callback(token, 11));
    rt.cancellation.release_owner(token);
    rt.cancellation.release_export(token);
    assert_eq!(cancel_snapshot(&rt).wait_bindings, 1);
    assert!(rt.win_wait_slot(slot, WAIT_TIMEOUT, 0));
    assert_eq!(rt.cancel_node_cascade(token), vec![11]);
    assert_eq!(rt.take_and_cleanup_wait_slot(slot).unwrap().outcome(), (WAIT_TIMEOUT, 0));
    assert_eq!(rt.pop_fired_callback(), 11);
    assert_eq!(rt.pop_fired_callback(), 0);
    assert_eq!(cancel_snapshot(&rt), CancelSnapshot::default());

    let fresh = rt.new_cancel_node(0);
    assert_ne!(fresh, token);
    rt.fire_timer_action(TimerAction::CancelNode { node_id: token });
    assert!(!rt.cancellation.is_canceled(fresh));
    rt.cancellation.release_owner(fresh);
}

#[test]
fn detached_cascade_preserves_callbacks_and_respects_intervening_slot_winners() {
    let rt = TaskRuntime::new();
    let root = rt.new_cancel_node(0);
    let child = rt.new_cancel_node(root);
    let first = rt.alloc_id();
    let second = rt.alloc_id();
    for slot in [first, second] {
        rt.wait_slots.insert(slot, WaitSlot::new(0, WaitKind::Delay, child));
        assert!(rt.cancellation.bind_wait(child, slot));
    }
    assert!(rt.cancellation.register_callback(root, 1));
    assert!(rt.cancellation.register_callback(child, 2));
    assert!(rt.cancellation.register_callback(child, 3));

    let work = rt.cancellation.cascade(root);
    assert!(rt.cancellation.is_canceled(child));
    assert_eq!(rt.pop_fired_callback(), 0);
    assert_eq!(rt.wait_slots.outcome(first), Some((WAIT_WAITING, 0)));
    assert!(!rt.cancellation.register_callback(child, 4));
    assert!(!rt.cancellation.bind_wait(child, rt.alloc_id()));
    assert!(rt.cancel_node_cascade(root).is_empty());
    assert!(rt.win_wait_slot(first, WAIT_TIMEOUT, 7));
    assert_eq!(rt.deliver_cancellation(work), vec![1, 3, 2]);

    assert_eq!(rt.take_and_cleanup_wait_slot(first).unwrap().outcome(), (WAIT_TIMEOUT, 7));
    assert_eq!(rt.take_and_cleanup_wait_slot(second).unwrap().outcome(), (WAIT_CANCELED, 0));
    for expected in [1, 3, 2, 0] {
        assert_eq!(rt.pop_fired_callback(), expected);
    }
}

#[test]
fn linking_to_an_already_canceled_parent_delivers_existing_child_work_once() {
    let rt = TaskRuntime::new();
    let source = rt.new_cancel_node(0);
    let bound = rt.new_cancel_node(0);
    assert!(rt.cancellation.register_callback(bound, 17));
    let slot = rt.alloc_id();
    rt.wait_slots.insert(slot, WaitSlot::new(0, WaitKind::Delay, bound));
    assert!(rt.cancellation.bind_wait(bound, slot));
    rt.cancel_node_cascade(source);
    rt.link_cancel_child(source, bound);
    assert!(rt.cancel_node_cascade(bound).is_empty());
    assert_eq!(rt.pop_fired_callback(), 17);
    assert_eq!(rt.pop_fired_callback(), 0);
    assert_eq!(rt.take_and_cleanup_wait_slot(slot).unwrap().outcome(), (WAIT_CANCELED, 0));
}

#[test]
fn linked_source_propagates_and_disposes_cleanly() {
    let rt = TaskRuntime::new();
    let p1 = rt.new_cancel_node(0);
    let p2 = rt.new_cancel_node(0);
    let child = rt.new_cancel_node(0);
    assert!(!rt.cancellation.link_linked_parent(p1, child));
    assert!(!rt.cancellation.link_linked_parent(p2, child));

    // Dispose detaches both parents so subsequent parent cancel does not affect child,
    // while child's IsCanceled remains queryable until owner release.
    rt.dispose_cancel_source(child);
    rt.cancel_node_cascade(p1);
    assert!(!rt.cancellation.is_canceled(child));

    // Re-link to already-canceled p1 reports true immediately.
    assert!(rt.cancellation.link_linked_parent(p1, child));
    rt.cancel_node_cascade(child);
    assert!(rt.cancellation.is_canceled(child));

    rt.cancellation.release_owner(child);
    rt.cancellation.release_owner(p1);
    rt.cancellation.release_owner(p2);
    assert_eq!(cancel_snapshot(&rt), CancelSnapshot::default());
}

#[test]
fn linked_source_gc_reclaims_extra_parents_without_dispose() {
    let rt = TaskRuntime::new();
    let p1 = rt.new_cancel_node(0);
    let p2 = rt.new_cancel_node(0);
    let child = rt.new_cancel_node(0);
    assert!(!rt.cancellation.link_linked_parent(p1, child));
    assert!(!rt.cancellation.link_linked_parent(p2, child));

    // Release owners of both parents first: they stay alive only because child references them.
    rt.cancellation.release_owner(p1);
    rt.cancellation.release_owner(p2);
    assert_eq!(cancel_snapshot(&rt).retired_other, 2);

    // Releasing child's owner without explicit Dispose must unlink both extra_parents and reclaim all 3 nodes.
    rt.cancellation.release_owner(child);
    assert_eq!(cancel_snapshot(&rt), CancelSnapshot::default());
}

