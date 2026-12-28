//! Native monitor storage and its ownership transitions, owned by a managed object's payload.
//! The state tracks [`ExecOwner`] identities (`OsThread` or async `Task`), OS-thread condvar
//! waiters, and non-GC async task wakers for both lock entry (`async_entry_waiters`),
//! condition wait (`async_wait_wakers`), and epoch observers (`async_signal_wakers`, e.g. `Selector`).
//! Uncontended acquire/release/pulse/epoch reads execute lock-free via atomic CAS (`thin_owner`)
//! and a SeqCst Dekker barrier against `slow_waiters`.
//! Contention reporting, GC parking and managed exceptions are supplied by `threads` and `corelib`.

use parking_lot::{Condvar, Mutex};
use smallvec::SmallVec;
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock, Weak};
use std::thread::ThreadId;
use std::time::Duration;

/// Execution identity owning a [`Monitor`]: either an OS carrier/worker thread (outside any
/// scheduled async task) or a distinct logical `TaskId` (`>= 1`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExecOwner {
    OsThread(ThreadId),
    Task(u64),
}

/// Non-GC notification hook triggered outside the monitor lock whenever [`Monitor`] wakes
/// an async waiter (lock acquisition, condition signal, or `Selector.Wait()`).
/// Returns `true` iff a waiting recipient claimed the wake (`false` if already canceled/timed out).
pub trait MonitorWaker: Send + Sync + std::fmt::Debug {
    fn wake(&self) -> bool;
}

#[derive(Debug, Default)]
pub struct Monitor {
    /// Authoritative owner tag (`0` = unlocked; non-zero even = OS thread; odd = async task).
    thin_owner: AtomicU64,
    /// Exact count of OS waiters (`entry_waiters + signal_waiters`) plus queued async wakers
    /// (`async_entry_waiters + senders + async_wait_wakers + async_signal_wakers`).
    slow_waiters: AtomicU32,
    /// Alternates single-waiter wakeups fairly when both OS threads and async tasks contend.
    entry_turn: AtomicU32,
    /// Monotonic signal epoch bumped on every signaling release or pulse.
    signal_epoch: AtomicU64,
    state: Mutex<MonitorState>,
    entry_cv: Condvar,
    signal_cv: Condvar,
}

#[derive(Debug, Default)]
struct MonitorState {
    entry_waiters: u32,
    signal_waiters: u32,
    /// FIFO async tasks waiting to acquire ownership (`Monitor.EnterAsync`).
    async_entry_waiters: VecDeque<Weak<dyn MonitorWaker>>,
    /// FIFO async tasks waiting inside `Monitor.WaitAsync` for a condition signal.
    async_wait_wakers: VecDeque<Weak<dyn MonitorWaker>>,
    /// Channel writers waiting for capacity, disjoint from readers waiting for data.
    senders: VecDeque<Weak<dyn MonitorWaker>>,
    /// Receive arms and general epoch observers.
    async_signal_wakers: Vec<Weak<dyn MonitorWaker>>,
    // An enqueue can only make receives ready, and a dequeue can only make sends ready.
    send_signal_wakers: Vec<Weak<dyn MonitorWaker>>,
}

/// What [`Monitor::acquire`] found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Acquired {
    /// It was free, and the caller holds it now.
    Taken,
    HeldByCaller,
    HeldByAnother,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SignalWake {
    None,
    One,
    Sender,
    All,
}

fn os_me() -> ExecOwner {
    ExecOwner::OsThread(std::thread::current().id())
}

static NEXT_OS_OWNER_TAG: AtomicU64 = AtomicU64::new(1);
static FOREIGN_OS_OWNERS: OnceLock<Mutex<HashMap<ThreadId, u64>>> = OnceLock::new();

struct OsOwnerSlot {
    tid: ThreadId,
    tag: u64,
}

impl Drop for OsOwnerSlot {
    fn drop(&mut self) {
        if let Some(map) = FOREIGN_OS_OWNERS.get() {
            map.lock().remove(&self.tid);
        }
    }
}

thread_local! {
    static CURRENT_OS_OWNER_PAIR: OsOwnerSlot = {
        let tid = std::thread::current().id();
        let tag = alloc_os_owner_tag(tid);
        OsOwnerSlot { tid, tag }
    };
}

fn alloc_os_owner_tag(tid: ThreadId) -> u64 {
    let map = FOREIGN_OS_OWNERS.get_or_init(|| Mutex::new(HashMap::new()));
    let mut guard = map.lock();
    *guard.entry(tid).or_insert_with(|| {
        // Non-zero even tag (`id << 1`, with `id >= 1`), disjoint from `0` and odd task tags.
        NEXT_OS_OWNER_TAG.fetch_add(1, Ordering::Relaxed) << 1
    })
}

#[inline]
fn owner_bits(owner: ExecOwner) -> u64 {
    match owner {
        ExecOwner::Task(id) => (id << 1) | 1,
        ExecOwner::OsThread(tid) => {
            let fast = CURRENT_OS_OWNER_PAIR
                .try_with(|slot| if slot.tid == tid { slot.tag } else { 0 })
                .unwrap_or(0);
            if fast != 0 {
                fast
            } else {
                alloc_os_owner_tag(tid)
            }
        }
    }
}

/// Pop until a live waker is found; returns `(live_waker, total_entries_popped)`.
fn pop_live(queue: &mut VecDeque<Weak<dyn MonitorWaker>>) -> (Option<Arc<dyn MonitorWaker>>, u32) {
    let mut popped = 0u32;
    while let Some(w) = queue.pop_front() {
        popped += 1;
        if let Some(strong) = w.upgrade() {
            return (Some(strong), popped);
        }
    }
    (None, popped)
}

/// Push `waker` onto a bounded deque, reclaiming dead entries when full.
/// Returns the number of dead entries dropped by compaction.
fn push_bounded_deque(
    queue: &mut VecDeque<Weak<dyn MonitorWaker>>,
    waker: &Weak<dyn MonitorWaker>,
) -> u32 {
    let mut removed = 0u32;
    if queue.len() >= 8 && queue.len() == queue.capacity() {
        let before = queue.len();
        queue.retain(|w| w.strong_count() != 0);
        removed = (before - queue.len()) as u32;
    }
    queue.push_back(waker.clone());
    removed
}

impl Monitor {
    pub fn new() -> Self {
        Self::default()
    }

    /// Relaxed probe used before CAS in adaptive spin loops to avoid exclusive cache-line grabs.
    #[inline]
    pub(crate) fn is_unlocked(&self) -> bool {
        self.thin_owner.load(Ordering::Relaxed) == 0
    }

    /// Take the monitor for the calling OS thread if nobody holds it; `false` otherwise.
    pub fn try_enter(&self) -> bool {
        self.acquire(os_me()) == Acquired::Taken
    }

    /// Take the monitor for `owner` if nobody holds it; `false` otherwise.
    pub(crate) fn try_enter_owner(&self, owner: ExecOwner) -> bool {
        self.acquire(owner) == Acquired::Taken
    }

    /// Take the monitor if it is free, or say who holds it, without blocking.
    #[inline]
    pub(crate) fn acquire(&self, me: ExecOwner) -> Acquired {
        let bits = owner_bits(me);
        match self
            .thin_owner
            .compare_exchange(0, bits, Ordering::Acquire, Ordering::Relaxed)
        {
            Ok(_) => Acquired::Taken,
            Err(cur) if cur == bits => Acquired::HeldByCaller,
            Err(_) => Acquired::HeldByAnother,
        }
    }

    #[inline]
    fn choose_os_waiter(&self, os_count: u32, has_async: bool) -> bool {
        os_count > 0 && (!has_async || (self.entry_turn.fetch_add(1, Ordering::Relaxed) & 1) != 0)
    }

    /// Select at most one entry contender under `st`: notifies `entry_cv` directly when an OS
    /// waiter is chosen, or returns an async waker to invoke outside `self.state`.
    fn select_entry_contender(&self, st: &mut MonitorState) -> (Option<Arc<dyn MonitorWaker>>, u32) {
        if self.choose_os_waiter(st.entry_waiters, !st.async_entry_waiters.is_empty()) {
            self.entry_cv.notify_one();
            return (None, 0);
        }
        let (ew, popped) = pop_live(&mut st.async_entry_waiters);
        if ew.is_none() && st.entry_waiters > 0 {
            self.entry_cv.notify_one();
        }
        (ew, popped)
    }

    /// Select at most one condition waiter under `st`.
    fn select_condition_contender(
        &self,
        st: &mut MonitorState,
        sender: bool,
    ) -> (Option<Arc<dyn MonitorWaker>>, u32) {
        if sender {
            return pop_live(&mut st.senders);
        }
        if self.choose_os_waiter(st.signal_waiters, !st.async_wait_wakers.is_empty()) {
            self.signal_cv.notify_one();
            return (None, 0);
        }
        let (one, popped) = pop_live(&mut st.async_wait_wakers);
        if one.is_none() && st.signal_waiters > 0 {
            self.signal_cv.notify_one();
        }
        (one, popped)
    }

    /// Deliver an entry wakeup outside `self.state`, retrying if the popped async task had
    /// already been canceled/timed out before its waker fired.
    fn deliver_entry_waker(&self, mut candidate: Option<Arc<dyn MonitorWaker>>) {
        while let Some(w) = candidate.take() {
            if w.wake() {
                return;
            }
            let mut st = self.state.lock();
            let (next, popped) = self.select_entry_contender(&mut st);
            if popped > 0 {
                self.slow_waiters.fetch_sub(popped, Ordering::Relaxed);
            }
            candidate = next;
        }
    }

    /// Deliver a single-waiter condition wakeup outside `self.state`, retrying if the popped
    /// async task had already settled via cancellation/timeout.
    fn deliver_condition_waker(&self, mut candidate: Option<Arc<dyn MonitorWaker>>, sender: bool) {
        while let Some(w) = candidate.take() {
            if w.wake() {
                return;
            }
            let mut st = self.state.lock();
            let (next, popped) = self.select_condition_contender(&mut st, sender);
            if popped > 0 {
                self.slow_waiters.fetch_sub(popped, Ordering::Relaxed);
            }
            candidate = next;
        }
    }

    /// Forward an entry wakeup when a previously woken task aborts on pre-acquire cancellation
    /// while the monitor is still unlocked.
    pub(crate) fn wake_one_entry_if_unlocked(&self) {
        if self.thin_owner.load(Ordering::SeqCst) != 0 || self.slow_waiters.load(Ordering::SeqCst) == 0 {
            return;
        }
        let candidate = {
            let mut st = self.state.lock();
            if self.thin_owner.load(Ordering::Relaxed) != 0 {
                return;
            }
            let (ew, popped) = self.select_entry_contender(&mut st);
            if popped > 0 {
                self.slow_waiters.fetch_sub(popped, Ordering::Relaxed);
            }
            ew
        };
        self.deliver_entry_waker(candidate);
    }

    /// Atomically acquire ownership if free, detect recursion, or enqueue `waker` on
    /// `async_entry_waiters` while still holding the internal lock (zero lost-wakeup window).
    pub(crate) fn try_enter_or_subscribe_entry(
        &self,
        me: ExecOwner,
        waker: &Weak<dyn MonitorWaker>,
    ) -> Acquired {
        let fast = self.acquire(me);
        if fast != Acquired::HeldByAnother {
            return fast;
        }
        let bits = owner_bits(me);
        let mut st = self.state.lock();
        // Publish slow-waiter visibility before re-trying `thin_owner` (SeqCst Dekker barrier).
        self.slow_waiters.fetch_add(1, Ordering::SeqCst);
        match self
            .thin_owner
            .compare_exchange(0, bits, Ordering::SeqCst, Ordering::SeqCst)
        {
            Ok(_) => {
                self.slow_waiters.fetch_sub(1, Ordering::Relaxed);
                return Acquired::Taken;
            }
            Err(cur) if cur == bits => {
                self.slow_waiters.fetch_sub(1, Ordering::Relaxed);
                return Acquired::HeldByCaller;
            }
            Err(_) => {}
        }
        let dropped = push_bounded_deque(&mut st.async_entry_waiters, waker);
        if dropped > 0 {
            self.slow_waiters.fetch_sub(dropped, Ordering::Relaxed);
        }
        Acquired::HeldByAnother
    }

    /// Park until the monitor is free, then hold it for `me`.
    pub(crate) fn park_until_held(&self, me: ExecOwner) {
        let bits = owner_bits(me);
        let mut st = self.state.lock();
        st.entry_waiters += 1;
        // Publish slow-waiter presence before re-trying CAS (SeqCst Dekker barrier with release).
        self.slow_waiters.fetch_add(1, Ordering::SeqCst);
        while self
            .thin_owner
            .compare_exchange(0, bits, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            self.entry_cv.wait(&mut st);
        }
        st.entry_waiters -= 1;
        self.slow_waiters.fetch_sub(1, Ordering::Relaxed);
    }

    /// Release the monitor and wake all signal waiters (OS + async + Selector); `false` if not held.
    pub(crate) fn release(&self, me: ExecOwner) -> bool {
        self.release_with(me, SignalWake::All)
    }

    /// Release the monitor and wake at most ONE condition waiter (plus Selector epoch observers).
    pub(crate) fn release_one(&self, me: ExecOwner) -> bool {
        self.release_with(me, SignalWake::One)
    }

    pub(crate) fn release_sender(&self, me: ExecOwner) -> bool {
        self.release_with(me, SignalWake::Sender)
    }

    /// Release after a readiness probe that left protected state unchanged (only wakes entry waiters).
    pub(crate) fn release_unchanged(&self, me: ExecOwner) -> bool {
        self.release_with(me, SignalWake::None)
    }

    /// While holding the monitor, wake one waiting condition waiter and notify Selector observers.
    pub(crate) fn pulse(&self, me: ExecOwner) -> bool {
        self.pulse_with(me, false)
    }

    /// While holding the monitor, wake all waiting condition waiters and notify Selector observers.
    pub(crate) fn pulse_all(&self, me: ExecOwner) -> bool {
        self.pulse_with(me, true)
    }

    fn pulse_with(&self, me: ExecOwner, all: bool) -> bool {
        let bits = owner_bits(me);
        if self.thin_owner.load(Ordering::Relaxed) != bits {
            return false;
        }
        self.signal_epoch.fetch_add(1, Ordering::SeqCst);
        if self.slow_waiters.load(Ordering::SeqCst) == 0 {
            return true;
        }
        let mut wait_waker_one: Option<Arc<dyn MonitorWaker>> = None;
        let mut wait_wakers_all: SmallVec<[Weak<dyn MonitorWaker>; 4]> = SmallVec::new();
        let mut signal_wakers: SmallVec<[Weak<dyn MonitorWaker>; 4]> = SmallVec::new();
        {
            let mut st = self.state.lock();
            let mut removed = 0u32;
            if all {
                removed += st.send_signal_wakers.len() as u32;
                signal_wakers.extend(st.send_signal_wakers.drain(..));
                removed += st.senders.len() as u32;
                wait_wakers_all.extend(st.senders.drain(..));
                if st.signal_waiters > 0 {
                    self.signal_cv.notify_all();
                }
                if !st.async_wait_wakers.is_empty() {
                    removed += st.async_wait_wakers.len() as u32;
                    wait_wakers_all.extend(st.async_wait_wakers.drain(..));
                }
            } else {
                let (one, popped) = self.select_condition_contender(&mut st, false);
                wait_waker_one = one;
                removed += popped;
            }
            if !st.async_signal_wakers.is_empty() {
                removed += st.async_signal_wakers.len() as u32;
                signal_wakers.extend(st.async_signal_wakers.drain(..));
            }
            if removed > 0 {
                self.slow_waiters.fetch_sub(removed, Ordering::Relaxed);
            }
        }
        self.deliver_condition_waker(wait_waker_one, false);
        for w in wait_wakers_all {
            if let Some(w) = w.upgrade() {
                let _ = w.wake();
            }
        }
        for w in signal_wakers {
            if let Some(w) = w.upgrade() {
                let _ = w.wake();
            }
        }
        true
    }

    fn release_with(&self, me: ExecOwner, wake: SignalWake) -> bool {
        let bits = owner_bits(me);
        if self.thin_owner.load(Ordering::Relaxed) != bits {
            return false;
        }
        if wake != SignalWake::None {
            self.signal_epoch.fetch_add(1, Ordering::SeqCst);
        }
        // Release ownership before checking `slow_waiters` (SeqCst Dekker barrier prevents lost wakeups).
        self.thin_owner.store(0, Ordering::SeqCst);
        if self.slow_waiters.load(Ordering::SeqCst) == 0 {
            return true;
        }
        let entry_waker;
        let mut wait_one: Option<Arc<dyn MonitorWaker>> = None;
        let is_sender = wake == SignalWake::Sender;
        let mut wait_all: SmallVec<[Weak<dyn MonitorWaker>; 4]> = SmallVec::new();
        let mut signal_wakers: SmallVec<[Weak<dyn MonitorWaker>; 4]> = SmallVec::new();
        {
            let mut st = self.state.lock();
            let mut removed = 0u32;
            let (ew, popped_entry) = self.select_entry_contender(&mut st);
            entry_waker = ew;
            removed += popped_entry;
            match wake {
                SignalWake::None => {}
                SignalWake::One | SignalWake::Sender => {
                    let (one, popped) = self.select_condition_contender(&mut st, is_sender);
                    wait_one = one;
                    removed += popped;
                }
                SignalWake::All => {
                    if st.signal_waiters > 0 {
                        self.signal_cv.notify_all();
                    }
                    removed += (st.async_wait_wakers.len() + st.senders.len()) as u32;
                    wait_all.extend(st.async_wait_wakers.drain(..));
                    wait_all.extend(st.senders.drain(..));
                }
            }
            if matches!(wake, SignalWake::Sender | SignalWake::All) {
                removed += st.send_signal_wakers.len() as u32;
                signal_wakers.extend(st.send_signal_wakers.drain(..));
            }
            if matches!(wake, SignalWake::One | SignalWake::All) {
                removed += st.async_signal_wakers.len() as u32;
                signal_wakers.extend(st.async_signal_wakers.drain(..));
            }
            if removed > 0 {
                self.slow_waiters.fetch_sub(removed, Ordering::Relaxed);
            }
        }
        self.deliver_entry_waker(entry_waker);
        self.deliver_condition_waker(wait_one, is_sender);
        for w in wait_all {
            if let Some(w) = w.upgrade() {
                let _ = w.wake();
            }
        }
        for w in signal_wakers {
            if let Some(w) = w.upgrade() {
                let _ = w.wake();
            }
        }
        true
    }

    /// Atomically release ownership (waking one entry waiter) and subscribe `waker` to
    /// `async_wait_wakers` so no concurrent `release`/`pulse` can be missed.
    pub(crate) fn release_and_subscribe_wait(
        &self,
        me: ExecOwner,
        waker: Option<&Weak<dyn MonitorWaker>>,
        sender: bool,
    ) -> Result<(), ()> {
        let bits = owner_bits(me);
        if self.thin_owner.load(Ordering::Relaxed) != bits {
            return Err(());
        }
        let entry_waker = {
            let mut st = self.state.lock();
            if let Some(w) = waker {
                let queue = if sender { &mut st.senders } else { &mut st.async_wait_wakers };
                let dropped = push_bounded_deque(queue, w);
                if dropped == 0 {
                    self.slow_waiters.fetch_add(1, Ordering::SeqCst);
                } else if dropped > 1 {
                    self.slow_waiters.fetch_sub(dropped - 1, Ordering::SeqCst);
                }
            }
            // Subscribe wait waker before releasing ownership so a subsequent acquire+signal sees it.
            self.thin_owner.store(0, Ordering::SeqCst);
            let (ew, popped) = self.select_entry_contender(&mut st);
            if popped > 0 {
                self.slow_waiters.fetch_sub(popped, Ordering::Relaxed);
            }
            ew
        };
        self.deliver_entry_waker(entry_waker);
        Ok(())
    }

    /// Current monotonic signal epoch bumped on every signaling [`Monitor::release`] / [`Monitor::pulse`].
    #[inline]
    pub(crate) fn signal_epoch(&self) -> u64 {
        self.signal_epoch.load(Ordering::Acquire)
    }

    /// Atomically subscribe `waker` iff `signal_epoch == expected_epoch`; returns `false` if a signal
    /// already arrived since `expected_epoch` was observed (preventing lost wakeups in `Selector`).
    pub(crate) fn subscribe_signal_if_epoch(
        &self,
        expected_epoch: u64,
        waker: &Weak<dyn MonitorWaker>,
    ) -> bool {
        let mut st = self.state.lock();
        // Publish slow-waiter visibility before re-checking `signal_epoch` (SeqCst Dekker barrier).
        self.slow_waiters.fetch_add(1, Ordering::SeqCst);
        // The sign bit in Selector's snapshot identifies a send arm. Keep the
        // other 63 bits for the epoch, including on repeated branches.
        let mask = i64::MAX as u64;
        if self.signal_epoch.load(Ordering::SeqCst) & mask != expected_epoch & mask {
            self.slow_waiters.fetch_sub(1, Ordering::Relaxed);
            return false;
        }
        let queue = if expected_epoch & !mask != 0 {
            &mut st.send_signal_wakers
        } else {
            &mut st.async_signal_wakers
        };
        // Check the epoch even for repeated branches. Keep the common retry path O(1).
        if let Some(last) = queue.last_mut() {
            if last.ptr_eq(waker) {
                self.slow_waiters.fetch_sub(1, Ordering::Relaxed);
                return true;
            }
            if last.strong_count() == 0 {
                *last = waker.clone();
                self.slow_waiters.fetch_sub(1, Ordering::Relaxed);
                return true;
            }
        }
        // A quiet monitor may never signal. Reclaim retired slots before growing its queue.
        if queue.len() == queue.capacity() {
            let before = queue.len();
            queue.retain(|entry| entry.strong_count() != 0);
            let removed = (before - queue.len()) as u32;
            if removed > 0 {
                self.slow_waiters.fetch_sub(removed, Ordering::Relaxed);
            }
        }
        queue.push(waker.clone());
        true
    }

    /// Release, wait for one signal, then hold the monitor again.
    pub(crate) fn release_wait_reacquire(&self, me: ExecOwner, timeout: Option<Duration>) -> Result<bool, ()> {
        let bits = owner_bits(me);
        if self.thin_owner.load(Ordering::Relaxed) != bits {
            return Err(());
        }
        let mut st = self.state.lock();
        // Snapshot epoch and register waiter BEFORE clearing `thin_owner` so no signal can be missed.
        let epoch_before = self.signal_epoch.load(Ordering::SeqCst);
        st.signal_waiters += 1;
        self.slow_waiters.fetch_add(1, Ordering::SeqCst);
        self.thin_owner.store(0, Ordering::SeqCst);
        let (entry_waker, popped) = self.select_entry_contender(&mut st);
        if popped > 0 {
            self.slow_waiters.fetch_sub(popped, Ordering::Relaxed);
        }
        if entry_waker.is_some() {
            drop(st);
            self.deliver_entry_waker(entry_waker);
            st = self.state.lock();
            if self.signal_epoch.load(Ordering::SeqCst) != epoch_before {
                st.signal_waiters -= 1;
                st.entry_waiters += 1;
                while self
                    .thin_owner
                    .compare_exchange(0, bits, Ordering::SeqCst, Ordering::SeqCst)
                    .is_err()
                {
                    self.entry_cv.wait(&mut st);
                }
                st.entry_waiters -= 1;
                self.slow_waiters.fetch_sub(1, Ordering::Relaxed);
                return Ok(true);
            }
        }
        let signalled = match timeout {
            Some(duration) if duration.is_zero() => false,
            Some(duration) => {
                #[cfg(not(target_arch = "wasm32"))]
                let deadline = std::time::Instant::now() + duration;
                loop {
                    if self.signal_epoch.load(Ordering::SeqCst) != epoch_before {
                        break true;
                    }
                    #[cfg(target_arch = "wasm32")]
                    {
                        let result = self.signal_cv.wait_for(&mut st, duration);
                        break !result.timed_out();
                    }
                    #[cfg(not(target_arch = "wasm32"))]
                    {
                        let now = std::time::Instant::now();
                        if now >= deadline {
                            break false;
                        }
                        let _ = self.signal_cv.wait_for(&mut st, deadline - now);
                    }
                }
            }
            None => {
                while self.signal_epoch.load(Ordering::SeqCst) == epoch_before {
                    self.signal_cv.wait(&mut st);
                }
                true
            }
        };
        st.signal_waiters -= 1;
        st.entry_waiters += 1;
        while self
            .thin_owner
            .compare_exchange(0, bits, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            self.entry_cv.wait(&mut st);
        }
        st.entry_waiters -= 1;
        self.slow_waiters.fetch_sub(1, Ordering::Relaxed);
        Ok(signalled)
    }
}

#[cfg(test)]
#[path = "monitor_tests.rs"]
mod monitor_tests;
