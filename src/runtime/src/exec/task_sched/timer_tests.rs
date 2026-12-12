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
                assert!(rt.bind_wait_slot_to_cancel(owner, slot_id));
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
                rt.release_cancel_owner(owner);
            }
            rt.release_cancel_owner(scope);
            assert!(rt.wait_slots.collect_ids(|_| true).is_empty());
            assert!(rt.cancel_nodes.collect_ids(|_| true).is_empty());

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
