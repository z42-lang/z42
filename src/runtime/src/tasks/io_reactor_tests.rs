use super::*;
use std::io::{Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::time::{Duration, Instant};

#[test]
fn reactor_is_lazy_and_shuts_down_cleanly_without_registration() {
    let reactor = IoReactor::new();
    assert!(reactor.is_supported());
    assert!(reactor.core.get().is_none());
    drop(reactor);
}

#[test]
fn reactor_wakes_sync_reader_on_incoming_connection_and_instant_close() {
    let reactor = IoReactor::new();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let addr = listener.local_addr().unwrap();
    let reg = reactor.register(crate::pal::io::tcp_listener_handle(&listener)).unwrap();

    let reg_clone = Arc::clone(&reg);
    let t = std::thread::spawn(move || reg_clone.wait_sync(Interest::READABLE).unwrap());
    std::thread::sleep(Duration::from_millis(15));
    let _client = TcpStream::connect(addr).unwrap();
    assert!(t.join().unwrap(), "connection arrival should wake reader as ready");
    let (_accepted, _) = listener.accept().unwrap();

    // Now verify instant close wakeup (well below the legacy 100ms poll interval).
    let reg_clone = Arc::clone(&reg);
    let t2 = std::thread::spawn(move || {
        let ready = reg_clone.wait_sync(Interest::READABLE).unwrap();
        (ready, Instant::now())
    });
    std::thread::sleep(Duration::from_millis(15));
    let t_close = Instant::now();
    reg.close();
    let (ready, t_woke) = t2.join().unwrap();
    assert!(!ready, "close should wake reader as closed");
    assert!(
        t_woke.saturating_duration_since(t_close) < Duration::from_millis(50),
        "close wakeup should be immediate, took {:?}",
        t_woke.saturating_duration_since(t_close)
    );
}

#[test]
fn reactor_supports_full_duplex_read_and_write_on_same_socket() {
    let reactor = IoReactor::new();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let mut client = TcpStream::connect(addr).unwrap();
    let (mut server, _) = listener.accept().unwrap();
    client.set_nonblocking(true).unwrap();
    server.set_nonblocking(true).unwrap();

    let reg = reactor.register(crate::pal::io::tcp_stream_handle(&client)).unwrap();
    let read_waiter = Arc::new(SyncIoWaiter::new());
    let write_waiter = Arc::new(SyncIoWaiter::new());
    assert_eq!(
        reg.register_waiter(Interest::READABLE, IoWaker::Sync(Arc::clone(&read_waiter)))
            .unwrap(),
        IoRegisterOutcome::Parked
    );
    assert_eq!(
        reg.register_waiter(Interest::WRITABLE, IoWaker::Sync(Arc::clone(&write_waiter)))
            .unwrap(),
        IoRegisterOutcome::Parked
    );

    // Writer should wake immediately without waking the reader.
    assert!(!write_waiter.wait(), "writer should wake as ready");
    // Now write from server so reader wakes even after writer fired (verifies one-shot re-arming of remaining interest!).
    server.write_all(b"ping").unwrap();
    assert!(!read_waiter.wait(), "reader should wake after server writes");
    let mut buf = [0u8; 4];
    assert_eq!(client.read(&mut buf).unwrap(), 4);
    assert_eq!(&buf, b"ping");
}

#[test]
fn sticky_read_eof_returns_ready_synchronously_without_parking() {
    let reactor = IoReactor::new();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let mut client = TcpStream::connect(addr).unwrap();
    let (server, _) = listener.accept().unwrap();
    client.set_nonblocking(true).unwrap();
    server.set_nonblocking(true).unwrap();

    let reg = reactor.register(crate::pal::io::tcp_stream_handle(&client)).unwrap();

    // Half-close from server (FIN): first wait arms and observes read_eof, subsequent readable waits fast-return Ready.
    server.shutdown(Shutdown::Write).unwrap();
    assert!(reg.wait_sync(Interest::READABLE).unwrap());
    let mut buf = [0u8; 8];
    assert_eq!(client.read(&mut buf).unwrap(), 0);
    assert_eq!(reg.try_consume_ready(Interest::READABLE), Some(true));
    let w = Arc::new(SyncIoWaiter::new());
    assert_eq!(
        reg.register_waiter(Interest::READABLE, IoWaker::Sync(w)).unwrap(),
        IoRegisterOutcome::Ready
    );
}

#[test]
fn rapid_single_socket_rearm_ping_pong_never_loses_wakeup() {
    let reactor = IoReactor::new();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let mut client = TcpStream::connect(addr).unwrap();
    let (mut server, _) = listener.accept().unwrap();
    client.set_nodelay(true).unwrap();
    server.set_nodelay(true).unwrap();
    client.set_nonblocking(true).unwrap();
    server.set_nonblocking(true).unwrap();

    let reg = reactor.register(crate::pal::io::tcp_stream_handle(&client)).unwrap();
    let sender = std::thread::spawn(move || {
        let mut ack = [0u8; 1];
        for i in 0..256u16 {
            server.set_nonblocking(false).unwrap();
            server.write_all(&[(i & 0xFF) as u8]).unwrap();
            server.read_exact(&mut ack).unwrap();
            assert_eq!(ack[0], (i & 0xFF) as u8);
        }
    });

    let mut buf = [0u8; 1];
    for i in 0..256u16 {
        // Yield before re-arming so the reactor poll thread races re-entering empty poll()
        // against `arm()`, mirroring single-socket DAP wire RPC turns.
        if i % 2 == 0 {
            std::thread::yield_now();
        }
        loop {
            match client.read(&mut buf) {
                Ok(1) => break,
                Ok(n) => panic!("unexpected EOF/len {n} at turn {i}"),
                Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    assert!(reg.wait_sync(Interest::READABLE).unwrap());
                }
                Err(e) => panic!("read error at turn {i}: {e}"),
            }
        }
        assert_eq!(buf[0], (i & 0xFF) as u8);
        client.set_nonblocking(false).unwrap();
        client.write_all(&buf).unwrap();
        client.set_nonblocking(true).unwrap();
    }

    sender.join().unwrap();
}
