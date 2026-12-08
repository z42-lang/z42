//! Cross-platform socket error codes (Winsock / .NET `SocketError`) and
//! `.NET SslStream`-compatible TLS error mapping.
use std::cell::RefCell;
use std::io;
use std::net::SocketAddr;
use z42_rs::module as sdk;

pub(crate) mod code {
    pub(crate) const SOCKET_ERROR: i32 = -1;
    pub(crate) const INTERRUPTED: i32 = 10004;
    pub(crate) const ACCESS_DENIED: i32 = 10013;
    pub(crate) const FAULT: i32 = 10014;
    pub(crate) const INVALID_ARGUMENT: i32 = 10022;
    pub(crate) const TOO_MANY_OPEN_SOCKETS: i32 = 10024;
    pub(crate) const IN_PROGRESS: i32 = 10036;
    pub(crate) const ALREADY_IN_PROGRESS: i32 = 10037;
    pub(crate) const NOT_SOCKET: i32 = 10038;
    pub(crate) const DESTINATION_ADDRESS_REQUIRED: i32 = 10039;
    pub(crate) const MESSAGE_SIZE: i32 = 10040;
    pub(crate) const PROTOCOL_TYPE: i32 = 10041;
    pub(crate) const PROTOCOL_OPTION: i32 = 10042;
    pub(crate) const PROTOCOL_NOT_SUPPORTED: i32 = 10043;
    pub(crate) const OPERATION_NOT_SUPPORTED: i32 = 10045;
    pub(crate) const PROTOCOL_FAMILY_NOT_SUPPORTED: i32 = 10046;
    pub(crate) const ADDRESS_FAMILY_NOT_SUPPORTED: i32 = 10047;
    pub(crate) const ADDRESS_ALREADY_IN_USE: i32 = 10048;
    pub(crate) const ADDRESS_NOT_AVAILABLE: i32 = 10049;
    pub(crate) const NETWORK_DOWN: i32 = 10050;
    pub(crate) const NETWORK_UNREACHABLE: i32 = 10051;
    pub(crate) const NETWORK_RESET: i32 = 10052;
    pub(crate) const CONNECTION_ABORTED: i32 = 10053;
    pub(crate) const CONNECTION_RESET: i32 = 10054;
    pub(crate) const NO_BUFFER_SPACE_AVAILABLE: i32 = 10055;
    pub(crate) const IS_CONNECTED: i32 = 10056;
    pub(crate) const NOT_CONNECTED: i32 = 10057;
    pub(crate) const SHUTDOWN: i32 = 10058;
    pub(crate) const TIMED_OUT: i32 = 10060;
    pub(crate) const CONNECTION_REFUSED: i32 = 10061;
    pub(crate) const HOST_DOWN: i32 = 10064;
    pub(crate) const HOST_UNREACHABLE: i32 = 10065;
    pub(crate) const HOST_NOT_FOUND: i32 = 11001;
}

thread_local! {
    static LAST_SOCKET_ERROR: RefCell<String> = const { RefCell::new(String::new()) };
}

pub(crate) fn set_last_error(message: String) {
    LAST_SOCKET_ERROR.with(|slot| *slot.borrow_mut() = message);
}

pub(crate) fn take_last_error() -> String {
    LAST_SOCKET_ERROR.with(|slot| std::mem::take(&mut *slot.borrow_mut()))
}

#[cfg(unix)]
fn from_os(errno: i32) -> Option<i32> {
    use libc::*;
    Some(match errno {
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

#[cfg(windows)]
fn from_os(raw: i32) -> Option<i32> {
    const WSAEWOULDBLOCK: i32 = 10035;
    match raw {
        WSAEWOULDBLOCK => Some(code::TIMED_OUT),
        995 | 997 | 10004..=11004 => Some(raw),
        _ => None,
    }
}

#[cfg(not(any(unix, windows)))]
fn from_os(_: i32) -> Option<i32> {
    None
}

fn from_kind(kind: io::ErrorKind) -> i32 {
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

pub(crate) fn socket_error_code(e: &io::Error) -> i32 {
    e.raw_os_error()
        .and_then(from_os)
        .unwrap_or_else(|| from_kind(e.kind()))
}

pub(crate) fn describe(e: &io::Error) -> String {
    let s = e.to_string();
    match s.rfind(" (os error ") {
        Some(i) if s.ends_with(')') => s[..i].to_string(),
        _ => s,
    }
}

pub(crate) fn timeout_message() -> String {
    #[cfg(unix)]
    let raw = Some(libc::ETIMEDOUT);
    #[cfg(windows)]
    let raw = Some(code::TIMED_OUT);
    #[cfg(not(any(unix, windows)))]
    let raw: Option<i32> = None;

    raw.map(|r| describe(&io::Error::from_raw_os_error(r)))
        .unwrap_or_else(|| "Connection timed out".to_string())
}

/// Record a `SocketException` failure in the thread-local slot and return the encoded
/// Winsock error code (`> 0`, or `-1` for generic `SocketError`).
pub(crate) fn record_socket_error(e: &io::Error, endpoint: Option<&SocketAddr>) -> i32 {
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
    set_last_error(msg);
    err_code
}

pub(crate) fn record_host_not_found(host: &str, e: Option<&io::Error>) -> i32 {
    let Some(e) = e else {
        set_last_error(format!("No such host is known: '{host}'."));
        return code::HOST_NOT_FOUND;
    };
    let err_code = e
        .raw_os_error()
        .and_then(from_os)
        .filter(|c| (code::HOST_NOT_FOUND..=11004).contains(c))
        .unwrap_or(code::HOST_NOT_FOUND);
    let msg = describe(e);
    let msg = msg
        .strip_prefix("failed to lookup address information: ")
        .map(str::to_string)
        .unwrap_or(msg);
    set_last_error(msg);
    err_code
}

/// Encode a Winsock error code as a negative `i64` return value for `__tls_connect`.
/// Positive Winsock codes (`995..=11004`) become `-code`; generic `SOCKET_ERROR` (`-1`) stays `-1`.
pub(crate) fn encode_connect_socket_error(err_code: i32) -> i64 {
    if err_code > 0 {
        -(err_code as i64)
    } else {
        -1
    }
}

fn tls_cause(e: &io::Error) -> Option<&rustls::Error> {
    e.get_ref()
        .and_then(|inner| inner.downcast_ref::<rustls::Error>())
}

fn transport_text(e: &io::Error) -> String {
    match e.kind() {
        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut => timeout_message(),
        _ => describe(e),
    }
}

pub(crate) fn handshake_error(e: &io::Error) -> sdk::Error {
    if let Some(tls) = tls_cause(e) {
        let message = match tls {
            rustls::Error::InvalidCertificate(_) | rustls::Error::NoCertificatesPresented => {
                format!(
                    "The remote certificate is invalid according to the validation procedure: {tls}."
                )
            }
            other => format!("Authentication failed: {other}."),
        };
        return sdk::Error::new(
            "Std.Security.Authentication.AuthenticationException",
            message,
        );
    }
    if e.kind() == io::ErrorKind::UnexpectedEof {
        return sdk::Error::new(
            "Std.IO.IOException",
            "Received an unexpected EOF or 0 bytes from the transport stream.",
        );
    }
    sdk::Error::new(
        "Std.IO.IOException",
        format!(
            "Unable to read data from the transport connection: {}.",
            transport_text(e)
        ),
    )
}

pub(crate) fn stream_error(e: &io::Error, op: &str) -> sdk::Error {
    let text = match tls_cause(e) {
        Some(tls) => tls.to_string(),
        None => transport_text(e),
    };
    sdk::Error::new(
        "Std.IO.IOException",
        format!(
            "Unable to {op} data {} the transport connection: {text}.",
            if op == "read" { "from" } else { "to" }
        ),
    )
}

pub(crate) fn closed() -> sdk::Error {
    sdk::Error::new(
        "Std.Net.Sockets.SocketClosedException",
        "Cannot access a disposed object.\nObject name: 'Std.Net.Sockets.Socket'.",
    )
}

pub(crate) fn out_of_range(param: &str) -> sdk::Error {
    sdk::Error::new(
        "Std.ArgumentOutOfRangeException",
        format!("Specified argument was out of the range of valid values. (Parameter '{param}')"),
    )
}
