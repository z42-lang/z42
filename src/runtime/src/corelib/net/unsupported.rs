//! Builds without sockets: the ABI v2 network / TLS builtins throw
//! `NetUnsupportedException : PlatformNotSupportedException` (closing is a no-op, as
//! there is never anything open). Same names and arities as `net/{tcp,udp}.rs` /
//! `tls.rs` — the stdlib declarations are shared.
//!
//! `net` stands in for `tcp` / `udp` when the `net` feature is off; `tls` stands in
//! for `corelib/net/tls.rs` when the `tls` feature is off (`tls` implies `net`, so a build
//! can have sockets without TLS but not the reverse). The wasm preset has neither.

#[cfg(not(feature = "net"))]
#[z42_rs::builtins]
pub(crate) mod net {
    use crate::exec::builtin_abi::BuiltinError;
    use crate::corelib::net::error::unsupported;
    use crate::object::Value;

    #[builtin(name = "__tcp_connect")]
    pub(crate) fn tcp_connect(_a0: &Value, _a1: &Value, _a2: &Value) -> Result<Value, BuiltinError> { Err(unsupported()) }
    #[builtin(name = "__tcp_connect_start")]
    pub(crate) fn tcp_connect_start(_a0: &Value, _a1: &Value) -> Result<Value, BuiltinError> { Err(unsupported()) }
    #[builtin(name = "__tcp_connect_finish")]
    pub(crate) fn tcp_connect_finish(_a0: &Value) -> Result<Value, BuiltinError> { Err(unsupported()) }
    #[builtin(name = "__tcp_listen")]
    pub(crate) fn tcp_listen(_a0: &Value, _a1: &Value, _a2: &Value) -> Result<Value, BuiltinError> { Err(unsupported()) }
    #[builtin(name = "__tcp_listener_port")]
    pub(crate) fn tcp_listener_port(_a0: &Value) -> Result<Value, BuiltinError> { Err(unsupported()) }
    #[builtin(name = "__tcp_local_addr")]
    pub(crate) fn tcp_local_addr(_a0: &Value) -> Result<Value, BuiltinError> { Err(unsupported()) }
    #[builtin(name = "__tcp_peer_addr")]
    pub(crate) fn tcp_peer_addr(_a0: &Value) -> Result<Value, BuiltinError> { Err(unsupported()) }
    #[builtin(name = "__tcp_accept")]
    pub(crate) fn tcp_accept(_a0: &Value) -> Result<Value, BuiltinError> { Err(unsupported()) }
    #[builtin(name = "__tcp_listener_try_accept")]
    pub(crate) fn tcp_listener_try_accept(_a0: &Value) -> Result<Value, BuiltinError> { Err(unsupported()) }
    #[builtin(name = "__tcp_listener_wait_readable")]
    pub(crate) fn tcp_listener_wait_readable(_a0: &Value) -> Result<Value, BuiltinError> { Err(unsupported()) }
    #[builtin(name = "__tcp_read")]
    pub(crate) fn tcp_read(_a0: &Value, _a1: &Value, _a2: &Value, _a3: &Value) -> Result<Value, BuiltinError> { Err(unsupported()) }
    #[builtin(name = "__tcp_try_read")]
    pub(crate) fn tcp_try_read(_a0: &Value, _a1: &Value, _a2: &Value, _a3: &Value) -> Result<Value, BuiltinError> { Err(unsupported()) }
    #[builtin(name = "__tcp_write")]
    pub(crate) fn tcp_write(_a0: &Value, _a1: &Value, _a2: &Value, _a3: &Value) -> Result<(), BuiltinError> { Err(unsupported()) }
    #[builtin(name = "__tcp_try_write")]
    pub(crate) fn tcp_try_write(_a0: &Value, _a1: &Value, _a2: &Value, _a3: &Value) -> Result<Value, BuiltinError> { Err(unsupported()) }
    #[builtin(name = "__tcp_wait_io")]
    pub(crate) fn tcp_wait_io(_a0: &Value, _a1: &Value, _a2: &Value) -> Result<Value, BuiltinError> { Err(unsupported()) }
    #[builtin(name = "__tcp_close")]
    pub(crate) fn tcp_close(_a0: &Value) {}
    #[builtin(name = "__tcp_listener_close")]
    pub(crate) fn tcp_listener_close(_a0: &Value) {}
    #[builtin(name = "__tcp_set_read_timeout")]
    pub(crate) fn tcp_set_read_timeout(_a0: &Value, _a1: &Value) -> Result<(), BuiltinError> { Err(unsupported()) }
    #[builtin(name = "__tcp_set_write_timeout")]
    pub(crate) fn tcp_set_write_timeout(_a0: &Value, _a1: &Value) -> Result<(), BuiltinError> { Err(unsupported()) }
    #[builtin(name = "__tcp_set_nodelay")]
    pub(crate) fn tcp_set_nodelay(_a0: &Value, _a1: &Value) -> Result<(), BuiltinError> { Err(unsupported()) }
    #[builtin(name = "__tcp_set_ttl")]
    pub(crate) fn tcp_set_ttl(_a0: &Value, _a1: &Value) -> Result<(), BuiltinError> { Err(unsupported()) }
    #[builtin(name = "__tcp_listener_set_ttl")]
    pub(crate) fn tcp_listener_set_ttl(_a0: &Value, _a1: &Value) -> Result<(), BuiltinError> { Err(unsupported()) }
    #[builtin(name = "__tcp_set_keepalive")]
    pub(crate) fn tcp_set_keepalive(_a0: &Value, _a1: &Value) -> Result<(), BuiltinError> { Err(unsupported()) }
    #[builtin(name = "__tcp_set_keepalive_tuned")]
    pub(crate) fn tcp_set_keepalive_tuned(_a0: &Value, _a1: &Value, _a2: &Value, _a3: &Value, _a4: &Value) -> Result<(), BuiltinError> { Err(unsupported()) }
    #[builtin(name = "__udp_bind")]
    pub(crate) fn udp_bind(_a0: &Value, _a1: &Value) -> Result<Value, BuiltinError> { Err(unsupported()) }
    #[builtin(name = "__udp_local_port")]
    pub(crate) fn udp_local_port(_a0: &Value) -> Result<Value, BuiltinError> { Err(unsupported()) }
    #[builtin(name = "__udp_send")]
    pub(crate) fn udp_send(_a0: &Value, _a1: &Value, _a2: &Value, _a3: &Value, _a4: &Value, _a5: &Value) -> Result<Value, BuiltinError> { Err(unsupported()) }
    #[builtin(name = "__udp_try_send")]
    pub(crate) fn udp_try_send(_a0: &Value, _a1: &Value, _a2: &Value, _a3: &Value, _a4: &Value, _a5: &Value) -> Result<Value, BuiltinError> { Err(unsupported()) }
    #[builtin(name = "__udp_recv")]
    pub(crate) fn udp_recv(_a0: &Value) -> Result<Value, BuiltinError> { Err(unsupported()) }
    #[builtin(name = "__udp_try_recv")]
    pub(crate) fn udp_try_recv(_a0: &Value) -> Result<Value, BuiltinError> { Err(unsupported()) }
    #[builtin(name = "__udp_recv_into")]
    pub(crate) fn udp_recv_into(_a0: &Value, _a1: &Value, _a2: &Value, _a3: &Value) -> Result<Value, BuiltinError> { Err(unsupported()) }
    #[builtin(name = "__udp_try_recv_into")]
    pub(crate) fn udp_try_recv_into(_a0: &Value, _a1: &Value, _a2: &Value, _a3: &Value) -> Result<Value, BuiltinError> { Err(unsupported()) }
    #[builtin(name = "__udp_wait_io")]
    pub(crate) fn udp_wait_io(_a0: &Value, _a1: &Value, _a2: &Value) -> Result<Value, BuiltinError> { Err(unsupported()) }
    #[builtin(name = "__udp_close")]
    pub(crate) fn udp_close(_a0: &Value) {}
    #[builtin(name = "__udp_join_multicast")]
    pub(crate) fn udp_join_multicast(_a0: &Value, _a1: &Value, _a2: &Value) -> Result<(), BuiltinError> { Err(unsupported()) }
    #[builtin(name = "__udp_leave_multicast")]
    pub(crate) fn udp_leave_multicast(_a0: &Value, _a1: &Value, _a2: &Value) -> Result<(), BuiltinError> { Err(unsupported()) }
    #[builtin(name = "__udp_set_multicast_loop")]
    pub(crate) fn udp_set_multicast_loop(_a0: &Value, _a1: &Value) -> Result<(), BuiltinError> { Err(unsupported()) }
    #[builtin(name = "__udp_set_ttl")]
    pub(crate) fn udp_set_ttl(_a0: &Value, _a1: &Value) -> Result<(), BuiltinError> { Err(unsupported()) }
    #[builtin(name = "__udp_set_read_timeout")]
    pub(crate) fn udp_set_read_timeout(_a0: &Value, _a1: &Value) -> Result<(), BuiltinError> { Err(unsupported()) }
    #[builtin(name = "__udp_set_write_timeout")]
    pub(crate) fn udp_set_write_timeout(_a0: &Value, _a1: &Value) -> Result<(), BuiltinError> { Err(unsupported()) }
    #[builtin(name = "__dns_lookup")]
    pub(crate) fn dns_lookup(_a0: &Value) -> Result<Value, BuiltinError> { Err(unsupported()) }
}
