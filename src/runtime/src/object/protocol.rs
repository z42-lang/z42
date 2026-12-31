//! Object-domain capabilities; callers supply their own context and error domain.
//!
//! The execution-layer protocol path is not an alternate entry:
//! ```compile_fail
//! use z42::exec::object_protocol::ObjectProtocol;
//! ```
use crate::object::Value;

/// Immutable per-core capabilities; function pointers own no context, error or
/// managed values. The caller owns default-text GC materialization and error mapping.
/// `Arg` is the caller's type-name storage, borrowed for the duration of the callback.
pub struct ObjectProtocol<Context, Error, Arg = String> {
    pub get_type: fn(&Context, &Value) -> Result<Value, Error>,
    pub default_to_string: fn(&Value) -> Result<String, Error>,
    pub make_type_from_name: fn(&Context, &str) -> Value,
    pub make_constructed_type: fn(&Context, &str, &[Arg]) -> Value,
}

// Function pointers are Copy independently of their parameter/result types.
impl<Context, Error, Arg> Copy for ObjectProtocol<Context, Error, Arg> {}
impl<Context, Error, Arg> Clone for ObjectProtocol<Context, Error, Arg> {
    fn clone(&self) -> Self { *self }
}
