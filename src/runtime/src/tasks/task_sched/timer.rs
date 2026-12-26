//! Monotonic clock and lazy background timer driver for `Task.Delay`, `Task.Timeout`,
//! `SelectTimer`, and `CancellationSource.CancelAfter`.

use parking_lot::{Condvar, Mutex};
use std::cmp::Ordering as CmpOrdering;
use std::sync::{
    atomic::{AtomicBool, AtomicI64, Ordering},
    Arc, OnceLock, Weak,
};
use std::time::{Duration, Instant};

/// A deadline and its numeric target IDs belong to the same scheduler. Never
/// accept the queue and dispatch target as separate arguments at call sites.
pub(super) trait TimerTarget: Sized + Send + Sync + 'static {
    fn timers(&self) -> &Arc<TimerDriver>;
    fn fire_timer_action(&self, action: TimerAction);

    /// Schedule a one-shot timer and return its cancellable `timer_id` (`0` if shut down).
    fn schedule_timer(self: &Arc<Self>, deadline_ns: i64, action: TimerAction) -> u64 {
        let driver = self.timers();
        let (timer_id, wake_thread) = {
            let mut g = driver.inner.lock();
            if g.shutdown {
                return 0;
            }
            let (id, wake) = g.push(deadline_ns, action);
            driver.sync_earliest(&g);
            (id, wake)
        };
        driver.ensure_thread(self);
        if wake_thread {
            driver.cv.notify_one();
        }
        timer_id
    }

    fn poll_timers_at(&self, now_ns: i64) {
        let driver = self.timers();
        if driver.earliest_deadline_ns.load(Ordering::Acquire) > now_ns {
            return;
        }
        let (due, _) = driver.pop_due(now_ns);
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
    /// Complete a native timer-backed `Task.Delay(ms)` directly on timer expiry.
    CompleteDelayTask {
        task_id: u64,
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

const FREE_NONE: u32 = u32::MAX;

enum SlotState {
    Occupied { entry: TimerEntry, heap_pos: usize },
    Free { next_free: u32 },
}

struct TimerSlot {
    generation: u32,
    state: SlotState,
}

/// Indexed binary min-heap supporting O(log N) insertion, earliest-deadline pop,
/// and O(log N) in-place cancellation by `timer_id` with zero tombstone retention.
pub(super) struct TimerHeap {
    next_seq: u64,
    slots: Vec<TimerSlot>,
    free_head: u32,
    pub(super) heap: Vec<u32>,
    /// Wakeup deadline the background timer thread is currently sleeping until:
    /// `0` = awake/not yet parked, `i64::MAX` = parked indefinitely on empty heap,
    /// `> 0` = parked in `wait_for` until that monotonic timestamp.
    worker_wakeup_ns: i64,
    shutdown: bool,
}

impl Default for TimerHeap {
    fn default() -> Self {
        Self {
            next_seq: 0,
            slots: Vec::new(),
            free_head: FREE_NONE,
            heap: Vec::new(),
            worker_wakeup_ns: 0,
            shutdown: false,
        }
    }
}

impl TimerHeap {
    #[inline]
    fn pack_id(slot_idx: u32, generation: u32) -> u64 {
        ((generation as u64) << 32) | ((slot_idx as u64) + 1)
    }

    #[inline]
    fn unpack_id(timer_id: u64) -> Option<(usize, u32)> {
        if timer_id == 0 {
            return None;
        }
        let low = (timer_id & 0xFFFF_FFFF) as u32;
        if low == 0 {
            return None;
        }
        let generation = (timer_id >> 32) as u32;
        Some(((low - 1) as usize, generation))
    }

    #[inline]
    fn entry_of(&self, slot_idx: u32) -> &TimerEntry {
        match &self.slots[slot_idx as usize].state {
            SlotState::Occupied { entry, .. } => entry,
            SlotState::Free { .. } => unreachable!("heap references free timer slot"),
        }
    }

    #[inline]
    fn set_heap_pos(&mut self, slot_idx: u32, pos: usize) {
        if let SlotState::Occupied { heap_pos, .. } = &mut self.slots[slot_idx as usize].state {
            *heap_pos = pos;
        }
    }

    fn sift_up(&mut self, mut pos: usize) {
        let slot_idx = self.heap[pos];
        let entry = *self.entry_of(slot_idx);
        while pos > 0 {
            let parent = (pos - 1) / 2;
            let parent_slot = self.heap[parent];
            if entry < *self.entry_of(parent_slot) {
                self.heap[pos] = parent_slot;
                self.set_heap_pos(parent_slot, pos);
                pos = parent;
            } else {
                break;
            }
        }
        self.heap[pos] = slot_idx;
        self.set_heap_pos(slot_idx, pos);
    }

    fn sift_down(&mut self, mut pos: usize) {
        let len = self.heap.len();
        let slot_idx = self.heap[pos];
        let entry = *self.entry_of(slot_idx);
        loop {
            let left = pos * 2 + 1;
            if left >= len {
                break;
            }
            let right = left + 1;
            let mut smallest = left;
            if right < len && *self.entry_of(self.heap[right]) < *self.entry_of(self.heap[left]) {
                smallest = right;
            }
            let smallest_slot = self.heap[smallest];
            if *self.entry_of(smallest_slot) < entry {
                self.heap[pos] = smallest_slot;
                self.set_heap_pos(smallest_slot, pos);
                pos = smallest;
            } else {
                break;
            }
        }
        self.heap[pos] = slot_idx;
        self.set_heap_pos(slot_idx, pos);
    }

    fn remove_at(&mut self, pos: usize) -> Option<TimerEntry> {
        let slot_idx = *self.heap.get(pos)?;
        let last_slot = self.heap.pop()?;
        if pos < self.heap.len() {
            self.heap[pos] = last_slot;
            self.set_heap_pos(last_slot, pos);
            if pos > 0 && *self.entry_of(last_slot) < *self.entry_of(self.heap[(pos - 1) / 2]) {
                self.sift_up(pos);
            } else {
                self.sift_down(pos);
            }
        }
        let slot = &mut self.slots[slot_idx as usize];
        let prev = std::mem::replace(&mut slot.state, SlotState::Free { next_free: self.free_head });
        slot.generation = slot.generation.wrapping_add(1).max(1);
        self.free_head = slot_idx;
        match prev {
            SlotState::Occupied { entry, .. } => Some(entry),
            SlotState::Free { .. } => None,
        }
    }

    #[inline]
    fn peek_deadline(&self) -> Option<i64> {
        self.heap.first().map(|&idx| self.entry_of(idx).deadline_ns)
    }

    /// Wake the background thread only when it is parked past `deadline_ns`.
    fn push(&mut self, deadline_ns: i64, action: TimerAction) -> (u64, bool) {
        let deadline_ns = deadline_ns.min(i64::MAX - 1);
        let seq = self.next_seq;
        self.next_seq = self.next_seq.wrapping_add(1);
        let wake = self.worker_wakeup_ns > deadline_ns;
        if wake {
            self.worker_wakeup_ns = 0;
        }
        let entry = TimerEntry { deadline_ns, seq, action };
        let heap_pos = self.heap.len();
        let (slot_idx, generation) = if self.free_head != FREE_NONE {
            let idx = self.free_head;
            let slot = &mut self.slots[idx as usize];
            self.free_head = match slot.state {
                SlotState::Free { next_free } => next_free,
                SlotState::Occupied { .. } => FREE_NONE,
            };
            slot.state = SlotState::Occupied { entry, heap_pos };
            (idx, slot.generation)
        } else {
            let idx = self.slots.len() as u32;
            self.slots.push(TimerSlot {
                generation: 1,
                state: SlotState::Occupied { entry, heap_pos },
            });
            (idx, 1)
        };
        self.heap.push(slot_idx);
        self.sift_up(heap_pos);
        (Self::pack_id(slot_idx, generation), wake)
    }

    fn pop_due_into(&mut self, now_ns: i64, out: &mut Vec<TimerAction>) {
        while let Some(top_dl) = self.peek_deadline() {
            if top_dl <= now_ns {
                if let Some(entry) = self.remove_at(0) {
                    out.push(entry.action);
                } else {
                    break;
                }
            } else {
                break;
            }
        }
    }

    fn cancel(&mut self, timer_id: u64) -> bool {
        let Some((slot_idx, generation)) = Self::unpack_id(timer_id) else {
            return false;
        };
        let Some(slot) = self.slots.get(slot_idx) else {
            return false;
        };
        if slot.generation != generation {
            return false;
        }
        let SlotState::Occupied { heap_pos, .. } = slot.state else {
            return false;
        };
        self.remove_at(heap_pos).is_some()
    }

    fn clear(&mut self) {
        self.heap.clear();
        self.slots.clear();
        self.free_head = FREE_NONE;
    }

    #[cfg(test)]
    pub(super) fn iter_actions(&self) -> impl Iterator<Item = TimerAction> + '_ {
        self.heap.iter().map(|&idx| self.entry_of(idx).action)
    }
}

pub(crate) struct TimerDriver {
    inner: Mutex<TimerHeap>,
    earliest_deadline_ns: AtomicI64,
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
            earliest_deadline_ns: AtomicI64::new(i64::MAX),
            cv: Condvar::new(),
            thread_started: AtomicBool::new(false),
            #[cfg(all(test, not(target_arch = "wasm32")))]
            worker: Mutex::new(None),
        }
    }

    #[inline]
    pub(super) fn has_armed_timers(&self) -> bool {
        self.earliest_deadline_ns.load(Ordering::Acquire) != i64::MAX
    }

    #[inline]
    fn sync_earliest(&self, heap: &TimerHeap) {
        self.earliest_deadline_ns
            .store(heap.peek_deadline().unwrap_or(i64::MAX), Ordering::Release);
    }

    /// Cancel a previously scheduled timer in O(log N) if it has not already fired.
    #[inline]
    pub(super) fn cancel(&self, timer_id: u64) -> bool {
        if timer_id == 0 {
            return false;
        }
        let mut g = self.inner.lock();
        let removed = g.cancel(timer_id);
        if removed {
            self.sync_earliest(&g);
        }
        removed
    }

    /// Pop all timer actions whose `deadline_ns <= now_ns`, returning `(due_actions, next_deadline_ns)`.
    fn pop_due(&self, now_ns: i64) -> (Vec<TimerAction>, Option<i64>) {
        let mut due = Vec::new();
        let mut g = self.inner.lock();
        g.pop_due_into(now_ns, &mut due);
        if !due.is_empty() {
            self.sync_earliest(&g);
        }
        let next = g.peek_deadline();
        (due, next)
    }

    pub(super) fn shutdown(&self) {
        let mut g = self.inner.lock();
        g.shutdown = true;
        g.worker_wakeup_ns = 0;
        g.clear();
        self.earliest_deadline_ns.store(i64::MAX, Ordering::Release);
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
        let mut due = Vec::new();
        loop {
            due.clear();
            {
                let mut g = self.inner.lock();
                loop {
                    if g.shutdown || target.strong_count() == 0 {
                        g.worker_wakeup_ns = 0;
                        return;
                    }
                    let now = monotonic_ns();
                    g.pop_due_into(now, &mut due);
                    if !due.is_empty() {
                        self.sync_earliest(&g);
                        g.worker_wakeup_ns = 0;
                        break;
                    }
                    match g.peek_deadline() {
                        None => {
                            g.worker_wakeup_ns = i64::MAX;
                            self.cv.wait(&mut g);
                            g.worker_wakeup_ns = 0;
                        }
                        Some(deadline) => {
                            if deadline <= now {
                                continue;
                            }
                            g.worker_wakeup_ns = deadline;
                            let wait_ns = (deadline - now) as u64;
                            self.cv.wait_for(&mut g, Duration::from_nanos(wait_ns));
                            g.worker_wakeup_ns = 0;
                        }
                    }
                }
            }
            let Some(rt) = target.upgrade() else {
                return;
            };
            for action in due.drain(..) {
                rt.fire_timer_action(action);
            }
        }
    }
}

#[cfg(test)]
#[path = "timer_tests.rs"]
mod timer_tests;
