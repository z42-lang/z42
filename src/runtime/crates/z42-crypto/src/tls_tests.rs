//! Unit tests for the independent `z42-crypto` Tier 3 native module.
//! Loopback peers are plain TCP listeners and an in-process rustls server
//! with a self-signed certificate (`tls_test_data/`: P-256, CN / SAN `localhost` +
//! `127.0.0.1`, valid until 2126), which the client must reject: it is not under the
//! bundled Mozilla roots.
use crate::error::{code, take_last_error};
use crate::tls::{self, TlsState};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::Arc;
use std::time::Duration;
use z42_abi::module as abi;
use z42_rs::module::Error;

fn listener() -> (TcpListener, u16) {
    let l = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = l.local_addr().expect("addr").port();
    (l, port)
}

fn self_signed_server() -> (std::thread::JoinHandle<()>, u16) {
    use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
    let cert = CertificateDer::from(include_bytes!("tls_test_data/cert.der").to_vec());
    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(
        include_bytes!("tls_test_data/key.der").to_vec(),
    ));
    let config = rustls::ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .unwrap()
    .with_no_client_auth()
    .with_single_cert(vec![cert], key)
    .expect("test cert");
    let config = Arc::new(config);
    let (l, port) = listener();
    let server = std::thread::spawn(move || {
        let (mut tcp, _) = l.accept().expect("accept");
        let mut conn = rustls::ServerConnection::new(config).unwrap();
        let _ = conn.complete_io(&mut tcp);
    });
    (server, port)
}

#[test]
fn module_descriptor_matches_declaration_and_uses_unified_name() {
    let decl = crate::registration::declaration();
    let imp = unsafe { &*crate::z42_crypto_module() };
    assert_eq!(imp.abi_version, abi::Z42_NATIVE_MODULE_ABI_VERSION);
    assert_eq!(decl.abi_version, abi::Z42_NATIVE_MODULE_ABI_VERSION);
    assert_eq!(imp.name.len, b"z42_crypto".len());
    assert_eq!(imp.function_count, 16);
    assert_eq!(decl.function_count, imp.function_count);
    assert!(imp.create_state.is_some());
    assert!(imp.destroy_state.is_some());
    assert!(decl.create_state.is_none());
    let imp_fns = unsafe { std::slice::from_raw_parts(imp.functions, imp.function_count) };
    let decl_fns = unsafe { std::slice::from_raw_parts(decl.functions, decl.function_count) };
    for (d, i) in decl_fns.iter().zip(imp_fns.iter()) {
        assert_eq!(d.name.len, i.name.len);
        assert_eq!(d.parameters.len, i.parameters.len);
        assert_eq!(d.result, i.result);
        assert_eq!(d.flags, i.flags);
        assert!(d.invoke.is_none());
        assert!(i.invoke.is_some());
    }
}

#[test]
fn sans_io_codec_client_and_server_handshake_and_duplex_round_trip() {
    use crate::codec::{
        self, STATE_HANDSHAKING, STATE_PEER_EOF, STATE_WANTS_WRITE,
    };
    let state = TlsState::default();
    let cert_der = include_bytes!("tls_test_data/cert.der");
    let key_der = include_bytes!("tls_test_data/key.der");

    let client = codec::client_new(&state.codecs, "localhost", cert_der).unwrap();
    let server = codec::server_new(&state.codecs, cert_der, key_der).unwrap();

    // Pump handshake packets purely in memory until both sides exit STATE_HANDSHAKING.
    for _ in 0..16 {
        let c_st = codec::state_bits(&state.codecs, client).unwrap();
        let s_st = codec::state_bits(&state.codecs, server).unwrap();
        if (c_st & STATE_HANDSHAKING) == 0
            && (s_st & STATE_HANDSHAKING) == 0
            && (c_st & STATE_WANTS_WRITE) == 0
            && (s_st & STATE_WANTS_WRITE) == 0
        {
            break;
        }
        let c_out = codec::pull_cipher(&state.codecs, client, 65536).unwrap();
        if !c_out.is_empty() {
            let fed = codec::feed_cipher(&state.codecs, server, &c_out, 0, c_out.len() as i64).unwrap();
            assert_eq!(fed as usize, c_out.len());
        }
        let s_out = codec::pull_cipher(&state.codecs, server, 65536).unwrap();
        if !s_out.is_empty() {
            let fed = codec::feed_cipher(&state.codecs, client, &s_out, 0, s_out.len() as i64).unwrap();
            assert_eq!(fed as usize, s_out.len());
        }
    }
    assert_eq!(codec::state_bits(&state.codecs, client).unwrap() & STATE_HANDSHAKING, 0);
    assert_eq!(codec::state_bits(&state.codecs, server).unwrap() & STATE_HANDSHAKING, 0);

    // Client -> Server application data.
    let msg = b"ping over sans-io rustls";
    codec::write_plain(&state.codecs, client, msg, 0, msg.len() as i64).unwrap();
    let cipher = codec::pull_cipher(&state.codecs, client, 65536).unwrap();
    codec::feed_cipher(&state.codecs, server, &cipher, 0, cipher.len() as i64).unwrap();
    let plain = codec::read_plain(&state.codecs, server, 4096).unwrap();
    assert_eq!(plain, msg);

    // Server -> Client application data + close_notify.
    let reply = b"pong from server";
    codec::write_plain(&state.codecs, server, reply, 0, reply.len() as i64).unwrap();
    codec::send_close_notify(&state.codecs, server).unwrap();
    let cipher_back = codec::pull_cipher(&state.codecs, server, 65536).unwrap();
    codec::feed_cipher(&state.codecs, client, &cipher_back, 0, cipher_back.len() as i64).unwrap();

    let got = codec::read_plain(&state.codecs, client, 4096).unwrap();
    assert_eq!(got, reply);
    assert_ne!(codec::state_bits(&state.codecs, client).unwrap() & STATE_PEER_EOF, 0);
    assert!(codec::read_plain(&state.codecs, client, 4096).unwrap().is_empty());

    state.codecs.remove(client);
    state.codecs.remove(server);
    assert_eq!(state.codecs.count(), 0);
}

#[test]
fn sans_io_codec_rejects_untrusted_server_certificate() {
    use crate::codec;
    let state = TlsState::default();
    let cert_der = include_bytes!("tls_test_data/cert.der");
    let key_der = include_bytes!("tls_test_data/key.der");

    // Empty CA slice => default Mozilla roots only; self-signed cert must be rejected.
    let client = codec::client_new(&state.codecs, "localhost", &[]).unwrap();
    let server = codec::server_new(&state.codecs, cert_der, key_der).unwrap();

    let c_hello = codec::pull_cipher(&state.codecs, client, 65536).unwrap();
    codec::feed_cipher(&state.codecs, server, &c_hello, 0, c_hello.len() as i64).unwrap();
    let s_flight = codec::pull_cipher(&state.codecs, server, 65536).unwrap();
    let err = codec::feed_cipher(&state.codecs, client, &s_flight, 0, s_flight.len() as i64).unwrap_err();
    match err {
        Error::Exception { class, message } => {
            assert_eq!(class, "Std.Security.Authentication.AuthenticationException");
            assert!(message.starts_with("The remote certificate is invalid"), "{message}");
        }
        other => panic!("unexpected error: {other:?}"),
    }
}

#[test]
fn a_peer_hanging_up_mid_handshake_is_an_io_exception() {
    let state = Arc::new(TlsState::default());
    let (l, port) = listener();
    let state_clone = Arc::clone(&state);
    let client =
        std::thread::spawn(move || tls::connect(&state_clone, "127.0.0.1".into(), port as i64, 0));
    let (mut peer, _) = l.accept().expect("accept");
    let mut hello = [0u8; 4096];
    let _ = peer.read(&mut hello);
    drop(peer);
    let err = client.join().unwrap().unwrap_err();
    match err {
        Error::Exception { class, message } => {
            assert_eq!(class, "Std.IO.IOException");
            assert!(message.contains("unexpected EOF"), "{message}");
        }
        other => panic!("unexpected error: {other:?}"),
    }
    assert_eq!(state.count(), 0);
}

#[test]
fn a_silent_peer_times_the_handshake_out_as_an_io_exception() {
    let state = TlsState::default();
    let (_l, port) = listener();
    let err = tls::connect(&state, "127.0.0.1".into(), port as i64, 150).unwrap_err();
    match err {
        Error::Exception { class, message } => {
            assert_eq!(class, "Std.IO.IOException");
            assert!(
                message.starts_with("Unable to read data from the transport connection"),
                "{message}"
            );
        }
        other => panic!("unexpected error: {other:?}"),
    }
}

#[test]
fn a_peer_that_does_not_speak_tls_fails_authentication() {
    let state = TlsState::default();
    let (l, port) = listener();
    let server = std::thread::spawn(move || {
        let (mut c, _) = l.accept().expect("accept");
        let mut hello = [0u8; 64];
        let _ = c.read(&mut hello);
        let _ = c.write_all(b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\n\r\n");
        std::thread::sleep(Duration::from_millis(200));
    });
    let err = tls::connect(&state, "127.0.0.1".into(), port as i64, 2000).unwrap_err();
    match err {
        Error::Exception { class, .. } => {
            assert_eq!(class, "Std.Security.Authentication.AuthenticationException");
        }
        other => panic!("unexpected error: {other:?}"),
    }
    server.join().unwrap();
}

#[test]
fn an_untrusted_certificate_fails_authentication() {
    let state = TlsState::default();
    let (server, port) = self_signed_server();
    let err = tls::connect(&state, "localhost".into(), port as i64, 5000).unwrap_err();
    match err {
        Error::Exception { class, message } => {
            assert_eq!(class, "Std.Security.Authentication.AuthenticationException");
            assert!(
                message.starts_with("The remote certificate is invalid"),
                "{message}"
            );
        }
        other => panic!("unexpected error: {other:?}"),
    }
    server.join().unwrap();
}

#[test]
fn refused_connection_reports_winsock_code_and_message() {
    let state = TlsState::default();
    let (l, port) = listener();
    drop(l);
    let rc = tls::connect(&state, "127.0.0.1".into(), port as i64, 0).unwrap();
    assert_eq!(rc, -(code::CONNECTION_REFUSED as i64));
    let message = take_last_error();
    assert!(!message.is_empty(), "expected non-empty last error message");
    assert_eq!(state.count(), 0);
}

#[test]
fn bad_arguments_and_unknown_handles() {
    let state = TlsState::default();
    let err = tls::connect(&state, "127.0.0.1".into(), -1, 0).unwrap_err();
    assert!(matches!(
        err,
        Error::Exception {
            class: "Std.ArgumentOutOfRangeException",
            ..
        }
    ));

    let err = tls::connect(&state, "not a host name".into(), 443, 0).unwrap_err();
    assert!(matches!(
        err,
        Error::Exception {
            class: "Std.ArgumentException",
            ..
        }
    ));

    let err = tls::read(&state, 999_999, 4).unwrap_err();
    assert!(matches!(
        err,
        Error::Exception {
            class: "Std.Net.Sockets.SocketClosedException",
            ..
        }
    ));

    let err = tls::read(&state, 999_999, -1).unwrap_err();
    assert!(matches!(
        err,
        Error::Exception {
            class: "Std.ArgumentOutOfRangeException",
            ..
        }
    ));

    let err = tls::write(&state, 999_999, b"x").unwrap_err();
    assert!(matches!(
        err,
        Error::Exception {
            class: "Std.Net.Sockets.SocketClosedException",
            ..
        }
    ));

    let err = tls::set_read_timeout(&state, 999_999, 10).unwrap_err();
    assert!(matches!(
        err,
        Error::Exception {
            class: "Std.Net.Sockets.SocketClosedException",
            ..
        }
    ));

    let err = tls::set_write_timeout(&state, 999_999, 10).unwrap_err();
    assert!(matches!(
        err,
        Error::Exception {
            class: "Std.Net.Sockets.SocketClosedException",
            ..
        }
    ));

    tls::close(&state, 999_999);
    assert_eq!(state.count(), 0);
}

#[test]
#[ignore = "requires outbound network on :443"]
fn real_https_handshake_and_get_round_trip() {
    let state = TlsState::default();
    let slot = tls::connect(&state, "example.com".into(), 443, 5000).unwrap();
    assert!(slot > 0, "expected positive slot id, got {slot}");
    let request = b"GET / HTTP/1.0\r\nHost: example.com\r\nConnection: close\r\n\r\n";
    tls::write(&state, slot, request).unwrap();
    let head = tls::read(&state, slot, 64).unwrap();
    assert!(head.starts_with(b"HTTP/"), "{head:?}");
    tls::close(&state, slot);
    assert_eq!(state.count(), 0);
}
