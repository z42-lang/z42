//! Prefer local work, but bound the delay of shared wakes. A shared wake transfers only the task ID.
use crate::exec::ThreadExecState;
use parking_lot::{Condvar, Mutex};
use std::collections::VecDeque;
use std::time::Duration;

#[derive(Default)]
pub(super) struct ReadyQueue {
    shared: Mutex<VecDeque<u64>>,
    activity: Condvar,
}

impl ReadyQueue {
    pub(super) fn next(&self, local: &ThreadExecState) -> Option<u64> {
        const INTERVAL: usize = 32;
        if local.next_ready_turn() % INTERVAL == INTERVAL - 1 {
            let shared = self.shared.lock().pop_front();
            shared.or_else(|| local.pop_local_ready())
        } else {
            local.pop_local_ready().or_else(|| self.shared.lock().pop_front())
        }
    }

    /// Publish after releasing the task or wait-slot shard. Even a completion
    /// without runnable work must serialize with the driver's final check.
    pub(super) fn publish(&self, runnable: Option<u64>) {
        {
            let mut queue = self.shared.lock();
            if let Some(id) = runnable {
                queue.push_back(id);
            }
        }
        // Drivers can be waiting on different targets.
        self.activity.notify_all();
    }

    /// Caller has entered a native safepoint. The predicate may read one
    /// shard, but must never enqueue work or invoke managed code.
    pub(super) fn wait_if_idle(&self, finished: impl FnOnce() -> bool) {
        let mut queue = self.shared.lock();
        if queue.is_empty() && !finished() {
            #[cfg(target_arch = "wasm32")]
            let fallback = Duration::from_millis(2);
            #[cfg(not(target_arch = "wasm32"))]
            let fallback = Duration::from_millis(50);
            self.activity.wait_for(&mut queue, fallback);
        }
    }

    #[cfg(test)]
    pub(super) fn drain(&self) -> Vec<u64> {
        self.shared.lock().drain(..).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::ReadyQueue;
    use crate::vm::VmContext;

    #[test]
    fn local_work_precedes_shared_work_and_both_are_fifo() {
        let ctx = VmContext::new();
        let local = ctx.exec();
        let ready = ReadyQueue::default();
        ready.publish(Some(3));
        local.push_local_ready(1);
        ready.publish(Some(4));
        local.push_local_ready(2);
        ready.wait_if_idle(|| panic!("queued work must bypass the shard lookup"));
        for id in 1..=4 {
            assert_eq!(ready.next(local), Some(id));
        }
        assert_eq!(ready.next(local), None);
    }

    #[test]
    fn completion_only_wakes_do_not_enqueue_and_queues_are_isolated() {
        let first = ReadyQueue::default();
        let second = ReadyQueue::default();
        std::thread::scope(|s| {
            s.spawn(|| first.publish(Some(17)));
            s.spawn(|| second.publish(None));
        });
        second.wait_if_idle(|| {
            assert!(second.shared.try_lock().is_none(), "idle check must exclude publication");
            true
        });
        assert!(second.drain().is_empty());
        assert_eq!(first.drain(), [17]);
        assert!(first.drain().is_empty());
    }

    #[test]
    fn a_continuously_yielding_task_cannot_starve_external_completion() {
        let ctx = VmContext::new();
        let ready = ReadyQueue::default();
        ready.publish(Some(2));
        ctx.exec().push_local_ready(1);
        for _ in 0..31 {
            assert_eq!(ready.next(ctx.exec()), Some(1));
            ctx.exec().push_local_ready(1);
        }
        assert_eq!(ready.next(ctx.exec()), Some(2));
        assert_eq!(ready.next(ctx.exec()), Some(1));
    }
}
