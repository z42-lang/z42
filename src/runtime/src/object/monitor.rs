//! Native monitor storage and its ownership transitions, owned by a managed object's payload.
//! The state tracks [`ExecOwner`] identities (`OsThread` or async `Task`), OS-thread condvar
//! waiters, and non-GC async task wakers for both lock entry (`async_entry_waiters`),
//! condition wait (`async_wait_wakers`), and epoch observers (`async_signal_wakers`, e.g. `Selector`).
//! Contention reporting, GC parking and managed exceptions are supplied by `threads` and `corelib`.

use parking_lot::{Condvar, Mutex};
use std::collections::VecDeque;
use std::sync::{Arc, Weak};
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
pub trait MonitorWaker: Send + Sync + std::fmt::Debug {
    fn wake(&self);
}

#[derive(Debug, Default)]
pub struct Monitor {
    state: Mutex<MonitorState>,
    entry_cv: Condvar,
    signal_cv: Condvar,
}

#[derive(Debug, Default)]
struct MonitorState {
    owner: Option<ExecOwner>,
    entry_waiters: u32,
    signal_waiters: u32,
    signal_epoch: u64,
    /// FIFO async tasks waiting to acquire ownership (`Monitor.EnterAsync`).
    async_entry_waiters: VecDeque<Weak<dyn MonitorWaker>>,
    /// FIFO async tasks waiting inside `Monitor.WaitAsync` for a condition signal.
    async_wait_wakers: VecDeque<Weak<dyn MonitorWaker>>,
    /// Epoch-based async observers (`Selector.Wait()`) broadcast on every state-changing signal.
    async_signal_wakers: Vec<Weak<dyn MonitorWaker>>,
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
    All,
}

fn os_me() -> ExecOwner {
    ExecOwner::OsThread(std::thread::current().id())
}

fn pop_live(queue: &mut VecDeque<Weak<dyn MonitorWaker>>) -> Option<Arc<dyn MonitorWaker>> {
    while let Some(w) = queue.pop_front() {
        if let Some(strong) = w.upgrade() {
            return Some(strong);
        }
    }
    None
}

fn push_bounded_deque(queue: &mut VecDeque<Weak<dyn MonitorWaker>>, waker: &Weak<dyn MonitorWaker>) {
    if queue.len() >= 8 && queue.len() == queue.capacity() {
        queue.retain(|w| w.strong_count() != 0);
    }
    queue.push_back(waker.clone());
}

impl Monitor {
    pub fn new() -> Self {
        Self::default()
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
    pub(crate) fn acquire(&self, me: ExecOwner) -> Acquired {
        let mut st = self.state.lock();
        if st.owner == Some(me) {
            return Acquired::HeldByCaller;
        }
        if st.owner.is_some() {
            return Acquired::HeldByAnother;
        }
        st.owner = Some(me);
        Acquired::Taken
    }

    /// Atomically acquire ownership if free, detect recursion, or enqueue `waker` on
    /// `async_entry_waiters` while still holding the internal lock (zero lost-wakeup window).
    pub(crate) fn try_enter_or_subscribe_entry(
        &self,
        me: ExecOwner,
        waker: &Weak<dyn MonitorWaker>,
    ) -> Acquired {
        let mut st = self.state.lock();
        if st.owner == Some(me) {
            return Acquired::HeldByCaller;
        }
        if st.owner.is_none() {
            st.owner = Some(me);
            return Acquired::Taken;
        }
        push_bounded_deque(&mut st.async_entry_waiters, waker);
        Acquired::HeldByAnother
    }

    /// Park until the monitor is free, then hold it for `me`.
    pub(crate) fn park_until_held(&self, me: ExecOwner) {
        let mut st = self.state.lock();
        st.entry_waiters += 1;
        while st.owner.is_some() {
            self.entry_cv.wait(&mut st);
        }
        st.entry_waiters -= 1;
        st.owner = Some(me);
    }

    /// Release the monitor and wake all signal waiters (OS + async + Selector); `false` if not held.
    pub(crate) fn release(&self, me: ExecOwner) -> bool {
        self.release_with(me, SignalWake::All)
    }

    /// Release the monitor and wake at most ONE condition waiter (plus Selector epoch observers).
    pub(crate) fn release_one(&self, me: ExecOwner) -> bool {
        self.release_with(me, SignalWake::One)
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
        let (wait_waker_one, wait_wakers_all, signal_wakers) = {
            let mut st = self.state.lock();
            if st.owner != Some(me) {
                return false;
            }
            st.signal_epoch = st.signal_epoch.wrapping_add(1);
            let one = if all {
                if st.signal_waiters > 0 {
                    self.signal_cv.notify_all();
                }
                None
            } else {
                if st.signal_waiters > 0 {
                    self.signal_cv.notify_one();
                }
                pop_live(&mut st.async_wait_wakers)
            };
            let all_waiters = if all {
                std::mem::take(&mut st.async_wait_wakers)
            } else {
                VecDeque::new()
            };
            let sig = std::mem::take(&mut st.async_signal_wakers);
            (one, all_waiters, sig)
        };
        if let Some(w) = wait_waker_one {
            w.wake();
        }
        for w in wait_wakers_all {
            if let Some(w) = w.upgrade() {
                w.wake();
            }
        }
        for w in signal_wakers {
            if let Some(w) = w.upgrade() {
                w.wake();
            }
        }
        true
    }

    fn release_with(&self, me: ExecOwner, wake: SignalWake) -> bool {
        let (entry_waker, wait_one, wait_all, signal_wakers) = {
            let mut st = self.state.lock();
            if st.owner != Some(me) {
                return false;
            }
            st.owner = None;
            if st.entry_waiters > 0 {
                self.entry_cv.notify_one();
            }
            let entry_waker = pop_live(&mut st.async_entry_waiters);
            match wake {
                SignalWake::None => (entry_waker, None, VecDeque::new(), Vec::new()),
                SignalWake::One => {
                    st.signal_epoch = st.signal_epoch.wrapping_add(1);
                    if st.signal_waiters > 0 {
                        self.signal_cv.notify_one();
                    }
                    let wait_one = pop_live(&mut st.async_wait_wakers);
                    let sig = std::mem::take(&mut st.async_signal_wakers);
                    (entry_waker, wait_one, VecDeque::new(), sig)
                }
                SignalWake::All => {
                    st.signal_epoch = st.signal_epoch.wrapping_add(1);
                    if st.signal_waiters > 0 {
                        self.signal_cv.notify_all();
                    }
                    let wait_all = std::mem::take(&mut st.async_wait_wakers);
                    let sig = std::mem::take(&mut st.async_signal_wakers);
                    (entry_waker, None, wait_all, sig)
                }
            }
        };
        if let Some(w) = entry_waker {
            w.wake();
        }
        if let Some(w) = wait_one {
            w.wake();
        }
        for w in wait_all {
            if let Some(w) = w.upgrade() {
                w.wake();
            }
        }
        for w in signal_wakers {
            if let Some(w) = w.upgrade() {
                w.wake();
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
    ) -> Result<(), ()> {
        let entry_waker = {
            let mut st = self.state.lock();
            if st.owner != Some(me) {
                return Err(());
            }
            st.owner = None;
            if st.entry_waiters > 0 {
                self.entry_cv.notify_one();
            }
            if let Some(w) = waker {
                push_bounded_deque(&mut st.async_wait_wakers, w);
            }
            pop_live(&mut st.async_entry_waiters)
        };
        if let Some(w) = entry_waker {
            w.wake();
        }
        Ok(())
    }

    /// Current monotonic signal epoch bumped on every signaling [`Monitor::release`] / [`Monitor::pulse`].
    pub(crate) fn signal_epoch(&self) -> u64 {
        self.state.lock().signal_epoch
    }

    /// Atomically subscribe `waker` iff `signal_epoch == expected_epoch`; returns `false` if a signal
    /// already arrived since `expected_epoch` was observed (preventing lost wakeups in `Selector`).
    pub(crate) fn subscribe_signal_if_epoch(
        &self,
        expected_epoch: u64,
        waker: &Weak<dyn MonitorWaker>,
    ) -> bool {
        let mut st = self.state.lock();
        if st.signal_epoch != expected_epoch {
            return false;
        }
        let queue = &mut st.async_signal_wakers;
        // Check the epoch even for repeated branches. Keep the common retry path O(1).
        if let Some(last) = queue.last_mut() {
            if last.ptr_eq(waker) {
                return true;
            }
            if last.strong_count() == 0 {
                *last = waker.clone();
                return true;
            }
        }
        // A quiet monitor may never signal. Reclaim retired slots before growing its queue.
        if queue.len() == queue.capacity() {
            queue.retain(|entry| entry.strong_count() != 0);
        }
        queue.push(waker.clone());
        true
    }

    /// Release, wait for one signal, then hold the monitor again.
    pub(crate) fn release_wait_reacquire(&self, me: ExecOwner, timeout: Option<Duration>) -> Result<bool, ()> {
        let mut st = self.state.lock();
        if st.owner != Some(me) {
            return Err(());
        }
        st.owner = None;
        if st.entry_waiters > 0 {
            self.entry_cv.notify_one();
        }
        let entry_waker = pop_live(&mut st.async_entry_waiters);
        st.signal_waiters += 1;
        if let Some(w) = entry_waker {
            // Wake async entry waiter outside the mutex only if we didn't have to hold st across wait;
            // wait_for / wait immediately releases `st` on entry, and `w.wake()` only touches TaskRuntime.
            // To preserve strict lock ordering (never call TaskRuntime under MonitorState lock),
            // drop `st` briefly? No — dropping `st` before `signal_waiters += 1` would miss a signal;
            // instead `signal_waiters` is already incremented, wait: we need `signal_cv.wait` atomically.
            // So deferring isn't possible without releasing st; wake AFTER re-check of signal_epoch!
            let epoch_before = st.signal_epoch;
            drop(st);
            w.wake();
            st = self.state.lock();
            if st.signal_epoch != epoch_before {
                st.signal_waiters -= 1;
                st.entry_waiters += 1;
                while st.owner.is_some() {
                    self.entry_cv.wait(&mut st);
                }
                st.entry_waiters -= 1;
                st.owner = Some(me);
                return Ok(true);
            }
        }
        let signalled = match timeout {
            Some(duration) => {
                let result = self.signal_cv.wait_for(&mut st, duration);
                !duration.is_zero() && !result.timed_out()
            }
            None => {
                self.signal_cv.wait(&mut st);
                true
            }
        };
        st.signal_waiters -= 1;
        st.entry_waiters += 1;
        while st.owner.is_some() {
            self.entry_cv.wait(&mut st);
        }
        st.entry_waiters -= 1;
        st.owner = Some(me);
        Ok(signalled)
    }
}

#[cfg(test)]
#[path = "monitor_tests.rs"]
mod monitor_tests;
