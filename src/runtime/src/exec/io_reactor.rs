//! Per-VM non-blocking I/O readiness reactor backed by [`crate::pal::io::Poller`].
//!
//! Spawns its single background poll thread lazily on first socket registration and
//! shuts down cleanly when the owning [`crate::exec::ExecState`] is dropped.
//! Registrations are sharded across 16 cache-line-aligned buckets; one-shot poller
//! arming avoids background reactor wakeups during unblocked streaming bursts while
//! tracking initial `EPOLL_CTL_ADD` state, sticky read-EOF / error readiness, and
//! canceled-waiter re-arming across full-duplex sockets.

use std::io;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::sync::{Arc, OnceLock, Weak};
use std::thread::JoinHandle;

use parking_lot::{Condvar, Mutex};
use rustc_hash::FxHashMap;
use smallvec::SmallVec;

use crate::pal::io::{Interest, IoEvent, Poller, RawIoHandle};

const REACTOR_SHARDS: usize = 16;

const BIT_READ_EOF: u8 = 1 << 0;
const BIT_ERROR: u8 = 1 << 1;
const BIT_CLOSED: u8 = 1 << 2;

#[inline]
const fn reactor_shard_index(token: u64) -> usize {
    ((token.wrapping_mul(0x9E37_79B9_7F4A_7C15)) >> 60) as usize
}

#[repr(align(64))]
#[derive(Default)]
struct ReactorShard {
    map: Mutex<FxHashMap<u64, Weak<IoRegistration>>>,
}

/// Async task waker delivered when a registered handle becomes ready or closes.
pub(crate) trait IoTaskWaker: Send + Sync {
    /// Wake the waiting task. Returns `true` if this task claimed the readiness event,
    /// or `false` if the wait slot had already completed/canceled.
    fn wake_io(&self, closed: bool) -> bool;
}

/// Synchronous OS-thread waiter used by blocking operations such as `TcpListener::accept`.
pub(crate) struct SyncIoWaiter {
    closed: AtomicBool,
    ready: Mutex<bool>,
    cv: Condvar,
}

impl SyncIoWaiter {
    pub(crate) fn new() -> Self {
        Self {
            closed: AtomicBool::new(false),
            ready: Mutex::new(false),
            cv: Condvar::new(),
        }
    }

    pub(crate) fn wake(&self, closed: bool) {
        if closed {
            self.closed.store(true, Ordering::Release);
        }
        let mut ready = self.ready.lock();
        *ready = true;
        self.cv.notify_one();
    }

    /// Block the calling OS thread until woken. Returns `true` if woken due to handle close.
    pub(crate) fn wait(&self) -> bool {
        let mut ready = self.ready.lock();
        while !*ready {
            self.cv.wait(&mut ready);
        }
        self.closed.load(Ordering::Acquire)
    }
}

/// Waiter stored inside an [`IoRegistration`].
#[derive(Clone)]
pub(crate) enum IoWaker {
    Task(Weak<dyn IoTaskWaker>),
    Sync(Arc<SyncIoWaiter>),
}

impl IoWaker {
    fn wake(self, closed: bool) -> bool {
        match self {
            IoWaker::Task(w) => w.upgrade().is_some_and(|waker| waker.wake_io(closed)),
            IoWaker::Sync(s) => {
                s.wake(closed);
                true
            }
        }
    }

    fn is_alive(&self) -> bool {
        match self {
            IoWaker::Task(w) => w.strong_count() > 0,
            IoWaker::Sync(_) => true,
        }
    }
}

/// Result of registering a waiter on an [`IoRegistration`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum IoRegisterOutcome {
    /// Sticky EOF/error readiness is already active; caller may retry I/O immediately without parking.
    Ready,
    /// Waiter is armed in the reactor; caller may suspend or block.
    Parked,
    /// Handle was already closed; caller must not suspend.
    Closed,
}

#[derive(Default)]
struct WaiterLists {
    read: SmallVec<[IoWaker; 2]>,
    write: SmallVec<[IoWaker; 2]>,
    armed: Interest,
    added: bool,
}

/// Per-socket reactor registration supporting concurrent full-duplex read/write waiters.
///
/// Structs owning both an `IoRegistration` and an OS socket MUST declare `IoRegistration`
/// before the socket field so `deregister` runs before the OS descriptor closes.
pub(crate) struct IoRegistration {
    core: Weak<ReactorCore>,
    handle: RawIoHandle,
    token: u64,
    state_bits: AtomicU8,
    waiters: Mutex<WaiterLists>,
}

impl IoRegistration {
    #[inline]
    fn is_closed(&self) -> bool {
        (self.state_bits.load(Ordering::Acquire) & BIT_CLOSED) != 0
    }

    /// Lock-free check for closed handle or sticky read-EOF / socket error readiness.
    ///
    /// Returns:
    /// - `Some(true)`: sticky EOF / error is set; caller can proceed to I/O immediately
    /// - `Some(false)`: handle is closed
    /// - `None`: caller should arm via [`Self::register_waiter`]
    #[inline]
    pub(crate) fn try_consume_ready(&self, interest: Interest) -> Option<bool> {
        let s = self.state_bits.load(Ordering::Acquire);
        if (s & BIT_CLOSED) != 0 {
            return Some(false);
        }
        if (s & BIT_ERROR) != 0 {
            return Some(true);
        }
        if interest.is_readable() && (s & BIT_READ_EOF) != 0 {
            return Some(true);
        }
        None
    }

    /// Register `waker` for `interest` (`READABLE` and/or `WRITABLE`) and arm the OS poller.
    pub(crate) fn register_waiter(
        &self,
        interest: Interest,
        waker: IoWaker,
    ) -> io::Result<IoRegisterOutcome> {
        if let Some(ready) = self.try_consume_ready(interest) {
            return Ok(if ready {
                IoRegisterOutcome::Ready
            } else {
                IoRegisterOutcome::Closed
            });
        }
        let Some(core) = self.core.upgrade() else {
            return Ok(IoRegisterOutcome::Closed);
        };
        if core.shutdown.load(Ordering::Acquire) {
            return Ok(IoRegisterOutcome::Closed);
        }

        let mut lists = self.waiters.lock();
        if let Some(ready) = self.try_consume_ready(interest) {
            return Ok(if ready {
                IoRegisterOutcome::Ready
            } else {
                IoRegisterOutcome::Closed
            });
        }

        if interest.is_readable() {
            if lists.read.len() >= 4 {
                lists.read.retain(|w| w.is_alive());
            }
            lists.read.push(waker.clone());
        }
        if interest.is_writable() {
            if lists.write.len() >= 4 {
                lists.write.retain(|w| w.is_alive());
            }
            lists.write.push(waker);
        }

        let desired = Self::desired_interest(&lists);
        if desired != lists.armed && !desired.is_empty() {
            core.poller.arm(self.handle, self.token, desired, lists.added)?;
            lists.added = true;
            lists.armed = desired;
        }
        Ok(IoRegisterOutcome::Parked)
    }

    /// Block the calling (parked) OS thread until the handle is ready for `interest` or closed.
    /// Returns `Ok(true)` if ready, `Ok(false)` if the handle was closed.
    pub(crate) fn wait_sync(&self, interest: Interest) -> io::Result<bool> {
        if let Some(ready) = self.try_consume_ready(interest) {
            return Ok(ready);
        }
        let waiter = Arc::new(SyncIoWaiter::new());
        match self.register_waiter(interest, IoWaker::Sync(Arc::clone(&waiter)))? {
            IoRegisterOutcome::Closed => Ok(false),
            IoRegisterOutcome::Ready => Ok(true),
            IoRegisterOutcome::Parked => Ok(!waiter.wait()),
        }
    }

    /// Mark closed, remove from the OS poller, and wake every pending reader and writer.
    pub(crate) fn close(&self) {
        let prev = self.state_bits.fetch_or(BIT_CLOSED, Ordering::AcqRel);
        if (prev & BIT_CLOSED) != 0 {
            return;
        }
        let was_added = {
            let mut lists = self.waiters.lock();
            lists.armed = Interest::EMPTY;
            lists.added
        };
        if let Some(core) = self.core.upgrade() {
            core.remove_registration(self.token);
            if was_added {
                let _ = core.poller.deregister(self.handle);
            }
        }
        let to_wake = {
            let mut lists = self.waiters.lock();
            let mut out = SmallVec::<[IoWaker; 4]>::new();
            out.extend(lists.read.drain(..));
            out.extend(lists.write.drain(..));
            out
        };
        for waker in to_wake {
            let _ = waker.wake(true);
        }
    }

    fn desired_interest(lists: &WaiterLists) -> Interest {
        let mut out = Interest::EMPTY;
        if lists.read.iter().any(IoWaker::is_alive) {
            out = out.union(Interest::READABLE);
        }
        if lists.write.iter().any(IoWaker::is_alive) {
            out = out.union(Interest::WRITABLE);
        }
        out
    }

    fn dispatch_event(&self, core: &ReactorCore, ev: IoEvent) {
        let to_wake = {
            let mut lists = self.waiters.lock();
            if self.is_closed() {
                return;
            }
            lists.armed = Interest::EMPTY;

            let mut set_bits = 0u8;
            if ev.error {
                set_bits |= BIT_ERROR;
            }
            if ev.read_eof {
                set_bits |= BIT_READ_EOF;
            }
            if set_bits != 0 {
                self.state_bits.fetch_or(set_bits, Ordering::AcqRel);
            }

            let mut out = SmallVec::<[IoWaker; 4]>::new();
            if ev.readable || ev.read_eof || ev.error {
                out.extend(lists.read.drain(..));
            }
            if ev.writable || ev.error {
                out.extend(lists.write.drain(..));
            }

            let remaining = Self::desired_interest(&lists);
            if !remaining.is_empty()
                && core
                    .poller
                    .arm(self.handle, self.token, remaining, lists.added)
                    .is_ok()
            {
                lists.added = true;
                lists.armed = remaining;
            }
            out
        };

        for waker in to_wake {
            let _ = waker.wake(false);
        }
    }
}

impl Drop for IoRegistration {
    fn drop(&mut self) {
        self.close();
    }
}

struct ReactorCore {
    poller: Poller,
    next_token: AtomicU64,
    shutdown: AtomicBool,
    shards: [ReactorShard; REACTOR_SHARDS],
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl ReactorCore {
    #[inline]
    fn shard(&self, token: u64) -> &ReactorShard {
        &self.shards[reactor_shard_index(token)]
    }

    #[inline]
    fn remove_registration(&self, token: u64) {
        self.shard(token).map.lock().remove(&token);
    }

    #[inline]
    fn lookup_registration(&self, token: u64) -> Option<Arc<IoRegistration>> {
        let mut table = self.shard(token).map.lock();
        match table.get(&token).and_then(Weak::upgrade) {
            Some(r) => Some(r),
            None => {
                table.remove(&token);
                None
            }
        }
    }

    fn run_loop(self: Arc<Self>) {
        let mut events = Vec::with_capacity(128);
        while !self.shutdown.load(Ordering::Acquire) {
            match self.poller.poll(&mut events, None) {
                Ok(_) => {}
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => {
                    if self.shutdown.load(Ordering::Acquire) {
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(1));
                    continue;
                }
            }
            if self.shutdown.load(Ordering::Acquire) {
                break;
            }
            for ev in events.drain(..) {
                if let Some(reg) = self.lookup_registration(ev.token) {
                    reg.dispatch_event(&self, ev);
                }
            }
        }
    }
}

/// Lazily-started per-VM non-blocking I/O reactor.
pub(crate) struct IoReactor {
    core: OnceLock<Result<Arc<ReactorCore>, String>>,
}

impl Default for IoReactor {
    fn default() -> Self {
        Self::new()
    }
}

impl IoReactor {
    pub(crate) fn new() -> Self {
        Self {
            core: OnceLock::new(),
        }
    }

    /// Whether the underlying platform supports non-blocking OS I/O polling.
    #[inline]
    pub(crate) fn is_supported(&self) -> bool {
        crate::pal::io::is_supported()
    }

    fn ensure_core(&self) -> io::Result<&Arc<ReactorCore>> {
        let res = self.core.get_or_init(|| {
            let poller = Poller::new().map_err(|e| e.to_string())?;
            let core = Arc::new(ReactorCore {
                poller,
                next_token: AtomicU64::new(1),
                shutdown: AtomicBool::new(false),
                shards: std::array::from_fn(|_| ReactorShard::default()),
                thread: Mutex::new(None),
            });
            let bg = Arc::clone(&core);
            let handle = std::thread::Builder::new()
                .name("z42-io-reactor".into())
                .spawn(move || bg.run_loop())
                .map_err(|e| format!("failed to spawn z42-io-reactor thread: {e}"))?;
            *core.thread.lock() = Some(handle);
            Ok(core)
        });
        res.as_ref()
            .map_err(|msg| io::Error::new(io::ErrorKind::Unsupported, msg.clone()))
    }

    /// Register an OS handle with this reactor and return a handle-scoped [`IoRegistration`].
    pub(crate) fn register(&self, handle: RawIoHandle) -> io::Result<Arc<IoRegistration>> {
        let core = self.ensure_core()?;
        let token = core.next_token.fetch_add(1, Ordering::Relaxed);
        let reg = Arc::new(IoRegistration {
            core: Arc::downgrade(core),
            handle,
            token,
            state_bits: AtomicU8::new(0),
            waiters: Mutex::new(WaiterLists::default()),
        });
        core.shard(token).map.lock().insert(token, Arc::downgrade(&reg));
        Ok(reg)
    }

    pub(crate) fn shutdown(&self) {
        let Some(Ok(core)) = self.core.get() else {
            return;
        };
        if core.shutdown.swap(true, Ordering::AcqRel) {
            return;
        }
        let _ = core.poller.wake();
        let mut regs = Vec::new();
        for shard in &core.shards {
            let mut table = shard.map.lock();
            regs.extend(table.drain().filter_map(|(_, w)| w.upgrade()));
        }
        for reg in regs {
            reg.close();
        }
        if let Some(handle) = core.thread.lock().take() {
            let _ = handle.join();
        }
    }
}

impl Drop for IoReactor {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "io_reactor_tests.rs"]
mod tests;
