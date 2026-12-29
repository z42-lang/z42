//! Concurrency unit tests for `TaskRuntime`: single-winner `WaitSlot` CAS race and
//! `ExecOwner` task-aware `Monitor` ownership & epoch signal subscription.

use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc, Barrier,
};

use crate::object::{Acquired, ExecOwner, Monitor, MonitorWaker};

use super::types::{
    WaitGroup, WaitMode, WaitKind, WaitSlot, WAIT_CANCELED, WAIT_READY, WAIT_TIMEOUT, WAIT_WAITING,
};
use super::TaskRuntime;

#[test]
fn wait_slot_single_winner_cas_race_allows_exactly_one_winner() {
    for round in 0..64u32 {
        let slot = Arc::new(WaitSlot::new(
            42,
            WaitKind::Group(WaitGroup::new(vec![], WaitMode::AnySettled)),
            0,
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
    fn wake(&self) -> bool {
        self.0.fetch_add(1, Ordering::SeqCst);
        true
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

fn task_fixture(ctx: &crate::vm::VmContext, id: i64) -> crate::object::Value {
    use crate::object::{FieldSlot, NativeData, TypeDesc, Value, tokens::TypeId};
    use crate::zpkg::NameIndex;
    let mut field_index = NameIndex::new();
    field_index.insert("_id".into(), 0);
    field_index.insert("_result".into(), 1);
    field_index.insert("_exception".into(), 2);
    let td = Arc::new(TypeDesc {
        class_flags: 0, visibility: 0, name: "Task".into(), base_name: None,
        fields: vec![
            FieldSlot { name: "_id".into(), type_tag: "long".into(), visibility: 0 },
            FieldSlot { name: "_result".into(), type_tag: "long".into(), visibility: 0 },
            FieldSlot { name: "_exception".into(), type_tag: "object".into(), visibility: 0 },
        ],
        field_index, vtable: Vec::new(), owner_assembly: Default::default(), vtable_index: NameIndex::new(),
        cold: None, id: TypeId::UNRESOLVED,
    });
    ctx.heap().alloc_object(td, vec![Value::I64(id), Value::Null, Value::Null], NativeData::None)
}

#[test]
fn completion_claim_rolls_back_and_publishes_late_subscribers_once() {
    use crate::object::Value;
    let ctx = crate::vm::VmContext::new();
    let rt = Arc::new(TaskRuntime::new());
    let task = task_fixture(&ctx, 0);
    let id = rt.promise_new(ctx.heap(), &task, true).unwrap() as u64;
    let before = rt.tasks.cutoff();
    let claim = rt.tasks.claim(id, true).unwrap();
    assert!(rt.tasks.claim(id, true).is_none());
    assert!(rt.tasks.subscribe(id, 10, 7));
    assert_eq!(rt.task_status(id), super::TASK_SUSPENDED as i32);
    drop(claim);
    assert_eq!(rt.tasks.cutoff(), before);

    let claim = rt.tasks.claim(id, true).unwrap();
    assert!(rt.tasks.subscribe(id, 11, 8));
    let published = claim.publish(super::TASK_COMPLETED).unwrap();
    assert_eq!(published.waiters.as_slice(), &[(10, 7), (11, 8)]);
    assert_eq!(rt.tasks.cutoff(), before + 1);
    assert!(!rt.tasks.subscribe(id, 12, 9));
    assert!(rt.tasks.claim(id, true).is_none());
    let root = published.root.unwrap();
    assert!(matches!(ctx.heap().read_root(root), Some(Value::Object(_))));
    ctx.heap().unpin_root(root);
}

#[test]
fn missing_manual_promise_target_allows_a_valid_retry() {
    use crate::object::Value;
    let ctx = crate::vm::VmContext::new();
    let rt = Arc::new(TaskRuntime::new());
    let module = empty_module();
    let task = task_fixture(&ctx, 0);
    let id = rt.promise_new(ctx.heap(), &task, false).unwrap() as u64;
    let Value::Object(target) = task else { panic!() };
    assert!(rt.promise_complete(&ctx, &module, id, None, 0, &Value::I64(1)).is_err());
    assert!(rt.promise_complete(&ctx, &module, id, Some(&target), 0, &Value::I64(2)).unwrap());
    assert!(!rt.promise_complete(&ctx, &module, id, Some(&target), 0, &Value::I64(3)).unwrap());
    assert_eq!(super::read_task_field(&target, "_result"), Value::I64(2));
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
    let id = rt.scope_new(ctx.exec(), false) as u64;
    rt.scope_join(ctx.heap(), ctx.exec(), id).unwrap();
    assert!(!rt.scopes.attach_child(id));
    rt.scope_harvest_faults(ctx.heap(), id);
    assert_eq!(rt.scopes.cancel_node(id), None);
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
    let ctx = crate::vm::VmContext::new();
    let rt = Arc::new(TaskRuntime::new());
    let scope = rt.scope_new(ctx.exec(), false) as u64;
    let task = task_fixture(&ctx, 0);
    let id = rt.spawn_task(ctx.heap(), ctx.exec(), &task, scope, &Value::FuncRef(FnId(77)), false).unwrap() as u64;
    assert_eq!(ctx.exec().pop_local_ready(), Some(id));
    let slot = rt.alloc_id();
    rt.wait_slots.insert(slot, WaitSlot::new(0, WaitKind::Group(WaitGroup::new(vec![id], WaitMode::AnySettled)), 0));
    assert!(rt.tasks.subscribe(id, slot, 3));
    let root = rt.tasks.with(id, |r| r.task_obj_root.unwrap()).unwrap();
    assert_eq!(rt.tasks.observe_terminal(id), None);
    assert_eq!(rt.tasks.with(id, |r| r.exception_observed), Some(false));

    // A join and an ordinary subscriber must both observe the failed start.
    rt.scope_join(ctx.heap(), ctx.exec(), scope).unwrap();
    let (join, _) = ctx.exec().take_async_suspend().unwrap();
    assert_ne!(join, 0);
    assert!(!rt.wait_slots.ready(join));

    let err = rt.run_task_quantum(&ctx, &empty_module(), id).unwrap_err();
    assert!(err.to_string().contains("unknown spawned FnId 77"));
    assert!(stack_guard::is_fatal(&ctx));
    assert!(stack_guard::take_report(&ctx).unwrap().contains("unknown spawned FnId 77"));
    assert_eq!(rt.task_status(id), super::TASK_FAULTED as i32);
    assert_eq!(rt.take_and_cleanup_wait_slot(slot).unwrap().outcome(), (WAIT_READY, 3));
    assert!(ctx.heap().read_root(root).is_none());
    assert!(rt.scopes.drained(scope));
    assert_eq!(rt.take_and_cleanup_wait_slot(join).unwrap().outcome(), (WAIT_READY, 0));
    assert!(rt.take_and_cleanup_wait_slot(join).is_none());
    assert!(rt.scopes.cancel_node(scope).is_some());
    assert_eq!(rt.scope_harvest_faults(ctx.heap(), scope), Value::Null);
    assert_eq!(rt.cancellation.diagnostic_len(), Some(0));
}

#[test]
fn retired_wait_owns_target_until_delivery_or_unwind() {
    use crate::object::Value;
    let ctx = crate::vm::VmContext::new();
    let heap = ctx.heap();
    let rt = Arc::new(TaskRuntime::new());
    let task = task_fixture(&ctx, 0);
    let task_id = rt.promise_new(ctx.heap(), &task, false).unwrap() as u64;
    let array = heap.alloc_array(vec![task, task]);
    let baseline = heap.stats().roots_pinned;
    for unwind in [false, true] {
        assert_eq!(rt.wait_any_settled(&ctx, &array).unwrap(), -1);
        assert!(ctx.exec().take_async_suspend().is_some());
        let [id] = rt.wait_slots.ids()[..] else { panic!("one suspended wait expected") };
        assert!(rt.win_wait_slot(id, WAIT_READY, 1));
        let retired = rt.retire_wait(heap, id).unwrap();
        assert!(rt.retire_wait(heap, id).is_none());
        assert_eq!(retired.outcome, (WAIT_READY, 1));
        assert!(matches!(retired.target.read(), Some(Value::Array(_))));
        assert_eq!(heap.stats().roots_pinned, baseline + 1);
        assert_eq!(rt.tasks.with(task_id, |task| task.waiters.len()), Some(0));
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
            if unwind {
                panic!("interrupted delivery");
            }
            drop(retired);
        }));
        assert_eq!(result.is_err(), unwind);
        assert_eq!(heap.stats().roots_pinned, baseline);
    }
}

#[test]
fn corrupt_continuation_releases_wait_target_and_retires_detached_task_once() {
    use crate::exec::stack_guard;
    use crate::object::{tokens::FnId, Value};
    let ctx = crate::vm::VmContext::new();
    let rt = Arc::new(TaskRuntime::new());
    let task = task_fixture(&ctx, 0);
    let id = rt.spawn_task(ctx.heap(), ctx.exec(), &task, 0, &Value::FuncRef(FnId(77)), true).unwrap() as u64;
    assert_eq!(ctx.exec().pop_local_ready(), Some(id));
    let target = ctx.heap().pin_persistent_root(task_fixture(&ctx, 9));
    let cont_root = ctx.heap().pin_persistent_root(Value::Null);
    let wait_slot_id = rt.alloc_id();
    let mut slot = WaitSlot::new(id, WaitKind::SingleTask { target_task_id: 9, rethrow: true }, 0);
    slot.target_root = Some(target);
    rt.wait_slots.insert(wait_slot_id, slot);
    assert!(rt.tasks.save_continuation(id, cont_root, wait_slot_id, true));

    let module = empty_module();
    let _ = stack_guard::fatal_error(&ctx, "original failure");
    let err = rt.run_task_quantum(&ctx, &module, id).unwrap_err();
    assert!(err.to_string().contains("corrupt continuation"));
    assert!(stack_guard::take_report(&ctx).unwrap().contains("original failure"));
    assert!(rt.take_and_cleanup_wait_slot(wait_slot_id).is_none());
    assert!(ctx.heap().read_root(target).is_none());
    assert!(ctx.heap().read_root(cont_root).is_none());
    assert!(!ctx.exec().is_cancel_shielded());
    assert_eq!(ctx.exec().current_task_id(), 0);
    rt.run_task_quantum(&ctx, &module, id).unwrap();
    assert_eq!(rt.active_detached.load(Ordering::Acquire), 0);
    assert_eq!(rt.cancellation.diagnostic_len(), Some(0));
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
    let id = rt.promise_new(ctx.heap(), &task, true).unwrap() as u64;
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
    let monitor = crate::exec::builtin_dispatch::exec_builtin_value(&ctx, "__monitor_new", &[]).unwrap();
    roots.pin(monitor);
    for n in [4, 256, 4096] {
        let monitors = ctx.heap().alloc_array(vec![monitor; n]);
        roots.pin(monitors);
        let epochs = ctx.heap().alloc_array(vec![Value::I64(-1); n]);
        roots.pin(epochs);
        let start = std::time::Instant::now();
        for _ in 0..(262_144 / n) {
            std::hint::black_box(rt.wait_signals(&ctx, &module, &monitors, &epochs, 0).unwrap());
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
        let id = rt.promise_new(ctx.heap(), &task, true).unwrap() as u64;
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
    rt.tasks.set_cutoff(2);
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
    let monitor = crate::exec::builtin_dispatch::exec_builtin_value(&ctx, "__monitor_new", &[]).unwrap();
    roots.pin(monitor);
    let monitors = ctx.heap().alloc_array(vec![Value::Null, monitor, monitor, monitor]);
    roots.pin(monitors);
    let epochs = ctx.heap().alloc_array(vec![Value::I64(-1), Value::Null, Value::I64(-1)]);
    roots.pin(epochs);
    assert!(matches!(rt.wait_signals(&ctx, &module, &monitors, &Value::Null, 0),
        Err(super::BuiltinError::Argument(_))));
    assert_eq!(rt.wait_signals(&ctx, &module, &monitors, &epochs, 0).unwrap(), 1);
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
    let monitor = crate::exec::builtin_dispatch::exec_builtin_value(&ctx, "__monitor_new", &[]).unwrap();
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
            std::hint::black_box(rt.wait_signals(&ctx, &module, &monitors, &epochs, 0).unwrap());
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
    let monitor = crate::exec::builtin_dispatch::exec_builtin_value(&ctx, "__monitor_new", &[]).unwrap();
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
        assert_eq!(rt.wait_signals(&ctx, &module, &monitors, &stale, 0).unwrap(), 1);
        assert!(!ctx.exec().has_async_cont());
        assert_eq!(Arc::weak_count(&rt), baseline);
    }
    for winner in [WAIT_CANCELED, WAIT_TIMEOUT, WAIT_READY] {
        rt.wait_signals(&ctx, &module, &monitors, &fresh, 0).unwrap();
        assert!(ctx.exec().take_async_suspend().is_some());
        let ids = rt.wait_slots.ids();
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

#[test]
fn wait_registry_assigns_resume_to_exactly_one_side_of_park() {
    let early = TaskRuntime::new();
    let late = TaskRuntime::new();
    let id = early.alloc_id();
    assert_eq!(id, late.alloc_id());
    for rt in [&early, &late] {
        rt.wait_slots.insert(id, WaitSlot::new(17, WaitKind::Delay, 0));
        assert!(!rt.wait_slots.ready(id));
    }
    assert!(early.win_wait_slot(id, WAIT_READY, 4));
    assert!(!early.wait_slots.park(id));
    assert!(early.ready.drain().is_empty());
    assert!(!late.wait_slots.ready(id));

    assert!(late.wait_slots.park(id));
    assert!(late.win_wait_slot(id, WAIT_TIMEOUT, 7));
    assert!(!late.win_wait_slot(id, WAIT_CANCELED, 0));
    assert_eq!(late.ready.drain(), [17]);
    assert_eq!(early.take_and_cleanup_wait_slot(id).unwrap().outcome(), (WAIT_READY, 4));
    assert_eq!(late.take_and_cleanup_wait_slot(id).unwrap().outcome(), (WAIT_TIMEOUT, 7));
    assert!(late.wait_slots.ready(id));
    assert!(!late.wait_slots.park(id));
    assert!(!late.win_wait_slot(id, WAIT_READY, 0));
}

#[test]
fn root_slot_completion_during_idle_check_never_enqueues_a_task() {
    let rt = TaskRuntime::new();
    let id = rt.alloc_id();
    rt.wait_slots.insert(id, WaitSlot::new(0, WaitKind::Delay, 0));
    std::thread::scope(|scope| {
        let (checked, start) = std::sync::mpsc::channel();
        let runtime = &rt;
        scope.spawn(move || {
            start.recv().unwrap();
            assert!(runtime.win_wait_slot(id, WAIT_READY, 0));
        });
        rt.ready.wait_if_idle(|| {
            assert!(!rt.wait_slots.ready(id));
            checked.send(()).unwrap();
            false
        });
    });
    assert!(rt.wait_slots.ready(id));
    assert!(!rt.win_wait_slot(id, WAIT_TIMEOUT, 0));
    drop(rt.take_and_cleanup_wait_slot(id).unwrap());
    assert!(rt.wait_slots.ready(id));
    assert!(rt.ready.drain().is_empty());
}

#[test]
fn nested_bindings_restore_the_carrier_without_leaking_into_task_waits() {
    let ctx = crate::vm::VmContext::new();
    let exec = ctx.exec();
    let rt = Arc::new(TaskRuntime::new());
    let (prev, node) = rt.bind_cancel_enter(exec, 0);
    let original = rt.push_deadline(exec, 5000);
    let outer = rt.current_deadline_ns(exec);
    assert!(outer > 0);
    assert_eq!(rt.push_deadline(exec, 10000), outer);
    assert_eq!(rt.wait_context(exec), (0, node, outer));

    let task = task_fixture(&ctx, 0);
    let id = rt.promise_new(ctx.heap(), &task, false).unwrap() as u64;
    exec.set_current_task_id(id);
    assert_eq!(rt.wait_context(exec), (id, 0, 0));
    let (parent, local) = rt.bind_cancel_enter(exec, node);
    let before = rt.push_deadline(exec, 100);
    let deadline = rt.current_deadline_ns(exec);
    assert!(deadline > 0);
    let shield = exec.enter_cancel_shield();
    assert_eq!(rt.wait_context(exec), (id, 0, 0));
    exec.exit_cancel_shield(shield);
    assert_eq!(rt.wait_context(exec), (id, local, deadline));
    rt.restore_deadline(exec, before);
    rt.bind_cancel_exit(exec, parent, node, local);
    assert_eq!(rt.wait_context(exec), (id, 0, 0));
    exec.set_current_task_id(0);
    assert_eq!(rt.wait_context(exec), (0, node, outer));
    rt.restore_deadline(exec, outer);
    rt.restore_deadline(exec, original);
    rt.bind_cancel_exit(exec, prev, 0, node);
    assert_eq!(rt.wait_context(exec), (0, 0, 0));
}

#[test]
fn missing_task_retires_both_roots_instead_of_parking() {
    let ctx = crate::vm::VmContext::new();
    let rt = TaskRuntime::new();
    let heap = ctx.heap();
    let target = heap.pin_persistent_root(task_fixture(&ctx, 9));
    let continuation = heap.pin_persistent_root(task_fixture(&ctx, 42));
    let slot_id = rt.alloc_id();
    let mut slot = WaitSlot::new(42, WaitKind::SingleTask { target_task_id: 9, rethrow: true }, 0);
    slot.target_root = Some(target);
    rt.wait_slots.insert(slot_id, slot);
    assert!(!rt.save_or_retire(heap, 42, continuation, slot_id, false));
    assert!(heap.read_root(continuation).is_none());
    assert!(heap.read_root(target).is_none());
    assert!(rt.take_and_cleanup_wait_slot(slot_id).is_none());
}

#[test]
fn failed_synchronous_capture_releases_the_wait_and_its_target() {
    use crate::tasks::async_cont::{capture_frame, Suspension};
    use crate::exec::stack::stack_tests::test_function;
    use crate::object::Value;
    use crate::zpkg::ir::{BasicBlock, BuiltinInsn, Instruction, Terminator};

    let ctx = crate::vm::VmContext::new();
    let rt = &ctx.core().exec().task_runtime;
    let task = task_fixture(&ctx, 0);
    let task_id = rt.promise_new(ctx.heap(), &task, false).unwrap() as u64;
    let array = ctx.heap().alloc_array(vec![task, task]);
    let baseline = ctx.heap().stats().roots_pinned;
    let mut f = test_function("capture", &["object"], vec![]);
    f.blocks.push(BasicBlock {
        label: "entry".into(),
        instructions: vec![Instruction::Builtin(Box::new(BuiltinInsn {
            dst: 1, name: "__async_suspend".into(), args: Box::new([0]),
        }))],
        terminator: Terminator::Ret { reg: Some(0) },
    });
    assert_eq!(f.live_regs_after_suspend(0, 0), &[0]);
    assert_eq!(rt.wait_any_settled(&ctx, &array).unwrap(), -1);
    let [slot] = rt.wait_slots.ids()[..] else { panic!("one wait expected") };
    assert_eq!(ctx.heap().stats().roots_pinned, baseline + 1);
    let bad = Value::StructRef { idx: 99, frame_id: 123 };
    assert!(capture_frame(&ctx, &f, 0, 0, 0, 1, Suspension::AwaitTask, &[bad], &[], &[]).is_err());
    assert!(!ctx.exec().has_async_cont());
    assert_eq!(ctx.heap().stats().roots_pinned, baseline);
    assert_eq!(rt.tasks.with(task_id, |task| task.waiters.len()), Some(0));
    assert!(!rt.win_wait_slot(slot, WAIT_READY, 0));
}

#[test]
fn synchronous_rejection_retires_parked_targets_even_after_an_early_wake() {
    let ctx = crate::vm::VmContext::new();
    let rt = &ctx.core().exec().task_runtime;
    let task = task_fixture(&ctx, 0);
    let id = rt.promise_new(ctx.heap(), &task, false).unwrap() as u64;
    let array = ctx.heap().alloc_array(vec![task, task]);
    let baseline = ctx.heap().stats().roots_pinned;
    for wake in [false, true] {
        assert_eq!(rt.wait_any_settled(&ctx, &array).unwrap(), -1);
        let [slot] = rt.wait_slots.ids()[..] else { panic!("one wait expected") };
        if wake {
            assert!(rt.win_wait_slot(slot, WAIT_READY, 1));
        }
        crate::exec::outcome::discard_suspension(&ctx);
        assert!(!ctx.exec().has_async_cont());
        assert!(rt.wait_slots.ids().is_empty());
        assert_eq!(rt.tasks.with(id, |task| task.waiters.len()), Some(0));
        assert_eq!(ctx.heap().stats().roots_pinned, baseline);
        assert!(!rt.win_wait_slot(slot, WAIT_READY, 0));
    }
}

#[test]
fn root_driver_retires_an_unfinished_wait_on_task_failure() {
    check_root_wait_failure(false, false);
    check_root_wait_failure(true, false);
}

#[test]
fn settlement_fatal_before_root_dispatch_retires_wait_without_running_work() {
    check_root_wait_failure(false, true);
}

fn check_root_wait_failure(wake_on_failure: bool, already_fatal: bool) {
    use crate::tasks::async_cont::{capture_frame, Suspension};
    use crate::object::{tokens::FnId, Value};
    use crate::zpkg::ir::{BasicBlock, BuiltinInsn, Instruction, Terminator};

    let ctx = crate::vm::VmContext::new();
    let rt = &ctx.core().exec().task_runtime;
    let target = task_fixture(&ctx, 0);
    let target_id = rt.promise_new(ctx.heap(), &target, false).unwrap() as u64;
    let baseline = ctx.heap().stats().roots_pinned;
    let failing = task_fixture(&ctx, 0);
    rt.spawn_task(ctx.heap(), ctx.exec(), &failing, 0, &Value::FuncRef(FnId(77)), false).unwrap();
    let baseline = if already_fatal { ctx.heap().stats().roots_pinned } else { baseline };
    let other = if wake_on_failure { failing } else { target };
    let array = ctx.heap().alloc_array(vec![target, other]);
    assert_eq!(rt.wait_any_settled(&ctx, &array).unwrap(), -1);
    let [slot] = rt.wait_slots.ids()[..] else { panic!("one wait expected") };
    let mut f = crate::exec::stack::stack_tests::test_function("waiting", &[], vec![]);
    f.blocks.push(BasicBlock {
        label: "entry".into(),
        instructions: vec![Instruction::Builtin(Box::new(BuiltinInsn {
            dst: 0, name: "__async_suspend".into(), args: Box::new([]),
        }))],
        terminator: Terminator::Ret { reg: None },
    });
    capture_frame(&ctx, &f, 0, 0, 0, 0, Suspension::AwaitTask, &[], &[], &[]).unwrap();
    ctx.exec().set_current_task_id(99);
    if already_fatal {
        let _ = crate::exec::stack_guard::fatal_error(&ctx, "another worker failed");
    }
    let error = rt.drive_root_continuation(&ctx, &empty_module()).unwrap_err();
    let expected = if already_fatal { "another worker failed" } else { "unknown spawned FnId 77" };
    assert!(error.to_string().contains(expected), "{error}");
    assert_eq!(ctx.exec().current_task_id(), 99);
    assert!(rt.wait_slots.ids().is_empty());
    assert_eq!(rt.tasks.with(target_id, |r| r.waiters.len()), Some(0));
    assert!(!rt.win_wait_slot(slot, WAIT_READY, 0));
    assert_eq!(ctx.heap().stats().roots_pinned, baseline);
}

#[test]
fn settlement_fatal_overrides_ready_sync_and_async_delivery() {
    use crate::object::Value;
    let ctx = crate::vm::VmContext::new();
    let rt = &ctx.core().exec().task_runtime;
    let task = task_fixture(&ctx, 0);
    let id = rt.promise_new(ctx.heap(), &task, true).unwrap() as u64;
    let module = empty_module();
    rt.complete_task(&ctx, &module, id, super::ExecOutcome::Returned(Some(Value::I64(42))));
    let _ = crate::exec::stack_guard::fatal_error(&ctx, "another worker failed");
    for result in [rt.sync_task(&ctx, &module, &task), rt.await_task(&ctx, &module, &task)] {
        assert!(matches!(result, Err(super::BuiltinError::Internal(ref msg)) if msg.contains("another worker failed")), "{result:?}");
    }
    assert_eq!(rt.tasks.with(id, |r| r.exception_observed), Some(false));
}

#[test]
fn detached_shutdown_stops_after_first_fatal_quantum() {
    use crate::object::{tokens::FnId, Value};
    let ctx = crate::vm::VmContext::new();
    let rt = &ctx.core().exec().task_runtime;
    let mut roots = Vec::new();
    for _ in 0..2 {
        let task = task_fixture(&ctx, 0);
        let id = rt.spawn_task(ctx.heap(), ctx.exec(), &task, 0, &Value::FuncRef(FnId(77)), true).unwrap() as u64;
        let root = ctx.heap().pin_persistent_root(Value::Null);
        let slot = rt.alloc_id();
        assert!(rt.tasks.save_continuation(id, root, slot, true));
        roots.push(root);
    }
    ctx.exec().set_current_task_id(99);
    rt.shutdown_detached_tasks(&ctx, &empty_module());
    assert!(crate::exec::stack_guard::is_fatal(&ctx));
    assert_eq!(ctx.exec().current_task_id(), 99);
    assert!(ctx.heap().read_root(roots[0]).is_none());
    assert!(ctx.heap().read_root(roots[1]).is_some(), "must not run a second task during fatal unwinding");
}

#[test]
fn root_driver_retires_a_park_without_a_caller_frame() {
    let ctx = crate::vm::VmContext::new();
    let rt = &ctx.core().exec().task_runtime;
    let target = task_fixture(&ctx, 0);
    let id = rt.promise_new(ctx.heap(), &target, false).unwrap() as u64;
    let array = ctx.heap().alloc_array(vec![target]);
    let baseline = ctx.heap().stats().roots_pinned;
    assert_eq!(rt.wait_any_settled(&ctx, &array).unwrap(), -1);
    let [slot] = rt.wait_slots.ids()[..] else { panic!("one wait expected") };
    let outcome = rt.drive_root_continuation(&ctx, &empty_module()).unwrap();
    assert!(matches!(outcome, crate::exec::outcome::ExecOutcome::Returned(None)));
    assert!(!rt.win_wait_slot(slot, WAIT_READY, 0));
    assert_eq!(rt.tasks.with(id, |r| r.waiters.len()), Some(0));
    assert_eq!(ctx.heap().stats().roots_pinned, baseline);
}

#[test]
fn settlement_invalid_worker_entry_faults_and_retires_the_root_without_stdlib() {
    use crate::object::{Value, tokens::FnId};
    let ctx = crate::vm::VmContext::with_module(empty_module());
    let rt = &ctx.core().exec().task_runtime;
    let task = task_fixture(&ctx, 0);
    let _task_pin = ctx.heap().pin_all([task]);
    let roots = ctx.heap().stats().roots_pinned;
    crate::exec::builtin_dispatch::exec_builtin(&ctx, "__task_run_blocking", &[task, Value::FuncRef(FnId(77))]).unwrap();
    let (_, id) = TaskRuntime::extract_task(&task).unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while (!super::is_terminal_status(rt.task_status(id) as u8) || ctx.heap().stats().roots_pinned != roots)
        && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    assert_eq!(rt.task_status(id), super::TASK_FAULTED as i32);
    assert_eq!(ctx.heap().stats().roots_pinned, roots);
    assert!(crate::exec::stack_guard::is_fatal(&ctx));
}

#[test]
fn settlement_out_of_range_mode_cannot_publish_success_by_narrowing() {
    use crate::object::Value;
    let ctx = crate::vm::VmContext::with_module(empty_module());
    let rt = &ctx.core().exec().task_runtime;
    let task = task_fixture(&ctx, 0);
    let id = rt.promise_new(ctx.heap(), &task, false).unwrap() as u64;
    let result = crate::exec::builtin_dispatch::exec_builtin(&ctx, "__task_promise_complete",
        &[task, Value::I64(1_i64 << 32), Value::I64(42)]).unwrap();
    assert_eq!(result, Some(Value::Bool(false)));
    assert_eq!(rt.task_status(id), super::TASK_SUSPENDED as i32);
}

#[test]
fn settlement_suspended_is_never_published_as_a_successful_task() {
    let ctx = crate::vm::VmContext::new();
    let rt = &ctx.core().exec().task_runtime;
    let task = task_fixture(&ctx, 0);
    let id = rt.promise_new(ctx.heap(), &task, true).unwrap() as u64;
    rt.complete_task(&ctx, &empty_module(), id, super::ExecOutcome::Suspended);
    assert_eq!(rt.task_status(id), super::TASK_FAULTED as i32);
    assert!(crate::exec::stack_guard::is_fatal(&ctx));
}

#[test]
fn settlement_first_failure_wins_over_a_worker_return() {
    use crate::exec::stack_guard;
    use crate::object::Value;
    let ctx = crate::vm::VmContext::new();
    let rt = &ctx.core().exec().task_runtime;
    let task = task_fixture(&ctx, 0);
    let id = rt.promise_new(ctx.heap(), &task, true).unwrap() as u64;
    let _ = stack_guard::fatal_error(&ctx, "first failure");
    rt.complete_task(&ctx, &empty_module(), id, super::ExecOutcome::Returned(Some(Value::I64(42))));
    assert_eq!(rt.task_status(id), super::TASK_FAULTED as i32);
    assert!(stack_guard::report(&ctx).unwrap().contains("first failure"));
}

#[test]
fn settlement_worker_throw_keeps_the_original_object_and_releases_the_root_once() {
    use crate::object::Value;
    let ctx = crate::vm::VmContext::new();
    let rt = &ctx.core().exec().task_runtime;
    let task = task_fixture(&ctx, 0);
    let Value::Object(target) = task else { panic!() };
    let exc = task_fixture(&ctx, 42);
    let _pin = ctx.heap().pin_all([task, exc]);
    let roots = ctx.heap().stats().roots_pinned;
    let id = rt.promise_new(ctx.heap(), &task, true).unwrap() as u64;
    rt.complete_task(&ctx, &empty_module(), id, super::ExecOutcome::Thrown(exc));
    rt.complete_task(&ctx, &empty_module(), id, super::ExecOutcome::Returned(None));
    assert_eq!(rt.task_status(id), super::TASK_FAULTED as i32);
    assert_eq!(super::read_task_field(&target, "_exception"), exc);
    assert_eq!(ctx.heap().stats().roots_pinned, roots);
}

#[cfg(feature = "jit")]
#[test]
fn jit_suspend_real_task_reuses_registers_and_retires_failed_wait() {
    use crate::exec::frames::VmFrame;
    use crate::object::tokens::UNRESOLVED;
    use crate::zpkg::ir::{BasicBlock, BuiltinInsn, Instruction, Terminator};
    use z42_abi::component::ComponentInterface;
    use z42_rs::engine::services::{AbiRegBuffer, DispatchService};
    use z42_abi::types::AbiValue;

    let dispatch = unsafe {
        &*crate::exec::services::lookup(DispatchService::ID, DispatchService::VERSION)
            .expect("DispatchService")
            .cast::<DispatchService>()
    };

    for active in [true, false] {
        let ctx = crate::vm::VmContext::with_module(empty_module());
        let rt = &ctx.core().exec().task_runtime;
        let task = task_fixture(&ctx, 0);
        let task_id = rt.promise_new(ctx.heap(), &task, false).unwrap() as u64;
        let mut f = crate::exec::stack::stack_tests::test_function("await", &["object"], vec![]);
        f.max_reg = 1;
        for label in ["first", "second"] {
            f.blocks.push(BasicBlock {
                label: label.into(),
                instructions: vec![Instruction::Builtin(Box::new(BuiltinInsn {
                    dst: 1, name: "__await_task".into(), args: Box::new([0]),
                }))],
                terminator: Terminator::Ret { reg: Some(1) },
            });
        }
        let mut regs = [crate::exec::services::val_to_abi(task), AbiValue::NULL];
        let mut frame = z42_rs::engine::layout::NativeFrame {
            regs: AbiRegBuffer { ptr: regs.as_mut_ptr(), len: regs.len(), cap: regs.len() },
            ret: AbiValue::NULL,
            has_ret: 0,
            _pad: [0; 3],
            frame_id: 0,
            method_type_args: z42_abi::types::AbiOpaqueSpan::EMPTY,
        };
        if active {
            crate::exec::push_frame(&ctx, VmFrame::new_abi(&f, &frame.regs));
        }
        let baseline = ctx.heap().stats().roots_pinned;
        let Instruction::Builtin(site) = &f.blocks[1].instructions[0] else { unreachable!() };
        let status = unsafe {
            (dispatch.exec_builtin_frame)(
                &mut frame,
                (&*ctx as *const crate::vm::VmContext).cast(),
                1,
                UNRESOLVED,
                site.name.as_ptr(),
                site.name.len(),
                site.args.as_ptr(),
                site.args.len(),
            )
        };
        if active {
            ctx.exec().pop_frame();
            assert_eq!(status, 2);
            let (slot, cont) = ctx.exec().take_async_suspend().unwrap();
            let (_, tail) = cont.unwrap();
            let meta = crate::object::continuation_meta(&tail).unwrap();
            super::abandon_wait_slot(&ctx, slot);
            assert_eq!((meta.resume_block, meta.resume_instr), (1, 1));
            assert_eq!(meta.call_site_offset, 1 << 16);
        } else {
            assert_eq!(status, 4);
            assert!(crate::exec::stack_guard::is_fatal(&ctx));
        }
        assert!(!ctx.exec().has_async_cont());
        assert_eq!(ctx.heap().stats().roots_pinned, baseline);
        assert_eq!(rt.tasks.with(task_id, |task| task.waiters.len()), Some(0));
    }
}

#[cfg(all(feature = "cli", feature = "debugger-hooks", not(target_arch = "wasm32")))]
#[test]
fn task_inspection_is_bounded_and_does_not_observe_faults() {
    let ctx = crate::vm::VmContext::new();
    let rt = Arc::new(TaskRuntime::new());
    let task = task_fixture(&ctx, 0);
    let id = rt.promise_new(ctx.heap(), &task, false).unwrap() as u64;
    assert!(rt.debug_tasks(0).1);
    assert_eq!(rt.debug_tasks(1).0[0].state, "promise");
    let claim = rt.tasks.claim(id, true).unwrap();
    assert_eq!(rt.debug_tasks(1).0[0].state, "completing");
    claim.publish(super::TASK_FAULTED).unwrap();
    let (rows, truncated) = rt.debug_tasks(1);
    assert!(!truncated);
    assert_eq!(rows[0].id, id);
    assert_eq!(rows[0].state, "faulted");
    assert_eq!(rt.tasks.with(id, |t| t.exception_observed), Some(false));
}

#[test]
fn observe_terminal_with_first_marks_first_observer_once() {
    let ctx = crate::vm::VmContext::new();
    let rt = Arc::new(TaskRuntime::new());
    let task = task_fixture(&ctx, 0);
    let id = rt.promise_new(ctx.heap(), &task, false).unwrap() as u64;
    let claim = rt.tasks.claim(id, true).unwrap();
    claim.publish(super::TASK_FAULTED).unwrap();

    assert_eq!(rt.tasks.observe_terminal_with_first(id), Some((super::TASK_FAULTED, true)));
    assert_eq!(rt.tasks.observe_terminal_with_first(id), Some((super::TASK_FAULTED, false)));
    assert_eq!(rt.tasks.observe_terminal_with_first(id), Some((super::TASK_FAULTED, false)));
}

#[test]
fn poll_budget_is_nonblocking_and_format_task_dump_reports_counts() {
    let ctx = crate::vm::VmContext::new();
    let rt = Arc::new(TaskRuntime::new());
    let module = empty_module();

    // Empty scheduler: poll_budget returns 0 immediately without blocking.
    assert_eq!(rt.poll_budget(&ctx, &module, 16).unwrap(), 0);

    // With a pending promise task and scope, dump reports non-zero counts cleanly.
    let scope = rt.scope_new(ctx.exec(), false) as u64;
    let task = task_fixture(&ctx, 0);
    let _id = rt.promise_new(ctx.heap(), &task, false).unwrap();
    let dump = rt.format_task_dump();
    assert!(dump.contains("--- z42 task runtime dump ---"), "{dump}");
    assert!(dump.contains("task_records:    1"), "{dump}");
    assert!(dump.contains("task_scopes:     1"), "{dump}");
    let _ = scope;
    assert_eq!(rt.poll_budget(&ctx, &module, 0).unwrap(), 0);
}


#[test]
fn cooperative_budget_checks_local_and_global_work_and_skips_idle_yields() {
    let ctx = crate::vm::VmContext::new();
    let rt = TaskRuntime::new();
    for _ in 0..32 { assert!(!rt.should_yield(ctx.exec())); }
    ctx.exec().swap_local_runnext(1);
    for _ in 0..31 { assert!(!rt.should_yield(ctx.exec())); }
    assert!(rt.should_yield(ctx.exec()));
    assert_eq!(ctx.exec().take_local_runnext(), Some(1));
    rt.ready.publish(Some(2));
    assert!((0..32).any(|_| rt.should_yield(ctx.exec())));
}

#[test]
fn completion_streams_keep_publication_order_duplicates_and_abandoned_subscribers_weak() {
    let ctx = crate::vm::VmContext::new();
    let rt = Arc::new(TaskRuntime::new());
    let a = task_fixture(&ctx, 0);
    let b = task_fixture(&ctx, 0);
    let x = rt.promise_new(ctx.heap(), &a, true).unwrap() as u64;
    let y = rt.promise_new(ctx.heap(), &b, true).unwrap() as u64;
    let ids = [x, y, x];
    let live = rt.tasks.stream(&ids).unwrap();
    let retired = Arc::downgrade(&rt.tasks.stream(&ids).unwrap());
    assert!(retired.upgrade().is_none());
    rt.tasks.claim(y, true).unwrap().publish(super::TASK_COMPLETED).unwrap();
    rt.tasks.claim(x, true).unwrap().publish(super::TASK_COMPLETED).unwrap();
    let late = rt.tasks.stream(&ids).unwrap();
    for queue in [live, late] {
        assert_eq!(queue.state.lock().ready.iter().map(|p| p.1).collect::<Vec<_>>(), [1, 0, 2]);
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn blocked_base_workers_trigger_compensation_on_subsequent_enqueue() {
    let ctx = crate::vm::VmContext::with_module(empty_module());
    let rt = &ctx.core().exec().task_runtime;
    rt.bind_vm(Arc::downgrade(ctx.core()), 2, 16);
    rt.worker_pool.set_spawned_base_for_test(2);

    // Simulate all 2 base workers already spawned and entering a blocking native call
    // while the ready queue is empty (so on_worker_blocking_enter spawns 0 compensation workers).
    let counters = ctx.core().diagnostics().counters();
    let base_before = counters.carrier_compensations.load(Ordering::Relaxed);
    ctx.exec().set_scheduler_worker_id(Some(0));
    rt.on_mutator_park_enter(ctx.exec());
    rt.on_mutator_park_enter(ctx.exec());
    ctx.exec().set_scheduler_worker_id(None);
    assert_eq!(counters.carrier_compensations.load(Ordering::Relaxed), base_before);

    // With both base workers blocked (0 idle workers) and new runnable work arriving,
    // ensure_worker must detect the active capacity deficit and spawn a compensation worker.
    rt.ready.publish(Some(999_999));
    rt.worker_pool.ensure_worker();

    assert_eq!(
        counters.carrier_compensations.load(Ordering::Relaxed),
        base_before + 1,
        "ensure_worker must spawn compensation worker when all base workers are blocked"
    );

    ctx.exec().set_scheduler_worker_id(Some(0));
    rt.on_mutator_park_exit(ctx.exec());
    rt.on_mutator_park_exit(ctx.exec());
    ctx.exec().set_scheduler_worker_id(None);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn blocking_pool_fast_aborts_pre_canceled_queued_job_without_invoking_missing_fn() {
    use crate::object::{tokens::FnId, Value};
    let ctx = crate::vm::VmContext::with_module(empty_module());
    let rt = &ctx.core().exec().task_runtime;

    // Bind an already-canceled ambient node so the blocking promise inherits canceled state.
    let cancel_root = rt.new_cancel_node_for(ctx.exec(), 0);
    rt.cancel_node_cascade(cancel_root);
    let (prev_node, bound_node) = rt.bind_cancel_enter(ctx.exec(), cancel_root);

    let task = task_fixture(&ctx, 0);
    let _pin = ctx.heap().pin_all([task]);
    // FnId(77) is invalid and would trigger a VM fatal error if execute_blocking_job ran it!
    crate::exec::builtin_dispatch::exec_builtin(
        &ctx,
        "__task_run_blocking",
        &[task, Value::FuncRef(FnId(77))],
    )
    .unwrap();
    rt.bind_cancel_exit(ctx.exec(), prev_node, cancel_root, bound_node);

    let (_, id) = TaskRuntime::extract_task(&task).unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while !super::is_terminal_status(rt.task_status(id) as u8) && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    // Pre-exec cancel check must settle as CANCELED (or FAULTED in bare empty_module without stdlib Exception type,
    // NEVER hitting FnId(77) fatal VM error!).
    assert!(!crate::exec::stack_guard::is_fatal(&ctx));
    assert!(super::is_terminal_status(rt.task_status(id) as u8));
}

#[test]
fn seven_state_task_fsm_and_presettled_sentinels() {
    use super::types::{
        PRESETTLED_CANCELED_ID, PRESETTLED_FAULTED_ID, PRESETTLED_SUCCEEDED_ID, TASK_CANCELED,
        TASK_COMPLETED, TASK_CREATED, TASK_EXECUTING, TASK_FAULTED, TASK_QUEUED, TASK_SUSPENDED,
    };
    use crate::object::{tokens::FnId, Value};

    let ctx = crate::vm::VmContext::new();
    let rt = Arc::new(TaskRuntime::new());

    // Cold and pre-settled sentinel IDs require zero TaskRegistry entries.
    assert_eq!(rt.task_status(0), TASK_CREATED as i32);
    assert_eq!(rt.task_status(PRESETTLED_SUCCEEDED_ID), TASK_COMPLETED as i32);
    assert_eq!(rt.task_status(PRESETTLED_CANCELED_ID), TASK_CANCELED as i32);
    assert_eq!(rt.task_status(PRESETTLED_FAULTED_ID), TASK_FAULTED as i32);
    assert_eq!(rt.tasks.diagnostic_len(), Some(0));

    // Spawned task transitions: Queued -> Executing -> Suspended -> Queued -> Succeeded.
    let task = task_fixture(&ctx, 0);
    let _pin = ctx.heap().pin_all([task]);
    let tid = rt
        .spawn_task(ctx.heap(), ctx.exec(), &task, 0, &Value::FuncRef(FnId(1)), false)
        .unwrap() as u64;
    assert_eq!(rt.task_status(tid), TASK_QUEUED as i32);

    let _claimed = rt.tasks.take_quantum(tid).unwrap();
    assert_eq!(rt.task_status(tid), TASK_EXECUTING as i32);

    let cont = ctx.heap().pin_persistent_root(Value::I64(1));
    assert!(rt.tasks.save_continuation(tid, cont, 99, false));
    assert_eq!(rt.task_status(tid), TASK_SUSPENDED as i32);

    rt.tasks.mark_queued(tid);
    assert_eq!(rt.task_status(tid), TASK_QUEUED as i32);

    let (entry, _, _) = rt.tasks.take_quantum(tid).unwrap();
    if let super::TaskEntry::Continuation { cont_root, .. } = entry {
        ctx.heap().unpin_root(cont_root);
    }
    assert_eq!(rt.task_status(tid), TASK_EXECUTING as i32);

    let claim = rt.tasks.claim(tid, false).unwrap();
    let pubd = claim.publish(TASK_COMPLETED).unwrap();
    if let Some(root) = pubd.root {
        ctx.heap().unpin_root(root);
    }
    assert_eq!(rt.task_status(tid), TASK_COMPLETED as i32);
}

#[test]
fn native_delay_task_completes_and_cancels_without_worker_quantum() {
    use super::types::{
        PRESETTLED_CANCELED_ID, PRESETTLED_SUCCEEDED_ID, TASK_CANCELED, TASK_COMPLETED,
        TASK_SUSPENDED,
    };

    let ctx = crate::vm::VmContext::new();
    let rt = &ctx.core().exec().task_runtime;

    // Long delay parks as a DelayTimer task and can be canceled cleanly.
    let cancel_task = task_fixture(&ctx, 0);
    let _p1 = ctx.heap().pin_all([cancel_task]);
    assert!(rt.delay_task(ctx.heap(), ctx.exec(), &cancel_task, 60_000).unwrap());
    let (_, cancel_id) = TaskRuntime::extract_task(&cancel_task).unwrap();
    assert_eq!(rt.task_status(cancel_id), TASK_SUSPENDED as i32);
    rt.cancel_task_obj(ctx.heap(), ctx.exec(), &cancel_task);
    let (_, cancel_obj_id) = TaskRuntime::extract_task(&cancel_task).unwrap();
    assert!(
        rt.task_status(cancel_id) == TASK_CANCELED as i32
            || cancel_obj_id == PRESETTLED_CANCELED_ID
    );

    // Short delay settles directly from the timer thread without any worker pool.
    let short_task = task_fixture(&ctx, 0);
    let _p2 = ctx.heap().pin_all([short_task]);
    assert!(rt.delay_task(ctx.heap(), ctx.exec(), &short_task, 1).unwrap());
    let (_, short_id) = TaskRuntime::extract_task(&short_task).unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    loop {
        let status = rt.task_status(short_id);
        let (_, obj_id) = TaskRuntime::extract_task(&short_task).unwrap();
        if status == TASK_COMPLETED as i32 || obj_id == PRESETTLED_SUCCEEDED_ID {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "native delay task did not settle within 2s (status={status}, obj_id={obj_id})"
        );
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

#[test]
fn lazy_cancel_node_task_wakes_parked_wait_slot_on_cancel() {
    use crate::object::{tokens::FnId, Value};

    let ctx = crate::vm::VmContext::new();
    let rt = &ctx.core().exec().task_runtime;

    // Spawned task without an ambient cancel node starts with cancel_node_id == 0.
    let task = task_fixture(&ctx, 0);
    let _pin = ctx.heap().pin_all([task]);
    let tid = rt
        .spawn_task(ctx.heap(), ctx.exec(), &task, 0, &Value::FuncRef(FnId(1)), false)
        .unwrap() as u64;
    let (_, _, cancel_node) = rt.tasks.take_quantum(tid).unwrap();
    assert_eq!(cancel_node, 0, "leaf task should lazily skip CancelNode allocation");

    // Parking a wait slot on this task and canceling it must wake the slot directly.
    let slot_id = rt.alloc_id_for(ctx.exec());
    rt.wait_slots.insert(slot_id, WaitSlot::new(tid, WaitKind::Delay, 0));
    let cont = ctx.heap().pin_persistent_root(Value::I64(7));
    assert!(rt.tasks.save_continuation(tid, cont, slot_id, false));
    assert!(rt.wait_slots.park(slot_id));
    rt.cancel_single_task(tid);
    assert!(
        rt.wait_slots.ready(slot_id),
        "canceling a task with lazy cancel_node_id == 0 must wake its parked wait slot"
    );
    ctx.heap().unpin_root(cont);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn nested_native_park_guard_preserves_blocked_workers_accounting() {
    let ctx = crate::vm::VmContext::with_module(empty_module());
    let rt = &ctx.core().exec().task_runtime;
    rt.bind_vm(Arc::downgrade(ctx.core()), 2, 16);
    rt.worker_pool.set_spawned_base_for_test(2);
    ctx.exec().set_pool_worker(true);

    let outer = crate::threads::safepoint::NativeParkGuard::enter(&ctx);
    let inner = crate::threads::safepoint::NativeParkGuard::enter(&ctx);
    drop(inner);
    drop(outer);

    // Extra exit calls must never underflow blocked_workers.
    rt.on_mutator_park_exit(ctx.exec());
    ctx.exec().set_pool_worker(false);

    let counters = ctx.core().diagnostics().counters();
    let before = counters.carrier_compensations.load(Ordering::Relaxed);
    rt.ready.publish(Some(999_998));
    rt.worker_pool.ensure_worker();
    assert_eq!(
        counters.carrier_compensations.load(Ordering::Relaxed),
        before,
        "unblocked pool must not spawn compensation workers after nested park/unpark"
    );
}

#[test]
fn root_continuation_driver_allows_cooperative_suspension() {
    let ctx = crate::vm::VmContext::new();
    assert_eq!(ctx.exec().current_task_id(), 0);
    assert!(!ctx.exec().can_suspend_as_task());

    ctx.exec().enter_scheduler_driver();
    assert!(
        ctx.exec().can_suspend_as_task(),
        "root continuation driving scheduler must be allowed to suspend cooperatively"
    );
    ctx.exec().exit_scheduler_driver();
    assert!(!ctx.exec().can_suspend_as_task());
}

