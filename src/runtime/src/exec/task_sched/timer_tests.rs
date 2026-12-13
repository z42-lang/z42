//! Drive deadlines explicitly so timer/cancellation interleavings need no sleeps.
use std::sync::{atomic::Ordering, Arc};

use super::{TaskRuntime, TimerAction};
use super::super::types::{WaitKind, WaitSlot, PARK_PARKED, WAIT_CANCELED, WAIT_READY, WAIT_TIMEOUT};

fn manual_runtime() -> Arc<TaskRuntime> {
    let rt = Arc::new(TaskRuntime::new());
    // Suppress the wall-clock worker; the test is the only consumer of this heap.
    rt.timers.thread_started.store(true, Ordering::Release);
    rt
}

fn drain(rt: &TaskRuntime, now: i64) {
    let (due, _) = rt.timers.pop_due(now);
    for action in due {
        rt.fire_timer_action(action);
    }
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
                let slot = WaitSlot::new(task, WaitKind::Delay, owner, None);
                slot.park_state.store(PARK_PARKED, Ordering::Release);
                rt.wait_slots.insert(slot_id, slot);
                assert!(rt.cancellation.bind_wait(owner, slot_id));
                for winner in [WAIT_READY, WAIT_TIMEOUT] {
                    let deadline = if expected == winner { 10 } else { 20 };
                    rt.timers.schedule(
                        Arc::downgrade(&rt),
                        deadline,
                        TimerAction::WinSlot { slot_id, winner, hint: 0 },
                    );
                }
                parked.push((task, owner, slot_id));
            }
            if expected == WAIT_CANCELED {
                rt.cancel_node_cascade(scope);
            }
            drain(&rt, 10);
            // Late cancellation can race a timer before the parked task resumes.
            rt.cancel_node_cascade(scope);
            let mut ready: Vec<_> = rt.global_ready.lock().drain(..).collect();
            ready.sort_unstable();
            assert_eq!(ready, parked.iter().map(|p| p.0).collect::<Vec<_>>());
            for (_, owner, slot_id) in parked {
                let slot = rt.take_and_cleanup_wait_slot(slot_id).unwrap();
                assert_eq!(slot.outcome(), (expected, 0));
                rt.cancellation.release_owner(owner);
            }
            rt.cancellation.release_owner(scope);
            assert!(rt.wait_slots.collect_ids(|_| true).is_empty());
            assert_eq!(rt.cancellation.diagnostic_len(), Some(0));

            // Losing timers may remain until their deadline. Delivery after
            // cleanup must neither enqueue a stale task nor recreate its slot.
            drain(&rt, 20);
            assert!(rt.global_ready.lock().is_empty());
            assert!(rt.wait_slots.collect_ids(|_| true).is_empty());
            assert!(rt.timers.inner.lock().heap.is_empty());
        }
    }
}

#[test]
fn runtime_drop_discards_outstanding_deadlines_and_rejects_late_schedules() {
    let rt = manual_runtime();
    let weak = Arc::downgrade(&rt);
    let driver = Arc::clone(&rt.timers);
    let action = TimerAction::CancelNode { node_id: rt.new_cancel_node(0) };
    driver.schedule(weak.clone(), i64::MAX, action);
    assert_eq!(driver.inner.lock().heap.len(), 1);
    drop(rt);
    assert!(weak.upgrade().is_none());
    driver.schedule(weak, i64::MAX, action);
    assert!(driver.inner.lock().heap.is_empty());
}

fn park_delay(rt: &TaskRuntime, owner: u64) -> (u64, u64) {
    let task = rt.alloc_id();
    let slot_id = rt.alloc_id();
    let slot = WaitSlot::new(task, WaitKind::Delay, owner, None);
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
    for entry in &timers.heap {
        match entry.0.action {
            TimerAction::WinSlot { slot_id, .. } => {
                if rt.wait_slots.with(slot_id, |s| s.outcome().0) == Some(super::super::types::WAIT_WAITING) {
                    delays += 1;
                }
            }
            TimerAction::CancelNode { node_id } => {
                if rt.cancellation.is_live_uncanceled(node_id) {
                    cancellations += 1;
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
    let schedule = |action| rt.timers.schedule(Arc::downgrade(&rt), FAR, action);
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
            assert_eq!(rt.global_ready.lock().pop_front(), Some(stale_task));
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
    assert!(rt.global_ready.lock().is_empty());
    assert_eq!(rt.pop_fired_callback(), 0);

    drain(&rt, FAR);
    assert_eq!(rt.global_ready.lock().pop_front(), Some(task));
    assert_eq!(rt.take_and_cleanup_wait_slot(slot_id).unwrap().outcome(), (WAIT_READY, 0));
    assert!(rt.cancellation.is_canceled(source));
    assert_eq!(rt.pop_fired_callback(), 17);
    rt.cancellation.release_owner(delay_owner);
    rt.cancellation.release_owner(source);
    drain(&rt, FAR + 1);
    assert_eq!(rt.pop_fired_callback(), 0);
    assert!(rt.global_ready.lock().is_empty());
    assert_eq!(rt.cancellation.diagnostic_len(), Some(0));
    assert!(rt.wait_slots.collect_ids(|_| true).is_empty());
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
            rt.timers.schedule(Arc::downgrade(&rt), 10, action);
        }
        drain(&rt, 10);
        assert_eq!(rt.global_ready.lock().pop_front(), Some(task));
        assert!(rt.global_ready.lock().is_empty());
        assert_eq!(rt.take_and_cleanup_wait_slot(slot_id).unwrap().outcome(), (expected, 0));
        assert!(rt.cancellation.is_canceled(owner));
        rt.cancellation.release_owner(owner);
    }
}
