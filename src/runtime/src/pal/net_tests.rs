use super::*;
use std::time::Instant;

#[test]
fn wait_readable_times_out_then_sees_a_queued_connection() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let start = Instant::now();
    assert!(!wait_readable(&listener, 20).unwrap(), "nothing queued: times out");
    assert!(start.elapsed().as_millis() >= 10);

    let _client = std::net::TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    assert!(wait_readable(&listener, 5_000).unwrap(), "a queued connection makes it readable");
    listener.accept().unwrap();
}

#[cfg(feature = "net")]
#[test]
fn set_tcp_keepalive_enables_keepalive() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let stream = std::net::TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    let secs = std::time::Duration::from_secs;
    set_tcp_keepalive(&stream, secs(30), secs(5), 3).unwrap();
    assert!(socket2::SockRef::from(&stream).keepalive().unwrap());
}
