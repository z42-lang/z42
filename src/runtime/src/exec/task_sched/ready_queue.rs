//! Multi-core work-stealing ready queue for `TaskRuntime`.
//!
//! Combines:
//! - Lock-free per-thread `local_runnext` LIFO slot (zero-contention sequential handoff),
//! - Per-worker stealable deques (LIFO local push/pop, FIFO batch steal from front),
//! - Global FIFO injection queue for cross-thread wakes and non-driving callers,
//! - Dekker-ordered idle worker parking (`SeqCst` + global mutex) with zero lost wakeups.

use crate::exec::ThreadExecState;
use crate::vm::VmCore;
use parking_lot::{Condvar, Mutex};
use std::collections::VecDeque;
use std::sync::{
    atomic::{AtomicBool, AtomicUsize, Ordering},
    OnceLock, Weak,
};
use std::time::Duration;

#[derive(Default)]
pub(super) struct ReadyQueue {
    shared: Mutex<VecDeque<u64>>,
    worker_deques: OnceLock<Vec<Mutex<VecDeque<u64>>>>,
    vm_core: OnceLock<Weak<VmCore>>,
    runnable_hint: AtomicUsize,
    idle_workers: AtomicUsize,
    idle_drivers: AtomicUsize,
    shutdown: AtomicBool,
    driver_activity: Condvar,
    worker_activity: Condvar,
}

impl ReadyQueue {
    /// Bind owning `VmCore` (weakly) so steal paths can update `RuntimeCounters.work_steals`.
    pub(super) fn bind_vm_core(&self, core: Weak<VmCore>) {
        let _ = self.vm_core.set(core);
    }

    /// Configure stealable per-worker deque slots (called once when binding pool concurrency).
    pub(super) fn init_worker_deques(&self, slots: usize) {
        if slots == 0 {
            return;
        }
        let _ = self
            .worker_deques
            .set((0..slots).map(|_| Mutex::new(VecDeque::new())).collect());
    }

    #[inline]
    pub(super) fn has_runnable_work(&self) -> bool {
        self.runnable_hint.load(Ordering::Acquire) > 0
    }

    #[inline]
    pub(super) fn has_idle_workers(&self) -> bool {
        self.idle_workers.load(Ordering::Acquire) > 0
    }

    #[inline]
    fn sub_hint(&self, n: usize) {
        if n == 0 {
            return;
        }
        let prev = self.runnable_hint.fetch_sub(n, Ordering::AcqRel);
        debug_assert!(prev >= n, "runnable_hint underflow: prev={prev} n={n}");
    }

    /// Wake one sleeping pool worker if any are parked.
    #[inline]
    pub(super) fn notify_one_worker(&self) {
        if self.idle_workers.load(Ordering::SeqCst) > 0 {
            let _g = self.shared.lock();
            self.worker_activity.notify_one();
        }
    }

    /// Wake all sleeping pool workers (e.g. when the last non-worker VmContext detaches).
    #[inline]
    pub(super) fn notify_all_workers(&self) {
        if self.idle_workers.load(Ordering::SeqCst) > 0 {
            let _g = self.shared.lock();
            self.worker_activity.notify_all();
        }
    }

    /// Enqueue a task produced on `local`.
    ///
    /// On a driving thread (main driver or pool worker), spawned tasks stage in thread-local
    /// storage (`runnext` + `local_ready_queue`) with zero shared-queue lock contention during
    /// spawn loops, and are batch-published to peer workers at quantum boundaries via
    /// [`publish_local_batch`]. Non-driving threads and overflow (>512) publish immediately.
    pub(super) fn enqueue_local(&self, local: &ThreadExecState, task_id: u64, multi_worker: bool) -> bool {
        if !multi_worker {
            local.push_local_ready(task_id);
            return false;
        }

        if local.is_driving_scheduler() {
            const LOCAL_STAGE_CAP: usize = 512;
            let Some(displaced) = local.swap_local_runnext(task_id) else {
                return false;
            };
            if local.push_local_ready(displaced) < LOCAL_STAGE_CAP {
                return false;
            }
            return self.publish_local_batch(local, |_| true);
        }

        // Caller is outside any scheduler driver (e.g. user Thread or pre-await spawn):
        // publish globally so a pool worker picks it up and it can never be orphaned.
        self.push_global(task_id);
        true
    }

    /// Batch-publish excess staged local tasks to this worker's stealable deque (or the global
    /// queue for non-worker drivers) in a single lock acquisition, skipping tasks that are
    /// already canceled/settled before waking any background worker.
    pub(super) fn publish_local_batch(
        &self,
        local: &ThreadExecState,
        mut is_live: impl FnMut(u64) -> bool,
    ) -> bool {
        if local.local_ready_count() == 0 {
            return false;
        }
        let mut drained = Vec::new();
        local.drain_local_ready(&mut drained);
        drained.retain(|&id| is_live(id));
        if drained.is_empty() {
            return false;
        }
        if drained.len() == 1 {
            local.swap_local_runnext(drained[0]);
            return false;
        }
        // Keep the newest task hot in `runnext` for the current thread; expose the rest in FIFO order.
        if let Some(keep) = drained.pop() {
            local.swap_local_runnext(keep);
        }
        let count = drained.len();
        if let Some(slot) = local.scheduler_worker_id() {
            if let Some(deque) = self.worker_deques.get().and_then(|d| d.get(slot)) {
                {
                    let mut q = deque.lock();
                    q.extend(drained);
                    self.runnable_hint.fetch_add(count, Ordering::SeqCst);
                }
                if count == 1 {
                    self.notify_one_worker();
                } else {
                    self.notify_all_workers();
                }
                return true;
            }
        }
        let wake_driver;
        let wake_worker;
        {
            let mut queue = self.shared.lock();
            queue.extend(drained);
            self.runnable_hint.fetch_add(count, Ordering::SeqCst);
            wake_worker = self.idle_workers.load(Ordering::SeqCst) > 0;
            wake_driver = !wake_worker && self.idle_drivers.load(Ordering::SeqCst) > 0;
        }
        if wake_driver {
            self.driver_activity.notify_all();
        }
        if wake_worker {
            if count == 1 {
                self.worker_activity.notify_one();
            } else {
                self.worker_activity.notify_all();
            }
        }
        true
    }

    fn push_global(&self, task_id: u64) {
        let wake_driver;
        let wake_worker;
        {
            let mut queue = self.shared.lock();
            queue.push_back(task_id);
            self.runnable_hint.fetch_add(1, Ordering::SeqCst);
            wake_worker = self.idle_workers.load(Ordering::SeqCst) > 0;
            wake_driver = !wake_worker && self.idle_drivers.load(Ordering::SeqCst) > 0;
        }
        if wake_driver {
            self.driver_activity.notify_all();
        }
        if wake_worker {
            self.worker_activity.notify_one();
        }
    }

    /// Flush any thread-local tasks (`runnext` / `local_ready_queue`) into the shared global
    /// queue before a thread parks in blocking native code, exits a driver, or drops.
    pub(super) fn flush_local(&self, local: &ThreadExecState) -> bool {
        let mut drained = Vec::new();
        local.drain_local_ready(&mut drained);
        if drained.is_empty() {
            return false;
        }
        let count = drained.len();
        let wake_driver;
        let wake_worker;
        {
            let mut queue = self.shared.lock();
            queue.extend(drained);
            self.runnable_hint.fetch_add(count, Ordering::SeqCst);
            wake_driver = self.idle_drivers.load(Ordering::SeqCst) > 0;
            wake_worker = self.idle_workers.load(Ordering::SeqCst) > 0;
        }
        if wake_driver {
            self.driver_activity.notify_all();
        }
        if wake_worker {
            if count == 1 {
                self.worker_activity.notify_one();
            } else {
                self.worker_activity.notify_all();
            }
        }
        true
    }

    pub(super) fn next(&self, local: &ThreadExecState) -> Option<u64> {
        let mut seed = local.scheduler_worker_id().unwrap_or(0) as u64 ^ 0x9E37_79B9_7F4A_7C15;
        self.next_with_rng(local, &mut seed)
    }

    pub(super) fn next_with_rng(&self, local: &ThreadExecState, rng: &mut u64) -> Option<u64> {
        const INTERVAL: usize = 32;
        let turn = local.next_ready_turn();
        // A hot handoff can keep runnext permanently occupied. Periodically service
        // the oldest local entry too, independently of the shared-queue turn.
        if turn % INTERVAL == INTERVAL / 2 - 1 {
            if let Some(id) = local.pop_local_ready() {
                return Some(id);
            }
            if let Some(deque) = local.scheduler_worker_id()
                .and_then(|slot| self.worker_deques.get()?.get(slot))
            {
                if let Some(id) = deque.lock().pop_front() {
                    self.sub_hint(1);
                    return Some(id);
                }
            }
        }
        if turn % INTERVAL == INTERVAL - 1 {
            if let Some(id) = self.pop_global(local.scheduler_worker_id()) {
                return Some(id);
            }
            if let Some(id) = self.pop_local(local) {
                return Some(id);
            }
            return self.steal_from_peers(local.scheduler_worker_id(), rng);
        }

        if let Some(id) = self.pop_local(local) {
            return Some(id);
        }
        if let Some(id) = self.pop_global(local.scheduler_worker_id()) {
            return Some(id);
        }
        self.steal_from_peers(local.scheduler_worker_id(), rng)
    }

    fn pop_local(&self, local: &ThreadExecState) -> Option<u64> {
        if let Some(id) = local.take_local_runnext() {
            return Some(id);
        }
        if let Some(slot) = local.scheduler_worker_id() {
            if let Some(deque) = self.worker_deques.get().and_then(|d| d.get(slot)) {
                if let Some(id) = deque.lock().pop_back() {
                    self.sub_hint(1);
                    return Some(id);
                }
            }
        }
        local.pop_local_ready()
    }

    fn pop_global(&self, worker_slot: Option<usize>) -> Option<u64> {
        if self.runnable_hint.load(Ordering::Acquire) == 0 {
            return None;
        }
        let mut queue = self.shared.lock();
        let first = queue.pop_front()?;

        // Batch-pull up to half of global queue (capped at 16) into a pool worker's local deque
        // to amortize global lock contention under large TaskScope fanouts.
        if let Some(slot) = worker_slot {
            if let Some(deque) = self.worker_deques.get().and_then(|d| d.get(slot)) {
                let extra = (queue.len() / 2).min(16);
                if extra > 0 {
                    let mut local_q = deque.lock();
                    for _ in 0..extra {
                        if let Some(id) = queue.pop_front() {
                            local_q.push_back(id);
                        } else {
                            break;
                        }
                    }
                }
            }
        }
        drop(queue);
        self.sub_hint(1);
        Some(first)
    }

    fn steal_from_peers(&self, self_slot: Option<usize>, rng: &mut u64) -> Option<u64> {
        if self.runnable_hint.load(Ordering::Acquire) == 0 {
            return None;
        }
        let deques = self.worker_deques.get()?;
        let n = deques.len();
        if n == 0 {
            return None;
        }
        // xorshift64* for lightweight victim rotation
        let mut x = *rng;
        if x == 0 {
            x = 0xD1B5_4A32_D192_ED03;
        }
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        *rng = x;
        let start = (x.wrapping_mul(0x2545_F491_4F6C_DD1D) as usize) % n;

        for offset in 0..n {
            let victim = (start + offset) % n;
            if self_slot == Some(victim) {
                continue;
            }
            let Some(mut vq) = deques[victim].try_lock() else {
                continue;
            };
            let len = vq.len();
            if len == 0 {
                continue;
            }
            let stolen = vq.pop_front()?;
            let batch = ((len - 1) / 2).min(16);
            let mut extras = smallvec::SmallVec::<[u64; 16]>::new();
            for _ in 0..batch {
                if let Some(id) = vq.pop_front() {
                    extras.push(id);
                }
            }
            drop(vq);

            if !extras.is_empty() {
                if let Some(my_slot) = self_slot {
                    if let Some(my_q) = deques.get(my_slot) {
                        my_q.lock().extend(extras);
                    }
                } else {
                    let mut g = self.shared.lock();
                    g.extend(extras);
                }
            }
            self.sub_hint(1);
            if let Some(core) = self.vm_core.get().and_then(Weak::upgrade) {
                core.diagnostics()
                    .counters()
                    .work_steals
                    .fetch_add(1, Ordering::Relaxed);
            }
            return Some(stolen);
        }
        None
    }

    /// Wait up to `timeout` for a task while the worker keeps its `VmContext` warm (GC-parked).
    /// Returns `None` if `should_detach()` becomes true, shutdown occurred, or `timeout` elapsed.
    pub(super) fn wait_for_worker_warm(
        &self,
        worker_slot: Option<usize>,
        rng: &mut u64,
        timeout: Duration,
        should_detach: impl Fn() -> bool,
    ) -> Option<u64> {
        let deadline = std::time::Instant::now() + timeout;
        loop {
            if self.shutdown.load(Ordering::Acquire) || should_detach() {
                return None;
            }
            if let Some(slot) = worker_slot {
                if let Some(deque) = self.worker_deques.get().and_then(|d| d.get(slot)) {
                    if let Some(id) = deque.lock().pop_back() {
                        self.sub_hint(1);
                        return Some(id);
                    }
                }
            }
            if let Some(id) = self.pop_global(worker_slot) {
                return Some(id);
            }
            if let Some(id) = self.steal_from_peers(worker_slot, rng) {
                return Some(id);
            }

            let Some(rem) = deadline.checked_duration_since(std::time::Instant::now()) else {
                return None;
            };
            let mut g = self.shared.lock();
            if self.shutdown.load(Ordering::Acquire) || should_detach() {
                return None;
            }
            if let Some(id) = g.pop_front() {
                drop(g);
                self.sub_hint(1);
                return Some(id);
            }
            self.idle_workers.fetch_add(1, Ordering::SeqCst);
            if self.runnable_hint.load(Ordering::SeqCst) > 0 {
                self.idle_workers.fetch_sub(1, Ordering::SeqCst);
                drop(g);
                continue;
            }
            let timed_out = self.worker_activity.wait_for(&mut g, rem).timed_out();
            self.idle_workers.fetch_sub(1, Ordering::SeqCst);
            if self.shutdown.load(Ordering::Acquire) || should_detach() {
                return None;
            }
            if let Some(id) = g.pop_front() {
                drop(g);
                self.sub_hint(1);
                return Some(id);
            }
            drop(g);
            if timed_out && self.runnable_hint.load(Ordering::Acquire) == 0 {
                return None;
            }
        }
    }

    /// Block a background pool worker (without holding `VmContext` or `Arc<VmCore>`) until
    /// work is available, shutdown occurs, or `idle_timeout` elapses (for compensation workers).
    pub(super) fn wait_for_worker_task(
        &self,
        worker_slot: Option<usize>,
        rng: &mut u64,
        idle_timeout: Option<Duration>,
    ) -> Option<u64> {
        loop {
            if self.shutdown.load(Ordering::Acquire) {
                return None;
            }
            if let Some(slot) = worker_slot {
                if let Some(deque) = self.worker_deques.get().and_then(|d| d.get(slot)) {
                    if let Some(id) = deque.lock().pop_back() {
                        self.sub_hint(1);
                        return Some(id);
                    }
                }
            }
            if let Some(id) = self.pop_global(worker_slot) {
                return Some(id);
            }
            if let Some(id) = self.steal_from_peers(worker_slot, rng) {
                return Some(id);
            }

            let mut g = self.shared.lock();
            if self.shutdown.load(Ordering::Acquire) {
                return None;
            }
            if let Some(id) = g.pop_front() {
                drop(g);
                self.sub_hint(1);
                return Some(id);
            }
            // Dekker publish-before-check: announce idle before re-checking `runnable_hint`.
            self.idle_workers.fetch_add(1, Ordering::SeqCst);
            if self.runnable_hint.load(Ordering::SeqCst) > 0 {
                self.idle_workers.fetch_sub(1, Ordering::SeqCst);
                drop(g);
                continue;
            }
            let timed_out = match idle_timeout {
                Some(dur) => self.worker_activity.wait_for(&mut g, dur).timed_out(),
                None => {
                    self.worker_activity.wait(&mut g);
                    false
                }
            };
            self.idle_workers.fetch_sub(1, Ordering::SeqCst);
            if self.shutdown.load(Ordering::Acquire) {
                return None;
            }
            if let Some(id) = g.pop_front() {
                drop(g);
                self.sub_hint(1);
                return Some(id);
            }
            drop(g);
            if timed_out && self.runnable_hint.load(Ordering::Acquire) == 0 {
                return None;
            }
        }
    }

    /// Publish after releasing the task or wait-slot shard. Even a completion
    /// without runnable work must serialize with the driver's final check.
    pub(super) fn publish(&self, runnable: Option<u64>) {
        let wake_driver;
        let wake_worker;
        {
            let mut queue = self.shared.lock();
            if let Some(id) = runnable {
                queue.push_back(id);
                self.runnable_hint.fetch_add(1, Ordering::SeqCst);
                wake_worker = self.idle_workers.load(Ordering::SeqCst) > 0;
                wake_driver = !wake_worker && self.idle_drivers.load(Ordering::SeqCst) > 0;
            } else {
                wake_worker = false;
                wake_driver = self.idle_drivers.load(Ordering::SeqCst) > 0;
            }
        }
        // Drivers can be waiting on different targets.
        if wake_driver {
            self.driver_activity.notify_all();
        }
        if wake_worker {
            self.worker_activity.notify_one();
        }
    }

    /// Caller has entered a native safepoint. The predicate may read one
    /// shard, but must never enqueue work or invoke managed code.
    pub(super) fn wait_if_idle(&self, finished: impl FnOnce() -> bool) {
        let mut queue = self.shared.lock();
        if queue.is_empty() && self.runnable_hint.load(Ordering::Acquire) == 0 && !finished() {
            #[cfg(target_arch = "wasm32")]
            let fallback = Duration::from_millis(2);
            #[cfg(not(target_arch = "wasm32"))]
            let fallback = Duration::from_millis(50);
            self.idle_drivers.fetch_add(1, Ordering::SeqCst);
            self.driver_activity.wait_for(&mut queue, fallback);
            self.idle_drivers.fetch_sub(1, Ordering::SeqCst);
        }
    }

    pub(super) fn shutdown(&self) {
        self.shutdown.store(true, Ordering::Release);
        let _g = self.shared.lock();
        self.driver_activity.notify_all();
        self.worker_activity.notify_all();
    }

    #[cfg(test)]
    pub(super) fn drain(&self) -> Vec<u64> {
        let mut out: Vec<u64> = self.shared.lock().drain(..).collect();
        if let Some(deques) = self.worker_deques.get() {
            for d in deques {
                out.extend(d.lock().drain(..));
            }
        }
        self.runnable_hint.store(0, Ordering::Release);
        out
    }
}

#[cfg(test)]
#[path = "ready_queue_tests.rs"]
mod tests;
