//! Native monitor storage and its ownership transitions, owned by a managed object's payload.
//! The state is thread identities and counters; a transition parks or wakes on the monitor's
//! own condition variables. Contention reporting, GC parking and the managed exceptions are
//! supplied by `threads` (the blocking adapters) and corelib.

use parking_lot::{Condvar, Mutex};
use std::thread::ThreadId;
use std::time::Duration;

#[derive(Debug, Default)]
pub struct Monitor {
    state:     Mutex<MonitorState>,
    entry_cv:  Condvar,
    signal_cv: Condvar,
}

#[derive(Debug, Default)]
struct MonitorState {
    owner:          Option<ThreadId>,
    entry_waiters:  u32,
    signal_waiters: u32,
}

/// What [`Monitor::acquire`] found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Acquired {
    /// It was free, and the caller holds it now.
    Taken,
    HeldByCaller,
    HeldByAnother,
}

fn me() -> ThreadId {
    std::thread::current().id()
}

impl Monitor {
    pub fn new() -> Self {
        Self::default()
    }

    /// Take the monitor if nobody holds it; `false` while any thread (this one included) does.
    pub fn try_enter(&self) -> bool {
        self.acquire(me()) == Acquired::Taken
    }

    /// Take the monitor if it is free, or say who holds it, without blocking.
    pub(crate) fn acquire(&self, me: ThreadId) -> Acquired {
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

    /// Park until the monitor is free, then hold it.
    pub(crate) fn park_until_held(&self, me: ThreadId) {
        let mut st = self.state.lock();
        st.entry_waiters += 1;
        while st.owner.is_some() {
            self.entry_cv.wait(&mut st);
        }
        st.entry_waiters -= 1;
        st.owner = Some(me);
    }

    /// Release the monitor and wake its waiters; `false` when `me` does not hold it.
    pub(crate) fn release(&self, me: ThreadId) -> bool {
        let mut st = self.state.lock();
        if st.owner != Some(me) {
            return false;
        }
        st.owner = None;
        if st.entry_waiters > 0 {
            self.entry_cv.notify_one();
        }
        if st.signal_waiters > 0 {
            self.signal_cv.notify_all();
        }
        true
    }

    /// Release, wait for one signal, then hold the monitor again. `timeout` bounds the wait for
    /// the signal; holding again afterwards is unbounded. `Err(())` when `me` does not hold the
    /// monitor. The flag says whether a signal, rather than the timeout, ended the wait.
    pub(crate) fn release_wait_reacquire(&self, me: ThreadId, timeout: Option<Duration>) -> Result<bool, ()> {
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
