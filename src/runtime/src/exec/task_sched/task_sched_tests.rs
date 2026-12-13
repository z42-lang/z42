//! Concurrency unit tests for `TaskRuntime`: single-winner `WaitSlot` CAS race,
//! `ExecOwner` task-aware `Monitor` ownership & epoch signal subscription, and
//! hierarchical `CancelNode` DAG cascade.

use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc, Barrier,
};

use crate::object::{Acquired, ExecOwner, Monitor, MonitorWaker};

use super::types::{
    WaitKind, WaitSlot, WAIT_CANCELED, WAIT_READY, WAIT_TIMEOUT, WAIT_WAITING,
};
use super::TaskRuntime;

#[test]
fn wait_slot_single_winner_cas_race_allows_exactly_one_winner() {
    for round in 0..64u32 {
        let slot = Arc::new(WaitSlot::new(
            42,
            WaitKind::AnyTask(Arc::from([])),
            0,
            None,
        ));
        let barrier = Arc::new(Barrier::new(8));
        let wins = Arc::new(AtomicUsize::new(0));
        let mut handles = Vec::with_capacity(8);

        for tid in 0..8u32 {
            let slot_c = Arc::clone(&slot);
            let bar_c = Arc::clone(&barrier);
            let wins_c = Arc::clone(&wins);
            let winner_code = match (tid + round) % 3 {
                0 => WAIT_READY,
                1 => WAIT_CANCELED,
                _ => WAIT_TIMEOUT,
            };
            handles.push(std::thread::spawn(move || {
                bar_c.wait();
                if slot_c.try_win(winner_code, tid + 100) {
                    wins_c.fetch_add(1, Ordering::SeqCst);
                }
            }));
        }

        for h in handles {
            h.join().unwrap();
        }
        assert_eq!(wins.load(Ordering::SeqCst), 1);
        let (winner, hint) = slot.outcome();
        assert_ne!(winner, WAIT_WAITING);
        assert!((100..108).contains(&hint));
    }
}

#[derive(Debug)]
struct CountingWaker(AtomicUsize);

impl MonitorWaker for CountingWaker {
    fn wake(&self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

#[test]
fn monitor_distinguishes_distinct_task_owners_on_same_os_thread_and_tracks_signal_epoch() {
    let mon = Monitor::new();
    let t1 = ExecOwner::Task(101);
    let t2 = ExecOwner::Task(202);

    assert_eq!(mon.acquire(t1), Acquired::Taken);
    assert_eq!(mon.acquire(t1), Acquired::HeldByCaller);
    // Same OS thread, different logical TaskId -> HeldByAnother, NOT recursive!
    assert_eq!(mon.acquire(t2), Acquired::HeldByAnother);
    assert!(!mon.release(t2));

    let ep0 = mon.signal_epoch();
    let waker = Arc::new(CountingWaker(AtomicUsize::new(0)));
    let subscription = Arc::downgrade(&(waker.clone() as Arc<dyn MonitorWaker>));
    assert!(mon.subscribe_signal_if_epoch(ep0, &subscription));
    assert!(mon.release(t1));
    assert_eq!(waker.0.load(Ordering::SeqCst), 1);
    assert_eq!(mon.signal_epoch(), ep0 + 1);
    // Stale epoch subscription rejects immediately without losing wakeup.
    assert!(!mon.subscribe_signal_if_epoch(ep0, &subscription));
}

#[test]
fn releasing_an_unchanged_channel_keeps_selector_subscription_valid() {
    let mon = Monitor::new();
    let owner = ExecOwner::Task(101);
    let waker = Arc::new(CountingWaker(AtomicUsize::new(0)));
    let subscription = Arc::downgrade(&(waker.clone() as Arc<dyn MonitorWaker>));
    let epoch = mon.signal_epoch();

    assert_eq!(mon.acquire(owner), Acquired::Taken);
    assert!(mon.release_unchanged(owner));
    assert!(mon.subscribe_signal_if_epoch(epoch, &subscription));
    assert_eq!(waker.0.load(Ordering::SeqCst), 0);

    assert_eq!(mon.acquire(owner), Acquired::Taken);
    assert!(mon.release(owner));
    assert_eq!(waker.0.load(Ordering::SeqCst), 1);
}

#[test]
fn cancel_node_dag_cascades_downward_and_fires_callbacks_lifo_without_affecting_ancestors() {
    let rt = TaskRuntime::new();
    let root = rt.new_cancel_node(0);
    let child_a = rt.new_cancel_node(root);
    let child_b = rt.new_cancel_node(root);
    let external_src = rt.new_cancel_node(0);
    let bound = rt.new_cancel_node(child_a);
    rt.link_cancel_child(external_src, bound);

    assert!(rt.register_cancel_callback(bound, 11));
    assert!(rt.register_cancel_callback(bound, 22));

    // Canceling `external_src` cancels `bound`, leaves `root`, `child_a`, `child_b` untouched!
    let fired = rt.cancel_node_cascade(external_src);
    assert_eq!(fired, vec![22, 11]);
    assert_eq!(rt.pop_fired_callback(), 22);
    assert_eq!(rt.pop_fired_callback(), 11);
    assert_eq!(rt.pop_fired_callback(), 0);
    assert!(rt.is_cancel_node_canceled(external_src));
    assert!(rt.is_cancel_node_canceled(bound));
    assert!(!rt.is_cancel_node_canceled(root));
    assert!(!rt.is_cancel_node_canceled(child_a));
    assert!(!rt.is_cancel_node_canceled(child_b));

    // Cascading `root` now cancels `child_a` and `child_b`.
    rt.cancel_node_cascade(root);
    assert!(rt.is_cancel_node_canceled(root));
    assert!(rt.is_cancel_node_canceled(child_a));
    assert!(rt.is_cancel_node_canceled(child_b));
}

#[test]
fn releasing_finished_tasks_and_scopes_reclaims_their_cancel_nodes() {
    let rt = TaskRuntime::new();
    for _ in 0..4 {
        let scope = rt.new_cancel_node(0);
        let tasks: Vec<_> = (0..1024).map(|_| rt.new_cancel_node(scope)).collect();
        for task in tasks {
            rt.release_cancel_owner(task);
        }
        assert_eq!(rt.cancel_nodes.with(scope, |node| node.children.len()), Some(0));
        rt.release_cancel_owner(scope);
        assert!(rt.cancel_nodes.collect_ids(|_| true).is_empty());
    }
}

#[test]
fn a_retired_branch_delivers_its_remaining_callback_before_reclamation() {
    let rt = TaskRuntime::new();
    let parent = rt.new_cancel_node(0);
    let child = rt.new_cancel_node(parent);
    assert!(rt.register_cancel_callback(child, 11));

    rt.release_cancel_owner(child);
    rt.release_cancel_owner(parent);

    assert_eq!(rt.cancel_node_cascade(parent), vec![11]);
    assert_eq!(rt.pop_fired_callback(), 11);
    assert!(rt.cancel_nodes.collect_ids(|_| true).is_empty());
}

#[test]
fn a_retired_node_keeps_its_wait_slot_binding_until_the_wait_exits() {
    let rt = TaskRuntime::new();
    let node = rt.new_cancel_node(0);
    assert!(rt.bind_wait_slot_to_cancel(node, 22));
    rt.release_cancel_owner(node);
    assert_eq!(rt.cancel_nodes.with(node, |node| node.bound_wait_slots.len()), Some(1));

    rt.unbind_wait_slot_from_cancel(node, 22);
    assert!(rt.cancel_nodes.collect_ids(|_| true).is_empty());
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
    let _ = rt.cancel_nodes.collect_ids(|node| {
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
    rt.export_cancel_token(saved);
    rt.release_cancel_owner(saved);

    for _ in 0..1000 {
        let task = rt.new_cancel_node(scope);
        assert!(!rt.is_cancel_node_canceled(task));
        assert!(rt.register_cancel_callback(task, 11));
        assert!(rt.bind_wait_slot_to_cancel(task, 22));
        rt.release_cancel_owner(task);
        rt.unregister_cancel_callback(task, 11);
        rt.unbind_wait_slot_from_cancel(task, 22);
    }
    assert_eq!(cancel_snapshot(&rt), CancelSnapshot {
        active: 1,
        retired_exported: 1,
        ..CancelSnapshot::default()
    });

    // The scope must still deliver cancellation to the completed task's token.
    assert!(rt.cancel_node_cascade(scope).is_empty());
    rt.release_cancel_owner(scope);
    assert!(rt.is_cancel_node_canceled(saved));
    let bound = rt.new_cancel_node(0);
    rt.link_cancel_child(saved, bound);
    assert!(rt.is_cancel_node_canceled(bound));
    rt.unlink_cancel_node(saved, bound);
    rt.release_cancel_owner(bound);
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
            rt.export_cancel_token(task);
            let index = i % ring.len();
            if ring[index] != 0 {
                dropped.push(ring[index]);
            }
            ring[index] = task;
            rt.release_cancel_owner(task);
        }
        rt.release_cancel_owner(scope);
        let before = cancel_snapshot(&rt);
        assert_eq!(before.retired_exported, 1000 + if batch == 1 { 0 } else { ring.len() });
        for id in dropped.drain(..) { rt.release_cancel_export(id); }
        let after = cancel_snapshot(&rt);
        assert_eq!(after, CancelSnapshot {
            retired_exported: ring.len(),
            retired_other: 1, // current scope is still the tokens' parent
            ..CancelSnapshot::default()
        });
        eprintln!(
            "batch={batch} inline_node_bytes={} retired_before={} retired_after={}",
            std::mem::size_of::<super::types::CancelNode>(),
            before.retired_exported + before.retired_other,
            after.retired_exported + after.retired_other,
        );
    }
    for id in ring { rt.release_cancel_export(id); }
    assert_eq!(cancel_snapshot(&rt), CancelSnapshot::default());
}

#[test]
fn export_reachability_preserves_parent_cancellation_and_cross_thread_binding() {
    let rt = TaskRuntime::new();
    let parent = rt.new_cancel_node(0);
    let token = rt.new_cancel_node(parent);
    rt.export_cancel_token(token);
    rt.release_cancel_owner(token);
    let copy = token;
    let bound = rt.new_cancel_node(0);
    std::thread::scope(|threads| {
        let runtime = &rt;
        threads.spawn(move || runtime.link_cancel_child(copy, bound));
    });
    // Even if all token copies die during the binding, its secondary edge
    // must still propagate a later cancellation from the primary parent.
    rt.release_cancel_export(token);
    assert!(!rt.is_cancel_node_canceled(bound));
    rt.cancel_node_cascade(parent);
    assert!(rt.is_cancel_node_canceled(bound));
    rt.unlink_cancel_node(token, bound);
    rt.unlink_cancel_node(token, bound);
    rt.release_cancel_owner(bound);
    rt.release_cancel_owner(parent);
    assert_eq!(cancel_snapshot(&rt), CancelSnapshot::default());
}

#[test]
fn export_reachability_defers_reclamation_until_wait_and_callback_exit() {
    let rt = TaskRuntime::new();
    let token = rt.new_cancel_node(0);
    rt.export_cancel_token(token);
    let slot = rt.alloc_id();
    rt.wait_slots.insert(slot, WaitSlot::new(0, WaitKind::Delay, token, None));
    assert!(rt.bind_wait_slot_to_cancel(token, slot));
    assert!(rt.register_cancel_callback(token, 11));
    rt.release_cancel_owner(token);
    rt.release_cancel_export(token);
    assert_eq!(cancel_snapshot(&rt).wait_bindings, 1);
    assert!(rt.win_wait_slot(slot, WAIT_TIMEOUT, 0));
    assert_eq!(rt.cancel_node_cascade(token), vec![11]);
    assert_eq!(rt.take_and_cleanup_wait_slot(slot).unwrap().outcome(), (WAIT_TIMEOUT, 0));
    assert_eq!(rt.pop_fired_callback(), 11);
    assert_eq!(rt.pop_fired_callback(), 0);
    assert_eq!(cancel_snapshot(&rt), CancelSnapshot::default());

    let fresh = rt.new_cancel_node(0);
    assert_ne!(fresh, token);
    rt.fire_timer_action(super::timer::TimerAction::CancelNode { node_id: token });
    assert!(!rt.is_cancel_node_canceled(fresh));
    rt.release_cancel_owner(fresh);
}

fn task_fixture(ctx: &crate::vm::VmContext, id: i64) -> crate::object::Value {
    use crate::object::{FieldSlot, NativeData, TypeDesc, Value, tokens::TypeId};
    use crate::zpkg::NameIndex;
    let mut field_index = NameIndex::new();
    field_index.insert("_id".into(), 0);
    let td = Arc::new(TypeDesc {
        class_flags: 0, visibility: 0, name: "Task".into(), base_name: None,
        fields: vec![FieldSlot { name: "_id".into(), type_tag: "long".into(), visibility: 0 }],
        field_index, vtable: Vec::new(), vtable_index: NameIndex::new(),
        cold: None, id: TypeId::UNRESOLVED,
    });
    ctx.heap().alloc_object(td, vec![Value::I64(id)], NativeData::None)
}

#[test]
fn wait_ids_preserve_order_duplicates_and_invalid_element_errors() {
    use crate::object::Value;
    let ctx = crate::vm::VmContext::new();
    let a = task_fixture(&ctx, 7);
    let b = task_fixture(&ctx, 3);
    let ids = |items| TaskRuntime::extract_task_ids(&ctx.heap().alloc_array(items));
    assert_eq!(ids(vec![a, b, a]).unwrap(), [7, 3, 7]);
    assert!(ids(vec![]).unwrap().is_empty());
    assert!(matches!(ids(vec![a, Value::Null]), Err(super::BuiltinError::Exception { .. })));
    assert!(ids(vec![Value::I64(1)]).is_err());
}

#[test]
#[ignore = "run optimized with --ignored --nocapture"]
fn vm_cost_task_ids() {
    let ctx = crate::vm::VmContext::new();
    let task = task_fixture(&ctx, 12);
    for n in [4, 256, 4096] {
        let tasks = ctx.heap().alloc_array(vec![task; n]);
        let start = std::time::Instant::now();
        for _ in 0..(1_048_576 / n) {
            std::hint::black_box(TaskRuntime::extract_task_ids(&tasks).unwrap());
        }
        println!("tasks {n} {:?}", start.elapsed());
    }
}

#[test]
fn spawned_root_is_live_only_while_owned_by_the_quantum() {
    let ctx = crate::vm::VmContext::new();
    let heap = ctx.heap();
    let env = heap.alloc_array(vec![]);
    let weak = heap.make_weak(&env).unwrap();
    let root = crate::gc::PersistentRoot::adopt(heap, Some(heap.pin_persistent_root(env)));
    heap.collect_full();
    assert_eq!(root.read(), Some(env));
    drop(root);
    heap.collect_full();
    assert!(heap.upgrade_weak(&weak).is_none());
}

#[test]
fn closing_scope_rejects_new_children() {
    let ctx = crate::vm::VmContext::new();
    let rt = TaskRuntime::new();
    let id = rt.scope_new(&ctx, false) as u64;
    rt.scope_join(&ctx, id).unwrap();
    assert!(!rt.attach_child(id, 7));
    rt.scope_harvest_faults(&ctx, id);
    assert_eq!(rt.scope_cancel_node(id), None);
}

fn empty_module() -> crate::metadata::Module {
    crate::metadata::Module::new(crate::zpkg::image::ModuleData {
        name: "test".into(),
        string_pool: vec![],
        classes: vec![],
        func_index: Default::default(),
    }, vec![], Default::default())
}

#[test]
fn failed_start_releases_task_and_scope_without_managed_fault() {
    use crate::exec::stack_guard;
    use crate::object::{tokens::FnId, Value};
    let _guard = stack_guard::FATAL_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let ctx = crate::vm::VmContext::new();
    let rt = Arc::new(TaskRuntime::new());
    let scope = rt.scope_new(&ctx, false) as u64;
    let task = task_fixture(&ctx, 0);
    let id = rt.spawn_task(&ctx, &task, scope, &Value::FuncRef(FnId(77)), false).unwrap() as u64;
    assert_eq!(ctx.exec().pop_local_ready(), Some(id));
    let slot = rt.alloc_id();
    rt.wait_slots.insert(slot, WaitSlot::new(0, WaitKind::AnyTask(Arc::from([id])), 0, None));
    let root = rt.tasks.with_mut(id, |r| {
        r.waiters.push((slot, 3));
        r.task_obj_root.unwrap()
    }).unwrap();

    let err = rt.run_task_quantum(&ctx, &empty_module(), id).unwrap_err();
    assert!(err.to_string().contains("unknown spawned FnId 77"));
    assert!(stack_guard::is_fatal(&ctx));
    assert!(stack_guard::take_report().unwrap().contains("unknown spawned FnId 77"));
    assert_eq!(rt.task_status(id), super::TASK_FAULTED as i32);
    assert_eq!(rt.take_and_cleanup_wait_slot(slot).unwrap().outcome(), (WAIT_READY, 3));
    assert!(ctx.heap().read_root(root).is_none());
    assert_eq!(rt.scopes.with(scope, |s| s.active_children), Some(0));
    assert_eq!(rt.scope_harvest_faults(&ctx, scope), Value::Null);
    assert_eq!(cancel_snapshot(&rt), CancelSnapshot::default());
}

#[test]
fn corrupt_continuation_releases_wait_target_and_retires_detached_task_once() {
    use crate::exec::stack_guard;
    use crate::object::{tokens::FnId, Value};
    let _guard = stack_guard::FATAL_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let ctx = crate::vm::VmContext::new();
    let rt = Arc::new(TaskRuntime::new());
    let task = task_fixture(&ctx, 0);
    let id = rt.spawn_task(&ctx, &task, 0, &Value::FuncRef(FnId(77)), true).unwrap() as u64;
    assert_eq!(ctx.exec().pop_local_ready(), Some(id));
    let target = ctx.heap().pin_persistent_root(task_fixture(&ctx, 9));
    let cont_root = ctx.heap().pin_persistent_root(Value::Null);
    let wait_slot_id = rt.alloc_id();
    let mut slot = WaitSlot::new(id, WaitKind::SingleTask { target_task_id: 9, rethrow: true }, 0, None);
    slot.target_root = Some(target);
    rt.wait_slots.insert(wait_slot_id, slot);
    rt.tasks.with_mut(id, |r| {
        r.entry = super::types::TaskEntry::Continuation {
            cont_root, wait_slot_id, cancel_shielded: true,
        };
    });

    let module = empty_module();
    let _ = stack_guard::fatal_error(&ctx, "original failure");
    let err = rt.run_task_quantum(&ctx, &module, id).unwrap_err();
    assert!(err.to_string().contains("corrupt continuation"));
    assert!(stack_guard::take_report().unwrap().contains("original failure"));
    assert!(rt.take_and_cleanup_wait_slot(wait_slot_id).is_none());
    assert!(ctx.heap().read_root(target).is_none());
    assert!(ctx.heap().read_root(cont_root).is_none());
    assert!(!ctx.exec().is_cancel_shielded());
    assert_eq!(ctx.exec().current_task_id(), 0);
    rt.run_task_quantum(&ctx, &module, id).unwrap();
    assert_eq!(rt.active_detached.load(Ordering::Acquire), 0);
    assert_eq!(cancel_snapshot(&rt), CancelSnapshot::default());
}

#[test]
#[ignore = "run optimized with --ignored --nocapture"]
fn vm_cost_find_first_completed() {
    use crate::object::Value;
    let ctx = crate::vm::VmContext::new();
    let rt = Arc::new(TaskRuntime::new());
    let mut roots = ctx.heap().pinned_roots();
    let task = task_fixture(&ctx, 0);
    roots.pin(task);
    let id = rt.promise_new(&ctx, &task, true).unwrap() as u64;
    assert!(rt.promise_complete(&ctx, &empty_module(), id, None, 0, &Value::Null).unwrap());
    for n in [4, 256, 4096] {
        let tasks = ctx.heap().alloc_array(vec![task; n]);
        roots.pin(tasks);
        for success in [true, false] {
            let start = std::time::Instant::now();
            for _ in 0..(262_144 / n) {
                std::hint::black_box(rt.find_first_completed(&tasks, success).unwrap());
            }
            println!("first {success} {n} {:?}", start.elapsed());
        }
    }
}

#[test]
#[ignore = "run optimized with --ignored --nocapture"]
fn vm_cost_stale_signal() {
    use crate::object::Value;
    let ctx = crate::vm::VmContext::new();
    let rt = Arc::new(TaskRuntime::new());
    let module = empty_module();
    let mut roots = ctx.heap().pinned_roots();
    let monitor = crate::exec::builtins::exec_builtin_value(&ctx, "__monitor_new", &[]).unwrap();
    roots.pin(monitor);
    for n in [4, 256, 4096] {
        let monitors = ctx.heap().alloc_array(vec![monitor; n]);
        roots.pin(monitors);
        let epochs = ctx.heap().alloc_array(vec![Value::I64(-1); n]);
        roots.pin(epochs);
        let start = std::time::Instant::now();
        for _ in 0..(262_144 / n) {
            std::hint::black_box(rt.wait_signals(&rt, &ctx, &module, &monitors, &epochs, 0).unwrap());
        }
        println!("stale {n} {:?}", start.elapsed());
    }
}

#[test]
fn first_completed_observes_order_cutoff_and_checks_the_tail() {
    use crate::object::Value;
    let ctx = crate::vm::VmContext::new();
    let rt = Arc::new(TaskRuntime::new());
    let module = empty_module();
    let mut roots = ctx.heap().pinned_roots();
    let mut promise = || {
        let task = task_fixture(&ctx, 0);
        roots.pin(task);
        let id = rt.promise_new(&ctx, &task, true).unwrap() as u64;
        (task, id)
    };
    let (late, late_id) = promise();
    let (early, early_id) = promise();
    let (failed, failed_id) = promise();
    let tasks = ctx.heap().alloc_array(vec![late, failed, early, early]);
    roots.pin(tasks);
    assert_eq!(rt.find_first_completed(&tasks, true).unwrap(), -1);
    assert!(rt.promise_complete(&ctx, &module, early_id, None, 0, &Value::Null).unwrap());
    assert!(rt.promise_complete(&ctx, &module, failed_id, None, 1, &Value::I64(1)).unwrap());
    assert!(rt.promise_complete(&ctx, &module, late_id, None, 0, &Value::Null).unwrap());
    assert_eq!(rt.find_first_completed(&tasks, true).unwrap(), 2);
    assert_eq!(rt.find_first_completed(&tasks, false).unwrap(), 1);
    assert_eq!(rt.first_settled(&[late_id, failed_id, early_id, early_id], |_| true), Some(2));
    // A completion at the snapshot boundary belongs to the next scan.
    rt.next_completion.store(2, Ordering::Relaxed);
    assert_eq!(rt.find_first_completed(&tasks, false).unwrap(), -1);
    let bad_tail = ctx.heap().alloc_array(vec![early, Value::Null]);
    assert!(matches!(rt.find_first_completed(&bad_tail, true), Err(super::BuiltinError::Exception { .. })));
    assert_eq!(rt.find_first_completed(&ctx.heap().alloc_array(vec![]), true).unwrap(), -1);
}

#[test]
fn signal_wait_skips_invalid_pairs_and_cleans_up_stale_subscription() {
    use crate::object::Value;
    let ctx = crate::vm::VmContext::new();
    let rt = Arc::new(TaskRuntime::new());
    let module = empty_module();
    let mut roots = ctx.heap().pinned_roots();
    let monitor = crate::exec::builtins::exec_builtin_value(&ctx, "__monitor_new", &[]).unwrap();
    roots.pin(monitor);
    let monitors = ctx.heap().alloc_array(vec![Value::Null, monitor, monitor, monitor]);
    roots.pin(monitors);
    let epochs = ctx.heap().alloc_array(vec![Value::I64(-1), Value::Null, Value::I64(-1)]);
    roots.pin(epochs);
    assert!(matches!(rt.wait_signals(&rt, &ctx, &module, &monitors, &Value::Null, 0),
        Err(super::BuiltinError::Argument(_))));
    assert_eq!(rt.wait_signals(&rt, &ctx, &module, &monitors, &epochs, 0).unwrap(), 1);
    assert_eq!(rt.wait_slots.diagnostic_len(), Some(0));
    assert!(!ctx.exec().has_async_cont());
}

#[test]
#[ignore = "run optimized with --ignored --nocapture"]
fn vm_cost_selector_retry() {
    use crate::object::{NativeData, Value};
    let ctx = crate::vm::VmContext::new();
    let rt = Arc::new(TaskRuntime::new());
    let module = empty_module();
    let mut roots = ctx.heap().pinned_roots();
    let monitor = crate::exec::builtins::exec_builtin_value(&ctx, "__monitor_new", &[]).unwrap();
    roots.pin(monitor);
    let Value::Object(obj) = monitor else { panic!() };
    let NativeData::Monitor(mon) = obj.borrow().native().clone() else { panic!() };
    for n in [2, 16, 256] {
        let monitors = ctx.heap().alloc_array(vec![monitor; n]);
        roots.pin(monitors);
        let mut epochs = vec![Value::I64(mon.signal_epoch() as i64); n];
        epochs[n - 1] = Value::I64(-1);
        let epochs = ctx.heap().alloc_array(epochs);
        roots.pin(epochs);
        let start = std::time::Instant::now();
        for _ in 0..(262_144 / n) {
            std::hint::black_box(rt.wait_signals(&rt, &ctx, &module, &monitors, &epochs, 0).unwrap());
        }
        println!("retry {n} {:?} runtime weak refs {}", start.elapsed(), Arc::weak_count(&rt));
        let owner = ExecOwner::Task(101);
        assert!(mon.try_enter_owner(owner));
        let start = std::time::Instant::now();
        assert!(mon.release(owner));
        println!("release {n} {:?}", start.elapsed());
    }
}

#[test]
fn quiet_monitor_releases_retired_selectors_and_still_wakes_the_live_slot() {
    use crate::object::{NativeData, Value};
    let ctx = crate::vm::VmContext::new();
    let rt = Arc::new(TaskRuntime::new());
    let module = empty_module();
    let mut roots = ctx.heap().pinned_roots();
    let monitor = crate::exec::builtins::exec_builtin_value(&ctx, "__monitor_new", &[]).unwrap();
    roots.pin(monitor);
    let Value::Object(obj) = monitor else { panic!() };
    let NativeData::Monitor(mon) = obj.borrow().native().clone() else { panic!() };
    let monitors = ctx.heap().alloc_array(vec![monitor; 2]);
    roots.pin(monitors);
    let stale = ctx.heap().alloc_array(vec![Value::I64(0), Value::I64(-1)]);
    roots.pin(stale);
    let fresh = ctx.heap().alloc_array(vec![Value::I64(0); 2]);
    roots.pin(fresh);
    let baseline = Arc::weak_count(&rt);
    for _ in 0..64 {
        assert_eq!(rt.wait_signals(&rt, &ctx, &module, &monitors, &stale, 0).unwrap(), 1);
        assert!(!ctx.exec().has_async_cont());
        assert_eq!(Arc::weak_count(&rt), baseline);
    }
    for winner in [WAIT_CANCELED, WAIT_TIMEOUT, WAIT_READY] {
        rt.wait_signals(&rt, &ctx, &module, &monitors, &fresh, 0).unwrap();
        assert!(ctx.exec().take_async_cont().is_some());
        let ids = rt.wait_slots.collect_ids(|_| true);
        assert_eq!(ids.len(), 1);
        if winner == WAIT_READY {
            let owner = ExecOwner::Task(101);
            assert!(mon.try_enter_owner(owner));
            assert!(mon.release(owner));
        } else {
            assert!(rt.win_wait_slot(ids[0], winner, 0));
        }
        assert_eq!(rt.take_and_cleanup_wait_slot(ids[0]).unwrap().outcome(), (winner, 0));
        assert_eq!(Arc::weak_count(&rt), baseline);
    }
}
