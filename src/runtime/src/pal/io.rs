//! Non-blocking OS I/O readiness poller (`epoll` / `kqueue` / `WSAPoll`).
//!
//! Pure leaf platform abstraction: exposes OS-neutral [`RawIoHandle`],
//! [`Interest`], [`IoEvent`], and [`Poller`] backed by `pal/sys/*/io.rs`.
//! Uses one-shot readiness arming (`EPOLLONESHOT` / `EV_ONESHOT`) so streaming
//! `try_read` / `try_write` bursts that do not hit `WouldBlock` trigger zero
//! background reactor thread wakeups.

use std::io;
use std::net::{TcpListener, TcpStream, UdpSocket};
use std::time::Duration;

/// Opaque OS descriptor / socket handle (`RawFd` on Unix, `RawSocket` on Windows).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct RawIoHandle(pub(crate) usize);

/// Readiness interest bitmask (`READABLE`, `WRITABLE`, or both).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Interest(u8);

impl Interest {
    pub(crate) const EMPTY: Self = Self(0);
    pub(crate) const READABLE: Self = Self(1 << 0);
    pub(crate) const WRITABLE: Self = Self(1 << 1);

    #[inline]
    pub(crate) const fn is_empty(self) -> bool {
        self.0 == 0
    }

    #[inline]
    pub(crate) const fn is_readable(self) -> bool {
        (self.0 & Self::READABLE.0) != 0
    }

    #[inline]
    pub(crate) const fn is_writable(self) -> bool {
        (self.0 & Self::WRITABLE.0) != 0
    }

    #[inline]
    pub(crate) const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }
}

/// A single readiness notification returned by [`Poller::poll`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct IoEvent {
    pub(crate) token: u64,
    pub(crate) readable: bool,
    pub(crate) writable: bool,
    pub(crate) read_eof: bool,
    pub(crate) error: bool,
}

/// Whether this platform provides a real non-blocking OS I/O poller.
#[inline]
pub(crate) fn is_supported() -> bool {
    super::sys::io::is_supported()
}

/// Extract the OS handle for a `TcpStream`.
#[inline]
pub(crate) fn tcp_stream_handle(stream: &TcpStream) -> RawIoHandle {
    super::sys::io::tcp_stream_handle(stream)
}

/// Extract the OS handle for a `TcpListener`.
#[inline]
pub(crate) fn tcp_listener_handle(listener: &TcpListener) -> RawIoHandle {
    super::sys::io::tcp_listener_handle(listener)
}

/// Extract the OS handle for a `UdpSocket`.
#[inline]
pub(crate) fn udp_socket_handle(socket: &UdpSocket) -> RawIoHandle {
    super::sys::io::udp_socket_handle(socket)
}

/// Check whether a non-blocking TCP `connect()` has completed its handshake.
/// Returns `Ok(true)` if connected, `Ok(false)` if still in progress.
#[inline]
pub(crate) fn tcp_is_connected(stream: &TcpStream) -> io::Result<bool> {
    super::sys::io::tcp_is_connected(stream)
}

/// OS readiness poller with explicit cross-thread wakeup and one-shot arming.
pub(crate) struct Poller {
    inner: super::sys::io::OsPoller,
}

impl Poller {
    pub(crate) fn new() -> io::Result<Self> {
        Ok(Self {
            inner: super::sys::io::OsPoller::new()?,
        })
    }

    /// Arm one-shot readiness notifications for `handle` carrying `token`.
    /// `already_added` selects direct `EPOLL_CTL_MOD` vs initial `EPOLL_CTL_ADD` on Linux/Android,
    /// avoiding a failing `ENOENT` syscall on first wait.
    /// Must never be called with `token == 0` (reserved for internal wakeup).
    pub(crate) fn arm(
        &self,
        handle: RawIoHandle,
        token: u64,
        interest: Interest,
        already_added: bool,
    ) -> io::Result<()> {
        debug_assert!(token != 0, "token 0 is reserved for poller wakeup");
        self.inner.arm(handle, token, interest, already_added)
    }

    /// Remove `handle` from the poller before the OS descriptor is closed.
    pub(crate) fn deregister(&self, handle: RawIoHandle) -> io::Result<()> {
        self.inner.deregister(handle)
    }

    /// Wake a thread currently blocked inside [`Self::poll`].
    pub(crate) fn wake(&self) -> io::Result<()> {
        self.inner.wake()
    }

    /// Block until at least one registered handle is ready, [`Self::wake`] is called,
    /// or `timeout` elapses. Appends ready events to `events` (after clearing it).
    pub(crate) fn poll(&self, events: &mut Vec<IoEvent>, timeout: Option<Duration>) -> io::Result<usize> {
        events.clear();
        self.inner.poll(events, timeout)
    }
}
