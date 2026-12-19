//! Socket platform operations exposed as std types.
//! Readiness waits and keepalive support live under `pal/sys/`.
//!
//! Everything except [`set_tcp_keepalive`] is plain std / libc and compiles on
//! every target (other targets degrade: `Unsupported`).
//! [`set_tcp_keepalive`] goes through `socket2` and exists with the `net`
//! feature only.

use std::io;
use std::net::TcpListener;

/// Wait until `listener` is readable (a connection is queued) or `timeout_ms` passes.
/// `Ok(true)` = ready, `Ok(false)` = timed out (an interrupted wait counts as a
/// timeout; the caller loops). Borrowing `listener` keeps its descriptor alive for
/// the whole wait. Pure std data — safe to call while parked.
pub(crate) fn wait_readable(listener: &TcpListener, timeout_ms: i32) -> io::Result<bool> {
    super::sys::net::wait_readable(listener, timeout_ms)
}

/// Enable TCP keep-alive on `stream`: first probe after `idle`, then every `interval`,
/// giving up after `retries` unanswered probes. Each knob is applied where the OS
/// exposes it (`interval` / `retries` are silently skipped elsewhere).
#[cfg(feature = "net")]
pub(crate) fn set_tcp_keepalive(
    stream: &std::net::TcpStream,
    idle: std::time::Duration,
    interval: std::time::Duration,
    retries: u32,
) -> io::Result<()> {
    super::sys::net::set_tcp_keepalive(stream, idle, interval, retries)
}

#[cfg(test)]
#[path = "net_tests.rs"]
mod net_tests;
