//! ABI v2 TCP / UDP / DNS builtins (`net/tcp.rs`, `net/udp.rs`): the .NET exception
//! mapping, and parking — a collection completes while a thread is blocked in accept /
//! read / receive. Loopback only.

use super::error::code;
use crate::exec::builtin_abi::BuiltinError;
use crate::object::Value;
use crate::vm::VmContext;
use std::sync::Arc;
use std::time::{Duration, Instant};

fn ctx() -> std::pin::Pin<Box<VmContext>> {
    VmContext::new()
}

fn s(v: &str) -> Value {
    Value::Str(v.to_string().into())
}

/// Call a builtin by name; the error comes back as the typed `BuiltinError`.
pub(crate) fn call(ctx: &VmContext, name: &str, args: &[Value]) -> Result<Option<Value>, BuiltinError> {
    crate::exec::builtin_dispatch::exec_builtin(ctx, name, args).map_err(|e| match e.downcast::<BuiltinError>() {
        Ok(b) => b,
        Err(e) => panic!("`{name}` failed with a non-typed error: {e}"),
    })
}

fn val(ctx: &VmContext, name: &str, args: &[Value]) -> Value {
    match call(ctx, name, args) {
        Ok(Some(v)) => v,
        other => panic!("`{name}`: expected a value, got {other:?}"),
    }
}

fn int(ctx: &VmContext, name: &str, args: &[Value]) -> i64 {
    match val(ctx, name, args) {
        Value::I64(n) => n,
        other => panic!("`{name}`: expected an int, got {other:?}"),
    }
}

/// The class a `Detailed` error is thrown as (first choice) and its `SocketErrorCode`.
pub(crate) fn detailed(e: &BuiltinError) -> (&'static str, Option<i64>) {
    match e {
        BuiltinError::Detailed(d) => (d.classes[0], d.fields.iter().find_map(|(n, v)| match (n, v) {
            (&"SocketErrorCode", crate::exec::builtin_abi::FieldInit::I64(c)) => Some(*c),
            _ => None,
        })),
        other => panic!("expected a Detailed exception, got {other:?}"),
    }
}

fn err(ctx: &VmContext, name: &str, args: &[Value]) -> BuiltinError {
    match call(ctx, name, args) {
        Err(e) => e,
        Ok(v) => panic!("`{name}`: expected a failure, got {v:?}"),
    }
}

fn bytes(ctx: &VmContext, n: usize) -> Value {
    ctx.heap().alloc_bytes(vec![0u8; n])
}

fn parked(ctx: &VmContext) -> usize {
    ctx.core().threads().parked_mutator_count()
}

fn wait_until(mut cond: impl FnMut() -> bool) -> bool {
    let t0 = Instant::now();
    while t0.elapsed() < Duration::from_secs(5) {
        if cond() { return true; }
        std::thread::sleep(Duration::from_millis(2));
    }
    cond()
}

/// With one other thread parked, this thread becomes the collector and a full
/// collection finishes promptly (it does not wait for the parked thread).
pub(crate) fn collect_while_parked(ctx: &VmContext) {
    assert!(wait_until(|| parked(ctx) == 1), "the blocked thread is parked");
    let t0 = Instant::now();
    {
        let pause = crate::threads::safepoint::request_gc_pause(ctx);
        assert!(pause.is_some(), "this thread becomes the collector");
        ctx.heap().collect_full();
    }
    assert!(t0.elapsed() < Duration::from_secs(1), "the collection waited for the blocked thread ({:?})", t0.elapsed());
}

/// `(listener slot, port)` on 127.0.0.1.
fn listen(ctx: &VmContext) -> (i64, i64) {
    let l = int(ctx, "__tcp_listen", &[s("127.0.0.1"), Value::I64(0), Value::Bool(false)]);
    (l, int(ctx, "__tcp_listener_port", &[Value::I64(l)]))
}

/// A connected pair `(client, server)`.
fn pair(ctx: &VmContext) -> (i64, i64, i64) {
    let (l, port) = listen(ctx);
    let c = int(ctx, "__tcp_connect", &[s("127.0.0.1"), Value::I64(port), Value::I64(0)]);
    let a = int(ctx, "__tcp_accept", &[Value::I64(l)]);
    (l, c, a)
}

#[test]
fn connect_status_keeps_the_socket_error_that_arrives_during_the_probe() {
    use std::io::{Error, ErrorKind};

    let mut errors = [None, Some(Error::from(ErrorKind::ConnectionRefused))].into_iter();
    let error = super::tcp::connect_status(
        || Ok(errors.next().unwrap()),
        || Err(ErrorKind::InvalidInput.into()),
    )
    .unwrap_err();
    assert_eq!(error.kind(), ErrorKind::ConnectionRefused);
}

#[test]
fn connect_status_does_not_invent_a_refusal_or_consume_another_error_on_success() {
    use std::io::ErrorKind;

    let error = super::tcp::connect_status(|| Ok(None), || Err(ErrorKind::InvalidInput.into())).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::InvalidInput);
    let mut reads = [Ok(None), Err(ErrorKind::Interrupted.into())].into_iter();
    let error = super::tcp::connect_status(
        || reads.next().unwrap(),
        || Err(ErrorKind::InvalidInput.into()),
    )
    .unwrap_err();
    assert_eq!(error.kind(), ErrorKind::InvalidInput);
    for ready in [true, false] {
        let mut reads = 0;
        let result = super::tcp::connect_status(
            || {
                reads += 1;
                Ok(None)
            },
            || Ok(ready),
        );
        assert_eq!(result.unwrap(), ready);
        assert_eq!(reads, 1);
    }
    let error = super::tcp::connect_status(
        || Ok(Some(ErrorKind::TimedOut.into())),
        || panic!("pending error must short-circuit the probe"),
    )
    .unwrap_err();
    assert_eq!(error.kind(), ErrorKind::TimedOut);
}

#[test]
fn nonblocking_connect_to_an_outbound_port_reports_connection_refused() {
    use std::net::{TcpListener, TcpStream};

    let ctx = ctx();
    let server = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let owner = TcpStream::connect(server.local_addr().unwrap()).unwrap();
    let port = i64::from(owner.local_addr().unwrap().port());
    let deadline = Instant::now() + Duration::from_secs(5);
    let error = match call(&ctx, "__tcp_connect_start", &[s("127.0.0.1"), Value::I64(port)]) {
        Err(error) => error,
        Ok(Some(Value::I64(slot))) => loop {
            match call(&ctx, "__tcp_connect_finish", &[Value::I64(slot)]) {
                Err(error) => break error,
                Ok(Some(Value::I64(0))) => {
                    assert!(Instant::now() < deadline, "connect remained pending");
                    std::thread::sleep(Duration::from_millis(1));
                }
                other => panic!("unexpected connect result: {other:?}"),
            }
        },
        other => panic!("unexpected connect start: {other:?}"),
    };
    assert_eq!(detailed(&error), ("Std.Net.Sockets.SocketException", Some(code::CONNECTION_REFUSED)));
}

#[test]
fn connect_refused_is_a_socket_exception_with_the_endpoint() {
    let ctx = ctx();
    let (l, port) = listen(&ctx);
    call(&ctx, "__tcp_listener_close", &[Value::I64(l)]).unwrap();
    let e = err(&ctx, "__tcp_connect", &[s("127.0.0.1"), Value::I64(port), Value::I64(0)]);
    assert_eq!(detailed(&e), ("Std.Net.Sockets.SocketException", Some(code::CONNECTION_REFUSED)), "{e}");
    assert!(e.message().ends_with(&format!(" 127.0.0.1:{port}")), "{}", e.message());
    assert!(!e.message().contains("os error"), "{}", e.message());
}

#[test]
fn bad_port_and_ttl_are_argument_out_of_range() {
    let ctx = ctx();
    let e = err(&ctx, "__tcp_connect", &[s("127.0.0.1"), Value::I64(70_000), Value::I64(0)]);
    assert!(matches!(e, BuiltinError::ArgumentOutOfRange(ref m) if m.contains("'port'")), "{e}");
    let (_l, c, _a) = pair(&ctx);
    let e = err(&ctx, "__tcp_set_ttl", &[Value::I64(c), Value::I64(256)]);
    assert!(matches!(e, BuiltinError::ArgumentOutOfRange(_)), "{e}");
    let e = err(&ctx, "__tcp_set_keepalive_tuned",
        &[Value::I64(c), Value::Bool(true), Value::I64(0), Value::I64(1), Value::I64(1)]);
    assert!(matches!(e, BuiltinError::ArgumentOutOfRange(ref m) if m.contains("idleSecs")), "{e}");
}

#[test]
fn an_unknown_handle_is_socket_closed() {
    let ctx = ctx();
    let buf = bytes(&ctx, 4);
    for (name, args) in [
        ("__tcp_read", vec![Value::I64(999_999), buf, Value::I64(0), Value::I64(4)]),
        ("__tcp_write", vec![Value::I64(-1), buf, Value::I64(0), Value::I64(4)]),
        ("__tcp_accept", vec![Value::I64(999_999)]),
        ("__tcp_set_nodelay", vec![Value::I64(999_999), Value::Bool(true)]),
        ("__udp_local_port", vec![Value::I64(999_999)]),
    ] {
        let e = err(&ctx, name, &args);
        assert_eq!(detailed(&e).0, "Std.Net.Sockets.SocketClosedException", "{name}: {e}");
        assert!(e.classes().contains(&"Std.ObjectDisposedException"), "{name}");
    }
    // Closing what is not open is a no-op.
    call(&ctx, "__tcp_close", &[Value::I64(999_999)]).unwrap();
    call(&ctx, "__udp_close", &[Value::I64(-3)]).unwrap();
}

#[test]
fn bind_in_use_is_address_already_in_use() {
    let ctx = ctx();
    let (_l, port) = listen(&ctx);
    let e = err(&ctx, "__tcp_listen", &[s("127.0.0.1"), Value::I64(port), Value::Bool(false)]);
    assert_eq!(detailed(&e), ("Std.Net.Sockets.SocketException", Some(code::ADDRESS_ALREADY_IN_USE)), "{e}");
}

#[test]
fn dns_failure_is_host_not_found_and_numeric_hosts_resolve_offline() {
    let ctx = ctx();
    // `.invalid` never resolves (RFC 2606) — unless a local proxy answers every name
    // (fake-IP DNS); then there is no failure to look at.
    match call(&ctx, "__dns_lookup", &[s("no-such-host.invalid")]) {
        Err(e) => {
            let (class, code) = detailed(&e);
            assert_eq!(class, "Std.Net.Sockets.SocketException");
            assert!((code::HOST_NOT_FOUND..=11004).contains(&code.unwrap()), "{e}");
            assert!(!e.message().starts_with("failed to lookup"), "{}", e.message());
        }
        Ok(_) => eprintln!("skipped: this host's resolver answers `.invalid` names"),
    }
    let e = super::error::host_not_found("h", Some(&std::io::Error::other(
        "failed to lookup address information: nodename nor servname provided, or not known")));
    assert_eq!(detailed(&e), ("Std.Net.Sockets.SocketException", Some(code::HOST_NOT_FOUND)));
    assert_eq!(e.message(), "nodename nor servname provided, or not known");
    match val(&ctx, "__dns_lookup", &[s("127.0.0.1")]) {
        Value::Array(a) => {
            let a = a.borrow();
            assert_eq!(a.len(), 1);
            assert!(matches!(a.get_boxed(0), Value::Str(t) if t.as_str() == "127.0.0.1"));
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn loopback_round_trip_and_read_timeout() {
    let ctx = ctx();
    let (_l, c, a) = pair(&ctx);
    let out = ctx.heap().alloc_bytes(b"hello".to_vec());
    assert!(call(&ctx, "__tcp_write", &[Value::I64(c), out, Value::I64(0), Value::I64(5)]).unwrap().is_none());
    let buf = bytes(&ctx, 16);
    let n = int(&ctx, "__tcp_read", &[Value::I64(a), buf, Value::I64(2), Value::I64(10)]);
    assert_eq!(n, 5);
    if let Value::Array(arr) = buf {
        assert_eq!(arr.borrow().byte_range(2, 5).unwrap(), b"hello");
    }
    // Out-of-range buffer window: .NET's argument check, before any I/O.
    let e = err(&ctx, "__tcp_read", &[Value::I64(a), buf, Value::I64(10), Value::I64(10)]);
    assert!(matches!(e, BuiltinError::Argument(_)), "{e}");
    // An expired SO_RCVTIMEO: SocketException(TimedOut), with the timeout's own text.
    call(&ctx, "__tcp_set_read_timeout", &[Value::I64(a), Value::I64(50)]).unwrap();
    let e = err(&ctx, "__tcp_read", &[Value::I64(a), buf, Value::I64(0), Value::I64(4)]);
    assert_eq!(detailed(&e), ("Std.Net.Sockets.SocketException", Some(code::TIMED_OUT)), "{e}");
    assert!(!e.message().contains("temporarily unavailable"), "{}", e.message());
    // The peer closing reads as 0.
    call(&ctx, "__tcp_set_read_timeout", &[Value::I64(a), Value::I64(0)]).unwrap();
    call(&ctx, "__tcp_close", &[Value::I64(c)]).unwrap();
    assert_eq!(int(&ctx, "__tcp_read", &[Value::I64(a), buf, Value::I64(0), Value::I64(4)]), 0);
}

#[test]
fn a_collection_completes_while_a_thread_is_blocked_in_accept_and_closing_wakes_it() {
    let ctx = ctx();
    let (l, _port) = listen(&ctx);
    let core = Arc::clone(&ctx.core);
    let t = std::thread::spawn(move || {
        let w = VmContext::new_with_core(core);
        call(&w, "__tcp_accept", &[Value::I64(l)]).err().map(|e| detailed(&e).0)
    });
    collect_while_parked(&ctx);
    call(&ctx, "__tcp_listener_close", &[Value::I64(l)]).unwrap();
    assert_eq!(t.join().unwrap(), Some("Std.Net.Sockets.SocketClosedException"));
    assert_eq!(parked(&ctx), 0);
}

#[test]
fn a_collection_completes_while_a_thread_is_blocked_in_read_and_closing_wakes_it() {
    let ctx = ctx();
    let (_l, c, a) = pair(&ctx);
    let core = Arc::clone(&ctx.core);
    let t = std::thread::spawn(move || {
        let w = VmContext::new_with_core(core);
        // In real code the buffer is in the caller's registers (a root); here, pin it.
        let buf = w.heap().alloc_bytes(vec![0u8; 8]);
        let root = w.heap().pin_root(buf);
        let r = call(&w, "__tcp_read", &[Value::I64(a), buf, Value::I64(0), Value::I64(8)]).err().map(|e| detailed(&e).0);
        w.heap().unpin_root(root);
        r
    });
    collect_while_parked(&ctx);
    // Full duplex: the other direction still works while the read blocks.
    let out = ctx.heap().alloc_bytes(vec![1, 2, 3]);
    call(&ctx, "__tcp_write", &[Value::I64(a), out, Value::I64(0), Value::I64(3)]).unwrap();
    let buf = bytes(&ctx, 3);
    assert_eq!(int(&ctx, "__tcp_read", &[Value::I64(c), buf, Value::I64(0), Value::I64(3)]), 3);
    // Closing wakes the blocked read on Unix (`shutdown`); Windows' shutdown does not wake
    // a blocked `recv`, so there the peer's close ends it. Either way the read reports the
    // handle as closed.
    call(&ctx, "__tcp_close", &[Value::I64(a)]).unwrap();
    #[cfg(not(unix))]
    call(&ctx, "__tcp_close", &[Value::I64(c)]).unwrap();
    assert_eq!(t.join().unwrap(), Some("Std.Net.Sockets.SocketClosedException"));
    assert_eq!(parked(&ctx), 0);
}

// Stop only the test worker inside the actual blocking builtin. A real
// connect may finish between observing the parked count and requesting GC.
thread_local! {
    static CONNECT_GATE: std::cell::Cell<Option<std::sync::mpsc::Receiver<()>>> =
        const { std::cell::Cell::new(None) };
}

pub(super) fn wait_at_connect() {
    if let Some(resume) = CONNECT_GATE.take() {
        resume.recv_timeout(Duration::from_secs(10)).expect("collector released connect");
    }
}

#[test]
fn a_collection_completes_while_a_thread_is_blocked_in_connect() {
    let ctx = ctx();
    let (listener, port) = listen(&ctx);
    let (resume, gate) = std::sync::mpsc::channel();
    let core = Arc::clone(&ctx.core);
    let worker = std::thread::spawn(move || {
        let w = VmContext::new_with_core(core);
        CONNECT_GATE.set(Some(gate));
        int(&w, "__tcp_connect", &[s("127.0.0.1"), Value::I64(port), Value::I64(1500)])
    });
    collect_while_parked(&ctx);
    resume.send(()).unwrap();
    let socket = worker.join().unwrap();
    assert_eq!(parked(&ctx), 0);
    call(&ctx, "__tcp_close", &[Value::I64(socket)]).unwrap();
    call(&ctx, "__tcp_listener_close", &[Value::I64(listener)]).unwrap();
}

#[test]
fn udp_round_trip_timeout_and_a_collection_while_blocked_in_receive() {
    let ctx = ctx();
    let rx = int(&ctx, "__udp_bind", &[s("127.0.0.1"), Value::I64(0)]);
    let port = int(&ctx, "__udp_local_port", &[Value::I64(rx)]);
    let tx = int(&ctx, "__udp_bind", &[s("127.0.0.1"), Value::I64(0)]);
    let out = ctx.heap().alloc_bytes(b"ping".to_vec());
    let _out_root = ctx.heap().pin_root(out);   // used again after the collection below
    let sent = int(&ctx, "__udp_send", &[Value::I64(tx), out, Value::I64(0), Value::I64(4), s("127.0.0.1"), Value::I64(port)]);
    assert_eq!(sent, 4);
    match val(&ctx, "__udp_recv", &[Value::I64(rx)]) {
        Value::Array(a) => {
            let a = a.borrow();
            match a.get_boxed(0) {
                Value::Array(b) => assert_eq!(b.borrow().byte_range(0, 4).unwrap(), b"ping"),
                other => panic!("{other:?}"),
            }
            assert!(matches!(a.get_boxed(1), Value::Str(h) if h.as_str() == "127.0.0.1"));
        }
        other => panic!("{other:?}"),
    }
    call(&ctx, "__udp_set_read_timeout", &[Value::I64(rx), Value::I64(50)]).unwrap();
    let e = err(&ctx, "__udp_recv", &[Value::I64(rx)]);
    assert_eq!(detailed(&e), ("Std.Net.Sockets.SocketException", Some(code::TIMED_OUT)), "{e}");
    call(&ctx, "__udp_set_read_timeout", &[Value::I64(rx), Value::I64(0)]).unwrap();

    let core = Arc::clone(&ctx.core);
    let t = std::thread::spawn(move || {
        let w = VmContext::new_with_core(core);
        let buf = w.heap().alloc_bytes(vec![0u8; 2]);
        let root = w.heap().pin_root(buf);
        let ok = match call(&w, "__udp_recv_into", &[Value::I64(rx), buf, Value::I64(0), Value::I64(2)]) {
            Ok(Some(Value::Array(a))) => matches!(a.borrow().get_boxed(0), Value::I64(2)),
            other => panic!("{other:?}"),
        };
        w.heap().unpin_root(root);
        ok
    });
    collect_while_parked(&ctx);
    // A longer datagram is truncated to the buffer window.
    call(&ctx, "__udp_send", &[Value::I64(tx), out, Value::I64(0), Value::I64(4), s("127.0.0.1"), Value::I64(port)]).unwrap();
    assert!(t.join().unwrap(), "recv_into reports the truncated length");
    assert_eq!(parked(&ctx), 0);
}

#[test]
fn multicast_arguments_follow_dotnet() {
    let ctx = ctx();
    let u = int(&ctx, "__udp_bind", &[s("0.0.0.0"), Value::I64(0)]);
    let e = err(&ctx, "__udp_join_multicast", &[Value::I64(u), s("not-an-ip"), s("0.0.0.0")]);
    assert!(matches!(e, BuiltinError::Format(_)), "{e}");
    let e = err(&ctx, "__udp_join_multicast", &[Value::I64(u), s("10.0.0.1"), s("0.0.0.0")]);
    assert_eq!(detailed(&e), ("Std.Net.Sockets.SocketException", Some(code::INVALID_ARGUMENT)), "{e}");
}

#[test]
fn the_unsupported_platform_error_falls_back_through_dotnet_classes() {
    let e = super::error::unsupported();
    assert_eq!(e.classes(), ["Std.Net.NetUnsupportedException", "Std.PlatformNotSupportedException", "Std.NotSupportedException"]);
}

#[test]
fn os_errors_map_to_dotnet_socket_error_codes() {
    use super::error::socket_error_code;
    use std::io::{Error, ErrorKind};
    assert_eq!(socket_error_code(&Error::from(ErrorKind::ConnectionRefused)), code::CONNECTION_REFUSED);
    assert_eq!(socket_error_code(&Error::from(ErrorKind::WouldBlock)), code::TIMED_OUT);
    assert_eq!(socket_error_code(&Error::from(ErrorKind::BrokenPipe)), code::SHUTDOWN);
    assert_eq!(socket_error_code(&Error::other("x")), code::SOCKET_ERROR);
    // Raw OS errors go through `z42_rs::socket_error::winsock_code` (per-OS tables tested there).
    let os_timeout = z42_rs::socket_error::timed_out_error().unwrap();
    assert_eq!(socket_error_code(&os_timeout), code::TIMED_OUT);
}

#[test]
fn nonblocking_tcp_and_udp_try_ops_round_trip() {
    let ctx = ctx();
    let (l, port) = listen(&ctx);
    // Listener has no pending connection yet -> -1 (WouldBlock).
    assert_eq!(int(&ctx, "__tcp_listener_try_accept", &[Value::I64(l)]), -1);

    let c = int(&ctx, "__tcp_connect_start", &[s("127.0.0.1"), Value::I64(port)]);
    assert!(c > 0);
    let mut a = -1;
    assert!(wait_until(|| {
        a = int(&ctx, "__tcp_listener_try_accept", &[Value::I64(l)]);
        a > 0
    }));
    assert!(wait_until(|| int(&ctx, "__tcp_connect_finish", &[Value::I64(c)]) == 1));

    // Nothing written yet -> TryRead returns -1 (WouldBlock).
    let rbuf = bytes(&ctx, 16);
    let _pin_r = ctx.heap().pin_root(rbuf);
    assert_eq!(int(&ctx, "__tcp_try_read", &[Value::I64(a), rbuf, Value::I64(0), Value::I64(16)]), -1);

    let wbuf = ctx.heap().alloc_bytes(b"hello".to_vec());
    let _pin_w = ctx.heap().pin_root(wbuf);
    assert_eq!(int(&ctx, "__tcp_try_write", &[Value::I64(c), wbuf, Value::I64(0), Value::I64(5)]), 5);

    let mut got = -1;
    assert!(wait_until(|| {
        got = int(&ctx, "__tcp_try_read", &[Value::I64(a), rbuf, Value::I64(0), Value::I64(16)]);
        got > 0
    }));
    assert_eq!(got, 5);
    call(&ctx, "__tcp_close", &[Value::I64(c)]).unwrap();
    call(&ctx, "__tcp_close", &[Value::I64(a)]).unwrap();
    call(&ctx, "__tcp_listener_close", &[Value::I64(l)]).unwrap();

    // UDP non-blocking TryReceive / TryReceiveInto / TrySend round-trip.
    let rx = int(&ctx, "__udp_bind", &[s("127.0.0.1"), Value::I64(0)]);
    let tx = int(&ctx, "__udp_bind", &[s("127.0.0.1"), Value::I64(0)]);
    let uport = int(&ctx, "__udp_local_port", &[Value::I64(rx)]);
    assert_eq!(val(&ctx, "__udp_try_recv", &[Value::I64(rx)]), Value::Null);
    assert_eq!(
        val(&ctx, "__udp_try_recv_into", &[Value::I64(rx), rbuf, Value::I64(0), Value::I64(16)]),
        Value::Null
    );

    assert_eq!(
        int(&ctx, "__udp_try_send", &[Value::I64(tx), wbuf, Value::I64(0), Value::I64(5), s("127.0.0.1"), Value::I64(uport)]),
        5
    );
    let mut recvd = Value::Null;
    assert!(wait_until(|| {
        recvd = val(&ctx, "__udp_try_recv_into", &[Value::I64(rx), rbuf, Value::I64(0), Value::I64(16)]);
        !matches!(recvd, Value::Null)
    }));
    let Value::Array(arr) = recvd else { panic!("expected udp recv_into array") };
    assert_eq!(arr.borrow().get_boxed(0), Value::I64(5));
    call(&ctx, "__udp_close", &[Value::I64(rx)]).unwrap();
    call(&ctx, "__udp_close", &[Value::I64(tx)]).unwrap();
}

#[cfg(feature = "interp")]
#[test]
fn task_runtime_wait_io_wakes_on_readiness_close_and_timeout() {
    use crate::tasks::async_cont::StepInput;
    use crate::metadata::Module;
    use crate::pal::io::{tcp_listener_handle, Interest};
    use std::net::{TcpListener, TcpStream};

    let ctx = ctx();
    let module = Module::new(
        crate::zpkg::image::ModuleData {
            name: "io_wait_test".into(),
            string_pool: vec![],
            classes: vec![],
            func_index: Default::default(),
        },
        vec![],
        Default::default(),
    );
    let rt = Arc::clone(&ctx.core().exec().task_runtime);
    let reactor = Arc::clone(&ctx.core().exec().io_reactor);

    // 1. Readiness wakeup via WaitSlot.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let addr = listener.local_addr().unwrap();
    let reg = reactor.register(tcp_listener_handle(&listener)).unwrap();

    assert_eq!(rt.wait_io(&ctx, &module, &reg, Interest::READABLE, 0).unwrap(), 1);
    let (parked_cont, _) = ctx.exec().take_async_cont().expect("should have parked WaitSlot");
    let slot_id = crate::object::continuation_meta(&parked_cont).unwrap().wait_slot_id;
    assert!(slot_id != 0);

    let _client = TcpStream::connect(addr).unwrap();
    assert!(wait_until(|| {
        matches!(
            rt.resolve_wait_slot_input_for_test(&ctx, &module, slot_id),
            Some(StepInput::Value(Value::I64(1)))
        )
    }));
    let _ = listener.accept();

    // 2. Per-operation socket timeout returns -1 (not ambient TimeoutException).
    assert_eq!(rt.wait_io(&ctx, &module, &reg, Interest::READABLE, 25).unwrap(), 1);
    let (parked_to, _) = ctx.exec().take_async_cont().expect("should have parked timed WaitSlot");
    let to_slot = crate::object::continuation_meta(&parked_to).unwrap().wait_slot_id;
    assert!(wait_until(|| {
        rt.poll_timers();
        matches!(
            rt.resolve_wait_slot_input_for_test(&ctx, &module, to_slot),
            Some(StepInput::Value(Value::I64(-1)))
        )
    }));

    // 3. Handle close while waiting returns 0 immediately.
    assert_eq!(rt.wait_io(&ctx, &module, &reg, Interest::READABLE, 0).unwrap(), 1);
    let (parked_cl, _) = ctx.exec().take_async_cont().expect("should have parked close WaitSlot");
    let cl_slot = crate::object::continuation_meta(&parked_cl).unwrap().wait_slot_id;
    reg.close();
    assert!(matches!(
        rt.resolve_wait_slot_input_for_test(&ctx, &module, cl_slot),
        Some(StepInput::Value(Value::I64(0)))
    ));
}

