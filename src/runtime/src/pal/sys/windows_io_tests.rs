use super::*;

#[test]
fn missed_wake_does_not_strand_a_new_listener() {
    let poller = OsPoller::new().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let handle = tcp_listener_handle(&listener);
    let (tx, rx) = std::sync::mpsc::channel();
    let worker = std::thread::spawn(move || {
        let mut events = Vec::new();
        // No datagram arrives for this stale, empty snapshot. Bound the
        // test externally so reverting to an infinite poll fails promptly.
        assert_eq!(poller.poll(&mut events, None).unwrap(), 0);
        tx.send(poller).unwrap();
    });
    let poller = rx.recv_timeout(Duration::from_secs(5)).expect("stale WSAPoll snapshot");
    worker.join().unwrap();

    // Rebuild with a pending connection but no wake byte.
    poller.entries.lock().insert(handle.0, (42, Interest::READABLE));
    let _peer = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    let mut events = Vec::new();
    assert_eq!(poller.poll(&mut events, Some(Duration::from_secs(2))).unwrap(), 1);
    assert_eq!(events[0].token, 42);
    assert!(events[0].readable);
    assert!(!events[0].error);
}
