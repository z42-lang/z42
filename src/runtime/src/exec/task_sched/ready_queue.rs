//! Multi-core work-stealing ready queue for `TaskRuntime`.
//!
//! Combines:
//! - Lock-free per-thread `local_runnext` LIFO slot (zero-contention sequential handoff),
//! - Cache-line-aligned lock-free per-worker rings (`WorkerRing`, zero-mutex owner push + FIFO steal),
//! - Global FIFO injection queue for cross-thread wakes, overflow, and non-driving callers,
//! - Dekker-ordered idle worker parking (`SeqCst` + global mutex) with targeted wakeups.

use crate::exec::ThreadExecState;
use crate::vm::VmCore;
use parking_lot::{Condvar, Mutex};
use std::collections::VecDeque;
use std::sync::{
    atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    OnceLock, Weak,
};
use std::time::Duration;

const RING_CAP: usize = 256;
const RING_MASK: usize = RING_CAP - 1;

struct RingSlot {
    seq: AtomicU64,
    val: AtomicU64,
}

#[repr(align(64))]
struct AlignedAtomicU64(AtomicU64);

/// Lock-free bounded SPMC work-stealing ring (single-owner push at `tail`, multi-consumer
/// FIFO pop/steal at `head`), guarded per-slot by monotonic sequence numbers so wraparound
/// never overwrites an in-flight thief read without `unsafe`.
#[repr(align(64))]
struct WorkerRing {
    head: AlignedAtomicU64,
    tail: AlignedAtomicU64,
    slots: [RingSlot; RING_CAP],
}

impl WorkerRing {
    fn new() -> Self {
        Self {
            head: AlignedAtomicU64(AtomicU64::new(0)),
            tail: AlignedAtomicU64(AtomicU64::new(0)),
            slots: std::array::from_fn(|i| RingSlot {
                seq: AtomicU64::new(i as u64),
                val: AtomicU64::new(0),
            }),
        }
    }

    #[inline]
    fn approx_len(&self) -> usize {
        let t = self.tail.0.load(Ordering::Acquire);
        let h = self.head.0.load(Ordering::Acquire);
        t.saturating_sub(h) as usize
    }

    /// Owner-only push (`scheduler_worker_id == Some(slot)`). Returns `false` when full.
    #[inline]
    fn try_push(&self, task_id: u64) -> bool {
        let pos = self.tail.0.load(Ordering::Relaxed);
        let slot = &self.slots[(pos as usize) & RING_MASK];
        if slot.seq.load(Ordering::Acquire) != pos {
            return false;
        }
        self.tail.0.store(pos + 1, Ordering::Relaxed);
        slot.val.store(task_id, Ordering::Relaxed);
        slot.seq.store(pos + 1, Ordering::Release);
        true
    }

    /// Thread-safe FIFO pop usable by both the owning worker and stealing peers.
    #[inline]
    fn pop_front(&self) -> Option<u64> {
        let mut pos = self.head.0.load(Ordering::Relaxed);
        loop {
            let slot = &self.slots[(pos as usize) & RING_MASK];
            let seq = slot.seq.load(Ordering::Acquire);
            let diff = (seq as i64).wrapping_sub((pos + 1) as i64);
            if diff == 0 {
                match self.head.0.compare_exchange_weak(
                    pos,
                    pos + 1,
                    Ordering::Relaxed,
                    Ordering::Relaxed,
                ) {
                    Ok(_) => {
                        let id = slot.val.swap(0, Ordering::Relaxed);
                        slot.seq.store(pos + (RING_CAP as u64), Ordering::Release);
                        return Some(id);
                    }
                    Err(cur) => pos = cur,
                }
            } else if diff < 0 {
                return None;
            } else {
                std::hint::spin_loop();
                pos = self.head.0.load(Ordering::Relaxed);
            }
        }
    }
}

#[derive(Default)]
pub(super) struct ReadyQueue {
    shared: Mutex<VecDeque<u64>>,
    worker_rings: OnceLock<Box<[WorkerRing]>>,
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

    /// Configure stealable per-worker ring slots (called once when binding pool concurrency).
    pub(super) fn init_worker_deques(&self, slots: usize) {
        if slots == 0 {
            return;
        }
        let rings: Vec<WorkerRing> = (0..slots).map(|_| WorkerRing::new()).collect();
        let _ = self.worker_rings.set(rings.into_boxed_slice());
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

    /// Wake up to `count` sleeping pool workers without causing a thundering herd.
    #[inline]
    fn wake_workers(&self, count: usize) {
        let idle = self.idle_workers.load(Ordering::SeqCst);
        if idle == 0 || count == 0 {
            return;
        }
        let to_wake = count.min(idle);
        let _g = self.shared.lock();
        for _ in 0..to_wake {
            self.worker_activity.notify_one();
        }
    }

    /// Wake one sleeping pool worker if any are parked.
    #[inline]
    pub(super) fn notify_one_worker(&self) {
        self.wake_workers(1);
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
        self.publish(Some(task_id));
        true
    }

    /// Batch-publish excess staged local tasks to this worker's stealable ring (or the global
    /// queue for non-worker drivers), skipping tasks that are already canceled/settled before
    /// waking any background worker.
    pub(super) fn publish_local_batch(
        &self,
        local: &ThreadExecState,
        mut is_live: impl FnMut(u64) -> bool,
    ) -> bool {
        if local.local_ready_count() == 0 {
            return false;
        }
        local.with_drained_local_ready(|batch| {
            // Compact in FIFO order, keeping the newest live task in runnext.
            let mut live = 0;
            for i in 0..batch.len() {
                let id = batch[i];
                if is_live(id) {
                    batch[live] = id;
                    live += 1;
                }
            }
            let Some((&keep, excess)) = batch[..live].split_last() else {
                return false;
            };
            local.swap_local_runnext(keep);
            if excess.is_empty() {
                return false;
            }
            self.publish_excess(local, excess);
            true
        })
    }

    fn publish_excess(&self, local: &ThreadExecState, drained: &[u64]) {
        let count = drained.len();
        if let Some(slot) = local.scheduler_worker_id() {
            if let Some(ring) = self.worker_rings.get().and_then(|r| r.get(slot)) {
                // Bump `runnable_hint` before publishing slots so concurrent thieves never underflow it.
                self.runnable_hint.fetch_add(count, Ordering::AcqRel);
                let mut pushed = 0;
                while pushed < count && ring.try_push(drained[pushed]) {
                    pushed += 1;
                }
                if pushed < count {
                    let mut g = self.shared.lock();
                    g.extend(drained[pushed..].iter().copied());
                }
                std::sync::atomic::fence(Ordering::SeqCst);
                self.wake_workers(count);
                return;
            }
        }
        self.publish_global_batch(drained, false);
    }

    /// Flush any thread-local tasks (`runnext` / `local_ready_queue`) into the shared global
    /// queue before a thread parks in blocking native code, exits a driver, or drops.
    pub(super) fn flush_local(&self, local: &ThreadExecState) -> bool {
        if !local.has_local_work() {
            return false;
        }
        local.with_drained_local_ready(|batch| self.publish_global_batch(batch, true));
        true
    }

    // A departing carrier wakes waiting drivers even if a worker can also run the batch.
    fn publish_global_batch(&self, batch: &[u64], flushing: bool) {
        debug_assert!(!batch.is_empty());
        let wake_driver;
        let to_wake_workers;
        {
            let mut queue = self.shared.lock();
            if let [id] = batch {
                queue.push_back(*id);
            } else {
                queue.extend(batch.iter().copied());
            }
            self.runnable_hint.fetch_add(batch.len(), Ordering::SeqCst);
            let idle = self.idle_workers.load(Ordering::SeqCst);
            to_wake_workers = idle.min(batch.len());
            wake_driver = (flushing || to_wake_workers == 0)
                && self.idle_drivers.load(Ordering::SeqCst) > 0;
        }
        if wake_driver {
            self.driver_activity.notify_all();
        }
        for _ in 0..to_wake_workers {
            self.worker_activity.notify_one();
        }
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
            if let Some(ring) = local
                .scheduler_worker_id()
                .and_then(|slot| self.worker_rings.get()?.get(slot))
            {
                if let Some(id) = ring.pop_front() {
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
            if let Some(ring) = self.worker_rings.get().and_then(|r| r.get(slot)) {
                if let Some(id) = ring.pop_front() {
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

        // Batch-pull up to half of global queue (capped at 16) into a pool worker's local ring
        // to amortize global lock contention under large TaskScope fanouts.
        if let Some(slot) = worker_slot {
            if let Some(ring) = self.worker_rings.get().and_then(|r| r.get(slot)) {
                let extra = (queue.len() / 2).min(16);
                for _ in 0..extra {
                    let Some(id) = queue.pop_front() else {
                        break;
                    };
                    if !ring.try_push(id) {
                        queue.push_front(id);
                        break;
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
        let rings = self.worker_rings.get()?;
        let n = rings.len();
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
            let vring = &rings[victim];
            let len = vring.approx_len();
            if len == 0 {
                continue;
            }
            let Some(stolen) = vring.pop_front() else {
                continue;
            };
            let batch = ((len - 1) / 2).min(16);
            let mut extras = smallvec::SmallVec::<[u64; 16]>::new();
            for _ in 0..batch {
                if let Some(id) = vring.pop_front() {
                    extras.push(id);
                } else {
                    break;
                }
            }

            if !extras.is_empty() {
                let mut spilled_from = 0;
                if let Some(my_slot) = self_slot {
                    if let Some(my_ring) = rings.get(my_slot) {
                        while spilled_from < extras.len() && my_ring.try_push(extras[spilled_from]) {
                            spilled_from += 1;
                        }
                    }
                }
                if spilled_from < extras.len() {
                    let mut g = self.shared.lock();
                    g.extend(extras[spilled_from..].iter().copied());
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
                if let Some(ring) = self.worker_rings.get().and_then(|r| r.get(slot)) {
                    if let Some(id) = ring.pop_front() {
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
                if let Some(ring) = self.worker_rings.get().and_then(|r| r.get(slot)) {
                    if let Some(id) = ring.pop_front() {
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
        if let Some(rings) = self.worker_rings.get() {
            for r in rings.iter() {
                while let Some(id) = r.pop_front() {
                    out.push(id);
                }
            }
        }
        self.runnable_hint.store(0, Ordering::Release);
        out
    }
}

#[cfg(test)]
#[path = "ready_queue_tests.rs"]
mod tests;
