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
#[path = "ready_queue_tests.rs"]
mod tests;
