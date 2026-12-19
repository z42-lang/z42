//! Sans-I/O `rustls` client and server session codecs for reactor-driven async TLS.
//!
//! Unlike [`crate::tls`], which wraps a blocking `std::net::TcpStream`, a `TlsCodecSlot`
//! performs pure in-memory TLS record framing, handshake validation, and AEAD encryption /
//! decryption. Socket I/O is driven by `z42.net` (`TlsStream` / `TlsListener`) over
//! non-blocking `NetworkStream` + `IoReactor`, parking zero OS threads.

use crate::error::{closed, out_of_range, stream_error};
use parking_lot::Mutex;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{
    CertificateDer, PrivateKeyDer, PrivatePkcs1KeyDer, PrivatePkcs8KeyDer, PrivateSec1KeyDer,
    ServerName,
};
use rustls::{ClientConfig, ClientConnection, Connection, RootCertStore, ServerConfig, ServerConnection};
use std::collections::HashMap;
use std::io::{self, Cursor, Read, Write};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use z42_rs::module as sdk;

pub(crate) const STATE_HANDSHAKING: i64 = 1;
pub(crate) const STATE_WANTS_READ: i64 = 2;
pub(crate) const STATE_WANTS_WRITE: i64 = 4;
pub(crate) const STATE_PEER_EOF: i64 = 8;

const MAX_CONFIG_CACHE_ENTRIES: usize = 8;

struct CodecInner {
    conn: Connection,
    plaintext_avail: usize,
    peer_closed_notify: bool,
    eof_reached: bool,
}

pub(crate) struct TlsCodecSlot {
    inner: Mutex<CodecInner>,
}

pub(crate) struct TlsCodecRegistry {
    next_id: AtomicU64,
    slots: Mutex<HashMap<u64, Arc<TlsCodecSlot>>>,
    client_configs: Mutex<Vec<(Vec<u8>, Arc<ClientConfig>)>>,
    server_configs: Mutex<Vec<((Vec<u8>, Vec<u8>), Arc<ServerConfig>)>>,
}

impl Default for TlsCodecRegistry {
    fn default() -> Self {
        Self {
            next_id: AtomicU64::new(1),
            slots: Mutex::new(HashMap::new()),
            client_configs: Mutex::new(Vec::new()),
            server_configs: Mutex::new(Vec::new()),
        }
    }
}

impl TlsCodecRegistry {
    fn insert(&self, conn: Connection) -> u64 {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let slot = Arc::new(TlsCodecSlot {
            inner: Mutex::new(CodecInner {
                conn,
                plaintext_avail: 0,
                peer_closed_notify: false,
                eof_reached: false,
            }),
        });
        self.slots.lock().insert(id, slot);
        id
    }

    fn get(&self, slot_arg: i64) -> sdk::Result<Arc<TlsCodecSlot>> {
        let id = u64::try_from(slot_arg).map_err(|_| closed())?;
        self.slots.lock().get(&id).cloned().ok_or_else(closed)
    }

    pub(crate) fn remove(&self, slot_arg: i64) {
        if let Ok(id) = u64::try_from(slot_arg) {
            self.slots.lock().remove(&id);
        }
    }

    #[cfg(test)]
    pub(crate) fn count(&self) -> usize {
        self.slots.lock().len()
    }

    fn client_config_for(&self, ca_bytes: &[u8]) -> sdk::Result<Arc<ClientConfig>> {
        if ca_bytes.is_empty() {
            return crate::tls::default_client_config();
        }
        {
            let cache = self.client_configs.lock();
            if let Some((_, cfg)) = cache.iter().find(|(k, _)| k.as_slice() == ca_bytes) {
                return Ok(Arc::clone(cfg));
            }
        }
        let mut roots = RootCertStore::empty();
        roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        for cert in parse_certs(ca_bytes, "caPem")? {
            roots.add(cert).map_err(|e| {
                sdk::Error::new(
                    "Std.ArgumentException",
                    format!("Invalid root certificate: {e}. (Parameter 'caPem')"),
                )
            })?;
        }
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let cfg = ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(|e| sdk::Error::new("Std.Exception", format!("tls client config: {e}")))?
            .with_root_certificates(roots)
            .with_no_client_auth();
        let arc = Arc::new(cfg);
        let mut cache = self.client_configs.lock();
        if let Some((_, existing)) = cache.iter().find(|(k, _)| k.as_slice() == ca_bytes) {
            return Ok(Arc::clone(existing));
        }
        if cache.len() >= MAX_CONFIG_CACHE_ENTRIES {
            cache.remove(0);
        }
        cache.push((ca_bytes.to_vec(), Arc::clone(&arc)));
        Ok(arc)
    }

    fn server_config_for(&self, cert_bytes: &[u8], key_bytes: &[u8]) -> sdk::Result<Arc<ServerConfig>> {
        if cert_bytes.is_empty() {
            return Err(sdk::Error::new(
                "Std.ArgumentException",
                "Server certificate must not be empty. (Parameter 'cert')",
            ));
        }
        if key_bytes.is_empty() {
            return Err(sdk::Error::new(
                "Std.ArgumentException",
                "Server private key must not be empty. (Parameter 'key')",
            ));
        }
        {
            let cache = self.server_configs.lock();
            if let Some((_, cfg)) = cache
                .iter()
                .find(|((c, k), _)| c.as_slice() == cert_bytes && k.as_slice() == key_bytes)
            {
                return Ok(Arc::clone(cfg));
            }
        }
        let certs = parse_certs(cert_bytes, "cert")?;
        let arc = build_server_config(certs, key_bytes)?;
        let mut cache = self.server_configs.lock();
        if let Some((_, existing)) = cache
            .iter()
            .find(|((c, k), _)| c.as_slice() == cert_bytes && k.as_slice() == key_bytes)
        {
            return Ok(Arc::clone(existing));
        }
        if cache.len() >= MAX_CONFIG_CACHE_ENTRIES {
            cache.remove(0);
        }
        cache.push(((cert_bytes.to_vec(), key_bytes.to_vec()), Arc::clone(&arc)));
        Ok(arc)
    }
}

fn contains_pem_marker(bytes: &[u8]) -> bool {
    bytes.windows(b"-----BEGIN".len()).any(|w| w == b"-----BEGIN")
}

fn parse_certs(bytes: &[u8], param: &str) -> sdk::Result<Vec<CertificateDer<'static>>> {
    if contains_pem_marker(bytes) {
        let mut certs = Vec::new();
        for item in CertificateDer::pem_slice_iter(bytes) {
            let cert = item.map_err(|e| {
                sdk::Error::new(
                    "Std.ArgumentException",
                    format!("Invalid PEM certificate: {e}. (Parameter '{param}')"),
                )
            })?;
            certs.push(cert);
        }
        if certs.is_empty() {
            return Err(sdk::Error::new(
                "Std.ArgumentException",
                format!("No certificates found in PEM input. (Parameter '{param}')"),
            ));
        }
        Ok(certs)
    } else {
        Ok(vec![CertificateDer::from(bytes.to_vec())])
    }
}

fn build_server_config(
    certs: Vec<CertificateDer<'static>>,
    key_bytes: &[u8],
) -> sdk::Result<Arc<ServerConfig>> {
    if contains_pem_marker(key_bytes) {
        let key = PrivateKeyDer::from_pem_slice(key_bytes).map_err(|e| {
            sdk::Error::new(
                "Std.ArgumentException",
                format!("Invalid PEM private key: {e}. (Parameter 'key')"),
            )
        })?;
        return make_server_config(certs, key);
    }
    // Raw DER key: try PKCS#8 first (most common, including `tls_test_data/key.der`),
    // then SEC1 EC and PKCS#1 RSA.
    let pkcs8 = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key_bytes.to_vec()));
    if let Ok(cfg) = make_server_config(certs.clone(), pkcs8) {
        return Ok(cfg);
    }
    let sec1 = PrivateKeyDer::Sec1(PrivateSec1KeyDer::from(key_bytes.to_vec()));
    if let Ok(cfg) = make_server_config(certs.clone(), sec1) {
        return Ok(cfg);
    }
    let pkcs1 = PrivateKeyDer::Pkcs1(PrivatePkcs1KeyDer::from(key_bytes.to_vec()));
    make_server_config(certs, pkcs1)
}

fn make_server_config(
    certs: Vec<CertificateDer<'static>>,
    key: PrivateKeyDer<'static>,
) -> sdk::Result<Arc<ServerConfig>> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let cfg = ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| sdk::Error::new("Std.Exception", format!("tls server config: {e}")))?
        .with_no_client_auth()
        .with_single_cert(certs, key)
        .map_err(|e| {
            sdk::Error::new(
                "Std.ArgumentException",
                format!("Invalid server certificate or private key: {e}."),
            )
        })?;
    Ok(Arc::new(cfg))
}

fn check_slice(data: &[u8], offset: i64, count: i64) -> sdk::Result<&[u8]> {
    let off = usize::try_from(offset).map_err(|_| out_of_range("offset"))?;
    let n = usize::try_from(count).map_err(|_| out_of_range("count"))?;
    if off > data.len() || n > data.len() - off {
        return Err(out_of_range("count"));
    }
    Ok(&data[off..off + n])
}

fn map_tls_error(tls: &rustls::Error, handshaking: bool) -> sdk::Error {
    if handshaking {
        let message = match tls {
            rustls::Error::InvalidCertificate(_) | rustls::Error::NoCertificatesPresented => {
                format!(
                    "The remote certificate is invalid according to the validation procedure: {tls}."
                )
            }
            other => format!("Authentication failed: {other}."),
        };
        sdk::Error::new(
            "Std.Security.Authentication.AuthenticationException",
            message,
        )
    } else {
        sdk::Error::new(
            "Std.IO.IOException",
            format!("Unable to read data from the transport connection: {tls}."),
        )
    }
}

pub(crate) fn client_new(
    reg: &TlsCodecRegistry,
    host: &str,
    ca_pem_or_der: &[u8],
) -> sdk::Result<i64> {
    let name = ServerName::try_from(host.to_owned()).map_err(|_| {
        sdk::Error::new(
            "Std.ArgumentException",
            format!("The target host name is not valid for TLS: '{host}'. (Parameter 'host')"),
        )
    })?;
    let config = reg.client_config_for(ca_pem_or_der)?;
    let conn = ClientConnection::new(config, name)
        .map_err(|e| sdk::Error::new("Std.Exception", format!("tls client init: {e}")))?;
    Ok(reg.insert(Connection::Client(conn)) as i64)
}

pub(crate) fn server_new(
    reg: &TlsCodecRegistry,
    cert_bytes: &[u8],
    key_bytes: &[u8],
) -> sdk::Result<i64> {
    let config = reg.server_config_for(cert_bytes, key_bytes)?;
    let conn = ServerConnection::new(config)
        .map_err(|e| sdk::Error::new("Std.Exception", format!("tls server init: {e}")))?;
    Ok(reg.insert(Connection::Server(conn)) as i64)
}

pub(crate) fn feed_cipher(
    reg: &TlsCodecRegistry,
    slot_arg: i64,
    data: &[u8],
    offset: i64,
    count: i64,
) -> sdk::Result<i64> {
    let slice = check_slice(data, offset, count)?;
    let slot = reg.get(slot_arg)?;
    if slice.is_empty() {
        return Ok(0);
    }
    let mut guard = slot.inner.lock();
    let mut consumed = 0usize;
    while consumed < slice.len() {
        let mut cursor = Cursor::new(&slice[consumed..]);
        let read_n = guard
            .conn
            .read_tls(&mut cursor)
            .map_err(|e| stream_error(&e, "read"))?;
        if read_n == 0 {
            break;
        }
        consumed += read_n;
        let handshaking = guard.conn.is_handshaking();
        match guard.conn.process_new_packets() {
            Ok(io_state) => {
                guard.plaintext_avail = io_state.plaintext_bytes_to_read();
                if io_state.peer_has_closed() {
                    guard.peer_closed_notify = true;
                    if guard.plaintext_avail == 0 {
                        guard.eof_reached = true;
                    }
                }
            }
            Err(tls_err) => {
                return Err(map_tls_error(&tls_err, handshaking));
            }
        }
    }
    Ok(consumed as i64)
}

pub(crate) fn pull_cipher(
    reg: &TlsCodecRegistry,
    slot_arg: i64,
    max_bytes: i64,
) -> sdk::Result<Vec<u8>> {
    let cap = usize::try_from(max_bytes).map_err(|_| out_of_range("maxBytes"))?;
    let slot = reg.get(slot_arg)?;
    if cap == 0 {
        return Ok(Vec::new());
    }
    let mut guard = slot.inner.lock();
    if !guard.conn.wants_write() {
        return Ok(Vec::new());
    }
    let limit = cap.min(65536);
    let mut out = Vec::with_capacity(limit.min(16384));
    while guard.conn.wants_write() && out.len() < limit {
        let wrote = guard
            .conn
            .write_tls(&mut out)
            .map_err(|e| stream_error(&e, "write"))?;
        if wrote == 0 {
            break;
        }
    }
    Ok(out)
}

pub(crate) fn write_plain(
    reg: &TlsCodecRegistry,
    slot_arg: i64,
    data: &[u8],
    offset: i64,
    count: i64,
) -> sdk::Result<i64> {
    let slice = check_slice(data, offset, count)?;
    let slot = reg.get(slot_arg)?;
    if slice.is_empty() {
        return Ok(0);
    }
    let mut guard = slot.inner.lock();
    guard
        .conn
        .writer()
        .write_all(slice)
        .map_err(|e| stream_error(&e, "write"))?;
    Ok(slice.len() as i64)
}

pub(crate) fn read_plain(
    reg: &TlsCodecRegistry,
    slot_arg: i64,
    max_bytes: i64,
) -> sdk::Result<Vec<u8>> {
    let max_n = usize::try_from(max_bytes).map_err(|_| out_of_range("maxBytes"))?;
    let slot = reg.get(slot_arg)?;
    if max_n == 0 {
        return Ok(Vec::new());
    }
    let mut guard = slot.inner.lock();
    if guard.plaintext_avail == 0 {
        if guard.peer_closed_notify {
            guard.eof_reached = true;
        }
        return Ok(Vec::new());
    }
    let to_read = guard.plaintext_avail.min(max_n);
    let mut buf = vec![0u8; to_read];
    match guard.conn.reader().read(&mut buf) {
        Ok(0) => {
            guard.plaintext_avail = 0;
            guard.eof_reached = true;
            Ok(Vec::new())
        }
        Ok(got) => {
            buf.truncate(got);
            guard.plaintext_avail = guard.plaintext_avail.saturating_sub(got);
            if guard.plaintext_avail == 0 && guard.peer_closed_notify {
                guard.eof_reached = true;
            }
            Ok(buf)
        }
        Err(ref e) if e.kind() == io::ErrorKind::WouldBlock => {
            guard.plaintext_avail = 0;
            Ok(Vec::new())
        }
        Err(ref e) if e.kind() == io::ErrorKind::UnexpectedEof => {
            guard.plaintext_avail = 0;
            guard.eof_reached = true;
            Ok(Vec::new())
        }
        Err(e) => Err(stream_error(&e, "read")),
    }
}

pub(crate) fn state_bits(reg: &TlsCodecRegistry, slot_arg: i64) -> sdk::Result<i64> {
    let slot = reg.get(slot_arg)?;
    let guard = slot.inner.lock();
    let mut bits = 0i64;
    if guard.conn.is_handshaking() {
        bits |= STATE_HANDSHAKING;
    }
    if guard.conn.wants_read() {
        bits |= STATE_WANTS_READ;
    }
    if guard.conn.wants_write() {
        bits |= STATE_WANTS_WRITE;
    }
    if guard.eof_reached || (guard.peer_closed_notify && guard.plaintext_avail == 0) {
        bits |= STATE_PEER_EOF;
    }
    Ok(bits)
}

pub(crate) fn send_close_notify(reg: &TlsCodecRegistry, slot_arg: i64) -> sdk::Result<()> {
    let slot = reg.get(slot_arg)?;
    slot.inner.lock().conn.send_close_notify();
    Ok(())
}
