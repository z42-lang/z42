//! Cross-platform socket error codes (Winsock / .NET `SocketError`) and
//! `.NET SslStream`-compatible TLS error mapping.
use std::cell::RefCell;
use std::io;
use std::net::SocketAddr;
use z42_rs::module as sdk;
pub(crate) use z42_rs::socket_error::{code, describe, socket_error_code, timeout_message};

thread_local! {
    static LAST_SOCKET_ERROR: RefCell<String> = const { RefCell::new(String::new()) };
}

pub(crate) fn set_last_error(message: String) {
    LAST_SOCKET_ERROR.with(|slot| *slot.borrow_mut() = message);
}

pub(crate) fn take_last_error() -> String {
    LAST_SOCKET_ERROR.with(|slot| std::mem::take(&mut *slot.borrow_mut()))
}

/// Record a `SocketException` failure in the thread-local slot and return the encoded
/// Winsock error code (`> 0`, or `-1` for generic `SocketError`).
pub(crate) fn record_socket_error(e: &io::Error, endpoint: Option<&SocketAddr>) -> i32 {
    let (err_code, msg) = z42_rs::socket_error::format_socket_error(e, endpoint);
    set_last_error(msg);
    err_code
}

pub(crate) fn record_host_not_found(host: &str, e: Option<&io::Error>) -> i32 {
    let (err_code, msg) = z42_rs::socket_error::format_host_not_found(host, e);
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
