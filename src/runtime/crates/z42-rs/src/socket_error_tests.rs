use super::*;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};

#[test]
fn unknown_os_errors_return_none() {
    assert_eq!(winsock_code(0), None);
    assert_eq!(winsock_code(-1), None);
}

#[cfg(unix)]
#[test]
fn unix_errnos_map_to_winsock_codes() {
    assert_eq!(winsock_code(libc::ECONNRESET), Some(code::CONNECTION_RESET));
    assert_eq!(winsock_code(libc::ECONNREFUSED), Some(code::CONNECTION_REFUSED));
    assert_eq!(winsock_code(libc::EHOSTUNREACH), Some(code::HOST_UNREACHABLE));
    assert_eq!(winsock_code(libc::EADDRINUSE), Some(code::ADDRESS_ALREADY_IN_USE));
    assert_eq!(winsock_code(libc::EAGAIN), Some(code::TIMED_OUT));
    assert_eq!(winsock_code(libc::EPIPE), winsock_code(libc::ESHUTDOWN));
    assert_eq!(winsock_code(libc::ENOENT), None);
}

#[cfg(windows)]
#[test]
fn windows_winsock_codes_pass_through() {
    assert_eq!(winsock_code(10054), Some(code::CONNECTION_RESET));
    assert_eq!(winsock_code(11001), Some(code::HOST_NOT_FOUND));
    assert_eq!(winsock_code(10035), Some(code::TIMED_OUT));
    assert_eq!(winsock_code(2), None);
}

#[test]
fn error_kind_fallback_maps_common_kinds() {
    assert_eq!(from_kind(io::ErrorKind::TimedOut), code::TIMED_OUT);
    assert_eq!(from_kind(io::ErrorKind::WouldBlock), code::TIMED_OUT);
    assert_eq!(from_kind(io::ErrorKind::ConnectionRefused), code::CONNECTION_REFUSED);
    assert_eq!(from_kind(io::ErrorKind::BrokenPipe), code::SHUTDOWN);
    assert_eq!(from_kind(io::ErrorKind::Other), code::SOCKET_ERROR);
}

#[test]
fn describe_strips_os_error_suffix() {
    let e = io::Error::new(io::ErrorKind::ConnectionRefused, "Connection refused (os error 111)");
    assert_eq!(describe(&e), "Connection refused");
    let plain = io::Error::new(io::ErrorKind::Other, "custom message");
    assert_eq!(describe(&plain), "custom message");
}

#[test]
fn format_socket_error_appends_endpoint_and_uses_timeout_text_for_would_block() {
    let ep = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 8443);
    let refused = io::Error::new(io::ErrorKind::ConnectionRefused, "refused");
    let (err_code, msg) = format_socket_error(&refused, Some(&ep));
    assert_eq!(err_code, code::CONNECTION_REFUSED);
    assert_eq!(msg, "refused 127.0.0.1:8443");

    let wb = io::Error::new(io::ErrorKind::WouldBlock, "Resource temporarily unavailable");
    let (wb_code, wb_msg) = format_socket_error(&wb, None);
    assert_eq!(wb_code, code::TIMED_OUT);
    assert_eq!(wb_msg, timeout_message());
}

#[test]
fn format_host_not_found_strips_rust_prefix_and_handles_missing_error() {
    let (c1, m1) = format_host_not_found("example.invalid", None);
    assert_eq!(c1, code::HOST_NOT_FOUND);
    assert_eq!(m1, "No such host is known: 'example.invalid'.");

    let err = io::Error::other("failed to lookup address information: Name or service not known");
    let (c2, m2) = format_host_not_found("example.invalid", Some(&err));
    assert_eq!(c2, code::HOST_NOT_FOUND);
    assert_eq!(m2, "Name or service not known");
}

#[cfg(any(unix, windows))]
#[test]
fn timed_out_error_is_the_os_timeout() {
    let e = timed_out_error().expect("desktop targets have an OS timeout error");
    assert_eq!(e.kind(), io::ErrorKind::TimedOut);
    assert_eq!(winsock_code(e.raw_os_error().unwrap()), Some(code::TIMED_OUT));
    assert_eq!(socket_error_code(&e), code::TIMED_OUT);
}
