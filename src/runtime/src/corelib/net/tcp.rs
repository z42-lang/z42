//! `Std.Net.Sockets` TCP builtins (builtin ABI v2): `TcpSocketNative` in z42.core,
//! used by z42.net's `TcpClient` / `TcpListener` / `NetworkStream`.
//!
//! Handles are registry slot ids (`tcp::TcpState.sockets` / `listeners`). Both blocking
//! sync builtins and non-blocking reactor-backed async builtins share the same
//! `TcpSocketSlot` / `ListenerSlot` handles so full-duplex I/O and immediate close
//! notification work uniformly across sync and async callers.

use std::io;
use std::net::{IpAddr, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::Arc;

use parking_lot::Mutex;

use super::error::{check_port, check_ttl, closed, out_of_range, resolve, slot_id, socket_error, timeout};
use super::listener::{accept_wait, AcceptWait, ListenerSlot};
use crate::exec::builtin_abi::BuiltinError;
use crate::tasks::io_reactor::{IoReactor, IoRegistration};
use crate::pal::io::{tcp_stream_handle, Interest};
use crate::vm::VmContext;

pub(crate) struct TcpSocketSlot {
    // Declared BEFORE `stream` so Drop deregisters from the OS poller before closing the fd.
    io_reg: Mutex<Option<Arc<IoRegistration>>>,
    stream: TcpStream,
    nonblocking: AtomicBool,
    closed: AtomicBool,
    read_timeout_ms: AtomicI64,
    write_timeout_ms: AtomicI64,
}

impl TcpSocketSlot {
    fn new(stream: TcpStream, nonblocking: bool) -> Arc<Self> {
        Arc::new(Self {
            io_reg: Mutex::new(None),
            stream,
            nonblocking: AtomicBool::new(nonblocking),
            closed: AtomicBool::new(false),
            read_timeout_ms: AtomicI64::new(0),
            write_timeout_ms: AtomicI64::new(0),
        })
    }

    #[inline]
    fn stream(&self) -> &TcpStream {
        &self.stream
    }

    #[inline]
    fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }

    fn ensure_nonblocking(&self, nb: bool) -> io::Result<()> {
        if self.nonblocking.load(Ordering::Acquire) != nb {
            self.stream.set_nonblocking(nb)?;
            self.nonblocking.store(nb, Ordering::Release);
        }
        Ok(())
    }

    fn registration(&self, reactor: &IoReactor) -> io::Result<Option<Arc<IoRegistration>>> {
        if self.is_closed() {
            return Ok(None);
        }
        let mut guard = self.io_reg.lock();
        if self.is_closed() {
            return Ok(None);
        }
        if let Some(reg) = guard.as_ref() {
            return Ok(Some(Arc::clone(reg)));
        }
        let reg = reactor.register(tcp_stream_handle(&self.stream))?;
        *guard = Some(Arc::clone(&reg));
        Ok(Some(reg))
    }

    fn close(&self) {
        self.closed.store(true, Ordering::Release);
        if let Some(reg) = self.io_reg.lock().take() {
            reg.close();
        }
        let _ = self.stream.shutdown(std::net::Shutdown::Both);
    }
}

#[derive(Default)]
pub(crate) struct TcpState {
    sockets: crate::corelib::resource_registry::ResourceRegistry<Arc<TcpSocketSlot>>,
    listeners: crate::corelib::resource_registry::ResourceRegistry<ListenerSlot>,
}

pub(super) fn state(ctx: &VmContext) -> Result<&TcpState, BuiltinError> {
    crate::corelib::resource_registry::state(ctx)
}

/// Connect to the first address of `addrs` that accepts (as `TcpStream::connect` does),
/// bounded by `limit` per address. The error is the last address's, with its endpoint.
fn connect_any(addrs: &[SocketAddr], limit: Option<std::time::Duration>) -> Result<TcpStream, BuiltinError> {
    #[cfg(test)]
    super::network_tests::wait_at_connect();
    let mut last = None;
    for addr in addrs {
        let r = match limit {
            Some(d) => TcpStream::connect_timeout(addr, d),
            None => TcpStream::connect(addr),
        };
        match r {
            Ok(s) => return Ok(s),
            Err(e) => last = Some(socket_error(&e, Some(addr))),
        }
    }
    Err(last.unwrap_or_else(|| BuiltinError::Internal("connect: no address to try".into())))
}

/// Start a non-blocking TCP connect to `addr` without blocking the calling thread.
fn connect_nonblocking(addr: SocketAddr) -> Result<TcpStream, BuiltinError> {
    let domain = if addr.is_ipv4() { socket2::Domain::IPV4 } else { socket2::Domain::IPV6 };
    let sock = socket2::Socket::new(domain, socket2::Type::STREAM, Some(socket2::Protocol::TCP))
        .map_err(|e| socket_error(&e, Some(&addr)))?;
    sock.set_nonblocking(true)
        .map_err(|e| socket_error(&e, Some(&addr)))?;
    match sock.connect(&addr.into()) {
        Ok(()) => Ok(sock.into()),
        Err(ref e) if is_connect_in_progress(e) => Ok(sock.into()),
        Err(e) => Err(socket_error(&e, Some(&addr))),
    }
}

pub(super) fn connect_status(
    mut take_error: impl FnMut() -> io::Result<Option<io::Error>>,
    probe: impl FnOnce() -> io::Result<bool>,
) -> io::Result<bool> {
    if let Some(error) = take_error()? {
        return Err(error);
    }
    probe().map_err(|probe_error| {
        // A connect failure can arrive after the initial SO_ERROR read. A failed
        // peer query may then describe the probe rather than the connection.
        take_error().ok().flatten().unwrap_or(probe_error)
    })
}

fn is_connect_in_progress(err: &io::Error) -> bool {
    if err.kind() == io::ErrorKind::WouldBlock {
        return true;
    }
    // EINPROGRESS (115 Linux / 36 macOS / 36 BSD) and WSAEWOULDBLOCK (10035) / WSAEINPROGRESS (10036)
    matches!(err.raw_os_error(), Some(115 | 36 | 10035 | 10036))
}

/// Bind + listen on `addr`. `reuse_addr` sets `SO_REUSEADDR` before the bind (POSIX wants
/// it pre-bind); without it this is std's `TcpListener::bind` (which itself sets the
/// option on Unix, not on Windows).
fn listen_on(addr: SocketAddr, reuse_addr: bool) -> io::Result<TcpListener> {
    if !reuse_addr {
        return TcpListener::bind(addr);
    }
    let domain = if addr.is_ipv4() { socket2::Domain::IPV4 } else { socket2::Domain::IPV6 };
    let sock = socket2::Socket::new(domain, socket2::Type::STREAM, None)?;
    sock.set_reuse_address(true)?;
    sock.bind(&addr.into())?;
    sock.listen(128)?;
    Ok(sock.into())
}

fn socket_slot(ctx: &VmContext, slot: i64) -> Result<Arc<TcpSocketSlot>, BuiltinError> {
    state(ctx)?.sockets.get_cloned(slot_id(slot)?).ok_or_else(closed)
}

fn listener(ctx: &VmContext, slot: i64) -> Result<ListenerSlot, BuiltinError> {
    state(ctx)?.listeners.get_cloned(slot_id(slot)?).ok_or_else(closed)
}

/// After a parked read / write: a close that happened meanwhile wins over whatever the
/// woken system call returned (the close's `shutdown` is what woke it).
fn still_open(ctx: &VmContext, id: u64) -> Result<(), BuiltinError> {
    if state(ctx)?.sockets.contains(id) { Ok(()) } else { Err(closed()) }
}

fn parse_interest(mask: i64) -> Result<Interest, BuiltinError> {
    let mut out = Interest::EMPTY;
    if (mask & 1) != 0 {
        out = out.union(Interest::READABLE);
    }
    if (mask & 2) != 0 {
        out = out.union(Interest::WRITABLE);
    }
    if out.is_empty() {
        return Err(BuiltinError::ArgumentOutOfRange(
            "interest must include readable (1) and/or writable (2)".into(),
        ));
    }
    Ok(out)
}

fn module_arc(ctx: &VmContext) -> Result<Arc<crate::metadata::Module>, BuiltinError> {
    ctx.core()
        .runtime()
        .module
        .as_ref()
        .cloned()
        .ok_or_else(|| BuiltinError::Internal("TcpSocketNative: VmCore.module is None".into()))
}

#[z42_rs::builtins]
pub(crate) mod typed {
    use super::*;
    use crate::corelib::io::buffer::{
        byte_array, check_buffer_range, read_byte_range, read_into_byte_range, with_byte_range,
        write_byte_range,
    };
    use crate::exec::builtin_abi::{Blocking, Then};
    use crate::object::Value;
    use std::io::{Read, Write};

    /// `Connect(host, port, timeoutMs) -> slot`; `timeoutMs <= 0` = no limit.
    #[builtin(name = "__tcp_connect")]
    pub(crate) fn tcp_connect(host: String, port: i64, timeout_ms: i64) -> Result<Then<i64>, BuiltinError> {
        let port = check_port(port)?;
        let limit = timeout(timeout_ms);
        Ok(Blocking::new(move || connect_any(&resolve(&host, port)?, limit))
            .then(|ctx: &VmContext, s: TcpStream| {
                Ok(state(ctx)?.sockets.insert_new(TcpSocketSlot::new(s, false)) as i64)
            }))
    }

    /// Non-blocking connect start: numeric IP fast-paths without thread parking;
    /// hostnames resolve on a parked call, then initiate non-blocking `connect()`.
    #[builtin(name = "__tcp_connect_start")]
    pub(crate) fn tcp_connect_start(host: String, port: i64) -> Result<Then<i64>, BuiltinError> {
        let port = check_port(port)?;
        let start = if let Ok(ip) = host.parse::<IpAddr>() {
            Blocking::ready(connect_nonblocking(SocketAddr::new(ip, port))?)
        } else {
            Blocking::new(move || {
                let addrs = resolve(&host, port)?;
                let mut last = None;
                for addr in addrs {
                    match connect_nonblocking(addr) {
                        Ok(s) => return Ok(s),
                        Err(e) => last = Some(e),
                    }
                }
                Err(last.unwrap_or_else(|| BuiltinError::Internal("connect: no address to try".into())))
            })
        };
        Ok(start.then(|ctx: &VmContext, s: TcpStream| {
            Ok(state(ctx)?.sockets.insert_new(TcpSocketSlot::new(s, true)) as i64)
        }))
    }

    /// Check completion of a non-blocking connect initiated by `__tcp_connect_start`.
    /// Returns `1` when connected, `0` if still in progress, or throws `SocketException`.
    #[builtin(name = "__tcp_connect_finish")]
    pub(crate) fn tcp_connect_finish(ctx: &VmContext, slot: i64) -> Result<i64, BuiltinError> {
        let s = socket_slot(ctx, slot)?;
        if s.is_closed() {
            return Err(closed());
        }
        connect_status(|| s.stream().take_error(), || crate::pal::io::tcp_is_connected(s.stream()))
            .map(i64::from)
            .map_err(|e| socket_error(&e, None))
    }

    /// `Listen(host, port, reuseAddress) -> listener slot` (port 0 = the OS picks).
    #[builtin(name = "__tcp_listen")]
    pub(crate) fn tcp_listen(host: String, port: i64, reuse_addr: bool) -> Result<Then<i64>, BuiltinError> {
        let port = check_port(port)?;
        let listen = if let Ok(ip) = host.parse::<IpAddr>() {
            let l = listen_on(SocketAddr::new(ip, port), reuse_addr)
                .map_err(|e| socket_error(&e, None))?;
            Blocking::ready(l)
        } else {
            Blocking::new(move || {
                let addr = resolve(&host, port)?[0];
                listen_on(addr, reuse_addr).map_err(|e| socket_error(&e, None))
            })
        };
        Ok(listen.then(|ctx: &VmContext, l: TcpListener| {
            Ok(state(ctx)?.listeners.insert_new(ListenerSlot::new(l)) as i64)
        }))
    }

    /// The port a listener is bound to.
    #[builtin(name = "__tcp_listener_port")]
    pub(crate) fn tcp_listener_port(ctx: &VmContext, slot: i64) -> Result<i64, BuiltinError> {
        let l = listener(ctx, slot)?;
        l.listener().local_addr().map(|a| a.port() as i64).map_err(|e| socket_error(&e, None))
    }

    /// Canonical `addr:port` / `[addr]:port` local endpoint of a connected TCP socket.
    #[builtin(name = "__tcp_local_addr")]
    pub(crate) fn tcp_local_addr(ctx: &VmContext, slot: i64) -> Result<String, BuiltinError> {
        socket_slot(ctx, slot)?
            .stream()
            .local_addr()
            .map(|a| a.to_string())
            .map_err(|e| socket_error(&e, None))
    }

    /// Canonical `addr:port` / `[addr]:port` remote endpoint of a connected TCP socket.
    #[builtin(name = "__tcp_peer_addr")]
    pub(crate) fn tcp_peer_addr(ctx: &VmContext, slot: i64) -> Result<String, BuiltinError> {
        socket_slot(ctx, slot)?
            .stream()
            .peer_addr()
            .map(|a| a.to_string())
            .map_err(|e| socket_error(&e, None))
    }

    /// `Accept(listener) -> slot`. Event-driven wait via [`IoReactor`]; close wakes immediately.
    #[builtin(name = "__tcp_accept")]
    pub(crate) fn tcp_accept(ctx: &VmContext, slot: i64) -> Result<Then<i64>, BuiltinError> {
        let l = listener(ctx, slot)?;
        let reactor = Arc::clone(&ctx.core().exec().io_reactor);
        Ok(Blocking::new(move || match accept_wait(&l, &reactor) {
            Ok((s, _peer)) => Ok(s),
            Err(AcceptWait::Closed) => Err(closed()),
            Err(AcceptWait::Io(e)) => Err(socket_error(&e, None)),
        }).then(|ctx: &VmContext, s: TcpStream| {
            Ok(state(ctx)?.sockets.insert_new(TcpSocketSlot::new(s, false)) as i64)
        }))
    }

    /// Non-blocking accept: returns new non-blocking socket slot `> 0`, or `-1` on `WouldBlock`.
    #[builtin(name = "__tcp_listener_try_accept")]
    pub(crate) fn tcp_listener_try_accept(ctx: &VmContext, slot: i64) -> Result<i64, BuiltinError> {
        let l = listener(ctx, slot)?;
        if l.is_closed() {
            return Err(closed());
        }
        l.ensure_nonblocking().map_err(|e| socket_error(&e, None))?;
        match l.listener().accept() {
            Ok((stream, _peer)) => {
                stream.set_nonblocking(true).map_err(|e| socket_error(&e, None))?;
                Ok(state(ctx)?.sockets.insert_new(TcpSocketSlot::new(stream, true)) as i64)
            }
            Err(ref e) if e.kind() == io::ErrorKind::WouldBlock => Ok(-1),
            Err(_) if l.is_closed() => Err(closed()),
            Err(e) => Err(socket_error(&e, None)),
        }
    }

    /// Suspend the current async task until the listener is readable (`1`) or closed (`0`).
    #[builtin(name = "__tcp_listener_wait_readable")]
    pub(crate) fn tcp_listener_wait_readable(ctx: &VmContext, slot: i64) -> Result<i64, BuiltinError> {
        #[cfg(feature = "interp")]
        {
            let l = listener(ctx, slot)?;
            if l.is_closed() {
                return Ok(0);
            }
            l.ensure_nonblocking().map_err(|e| socket_error(&e, None))?;
            let reactor = &ctx.core().exec().io_reactor;
            let Some(reg) = l.registration(reactor).map_err(|e| socket_error(&e, None))? else {
                return Ok(0);
            };
            let module = module_arc(ctx)?;
            let code = ctx.core().exec().task_runtime.wait_io(
                ctx,
                &module,
                &reg,
                Interest::READABLE,
                0,
            )?;
            Ok(code as i64)
        }
        #[cfg(not(feature = "interp"))]
        {
            let _ = (ctx, slot);
            Err(super::error::unsupported())
        }
    }

    /// `Read(slot, buffer, offset, count) -> n` (0 = the peer closed).
    #[builtin(name = "__tcp_read")]
    pub(crate) fn tcp_read(ctx: &VmContext, slot: i64, buffer: Value, offset: i64, count: i64) -> Result<Then<i64>, BuiltinError> {
        let arr = byte_array(&buffer, "buffer")?;
        let (off, n) = check_buffer_range(offset, count, arr.borrow().len())?;
        let id = slot_id(slot)?;
        let s = socket_slot(ctx, slot)?;
        let read = if n == 0 {
            Blocking::ready(Ok(Vec::new()))
        } else {
            Blocking::new(move || {
                s.ensure_nonblocking(false).map_err(|e| socket_error(&e, None))?;
                let mut tmp = vec![0u8; n];
                Ok(s.stream().read(&mut tmp).map(|got| { tmp.truncate(got); tmp }))
            })
        };
        Ok(read.then(move |ctx: &VmContext, r: io::Result<Vec<u8>>| {
            still_open(ctx, id)?;
            let bytes = r.map_err(|e| socket_error(&e, None))?;
            write_byte_range(&arr.borrow(), off, &bytes);
            Ok(bytes.len() as i64)
        }))
    }

    /// Non-blocking read: returns bytes read (`0` = EOF), or `-1` on `WouldBlock`.
    #[builtin(name = "__tcp_try_read")]
    pub(crate) fn tcp_try_read(
        ctx: &VmContext,
        slot: i64,
        buffer: Value,
        offset: i64,
        count: i64,
    ) -> Result<i64, BuiltinError> {
        let arr = byte_array(&buffer, "buffer")?;
        let (off, n) = check_buffer_range(offset, count, arr.borrow().len())?;
        let s = socket_slot(ctx, slot)?;
        if s.is_closed() {
            return Err(closed());
        }
        if n == 0 {
            return Ok(0);
        }
        s.ensure_nonblocking(true).map_err(|e| socket_error(&e, None))?;
        let a = arr.borrow();
        match read_into_byte_range(&a, off, n, |dst| s.stream().read(dst)) {
            Ok(got) => Ok(got as i64),
            Err(ref e) if e.kind() == io::ErrorKind::WouldBlock => Ok(-1),
            Err(_) if s.is_closed() => Err(closed()),
            Err(e) => Err(socket_error(&e, None)),
        }
    }

    /// `Write(slot, buffer, offset, count)` — all of it (`write_all`).
    #[builtin(name = "__tcp_write")]
    pub(crate) fn tcp_write(ctx: &VmContext, slot: i64, buffer: &Value, offset: i64, count: i64) -> Result<Then<()>, BuiltinError> {
        let arr = byte_array(buffer, "buffer")?;
        let bytes = {
            let a = arr.borrow();
            let (off, n) = check_buffer_range(offset, count, a.len())?;
            read_byte_range(&a, off, n)?
        };
        let id = slot_id(slot)?;
        let s = socket_slot(ctx, slot)?;
        let write = if bytes.is_empty() {
            Blocking::ready(Ok(()))
        } else {
            Blocking::new(move || {
                s.ensure_nonblocking(false).map_err(|e| socket_error(&e, None))?;
                Ok(s.stream().write_all(&bytes))
            })
        };
        Ok(write.then(move |ctx: &VmContext, r: io::Result<()>| {
            still_open(ctx, id)?;
            r.map_err(|e| socket_error(&e, None))
        }))
    }

    /// Non-blocking write: returns bytes written (`>= 0`), or `-1` on `WouldBlock`.
    #[builtin(name = "__tcp_try_write")]
    pub(crate) fn tcp_try_write(
        ctx: &VmContext,
        slot: i64,
        buffer: &Value,
        offset: i64,
        count: i64,
    ) -> Result<i64, BuiltinError> {
        let arr = byte_array(buffer, "buffer")?;
        let a = arr.borrow();
        let (off, n) = check_buffer_range(offset, count, a.len())?;
        let s = socket_slot(ctx, slot)?;
        if s.is_closed() {
            return Err(closed());
        }
        if n == 0 {
            return Ok(0);
        }
        s.ensure_nonblocking(true).map_err(|e| socket_error(&e, None))?;
        with_byte_range(&a, off, n, |bytes| match s.stream().write(bytes) {
            Ok(wrote) => Ok(wrote as i64),
            Err(ref e) if e.kind() == io::ErrorKind::WouldBlock => Ok(-1),
            Err(_) if s.is_closed() => Err(closed()),
            Err(e) => Err(socket_error(&e, None)),
        })
    }

    /// Suspend the current async task until TCP socket `slot` satisfies `interest`
    /// (`1` = readable, `2` = writable, `3` = both). Returns `1` ready, `0` closed,
    /// `-1` socket timeout; throws on ambient task cancel/timeout.
    #[builtin(name = "__tcp_wait_io")]
    pub(crate) fn tcp_wait_io(
        ctx: &VmContext,
        slot: i64,
        interest_mask: i64,
        timeout_ms: i64,
    ) -> Result<i64, BuiltinError> {
        #[cfg(feature = "interp")]
        {
            let interest = parse_interest(interest_mask)?;
            let s = socket_slot(ctx, slot)?;
            if s.is_closed() {
                return Ok(0);
            }
            s.ensure_nonblocking(true).map_err(|e| socket_error(&e, None))?;
            let eff_timeout = if timeout_ms > 0 {
                timeout_ms
            } else if interest == Interest::READABLE {
                s.read_timeout_ms.load(Ordering::Relaxed)
            } else if interest == Interest::WRITABLE {
                s.write_timeout_ms.load(Ordering::Relaxed)
            } else {
                0
            };
            let reactor = &ctx.core().exec().io_reactor;
            let Some(reg) = s.registration(reactor).map_err(|e| socket_error(&e, None))? else {
                return Ok(0);
            };
            let module = module_arc(ctx)?;
            let code = ctx.core().exec().task_runtime.wait_io(
                ctx,
                &module,
                &reg,
                interest,
                eff_timeout,
            )?;
            Ok(code as i64)
        }
        #[cfg(not(feature = "interp"))]
        {
            let _ = (ctx, slot, interest_mask, timeout_ms);
            Err(super::error::unsupported())
        }
    }

    /// Idempotent. Marks closed, wakes reactor waiters, and shuts down the socket.
    #[builtin(name = "__tcp_close")]
    pub(crate) fn tcp_close(ctx: &VmContext, slot: i64) -> Result<(), BuiltinError> {
        if let Ok(id) = u64::try_from(slot) {
            if let Some(s) = state(ctx)?.sockets.take(id) {
                s.close();
            }
        }
        Ok(())
    }

    /// Idempotent. Marks closed and wakes reactor accept waiters immediately.
    #[builtin(name = "__tcp_listener_close")]
    pub(crate) fn tcp_listener_close(ctx: &VmContext, slot: i64) -> Result<(), BuiltinError> {
        let Ok(id) = u64::try_from(slot) else { return Ok(()) };
        if let Some(l) = state(ctx)?.listeners.take(id) {
            l.close();
        }
        Ok(())
    }

    /// `millis <= 0` clears the timeout (blocking again).
    #[builtin(name = "__tcp_set_read_timeout")]
    pub(crate) fn tcp_set_read_timeout(ctx: &VmContext, slot: i64, millis: i64) -> Result<(), BuiltinError> {
        let s = socket_slot(ctx, slot)?;
        s.read_timeout_ms.store(millis.max(0), Ordering::Relaxed);
        s.stream().set_read_timeout(timeout(millis)).map_err(|e| socket_error(&e, None))
    }

    #[builtin(name = "__tcp_set_write_timeout")]
    pub(crate) fn tcp_set_write_timeout(ctx: &VmContext, slot: i64, millis: i64) -> Result<(), BuiltinError> {
        let s = socket_slot(ctx, slot)?;
        s.write_timeout_ms.store(millis.max(0), Ordering::Relaxed);
        s.stream().set_write_timeout(timeout(millis)).map_err(|e| socket_error(&e, None))
    }

    /// `TCP_NODELAY` (disable Nagle).
    #[builtin(name = "__tcp_set_nodelay")]
    pub(crate) fn tcp_set_nodelay(ctx: &VmContext, slot: i64, enable: bool) -> Result<(), BuiltinError> {
        socket_slot(ctx, slot)?.stream().set_nodelay(enable).map_err(|e| socket_error(&e, None))
    }

    /// `IP_TTL` (0..=255, else `ArgumentOutOfRangeException`, as .NET's `Socket.Ttl`).
    #[builtin(name = "__tcp_set_ttl")]
    pub(crate) fn tcp_set_ttl(ctx: &VmContext, slot: i64, ttl: i64) -> Result<(), BuiltinError> {
        let ttl = check_ttl(ttl)?;
        socket_slot(ctx, slot)?.stream().set_ttl(ttl).map_err(|e| socket_error(&e, None))
    }

    #[builtin(name = "__tcp_listener_set_ttl")]
    pub(crate) fn tcp_listener_set_ttl(ctx: &VmContext, slot: i64, ttl: i64) -> Result<(), BuiltinError> {
        let ttl = check_ttl(ttl)?;
        listener(ctx, slot)?.listener().set_ttl(ttl).map_err(|e| socket_error(&e, None))
    }

    /// `SO_KEEPALIVE` with the OS's idle / interval / probe defaults.
    #[builtin(name = "__tcp_set_keepalive")]
    pub(crate) fn tcp_set_keepalive(ctx: &VmContext, slot: i64, enable: bool) -> Result<(), BuiltinError> {
        let s = socket_slot(ctx, slot)?;
        socket2::SockRef::from(s.stream()).set_keepalive(enable).map_err(|e| socket_error(&e, None))
    }

    /// `SO_KEEPALIVE` + idle / interval / probe count (seconds, each `>= 1`, else
    /// `ArgumentOutOfRangeException`). The probe count is ignored where the OS has no
    /// `TCP_KEEPCNT` (Windows); `enable = false` ignores the tuning arguments.
    #[builtin(name = "__tcp_set_keepalive_tuned")]
    pub(crate) fn tcp_set_keepalive_tuned(
        ctx: &VmContext, slot: i64, enable: bool, idle_secs: i64, interval_secs: i64, probes: i64,
    ) -> Result<(), BuiltinError> {
        let s = socket_slot(ctx, slot)?;
        let sref = socket2::SockRef::from(s.stream());
        if !enable {
            return sref.set_keepalive(false).map_err(|e| socket_error(&e, None));
        }
        for (v, name) in [(idle_secs, "idleSecs"), (interval_secs, "intervalSecs"), (probes, "probes")] {
            if v < 1 || v > u32::MAX as i64 {
                return Err(out_of_range(name));
            }
        }
        let secs = std::time::Duration::from_secs;
        crate::pal::net::set_tcp_keepalive(s.stream(), secs(idle_secs as u64), secs(interval_secs as u64), probes as u32)
            .map_err(|e| socket_error(&e, None))
    }
}
