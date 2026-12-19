//! `Std.Net.Sockets` UDP + DNS builtins (builtin ABI v2): `UdpSocketNative` /
//! `DnsNative.Resolve` in z42.core, used by z42.net's `UdpClient` / `Dns`.
//!
//! Both blocking sync builtins and non-blocking reactor-backed async builtins share
//! the same `UdpSocketSlot` handles.

use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::Arc;

use parking_lot::Mutex;

use super::error::code;
use super::error::{check_port, check_ttl, closed, resolve, slot_id, socket_error, socket_exception, timeout};
use crate::exec::builtin_abi::BuiltinError;
use crate::tasks::io_reactor::{IoReactor, IoRegistration};
use crate::pal::io::{udp_socket_handle, Interest};
use crate::vm::VmContext;

pub(crate) struct UdpSocketSlot {
    // Declared BEFORE `socket` so Drop deregisters from the OS poller before closing the fd.
    io_reg: Mutex<Option<Arc<IoRegistration>>>,
    socket: UdpSocket,
    nonblocking: AtomicBool,
    closed: AtomicBool,
    read_timeout_ms: AtomicI64,
    write_timeout_ms: AtomicI64,
}

impl UdpSocketSlot {
    fn new(socket: UdpSocket) -> Arc<Self> {
        Arc::new(Self {
            io_reg: Mutex::new(None),
            socket,
            nonblocking: AtomicBool::new(false),
            closed: AtomicBool::new(false),
            read_timeout_ms: AtomicI64::new(0),
            write_timeout_ms: AtomicI64::new(0),
        })
    }

    #[inline]
    fn socket(&self) -> &UdpSocket {
        &self.socket
    }

    #[inline]
    fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }

    fn ensure_nonblocking(&self, nb: bool) -> io::Result<()> {
        if self.nonblocking.load(Ordering::Acquire) != nb {
            self.socket.set_nonblocking(nb)?;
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
        let reg = reactor.register(udp_socket_handle(&self.socket))?;
        *guard = Some(Arc::clone(&reg));
        Ok(Some(reg))
    }

    fn close(&self) {
        self.closed.store(true, Ordering::Release);
        if let Some(reg) = self.io_reg.lock().take() {
            reg.close();
        }
    }
}

#[derive(Default)]
pub(crate) struct UdpState {
    slots: crate::corelib::resource_registry::ResourceRegistry<Arc<UdpSocketSlot>>,
}

pub(super) fn state(ctx: &VmContext) -> Result<&UdpState, BuiltinError> {
    crate::corelib::resource_registry::state(ctx)
}

/// Receive buffer for `Receive()`: room for any datagram (IPv4 / IPv6 payloads stay below 64 KiB).
const MAX_DATAGRAM: usize = 65_536;

thread_local! {
    static UDP_SCRATCH: std::cell::RefCell<Vec<u8>> = std::cell::RefCell::new(vec![0u8; MAX_DATAGRAM]);
}

fn socket_slot(ctx: &VmContext, slot: i64) -> Result<Arc<UdpSocketSlot>, BuiltinError> {
    state(ctx)?.slots.get_cloned(slot_id(slot)?).ok_or_else(closed)
}

/// `[n-or-bytes, remoteHost, remotePort]` — what both receive builtins return.
fn received(ctx: &VmContext, first: crate::object::Value, peer: SocketAddr) -> crate::object::Value {
    use crate::object::Value;
    ctx.heap().alloc_array(vec![first, Value::Str(peer.ip().to_string().into()), Value::I64(peer.port() as i64)])
}

/// A dotted-quad multicast group / interface argument. Not an IPv4 address →
/// `FormatException` (.NET's `IPAddress.Parse` text).
fn ipv4(s: &str) -> Result<Ipv4Addr, BuiltinError> {
    s.parse::<Ipv4Addr>().map_err(|_| BuiltinError::Format("An invalid IP address was specified.".into()))
}

fn multicast_group(group: &str) -> Result<Ipv4Addr, BuiltinError> {
    let ip = ipv4(group)?;
    if !ip.is_multicast() {
        return Err(socket_exception(code::INVALID_ARGUMENT, format!(
            "An invalid argument was supplied: {group} is not a multicast address.")));
    }
    Ok(ip)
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
        .ok_or_else(|| BuiltinError::Internal("UdpSocketNative: VmCore.module is None".into()))
}

#[z42_rs::builtins]
pub(crate) mod typed {
    use super::*;
    use crate::corelib::io::buffer::{
        byte_array, check_buffer_range, read_byte_range, with_byte_range, write_byte_range,
    };
    use crate::exec::builtin_abi::{Blocking, Then};
    use crate::object::Value;

    /// `Bind(host, port) -> slot` (port 0 = the OS picks).
    #[builtin(name = "__udp_bind")]
    pub(crate) fn udp_bind(host: String, port: i64) -> Result<Then<i64>, BuiltinError> {
        let port = check_port(port)?;
        let bind = if let Ok(ip) = host.parse::<IpAddr>() {
            let sock = UdpSocket::bind(SocketAddr::new(ip, port))
                .map_err(|e| socket_error(&e, None))?;
            Blocking::ready(sock)
        } else {
            Blocking::new(move || {
                let addr = resolve(&host, port)?[0];
                UdpSocket::bind(addr).map_err(|e| socket_error(&e, None))
            })
        };
        Ok(bind.then(|ctx: &VmContext, s: UdpSocket| {
            Ok(state(ctx)?.slots.insert_new(UdpSocketSlot::new(s)) as i64)
        }))
    }

    /// The port the socket is bound to.
    #[builtin(name = "__udp_local_port")]
    pub(crate) fn udp_local_port(ctx: &VmContext, slot: i64) -> Result<i64, BuiltinError> {
        socket_slot(ctx, slot)?.socket().local_addr().map(|a| a.port() as i64).map_err(|e| socket_error(&e, None))
    }

    /// `Send(slot, buf, offset, count, host, port) -> bytes sent`.
    #[builtin(name = "__udp_send")]
    pub(crate) fn udp_send(
        ctx: &VmContext, slot: i64, buffer: &Value, offset: i64, count: i64, host: String, port: i64,
    ) -> Result<Blocking<i64>, BuiltinError> {
        let arr = byte_array(buffer, "buffer")?;
        let bytes = {
            let a = arr.borrow();
            let (off, n) = check_buffer_range(offset, count, a.len())?;
            read_byte_range(&a, off, n)?
        };
        let port = check_port(port)?;
        let s = socket_slot(ctx, slot)?;
        Ok(Blocking::new(move || {
            s.ensure_nonblocking(false).map_err(|e| socket_error(&e, None))?;
            let to = resolve(&host, port)?[0];
            s.socket().send_to(&bytes, to).map(|n| n as i64).map_err(|e| socket_error(&e, None))
        }))
    }

    /// Non-blocking UDP send: returns bytes sent (`>= 0`), or `-1` on `WouldBlock`.
    #[builtin(name = "__udp_try_send")]
    pub(crate) fn udp_try_send(
        ctx: &VmContext,
        slot: i64,
        buffer: &Value,
        offset: i64,
        count: i64,
        host: String,
        port: i64,
    ) -> Result<Blocking<i64>, BuiltinError> {
        let arr = byte_array(buffer, "buffer")?;
        let port = check_port(port)?;
        let s = socket_slot(ctx, slot)?;
        if let Ok(ip) = host.parse::<IpAddr>() {
            let a = arr.borrow();
            let (off, n) = check_buffer_range(offset, count, a.len())?;
            if s.is_closed() {
                return Err(closed());
            }
            s.ensure_nonblocking(true).map_err(|e| socket_error(&e, None))?;
            let to = SocketAddr::new(ip, port);
            let sent = with_byte_range(&a, off, n, |bytes| match s.socket().send_to(bytes, to) {
                Ok(wrote) => Ok(wrote as i64),
                Err(ref e) if e.kind() == io::ErrorKind::WouldBlock => Ok(-1),
                Err(_) if s.is_closed() => Err(closed()),
                Err(e) => Err(socket_error(&e, None)),
            })?;
            return Ok(Blocking::ready(sent));
        }
        let bytes = {
            let a = arr.borrow();
            let (off, n) = check_buffer_range(offset, count, a.len())?;
            read_byte_range(&a, off, n)?
        };
        if s.is_closed() {
            return Err(closed());
        }
        s.ensure_nonblocking(true).map_err(|e| socket_error(&e, None))?;
        Ok(Blocking::new(move || {
            let to = resolve(&host, port)?[0];
            match s.socket().send_to(&bytes, to) {
                Ok(n) => Ok(n as i64),
                Err(ref e) if e.kind() == io::ErrorKind::WouldBlock => Ok(-1),
                Err(_) if s.is_closed() => Err(closed()),
                Err(e) => Err(socket_error(&e, None)),
            }
        }))
    }

    /// `Receive(slot) -> [byte[] datagram, remoteHost, remotePort]`.
    #[builtin(name = "__udp_recv")]
    pub(crate) fn udp_recv(ctx: &VmContext, slot: i64) -> Result<Then<Value>, BuiltinError> {
        let s = socket_slot(ctx, slot)?;
        Ok(Blocking::new(move || {
            s.ensure_nonblocking(false).map_err(|e| socket_error(&e, None))?;
            let mut tmp = vec![0u8; MAX_DATAGRAM];
            let (n, peer) = s.socket().recv_from(&mut tmp).map_err(|e| socket_error(&e, None))?;
            tmp.truncate(n);
            Ok((tmp, peer))
        }).then(|ctx: &VmContext, (bytes, peer): (Vec<u8>, SocketAddr)| {
            let data = ctx.heap().alloc_bytes(bytes);
            Ok(received(ctx, data, peer))
        }))
    }

    /// Non-blocking UDP receive: returns `[byte[], remoteHost, remotePort]` or `null` on `WouldBlock`.
    #[builtin(name = "__udp_try_recv")]
    pub(crate) fn udp_try_recv(ctx: &VmContext, slot: i64) -> Result<Value, BuiltinError> {
        let s = socket_slot(ctx, slot)?;
        if s.is_closed() {
            return Err(closed());
        }
        s.ensure_nonblocking(true).map_err(|e| socket_error(&e, None))?;
        let res = UDP_SCRATCH.with_borrow_mut(|tmp| match s.socket().recv_from(tmp) {
            Ok((n, peer)) => Ok(Some((tmp[..n].to_vec(), peer))),
            Err(ref e) if e.kind() == io::ErrorKind::WouldBlock => Ok(None),
            Err(_) if s.is_closed() => Err(closed()),
            Err(e) => Err(socket_error(&e, None)),
        })?;
        match res {
            Some((bytes, peer)) => {
                let data = ctx.heap().alloc_bytes(bytes);
                Ok(received(ctx, data, peer))
            }
            None => Ok(Value::Null),
        }
    }

    /// `ReceiveInto(slot, buf, offset, count) -> [n, remoteHost, remotePort]`; a datagram
    /// longer than `count` is truncated to it.
    #[builtin(name = "__udp_recv_into")]
    pub(crate) fn udp_recv_into(ctx: &VmContext, slot: i64, buffer: Value, offset: i64, count: i64) -> Result<Then<Value>, BuiltinError> {
        let arr = byte_array(&buffer, "buffer")?;
        let (off, n) = check_buffer_range(offset, count, arr.borrow().len())?;
        let s = socket_slot(ctx, slot)?;
        Ok(Blocking::new(move || {
            s.ensure_nonblocking(false).map_err(|e| socket_error(&e, None))?;
            UDP_SCRATCH.with_borrow_mut(|tmp| {
                let (got, peer) = s.socket().recv_from(tmp).map_err(|e| socket_error(&e, None))?;
                Ok((tmp[..got.min(n)].to_vec(), peer))
            })
        }).then(move |ctx: &VmContext, (bytes, peer): (Vec<u8>, SocketAddr)| {
            write_byte_range(&arr.borrow(), off, &bytes);
            Ok(received(ctx, Value::I64(bytes.len() as i64), peer))
        }))
    }

    /// Non-blocking UDP receive into caller buffer: returns `[bytesWritten, remoteHost, remotePort]`
    /// or `null` on `WouldBlock`.
    #[builtin(name = "__udp_try_recv_into")]
    pub(crate) fn udp_try_recv_into(
        ctx: &VmContext,
        slot: i64,
        buffer: Value,
        offset: i64,
        count: i64,
    ) -> Result<Value, BuiltinError> {
        let arr = byte_array(&buffer, "buffer")?;
        let (off, n) = check_buffer_range(offset, count, arr.borrow().len())?;
        let s = socket_slot(ctx, slot)?;
        if s.is_closed() {
            return Err(closed());
        }
        s.ensure_nonblocking(true).map_err(|e| socket_error(&e, None))?;
        let res = UDP_SCRATCH.with_borrow_mut(|tmp| match s.socket().recv_from(tmp) {
            Ok((got, peer)) => {
                let take = got.min(n);
                write_byte_range(&arr.borrow(), off, &tmp[..take]);
                Ok(Some((take as i64, peer)))
            }
            Err(ref e) if e.kind() == io::ErrorKind::WouldBlock => Ok(None),
            Err(_) if s.is_closed() => Err(closed()),
            Err(e) => Err(socket_error(&e, None)),
        })?;
        match res {
            Some((written, peer)) => Ok(received(ctx, Value::I64(written), peer)),
            None => Ok(Value::Null),
        }
    }

    /// Suspend the current async task until UDP socket `slot` satisfies `interest`
    /// (`1` = readable, `2` = writable, `3` = both). Returns `1` ready, `0` closed, `-1` timed out.
    #[builtin(name = "__udp_wait_io")]
    pub(crate) fn udp_wait_io(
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

    /// Idempotent. Marks closed and wakes reactor waiters immediately.
    #[builtin(name = "__udp_close")]
    pub(crate) fn udp_close(ctx: &VmContext, slot: i64) -> Result<(), BuiltinError> {
        if let Ok(id) = u64::try_from(slot) {
            if let Some(s) = state(ctx)?.slots.take(id) {
                s.close();
            }
        }
        Ok(())
    }

    /// IPv4 multicast membership; `iface` `0.0.0.0` = the OS's default interface.
    #[builtin(name = "__udp_join_multicast")]
    pub(crate) fn udp_join_multicast(ctx: &VmContext, slot: i64, group: &str, iface: &str) -> Result<(), BuiltinError> {
        let (g, i) = (multicast_group(group)?, ipv4(iface)?);
        socket_slot(ctx, slot)?.socket().join_multicast_v4(&g, &i).map_err(|e| socket_error(&e, None))
    }

    #[builtin(name = "__udp_leave_multicast")]
    pub(crate) fn udp_leave_multicast(ctx: &VmContext, slot: i64, group: &str, iface: &str) -> Result<(), BuiltinError> {
        let (g, i) = (ipv4(group)?, ipv4(iface)?);
        socket_slot(ctx, slot)?.socket().leave_multicast_v4(&g, &i).map_err(|e| socket_error(&e, None))
    }

    /// `IP_MULTICAST_LOOP`.
    #[builtin(name = "__udp_set_multicast_loop")]
    pub(crate) fn udp_set_multicast_loop(ctx: &VmContext, slot: i64, enable: bool) -> Result<(), BuiltinError> {
        socket_slot(ctx, slot)?.socket().set_multicast_loop_v4(enable).map_err(|e| socket_error(&e, None))
    }

    /// Unicast `IP_TTL` (0..=255).
    #[builtin(name = "__udp_set_ttl")]
    pub(crate) fn udp_set_ttl(ctx: &VmContext, slot: i64, ttl: i64) -> Result<(), BuiltinError> {
        let ttl = check_ttl(ttl)?;
        socket_slot(ctx, slot)?.socket().set_ttl(ttl).map_err(|e| socket_error(&e, None))
    }

    /// `millis <= 0` clears the timeout.
    #[builtin(name = "__udp_set_read_timeout")]
    pub(crate) fn udp_set_read_timeout(ctx: &VmContext, slot: i64, millis: i64) -> Result<(), BuiltinError> {
        let s = socket_slot(ctx, slot)?;
        s.read_timeout_ms.store(millis.max(0), Ordering::Relaxed);
        s.socket().set_read_timeout(timeout(millis)).map_err(|e| socket_error(&e, None))
    }

    #[builtin(name = "__udp_set_write_timeout")]
    pub(crate) fn udp_set_write_timeout(ctx: &VmContext, slot: i64, millis: i64) -> Result<(), BuiltinError> {
        let s = socket_slot(ctx, slot)?;
        s.write_timeout_ms.store(millis.max(0), Ordering::Relaxed);
        s.socket().set_write_timeout(timeout(millis)).map_err(|e| socket_error(&e, None))
    }

    /// `Dns.GetHostAddresses(host)`: the addresses as text, in resolver order, without
    /// duplicates. Failure → `SocketException(HostNotFound)`.
    #[builtin(name = "__dns_lookup", blocking)]
    pub(crate) fn dns_lookup(host: String) -> Result<Vec<String>, BuiltinError> {
        let mut seen = std::collections::HashSet::new();
        Ok(resolve(&host, 0)?.into_iter()
            .map(|a| a.ip().to_string())
            .filter(|s| seen.insert(s.clone()))
            .collect())
    }
}
