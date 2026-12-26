//! Native implementations backing the standard library.
//!
//! `builtin_registry` groups typed Rust descriptors by provider. The VM pairs
//! the builtin name catalog with its execution table. Engines dispatch bare
//! calls through `invoke_builtin`; slice callers use `exec_builtin`. Qualified
//! module calls use `invoke_module` and retain the provider name.
mod resource_registry;
pub(crate) mod application;
pub(crate) mod core;
pub(crate) use self::core::reflection;
#[cfg(test)]
pub(crate) use self::core::threading;
#[cfg(test)]
mod resource_state_tests;
pub(crate) mod io;
pub(crate) mod os;
pub(crate) mod net;


#[cfg(test)]
mod corelib_tests;
#[cfg(test)]
mod native_decl_tests;   // [Native] declarations ↔ BUILTINS consistency

pub(crate) mod builtin_registry;

pub(crate) fn object_protocol() -> crate::object::ObjectProtocol<crate::vm::VmContext, crate::exec::builtin_abi::BuiltinError> {
    crate::object::ObjectProtocol {
        get_type: crate::corelib::core::object::obj_get_type,
        default_to_string: crate::corelib::core::object::obj_to_str,
        make_type_from_name: crate::corelib::core::reflection::make_type_from_name,
        make_constructed_type: crate::corelib::core::reflection::make_constructed_type,
    }
}
