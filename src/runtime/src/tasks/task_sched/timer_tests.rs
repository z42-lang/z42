//! Drive deadlines explicitly so timer/cancellation interleavings need no sleeps.
use std::sync::{atomic::Ordering, Arc};

use super::{TimerAction, TimerTarget};
use super::super::TaskRuntime;
use super::super::types::{WaitKind, WaitSlot, PARK_PARKED, WAIT_CANCELED, WAIT_READY, WAIT_TIMEOUT};

fn manual_runtime() -> Arc<TaskRuntime> {
    let rt = Arc::new(TaskRuntime::new());
    // Suppress the wall-clock worker; the test is the only consumer of this heap.
    rt.timers.thread_started.store(true, Ordering::Release);
    rt
}

#[test]
fn fanout_timer_winners_enqueue_each_parked_task_once() {
    let rt = manual_runtime();
    for width in [1, 32, 256] {
        for expected in [WAIT_READY, WAIT_CANCELED, WAIT_TIMEOUT] {
            let scope = rt.new_cancel_node(0);
            let mut parked = Vec::new();
            for _ in 0..width {
                let task = rt.alloc_id();
                let owner = rt.new_cancel_node(scope);
                let slot_id = rt.alloc_id();
                let slot = WaitSlot::new(task, WaitKind::Delay, owner);
                slot.park_state.store(PARK_PARKED, Ordering::Release);
                rt.wait_slots.insert(slot_id, slot);
                assert!(rt.cancellation.bind_wait(owner, slot_id));
                for winner in [WAIT_READY, WAIT_TIMEOUT] {
                    let deadline = if expected == winner { 10 } else { 20 };
                    rt.schedule_timer(
                        deadline,
                        TimerAction::WinSlot { slot_id, winner, hint: 0 },
                    );
                }
                parked.push((task, owner, slot_id));
            }
            if expected == WAIT_CANCELED {
                rt.cancel_node_cascade(scope);
            }
            rt.poll_timers_at(10);
            // Late cancellation can race a timer before the parked task resumes.
            rt.cancel_node_cascade(scope);
            let mut ready: Vec<_> = rt.ready.drain();
            ready.sort_unstable();
            assert_eq!(ready, parked.iter().map(|p| p.0).collect::<Vec<_>>());
            for (_, owner, slot_id) in parked {
                let slot = rt.take_and_cleanup_wait_slot(slot_id).unwrap();
                assert_eq!(slot.outcome(), (expected, 0));
                rt.cancellation.release_owner(owner);
            }
            rt.cancellation.release_owner(scope);
            assert!(rt.wait_slots.ids().is_empty());
            assert_eq!(rt.cancellation.diagnostic_len(), Some(0));

            // Losing timers may remain until their deadline. Delivery after
            // cleanup must neither enqueue a stale task nor recreate its slot.
            rt.poll_timers_at(20);
            assert!(rt.ready.drain().is_empty());
            assert!(rt.wait_slots.ids().is_empty());
            assert!(rt.timers.inner.lock().heap.is_empty());
        }
    }
}

#[test]
fn runtime_drop_discards_outstanding_deadlines() {
    let rt = manual_runtime();
    let weak = Arc::downgrade(&rt);
    let driver = Arc::clone(&rt.timers);
    let action = TimerAction::CancelNode { node_id: rt.new_cancel_node(0) };
    rt.schedule_timer(i64::MAX, action);
    assert_eq!(driver.inner.lock().heap.len(), 1);
    drop(rt);
    assert!(weak.upgrade().is_none());
    assert!(driver.inner.lock().heap.is_empty());
}

fn park_delay(rt: &TaskRuntime, owner: u64) -> (u64, u64) {
    let task = rt.alloc_id();
    let slot_id = rt.alloc_id();
    let slot = WaitSlot::new(task, WaitKind::Delay, owner);
    slot.park_state.store(PARK_PARKED, Ordering::Release);
    rt.wait_slots.insert(slot_id, slot);
    assert!(rt.cancellation.bind_wait(owner, slot_id));
    (task, slot_id)
}

// Only inspect a quiescent manual runtime. Count actionable entries separately
// from allocated heap storage; a future pruning policy may reduce either.
fn timer_occupancy(rt: &TaskRuntime, batches: usize, phase: &str) -> (usize, usize) {
    let timers = rt.timers.inner.lock();
    let mut delays = 0;
    let mut cancellations = 0;
    for action in timers.iter_actions() {
        match action {
            TimerAction::WinSlot { slot_id, .. } => {
                if !rt.wait_slots.ready(slot_id) {
                    delays += 1;
                }
            }
            TimerAction::CancelNode { node_id } => {
                if rt.cancellation.is_live_uncanceled(node_id) {
                    cancellations += 1;
                }
            }
            TimerAction::CompleteDelayTask { task_id } => {
                if !super::super::types::is_terminal_status(rt.tasks.status_of(task_id)) {
                    delays += 1;
                }
            }
        }
    }
    eprintln!(
        "timer_occupancy phase={phase} batches={batches} queued={} capacity={} live_delays={delays} live_cancellations={cancellations}",
        timers.heap.len(),
        timers.heap.capacity(),
    );
    (delays, cancellations)
}

#[test]
fn far_deadlines_after_early_winners_only_wake_live_targets() {
    const FAR: i64 = 86_400_000_000_000;
    let rt = manual_runtime();
    let schedule = |action| rt.schedule_timer(FAR, action);
    let delay_owner = rt.new_cancel_node(0);
    let (task, slot_id) = park_delay(&rt, delay_owner);
    schedule(TimerAction::WinSlot { slot_id, winner: WAIT_READY, hint: 0 });
    let source = rt.new_cancel_node(0);
    assert!(rt.cancellation.register_callback(source, 17));
    schedule(TimerAction::CancelNode { node_id: source });
    assert_eq!(timer_occupancy(&rt, 0, "armed"), (1, 1));

    for batch in 1..=16 {
        for i in 0..128 {
            let owner = rt.new_cancel_node(0);
            let (stale_task, stale_slot) = park_delay(&rt, owner);
            schedule(TimerAction::WinSlot { slot_id: stale_slot, winner: WAIT_READY, hint: 0 });
            schedule(TimerAction::CancelNode { node_id: owner });
            let expected = if i % 2 == 0 {
                rt.cancel_node_cascade(owner);
                WAIT_CANCELED
            } else {
                assert!(rt.win_wait_slot(stale_slot, WAIT_TIMEOUT, 0));
                WAIT_TIMEOUT
            };
            assert_eq!(rt.ready.drain(), [stale_task]);
            let slot = rt.take_and_cleanup_wait_slot(stale_slot).unwrap();
            assert_eq!(slot.outcome(), (expected, 0));
            rt.cancellation.release_owner(owner);
        }
        if matches!(batch, 1 | 4 | 16) {
            assert_eq!(timer_occupancy(&rt, batch, "before"), (1, 1));
        }
    }
    let (early, next) = rt.timers.pop_due(FAR - 1);
    assert!(early.is_empty());
    assert_eq!(next, Some(FAR));
    assert!(rt.ready.drain().is_empty());
    assert_eq!(rt.pop_fired_callback(), 0);

    rt.poll_timers_at(FAR);
    assert_eq!(rt.ready.drain(), [task]);
    assert_eq!(rt.take_and_cleanup_wait_slot(slot_id).unwrap().outcome(), (WAIT_READY, 0));
    assert!(rt.cancellation.is_canceled(source));
    assert_eq!(rt.pop_fired_callback(), 17);
    rt.cancellation.release_owner(delay_owner);
    rt.cancellation.release_owner(source);
    rt.poll_timers_at(FAR + 1);
    assert_eq!(rt.pop_fired_callback(), 0);
    assert!(rt.ready.drain().is_empty());
    assert_eq!(rt.cancellation.diagnostic_len(), Some(0));
    assert!(rt.wait_slots.ids().is_empty());
    assert_eq!(timer_occupancy(&rt, 16, "after"), (0, 0));
    assert!(rt.timers.inner.lock().heap.is_empty());
}

#[test]
fn equal_deadline_timeout_and_cancel_follow_schedule_order_and_wake_once() {
    for expected in [WAIT_TIMEOUT, WAIT_CANCELED] {
        let rt = manual_runtime();
        let owner = rt.new_cancel_node(0);
        let (task, slot_id) = park_delay(&rt, owner);
        let timeout = TimerAction::WinSlot { slot_id, winner: WAIT_TIMEOUT, hint: 0 };
        let cancel = TimerAction::CancelNode { node_id: owner };
        let actions = if expected == WAIT_TIMEOUT { [timeout, cancel] } else { [cancel, timeout] };
        for action in actions {
            rt.schedule_timer(10, action);
        }
        rt.poll_timers_at(10);
        assert_eq!(rt.ready.drain(), [task]);
        assert_eq!(rt.take_and_cleanup_wait_slot(slot_id).unwrap().outcome(), (expected, 0));
        assert!(rt.cancellation.is_canceled(owner));
        rt.cancellation.release_owner(owner);
    }
}

#[test]
fn cancel_after_is_local_to_the_owner_even_with_identical_node_ids() {
    let a = manual_runtime();
    let b = manual_runtime();
    let node = a.new_cancel_node(0);
    assert_eq!(node, b.new_cancel_node(0));
    for (rt, callback) in [(&a, 11), (&b, 22)] {
        assert!(rt.cancellation.register_callback(node, callback));
        rt.schedule_cancel_after(node, 1);
    }
    a.poll_timers_at(i64::MAX);
    assert_eq!(a.pop_fired_callback(), 11);
    assert!(!b.cancellation.is_canceled(node));
    assert_eq!(b.pop_fired_callback(), 0);
    b.poll_timers_at(i64::MAX);
    assert_eq!(b.pop_fired_callback(), 22);
    assert_eq!(a.pop_fired_callback(), 0);
}

#[test]
fn shutdown_rejects_late_schedules_and_does_not_restart_worker() {
    let rt = Arc::new(TaskRuntime::new());
    let node = rt.new_cancel_node(0);
    rt.timers.shutdown();
    rt.schedule_cancel_after(node, 1);
    assert!(!rt.timers.thread_started.load(Ordering::Acquire));
    assert!(rt.timers.inner.lock().heap.is_empty());
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn background_worker_delivers_without_holding_timer_lock() {
    use std::sync::mpsc;
    use std::time::Duration;
    use super::TimerDriver;

    struct Probe {
        driver: Arc<TimerDriver>,
        delivered: mpsc::Sender<bool>,
    }
    impl TimerTarget for Probe {
        fn timers(&self) -> &Arc<TimerDriver> { &self.driver }

        fn fire_timer_action(&self, action: TimerAction) {
            let unlocked = self.driver.inner.try_lock().is_some();
            self.delivered.send(unlocked && matches!(action, TimerAction::CancelNode { node_id: 7 })).unwrap();
        }
    }

    let (delivered, rx) = mpsc::channel();
    let probe = Arc::new(Probe { driver: Arc::default(), delivered });
    probe.schedule_timer(1, TimerAction::CancelNode { node_id: 7 });
    let result = rx.recv_timeout(Duration::from_secs(5));
    probe.driver.shutdown();
    probe.driver.worker.lock().take().unwrap().join().unwrap();
    assert_eq!(result, Ok(true));
}

#[test]
fn canceled_wait_and_cancel_after_timers_are_removed_from_heap_immediately() {
    let rt = manual_runtime();
    for _ in 0..128 {
        let owner = rt.new_cancel_node(0);
        let (_task, slot_id) = park_delay(&rt, owner);
        let tid = rt.schedule_timer(
            i64::MAX,
            TimerAction::WinSlot { slot_id, winner: WAIT_TIMEOUT, hint: 0 },
        );
        assert!(rt.wait_slots.attach_timer(slot_id, tid));
        assert!(rt.win_wait_slot(slot_id, WAIT_READY, 0));
        let _ = rt.take_and_cleanup_wait_slot(slot_id);
        rt.cancellation.release_owner(owner);
    }
    assert!(rt.timers.inner.lock().heap.is_empty());

    for _ in 0..128 {
        let src = rt.new_cancel_node(0);
        rt.schedule_cancel_after(src, 60_000);
        assert_eq!(rt.timers.inner.lock().heap.len(), 1);
        rt.cancel_node_cascade(src);
        assert!(rt.timers.inner.lock().heap.is_empty());
        rt.cancellation.release_owner(src);
    }
    assert!(rt.timers.inner.lock().heap.is_empty());
}

#[test]
fn concurrent_timer_churn_with_equal_deadlines_preserves_every_live_id() {
    let rt = manual_runtime();
    std::thread::scope(|scope| {
        for worker in 0..4u64 {
            let rt = &rt;
            scope.spawn(move || {
                for index in 0..25_000 {
                    let node_id = worker * 25_000 + index;
                    let id = rt.schedule_timer(1_000, TimerAction::CancelNode { node_id });
                    if index % 2 == 0 { assert!(rt.timers.cancel(id)); }
                }
            });
        }
    });
    let (actions, next) = rt.timers.pop_due(1_000);
    assert!(next.is_none());
    let mut live: Vec<_> = actions.into_iter().map(|a| match a {
        TimerAction::CancelNode { node_id } => node_id,
        _ => panic!("unexpected timer action"),
    }).collect();
    live.sort_unstable();
    assert!(live.into_iter().eq((1..100_000).step_by(2)));
}
