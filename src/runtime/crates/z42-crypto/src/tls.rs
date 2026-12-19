//! Per-VM TLS session table and blocking rustls client operations.
use crate::error::{
    closed, encode_connect_socket_error, handshake_error, out_of_range, record_host_not_found,
    record_socket_error, stream_error,
};
use parking_lot::Mutex;
use rustls::pki_types::ServerName;
use rustls::{ClientConfig, ClientConnection, StreamOwned};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{Shutdown, SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use z42_rs::module as sdk;

pub(crate) struct TlsSlot {
    stream: Mutex<StreamOwned<ClientConnection, TcpStream>>,
    sock: TcpStream,
}

pub(crate) struct TlsState {
    next_id: AtomicU64,
    slots: Mutex<HashMap<u64, Arc<TlsSlot>>>,
    pub(crate) codecs: crate::codec::TlsCodecRegistry,
}

impl Default for TlsState {
    fn default() -> Self {
        Self {
            next_id: AtomicU64::new(1),
            slots: Mutex::new(HashMap::new()),
            codecs: crate::codec::TlsCodecRegistry::default(),
        }
    }
}

impl Drop for TlsState {
    fn drop(&mut self) {
        let slots = std::mem::take(self.slots.get_mut());
        for (_, slot) in slots {
            let _ = slot.sock.shutdown(Shutdown::Both);
        }
    }
}

impl TlsState {
    fn insert(&self, slot: Arc<TlsSlot>) -> u64 {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        self.slots.lock().insert(id, slot);
        id
    }

    fn get(&self, slot_arg: i64) -> sdk::Result<(u64, Arc<TlsSlot>)> {
        let id = u64::try_from(slot_arg).map_err(|_| closed())?;
        let slot = self.slots.lock().get(&id).cloned().ok_or_else(closed)?;
        Ok((id, slot))
    }

    fn still_open(&self, id: u64) -> sdk::Result<()> {
        if self.slots.lock().contains_key(&id) {
            Ok(())
        } else {
            Err(closed())
        }
    }

    fn take(&self, slot_arg: i64) -> Option<Arc<TlsSlot>> {
        let id = u64::try_from(slot_arg).ok()?;
        self.slots.lock().remove(&id)
    }

    #[cfg(test)]
    pub(crate) fn count(&self) -> usize {
        self.slots.lock().len()
    }
}

fn timeout(millis: i64) -> Option<Duration> {
    (millis > 0).then(|| Duration::from_millis(millis as u64))
}

pub(crate) fn default_client_config() -> sdk::Result<Arc<ClientConfig>> {
    static CONFIG: OnceLock<Arc<ClientConfig>> = OnceLock::new();
    if let Some(config) = CONFIG.get() {
        return Ok(config.clone());
    }
    let mut roots = rustls::RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| sdk::Error::new("Std.Exception", format!("tls config: {e}")))?
        .with_root_certificates(roots)
        .with_no_client_auth();
    Ok(CONFIG.get_or_init(|| Arc::new(config)).clone())
}

fn client_config() -> sdk::Result<Arc<ClientConfig>> {
    default_client_config()
}

fn resolve(host: &str, port: u16) -> Result<Vec<SocketAddr>, i32> {
    match (host, port).to_socket_addrs() {
        Ok(it) => {
            let addrs: Vec<_> = it.collect();
            if addrs.is_empty() {
                Err(record_host_not_found(host, None))
            } else {
                Ok(addrs)
            }
        }
        Err(e) => Err(record_host_not_found(host, Some(&e))),
    }
}

/// Returns `>= 1` slot id on success, or `< 0` encoded Winsock error code on TCP/DNS
/// `SocketException` (with message in thread-local last error).
/// TLS handshake, argument, and transport EOF/timeout failures return `Err(sdk::Error)`.
pub(crate) fn connect(
    state: &TlsState,
    host: String,
    port: i64,
    timeout_ms: i64,
) -> sdk::Result<i64> {
    let port = u16::try_from(port).map_err(|_| out_of_range("port"))?;
    let limit = timeout(timeout_ms);
    let name = ServerName::try_from(host.clone()).map_err(|_| {
        sdk::Error::new(
            "Std.ArgumentException",
            format!("The target host name is not valid for TLS: '{host}'. (Parameter 'host')"),
        )
    })?;
    let conn = ClientConnection::new(client_config()?, name)
        .map_err(|e| sdk::Error::new("Std.Exception", format!("tls client init: {e}")))?;

    let addrs = match resolve(&host, port) {
        Ok(addrs) => addrs,
        Err(err_code) => return Ok(encode_connect_socket_error(err_code)),
    };

    let mut last_err = None;
    let mut tcp = None;
    for addr in &addrs {
        let res = match limit {
            Some(d) => TcpStream::connect_timeout(addr, d),
            None => TcpStream::connect(addr),
        };
        match res {
            Ok(s) => {
                tcp = Some(s);
                break;
            }
            Err(e) => last_err = Some(record_socket_error(&e, Some(addr))),
        }
    }
    let Some(tcp) = tcp else {
        let code = last_err.unwrap_or(crate::error::code::SOCKET_ERROR);
        return Ok(encode_connect_socket_error(code));
    };

    if limit.is_some() {
        let _ = tcp.set_read_timeout(limit);
        let _ = tcp.set_write_timeout(limit);
    }
    let mut stream = StreamOwned::new(conn, tcp);
    stream
        .conn
        .complete_io(&mut stream.sock)
        .map_err(|e| handshake_error(&e))?;
    if limit.is_some() {
        let _ = stream.sock.set_read_timeout(None);
        let _ = stream.sock.set_write_timeout(None);
    }
    let sock = match stream.sock.try_clone() {
        Ok(s) => s,
        Err(e) => {
            let err_code = record_socket_error(&e, None);
            return Ok(encode_connect_socket_error(err_code));
        }
    };
    let id = state.insert(Arc::new(TlsSlot {
        stream: Mutex::new(stream),
        sock,
    }));
    Ok(id as i64)
}

pub(crate) fn read(state: &TlsState, slot_arg: i64, count: i64) -> sdk::Result<Vec<u8>> {
    let n = usize::try_from(count).map_err(|_| out_of_range("count"))?;
    let (id, slot) = state.get(slot_arg)?;
    if n == 0 {
        return Ok(Vec::new());
    }
    let mut tmp = vec![0u8; n];
    let result = match slot.stream.lock().read(&mut tmp) {
        Ok(got) => {
            tmp.truncate(got);
            Ok(tmp)
        }
        // Peer closed without TLS close_notify: treat as EOF (matches .NET SslStream).
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => Ok(Vec::new()),
        Err(e) => Err(e),
    };
    state.still_open(id)?;
    result.map_err(|e| stream_error(&e, "read"))
}

pub(crate) fn write(state: &TlsState, slot_arg: i64, data: &[u8]) -> sdk::Result<()> {
    let (id, slot) = state.get(slot_arg)?;
    if data.is_empty() {
        return Ok(());
    }
    let result = {
        let mut stream = slot.stream.lock();
        stream.write_all(data).and_then(|_| stream.flush())
    };
    state.still_open(id)?;
    result.map_err(|e| stream_error(&e, "write"))
}

pub(crate) fn close(state: &TlsState, slot_arg: i64) {
    if let Some(slot) = state.take(slot_arg) {
        let _ = slot.sock.shutdown(Shutdown::Both);
    }
}

/// Returns `0` on success, or Winsock error code (`> 0`, or `-1`) on OS failure
/// (message stored in thread-local last error).
pub(crate) fn set_read_timeout(state: &TlsState, slot_arg: i64, millis: i64) -> sdk::Result<i64> {
    let (_, slot) = state.get(slot_arg)?;
    match slot.sock.set_read_timeout(timeout(millis)) {
        Ok(()) => Ok(0),
        Err(e) => Ok(record_socket_error(&e, None) as i64),
    }
}

pub(crate) fn set_write_timeout(state: &TlsState, slot_arg: i64, millis: i64) -> sdk::Result<i64> {
    let (_, slot) = state.get(slot_arg)?;
    match slot.sock.set_write_timeout(timeout(millis)) {
        Ok(()) => Ok(0),
        Err(e) => Ok(record_socket_error(&e, None) as i64),
    }
}
