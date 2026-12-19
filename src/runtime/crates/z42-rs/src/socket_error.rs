//! Cross-platform Winsock / `.NET SocketError` code mapping and OS error text
//! formatting shared by core network builtins and independent native modules
//! (such as `z42-crypto`).

use std::io;
use std::net::SocketAddr;

/// `System.Net.Sockets.SocketError` / Winsock (`WSAE*`) codes.
pub mod code {
    pub const SOCKET_ERROR: i32 = -1;
    pub const INTERRUPTED: i32 = 10004;
    pub const ACCESS_DENIED: i32 = 10013;
    pub const FAULT: i32 = 10014;
    pub const INVALID_ARGUMENT: i32 = 10022;
    pub const TOO_MANY_OPEN_SOCKETS: i32 = 10024;
    pub const IN_PROGRESS: i32 = 10036;
    pub const ALREADY_IN_PROGRESS: i32 = 10037;
    pub const NOT_SOCKET: i32 = 10038;
    pub const DESTINATION_ADDRESS_REQUIRED: i32 = 10039;
    pub const MESSAGE_SIZE: i32 = 10040;
    pub const PROTOCOL_TYPE: i32 = 10041;
    pub const PROTOCOL_OPTION: i32 = 10042;
    pub const PROTOCOL_NOT_SUPPORTED: i32 = 10043;
    pub const OPERATION_NOT_SUPPORTED: i32 = 10045;
    pub const PROTOCOL_FAMILY_NOT_SUPPORTED: i32 = 10046;
    pub const ADDRESS_FAMILY_NOT_SUPPORTED: i32 = 10047;
    pub const ADDRESS_ALREADY_IN_USE: i32 = 10048;
    pub const ADDRESS_NOT_AVAILABLE: i32 = 10049;
    pub const NETWORK_DOWN: i32 = 10050;
    pub const NETWORK_UNREACHABLE: i32 = 10051;
    pub const NETWORK_RESET: i32 = 10052;
    pub const CONNECTION_ABORTED: i32 = 10053;
    pub const CONNECTION_RESET: i32 = 10054;
    pub const NO_BUFFER_SPACE_AVAILABLE: i32 = 10055;
    pub const IS_CONNECTED: i32 = 10056;
    pub const NOT_CONNECTED: i32 = 10057;
    pub const SHUTDOWN: i32 = 10058;
    pub const TIMED_OUT: i32 = 10060;
    pub const CONNECTION_REFUSED: i32 = 10061;
    pub const HOST_DOWN: i32 = 10064;
    pub const HOST_UNREACHABLE: i32 = 10065;
    pub const HOST_NOT_FOUND: i32 = 11001;
}

/// The Winsock (`WSAE*`) code equivalent to the raw OS error `raw` — the
/// numbering `.NET`'s `SocketError` uses on every platform.
///
/// - Unix: `.NET`'s errno table (`SocketErrorPal`), with `EAGAIN` mapped to
///   `WSAETIMEDOUT` (on blocking sockets it only comes from an expired
///   `SO_RCVTIMEO` / `SO_SNDTIMEO`).
/// - Windows: the Winsock code itself (`WSAEWOULDBLOCK` → `WSAETIMEDOUT`
///   likewise; `995` / `997` are the overlapped-I/O pair).
/// - Other targets: `None`.
#[cfg(unix)]
pub fn winsock_code(raw: i32) -> Option<i32> {
    use libc::*;
    Some(match raw {
        EINTR => code::INTERRUPTED,
        EACCES | EPERM => code::ACCESS_DENIED,
        EFAULT => code::FAULT,
        EINVAL => code::INVALID_ARGUMENT,
        EMFILE | ENFILE => code::TOO_MANY_OPEN_SOCKETS,
        EAGAIN => code::TIMED_OUT,
        EINPROGRESS => code::IN_PROGRESS,
        EALREADY => code::ALREADY_IN_PROGRESS,
        ENOTSOCK => code::NOT_SOCKET,
        EDESTADDRREQ => code::DESTINATION_ADDRESS_REQUIRED,
        EMSGSIZE => code::MESSAGE_SIZE,
        EPROTOTYPE => code::PROTOCOL_TYPE,
        ENOPROTOOPT => code::PROTOCOL_OPTION,
        EPROTONOSUPPORT => code::PROTOCOL_NOT_SUPPORTED,
        EOPNOTSUPP => code::OPERATION_NOT_SUPPORTED,
        EPFNOSUPPORT => code::PROTOCOL_FAMILY_NOT_SUPPORTED,
        EAFNOSUPPORT => code::ADDRESS_FAMILY_NOT_SUPPORTED,
        EADDRINUSE => code::ADDRESS_ALREADY_IN_USE,
        EADDRNOTAVAIL => code::ADDRESS_NOT_AVAILABLE,
        ENETDOWN => code::NETWORK_DOWN,
        ENETUNREACH => code::NETWORK_UNREACHABLE,
        ENETRESET => code::NETWORK_RESET,
        ECONNABORTED => code::CONNECTION_ABORTED,
        ECONNRESET => code::CONNECTION_RESET,
        ENOBUFS => code::NO_BUFFER_SPACE_AVAILABLE,
        EISCONN => code::IS_CONNECTED,
        ENOTCONN => code::NOT_CONNECTED,
        EPIPE | ESHUTDOWN => code::SHUTDOWN,
        ETIMEDOUT => code::TIMED_OUT,
        ECONNREFUSED => code::CONNECTION_REFUSED,
        EHOSTDOWN => code::HOST_DOWN,
        EHOSTUNREACH => code::HOST_UNREACHABLE,
        _ => return None,
    })
}

/// The Winsock (`WSAE*`) code equivalent to the raw OS error `raw`.
#[cfg(windows)]
pub fn winsock_code(raw: i32) -> Option<i32> {
    const WSAEWOULDBLOCK: i32 = 10035;
    match raw {
        WSAEWOULDBLOCK => Some(code::TIMED_OUT),
        995 | 997 | 10004..=11004 => Some(raw),
        _ => None,
    }
}

/// The Winsock (`WSAE*`) code equivalent to the raw OS error `raw`.
#[cfg(not(any(unix, windows)))]
pub fn winsock_code(_: i32) -> Option<i32> {
    None
}

/// Raw OS error for "connection timed out" (`ETIMEDOUT` / `WSAETIMEDOUT`).
pub fn timed_out_raw() -> Option<i32> {
    #[cfg(unix)]
    {
        Some(libc::ETIMEDOUT)
    }
    #[cfg(windows)]
    {
        Some(code::TIMED_OUT)
    }
    #[cfg(not(any(unix, windows)))]
    {
        None
    }
}

/// The OS's own "connection timed out" `io::Error` (`ETIMEDOUT` / `WSAETIMEDOUT`),
/// or `None` on targets without a matching raw OS error.
pub fn timed_out_error() -> Option<io::Error> {
    timed_out_raw().map(io::Error::from_raw_os_error)
}

/// Fallback `SocketError` code derived from [`io::ErrorKind`] when `raw_os_error()`
/// has no socket-level mapping.
pub fn from_kind(kind: io::ErrorKind) -> i32 {
    use io::ErrorKind::*;
    match kind {
        TimedOut | WouldBlock => code::TIMED_OUT,
        ConnectionRefused => code::CONNECTION_REFUSED,
        ConnectionReset => code::CONNECTION_RESET,
        ConnectionAborted => code::CONNECTION_ABORTED,
        NotConnected => code::NOT_CONNECTED,
        AddrInUse => code::ADDRESS_ALREADY_IN_USE,
        AddrNotAvailable => code::ADDRESS_NOT_AVAILABLE,
        BrokenPipe => code::SHUTDOWN,
        PermissionDenied => code::ACCESS_DENIED,
        InvalidInput => code::INVALID_ARGUMENT,
        Interrupted => code::INTERRUPTED,
        HostUnreachable => code::HOST_UNREACHABLE,
        NetworkUnreachable => code::NETWORK_UNREACHABLE,
        NetworkDown => code::NETWORK_DOWN,
        Unsupported => code::OPERATION_NOT_SUPPORTED,
        _ => code::SOCKET_ERROR,
    }
}

/// Map an [`io::Error`] to its `.NET SocketError` / Winsock code.
pub fn socket_error_code(e: &io::Error) -> i32 {
    e.raw_os_error()
        .and_then(winsock_code)
        .unwrap_or_else(|| from_kind(e.kind()))
}

/// The OS text of `e` without Rust's ` (os error N)` suffix — what `.NET` puts
/// in `SocketException.Message`.
pub fn describe(e: &io::Error) -> String {
    let s = e.to_string();
    match s.rfind(" (os error ") {
        Some(i) if s.ends_with(')') => s[..i].to_string(),
        _ => s,
    }
}

/// The OS's own timeout message (`ETIMEDOUT` / `WSAETIMEDOUT`). An expired
/// `SO_RCVTIMEO` surfaces as `EAGAIN` ("Resource temporarily unavailable") on
/// Unix, which does not match `.NET`'s timeout message.
pub fn timeout_message() -> String {
    timed_out_error()
        .map(|e| describe(&e))
        .unwrap_or_else(|| "Connection timed out".to_string())
}

/// Map an OS socket `io::Error` (with optional remote `endpoint`) to
/// `(winsock_code, message)`.
pub fn format_socket_error(e: &io::Error, endpoint: Option<&SocketAddr>) -> (i32, String) {
    let err_code = socket_error_code(e);
    let mut msg = if err_code == code::TIMED_OUT && e.kind() == io::ErrorKind::WouldBlock {
        timeout_message()
    } else {
        describe(e)
    };
    if let Some(ep) = endpoint {
        msg.push(' ');
        msg.push_str(&ep.to_string());
    }
    (err_code, msg)
}

/// Map a name resolution failure to `(winsock_code, message)`.
pub fn format_host_not_found(host: &str, e: Option<&io::Error>) -> (i32, String) {
    let Some(e) = e else {
        return (code::HOST_NOT_FOUND, format!("No such host is known: '{host}'."));
    };
    let err_code = e
        .raw_os_error()
        .and_then(winsock_code)
        .filter(|c| (code::HOST_NOT_FOUND..=11004).contains(c))
        .unwrap_or(code::HOST_NOT_FOUND);
    let msg = describe(e);
    let msg = msg
        .strip_prefix("failed to lookup address information: ")
        .map(str::to_string)
        .unwrap_or(msg);
    (err_code, msg)
}

#[cfg(test)]
#[path = "socket_error_tests.rs"]
mod tests;
