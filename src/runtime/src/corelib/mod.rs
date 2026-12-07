/// Core library — native function implementations backing the z42 standard library.
///
/// Provider descriptors are assembled in corelib::builtins.
/// Every builtin is reachable through the `BUILTINS` table (`crate::corelib::builtins`): the
/// engines call `exec::call::builtins::invoke_builtin` (interp `Instruction::Builtin`, JIT `jit_builtin`, and
/// the `[Native]` wrapper short-circuit of both — `exec::call::forward`), reading the
/// arguments in place from the caller's registers; callers that hold the arguments as a
/// slice use `exec::call::builtins::exec_builtin`. A builtin is a typed Rust function (builtin ABI v2,
/// `exec::call::builtin_abi`) — arguments and errors are typed by its Rust signature.
///
/// Submodules are organised by functional category (≈ CoreCLR `classlibnative/`):
///   `core`        — values, reflection, threading, diagnostics, and basic builtins
///   `io`          — console, TestIO sinks, filesystem, and shared byte buffers
///   `os`          — processes, platform capabilities, and system queries

mod resource_registry;
pub(crate) mod application;
pub(crate) mod core;
pub(crate) use self::core::reflection;
#[cfg(test)]
pub(crate) use self::core::{
    appprops, array, assemblyloadcontext, bench, char, config, convert, crypto,
    diagnostics, gc, math, monitor, object, string, threading,
};
#[cfg(test)]
mod resource_state_tests;
pub(crate) mod io;
#[cfg(test)]
pub(crate) use io::fs;
pub(crate) mod os;
#[cfg(test)]
pub(crate) use os::{platform, process, system};
pub(crate) mod net;


#[cfg(test)]
mod tests;
#[cfg(test)]
mod native_decl_tests;   // [Native] declarations ↔ BUILTINS consistency

pub(crate) mod builtins;

pub(crate) fn object_protocol() -> crate::object::ObjectProtocol<crate::vm::VmContext, crate::exec::builtin_abi::BuiltinError> {
    crate::object::ObjectProtocol {
        get_type: crate::corelib::core::object::obj_get_type,
        default_to_string: crate::corelib::core::object::obj_to_str,
        make_type_from_name: crate::corelib::core::reflection::make_type_from_name,
        make_constructed_type: crate::corelib::core::reflection::make_constructed_type,
    }
}
