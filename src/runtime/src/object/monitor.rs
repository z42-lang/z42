//! Native monitor storage and its ownership transitions, owned by a managed object's payload.
//! The state tracks [`ExecOwner`] identities (`OsThread` or async `Task`), counters, and
//! non-GC async signal wakers (`Selector` / async channel waiters). Contention reporting,
//! GC parking and managed exceptions are supplied by `threads` and `corelib`.

use parking_lot::{Condvar, Mutex};
use std::sync::Weak;
use std::thread::ThreadId;
use std::time::Duration;

/// Execution identity owning a [`Monitor`]: either an OS carrier/worker thread (outside any
/// scheduled async task) or a distinct logical `TaskId` (`>= 1`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExecOwner {
    OsThread(ThreadId),
    Task(u64),
}

/// Non-GC notification hook triggered outside the monitor lock whenever [`Monitor::release`]
/// signals the monitor (used by `Selector.Wait()` and async waiters).
pub trait MonitorWaker: Send + Sync + std::fmt::Debug {
    fn wake(&self);
}

#[derive(Debug, Default)]
pub struct Monitor {
    state:     Mutex<MonitorState>,
    entry_cv:  Condvar,
    signal_cv: Condvar,
}

#[derive(Debug, Default)]
struct MonitorState {
    owner:               Option<ExecOwner>,
    entry_waiters:       u32,
    signal_waiters:      u32,
    signal_epoch:        u64,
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

fn os_me() -> ExecOwner {
    ExecOwner::OsThread(std::thread::current().id())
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

    /// Release the monitor and wake both OS-thread and async signal waiters; `false` when `me` does not hold it.
    pub(crate) fn release(&self, me: ExecOwner) -> bool {
        self.release_with_signal(me, true)
    }

    /// Release after a channel readiness probe that left the protected state unchanged.
    pub(crate) fn release_unchanged(&self, me: ExecOwner) -> bool {
        self.release_with_signal(me, false)
    }

    fn release_with_signal(&self, me: ExecOwner, signal: bool) -> bool {
        let wakers = {
            let mut st = self.state.lock();
            if st.owner != Some(me) {
                return false;
            }
            st.owner = None;
            if st.entry_waiters > 0 {
                self.entry_cv.notify_one();
            }
            if !signal {
                return true;
            }
            st.signal_epoch = st.signal_epoch.wrapping_add(1);
            if st.signal_waiters > 0 {
                self.signal_cv.notify_all();
            }
            std::mem::take(&mut st.async_signal_wakers)
        };
        for waker in wakers {
            if let Some(waker) = waker.upgrade() {
                waker.wake();
            }
        }
        true
    }

    /// Current monotonic signal epoch bumped on every [`Monitor::release`].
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
        st.signal_waiters += 1;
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
