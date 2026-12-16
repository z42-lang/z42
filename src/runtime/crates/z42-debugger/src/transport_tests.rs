use super::*;
use std::net::TcpListener;
use std::sync::mpsc;

const TOKEN: &str = "0123456789abcdef0123456789abcdef";

#[test]
fn multiplexes_stops_and_releases_waiters_on_peer_loss() {
    let server = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = server.local_addr().unwrap().port();
    let connecting = thread::spawn(move || Connection::connect(port, 5000, TOKEN).unwrap());
    let (mut peer, _) = server.accept().unwrap();
    let timeout = Duration::from_secs(3);
    peer.set_read_timeout(Some(timeout)).unwrap();
    let mut input = BufReader::new(peer.try_clone().unwrap());
    assert_eq!(record(&mut input).unwrap(), format!("Z42/1\t{TOKEN}"));
    peer.write_all(b"BREAK\t9\tapp:/a.z42\nREADY\nPING\n")
        .unwrap();
    let (remote, points) = connecting.join().unwrap();
    assert_eq!(points["app:/a.z42"], BTreeSet::from([9]));
    assert_eq!(record(&mut input).unwrap(), "PONG");
    let (done, resumed) = mpsc::channel();
    thread::scope(|scope| {
        for name in ["first", "second"] {
            let remote = &remote;
            let done = done.clone();
            scope.spawn(move || {
                remote.stopped("app:/a.z42", 9, 3, name);
                done.send(name).unwrap();
            });
            let id = if name == "first" { 1 } else { 2 };
            assert_eq!(
                record(&mut input).unwrap(),
                format!("STOP\t{id}\t9\t3\tapp:/a.z42\t{name}")
            );
        }
        peer.write_all(b"CONTINUE\t2\n").unwrap();
        assert_eq!(resumed.recv_timeout(timeout).unwrap(), "second");
        assert!(resumed.try_recv().is_err());
        peer.shutdown(Shutdown::Both).unwrap();
        assert_eq!(resumed.recv_timeout(timeout).unwrap(), "first");
    });
}

#[test]
fn rejects_bad_options_and_incomplete_or_oversized_records() {
    assert!(Connection::connect(0, 5000, TOKEN).is_err());
    assert!(Connection::connect(1, 1, TOKEN).is_err());
    assert!(Connection::connect(1, 5000, "invalid").is_err());
    assert!(record(&mut &b"READY"[..]).is_err());
    assert!(record(&mut format!("{}\n", "x".repeat(LIMIT as usize + 1)).as_bytes()).is_err());
}
