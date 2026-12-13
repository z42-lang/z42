//! Monotonic clock and lazy background timer driver for `Task.Delay`, `Task.Timeout`,
//! `SelectTimer`, and `CancellationSource.CancelAfter`.

use parking_lot::{Condvar, Mutex};
use std::cmp::{Ordering as CmpOrdering, Reverse};
use std::collections::BinaryHeap;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, OnceLock, Weak,
};
use std::time::{Duration, Instant};

/// A deadline and its numeric target IDs belong to the same scheduler. Never
/// accept the queue and dispatch target as separate arguments at call sites.
pub(super) trait TimerTarget: Sized + Send + Sync + 'static {
    fn timers(&self) -> &Arc<TimerDriver>;
    fn fire_timer_action(&self, action: TimerAction);

    fn schedule_timer(self: &Arc<Self>, deadline_ns: i64, action: TimerAction) {
        let driver = self.timers();
        let wake_thread = {
            let mut g = driver.inner.lock();
            if g.shutdown {
                return;
            }
            g.push(deadline_ns, action)
        };
        driver.ensure_thread(self);
        if wake_thread {
            driver.cv.notify_one();
        }
    }

    fn poll_timers_at(&self, now_ns: i64) {
        let (due, _) = self.timers().pop_due(now_ns);
        for action in due {
            self.fire_timer_action(action);
        }
    }
}

/// Monotonic nanoseconds elapsed since process-wide timer origin (`>= 1`; `0` = no deadline).
pub(crate) fn monotonic_ns() -> i64 {
    static ORIGIN: OnceLock<Instant> = OnceLock::new();
    let origin = ORIGIN.get_or_init(Instant::now);
    let nanos = origin.elapsed().as_nanos();
    let clamped = nanos.min((i64::MAX - 1) as u128) as i64;
    clamped.saturating_add(1)
}

#[derive(Clone, Copy, Debug)]
pub(super) enum TimerAction {
    /// Win `WaitSlot` with `(winner, hint)`.
    WinSlot {
        slot_id: u64,
        winner: u8,
        hint: u32,
    },
    /// Trigger `CancellationSource.CancelAfter(ms)`.
    CancelNode {
        node_id: u64,
    },
}

#[derive(Clone, Copy, Debug)]
struct TimerEntry {
    deadline_ns: i64,
    seq: u64,
    action: TimerAction,
}

impl PartialEq for TimerEntry {
    fn eq(&self, other: &Self) -> bool {
        self.deadline_ns == other.deadline_ns && self.seq == other.seq
    }
}
impl Eq for TimerEntry {}

impl PartialOrd for TimerEntry {
    fn partial_cmp(&self, other: &Self) -> Option<CmpOrdering> {
        Some(self.cmp(other))
    }
}

impl Ord for TimerEntry {
    fn cmp(&self, other: &Self) -> CmpOrdering {
        self.deadline_ns
            .cmp(&other.deadline_ns)
            .then_with(|| self.seq.cmp(&other.seq))
    }
}

#[derive(Default)]
struct TimerHeap {
    next_seq: u64,
    heap: BinaryHeap<Reverse<TimerEntry>>,
    shutdown: bool,
}

impl TimerHeap {
    /// Only a new earliest deadline can shorten the worker's current wait.
    fn push(&mut self, deadline_ns: i64, action: TimerAction) -> bool {
        let seq = self.next_seq;
        self.next_seq = self.next_seq.wrapping_add(1);
        let earlier = self.heap.peek().is_none_or(|top| deadline_ns < top.0.deadline_ns);
        self.heap.push(Reverse(TimerEntry { deadline_ns, seq, action }));
        earlier
    }
}

pub(crate) struct TimerDriver {
    inner: Mutex<TimerHeap>,
    cv: Condvar,
    thread_started: AtomicBool,
    #[cfg(all(test, not(target_arch = "wasm32")))]
    pub(crate) worker: Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl Default for TimerDriver {
    fn default() -> Self {
        Self::new()
    }
}

impl TimerDriver {
    pub(crate) fn new() -> Self {
        Self {
            inner: Mutex::new(TimerHeap::default()),
            cv: Condvar::new(),
            thread_started: AtomicBool::new(false),
            #[cfg(all(test, not(target_arch = "wasm32")))]
            worker: Mutex::new(None),
        }
    }

    /// Pop all timer actions whose `deadline_ns <= now_ns`, returning `(due_actions, next_deadline_ns)`.
    fn pop_due(&self, now_ns: i64) -> (Vec<TimerAction>, Option<i64>) {
        let mut due = Vec::new();
        let mut g = self.inner.lock();
        while let Some(top) = g.heap.peek() {
            if top.0.deadline_ns <= now_ns {
                if let Some(Reverse(entry)) = g.heap.pop() {
                    due.push(entry.action);
                }
            } else {
                break;
            }
        }
        let next = g.heap.peek().map(|top| top.0.deadline_ns);
        (due, next)
    }

    pub(super) fn shutdown(&self) {
        let mut g = self.inner.lock();
        g.shutdown = true;
        g.heap.clear();
        self.cv.notify_all();
    }

    #[cfg(target_arch = "wasm32")]
    fn ensure_thread(self: &Arc<Self>, _owner: &Arc<impl TimerTarget>) {}

    #[cfg(not(target_arch = "wasm32"))]
    fn ensure_thread(self: &Arc<Self>, owner: &Arc<impl TimerTarget>) {
        if self
            .thread_started
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return;
        }
        let driver = Arc::clone(self);
        let target = Arc::downgrade(owner);
        let spawned = std::thread::Builder::new()
            .name("z42-async-timer".into())
            .spawn(move || driver.run_loop(target));
        if spawned.is_err() {
            self.thread_started.store(false, Ordering::Release);
        }
        #[cfg(test)]
        if let Ok(handle) = spawned {
            *self.worker.lock() = Some(handle);
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn run_loop(&self, target: Weak<impl TimerTarget>) {
        loop {
            let now = monotonic_ns();
            let (due, next_deadline) = self.pop_due(now);
            if !due.is_empty() {
                let Some(rt) = target.upgrade() else {
                    return;
                };
                for action in due {
                    rt.fire_timer_action(action);
                }
            }

            let mut g = self.inner.lock();
            if g.shutdown || target.strong_count() == 0 {
                return;
            }
            match g.heap.peek().map(|top| top.0.deadline_ns).or(next_deadline) {
                None => {
                    self.cv.wait(&mut g);
                }
                Some(deadline) => {
                    let now2 = monotonic_ns();
                    if deadline > now2 {
                        let wait_ns = (deadline - now2) as u64;
                        self.cv.wait_for(&mut g, Duration::from_nanos(wait_ns));
                    }
                }
            }
        }
    }
}

#[cfg(all(test, z42_test_facade))]
#[path = "timer_tests.rs"]
mod timer_tests;
