#![cfg_attr(not(feature = "net"), allow(dead_code))]
//! .NET-shaped socket failures for the ABI v2 network builtins (`net/tcp.rs`,
//! `net/udp.rs`, `tls.rs`, the `net/unsupported.rs` stubs).
//!
//! | failure | exception (fallbacks when the class is not loaded) |
//! |---|---|
//! | an OS socket error (connect refused / reset / bind in use / unreachable / …) | `Std.Net.Sockets.SocketException` (`SocketErrorCode` / `ErrorCode` = the Winsock code [`socket_error_code`] maps the OS error to; message = the OS text, plus the endpoint for connect, as .NET 6+) |
//! | a socket read / write / connect timeout (`SO_RCVTIMEO` expiry, `connect_timeout`) | `SocketException`, `SocketErrorCode == TimedOut` — what .NET's `Socket.Receive` / `Connect` throw; only higher layers (HttpClient) turn it into a timeout exception |
//! | host name resolution failed | `SocketException`, `HostNotFound` (11001) — the resolver's text (`gai_strerror` on Unix, `No such host is known.` on Windows) |
//! | a closed / disposed / unknown socket handle, or closed while blocked on it | `Std.Net.Sockets.SocketClosedException : Std.ObjectDisposedException : InvalidOperationException` (`ObjectName` = `Std.Net.Sockets.Socket`) |
//! | port / TTL / keep-alive argument out of range | `ArgumentOutOfRangeException` |
//! | the build has no sockets (`net` / `tls` feature off, e.g. wasm32) | `Std.Net.NetUnsupportedException : Std.PlatformNotSupportedException : NotSupportedException` |

use crate::exec::builtin_abi::{BuiltinError, FieldInit};

/// `SocketException`, then fallbacks (the builtins are only reachable through z42.net,
/// which declares the first one).
pub(crate) const SOCKET_EXCEPTION: &[&str] =
    &["Std.Net.Sockets.SocketException", "Std.Net.NetException", "Std.IO.IOException"];
const SOCKET_CLOSED: &[&str] = &[
    "Std.Net.Sockets.SocketClosedException", "Std.ObjectDisposedException", "Std.InvalidOperationException",
];
#[cfg(any(not(feature = "net"), test))]
const NET_UNSUPPORTED: &[&str] = &[
    "Std.Net.NetUnsupportedException", "Std.PlatformNotSupportedException", "Std.NotSupportedException",
];

/// `System.Net.Sockets.SocketError` values used by name here (the z42 enum
/// `Std.Net.Sockets.SocketError` has them all).
pub(crate) mod code {
    use z42_rs::socket_error::code as c;
    pub(crate) const INVALID_ARGUMENT: i64 = c::INVALID_ARGUMENT as i64;
    #[cfg(test)]
    pub(crate) const SOCKET_ERROR: i64 = c::SOCKET_ERROR as i64;
    #[cfg(test)]
    pub(crate) const ADDRESS_ALREADY_IN_USE: i64 = c::ADDRESS_ALREADY_IN_USE as i64;
    #[cfg(test)]
    pub(crate) const SHUTDOWN: i64 = c::SHUTDOWN as i64;
    #[cfg(test)]
    pub(crate) const TIMED_OUT: i64 = c::TIMED_OUT as i64;
    #[cfg(test)]
    pub(crate) const CONNECTION_REFUSED: i64 = c::CONNECTION_REFUSED as i64;
    #[cfg(test)]
    pub(crate) const HOST_NOT_FOUND: i64 = c::HOST_NOT_FOUND as i64;
}

/// The `SocketError` code of an OS error — delegated to [`z42_rs::socket_error`].
#[cfg(test)]
pub(crate) fn socket_error_code(e: &std::io::Error) -> i64 {
    i64::from(z42_rs::socket_error::socket_error_code(e))
}

/// A `SocketException` with `code` / `message`.
pub(crate) fn socket_exception(code: i64, message: String) -> BuiltinError {
    BuiltinError::detailed(SOCKET_EXCEPTION, message, vec![
        ("SocketErrorCode", FieldInit::I64(code)),
        ("ErrorCode", FieldInit::I64(code)),
    ])
}

/// `e` as a `SocketException`; `endpoint` (connect) is appended to the message, as .NET does.
pub(crate) fn socket_error(e: &std::io::Error, endpoint: Option<&std::net::SocketAddr>) -> BuiltinError {
    let (code, msg) = z42_rs::socket_error::format_socket_error(e, endpoint);
    socket_exception(i64::from(code), msg)
}

/// Name resolution failed: `SocketException(HostNotFound)` (`TryAgain` / `NoRecovery` /
/// `NoData` when the OS says so — Windows), message = the resolver's text.
pub(crate) fn host_not_found(host: &str, e: Option<&std::io::Error>) -> BuiltinError {
    let (code, msg) = z42_rs::socket_error::format_host_not_found(host, e);
    socket_exception(i64::from(code), msg)
}

/// A closed / disposed / unknown socket handle.
pub(crate) fn closed() -> BuiltinError {
    BuiltinError::detailed(
        SOCKET_CLOSED,
        "Cannot access a disposed object.\nObject name: 'Std.Net.Sockets.Socket'.",
        vec![("ObjectName", FieldInit::Str("Std.Net.Sockets.Socket".into()))],
    )
}

/// No sockets in this build (the `net` / `tls` feature is off, e.g. wasm32).
#[cfg(any(not(feature = "net"), test))]
pub(crate) fn unsupported() -> BuiltinError {
    BuiltinError::detailed(NET_UNSUPPORTED, "network sockets are not supported on this target (e.g. wasm32)", vec![])
}

/// A handle argument as a registry id (a negative id is a handle that never existed).
pub(crate) fn slot_id(slot: i64) -> Result<u64, BuiltinError> {
    u64::try_from(slot).map_err(|_| closed())
}

/// `ArgumentOutOfRangeException` for `param` (.NET's text).
pub(crate) fn out_of_range(param: &str) -> BuiltinError {
    BuiltinError::ArgumentOutOfRange(format!(
        "Specified argument was out of the range of valid values. (Parameter '{param}')"))
}

/// A port argument (0 = let the OS pick, for bind).
pub(crate) fn check_port(port: i64) -> Result<u16, BuiltinError> {
    u16::try_from(port).map_err(|_| out_of_range("port"))
}

/// An IP TTL argument (0..=255, as .NET's `Socket.Ttl`).
pub(crate) fn check_ttl(ttl: i64) -> Result<u32, BuiltinError> {
    if (0..=255).contains(&ttl) { Ok(ttl as u32) } else { Err(out_of_range("ttl")) }
}

/// A timeout argument: `<= 0` = none (blocking).
pub(crate) fn timeout(millis: i64) -> Option<std::time::Duration> {
    (millis > 0).then(|| std::time::Duration::from_millis(millis as u64))
}

/// Resolve `host:port` (numeric addresses do not touch the network). Blocks for the
/// resolver: callers run it parked. No address → `HostNotFound`.
#[cfg(feature = "net")]
pub(crate) fn resolve(host: &str, port: u16) -> Result<Vec<std::net::SocketAddr>, BuiltinError> {
    use std::net::ToSocketAddrs;
    match (host, port).to_socket_addrs() {
        Ok(it) => {
            let addrs: Vec<_> = it.collect();
            if addrs.is_empty() { Err(host_not_found(host, None)) } else { Ok(addrs) }
        }
        Err(e) => Err(host_not_found(host, Some(&e))),
    }
}
