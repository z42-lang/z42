//! Per-VM native resources, module calls and optional native type registration.
//! Buffer pinning is available on every target. External type registration,
//! libffi dispatch and dynamic loading require `native-interop`.
//!
//! ```
//! # #[cfg(feature = "native-interop")] {
//! use std::ffi::c_char;
//! use z42::interop::{z42_type_last_error, z42_type_register, z42_type_resolve,
//!     Z42Error, Z42TypeDescriptor, Z42TypeRef};
//! let _: unsafe extern "C" fn(*const Z42TypeDescriptor) -> Z42TypeRef = z42_type_register;
//! let _: unsafe extern "C" fn(*const c_char, *const c_char) -> Z42TypeRef = z42_type_resolve;
//! let _: extern "C" fn() -> Z42Error = z42_type_last_error;
//! # }
//! ```
//! ```compile_fail
//! use z42::interop::ffi::z42_type_last_error;
//! ```
//! ```compile_fail
//! use z42::interop::exports::z42_type_last_error;
//! ```
//! ```compile_fail
//! use z42::interop::dispatch::SigType;
//! ```
//! ```compile_fail
//! use z42::interop::install::load_library;
//! ```
//! ```compile_fail
//! use z42::interop::registry::MethodEntry;
//! ```
//! ```compile_fail
//! use z42::interop::providers::NativeRegistry;
//! ```
mod native_resources;
pub use native_resources::{pin_owned_buffer, release_owned_buffer, pinned_owned_buffer_count};
pub(crate) use native_resources::release_owned_buffer_on_core;
#[cfg(feature = "native-interop")]
pub use native_resources::{register_native_type, resolve_native_type, native_type_count};

// C ABI declarations: src/runtime/include/z42_abi.h, included by z42.h.
#[cfg(feature = "native-interop")]
mod ffi;
#[cfg(feature = "native-interop")]
pub use ffi::{z42_type_last_error, z42_type_register, z42_type_resolve};
#[cfg(feature = "native-interop")]
pub use z42_abi::{Z42Error, Z42TypeDescriptor, Z42TypeRef};

#[cfg(feature = "native-interop")]
pub(crate) mod dispatch;
#[cfg(feature = "native-interop")]
pub(crate) mod error;
#[cfg(feature = "native-interop")]
pub(crate) mod marshal;
#[cfg(feature = "native-interop")]
pub(crate) mod registry;
#[cfg(feature = "native-interop")]
mod registered_call;
#[cfg(feature = "native-interop")]
pub use registry::{MethodEntry, RegisteredType};
#[cfg(feature = "native-interop")]
pub(crate) use registered_call::call_registered;
#[cfg(feature = "native-interop")]
pub(crate) use error::install_native_panic_forwarder;

#[cfg(all(test, feature = "native-interop"))]
mod dispatch_tests;
#[cfg(all(test, feature = "native-interop"))]
mod marshal_tests;
#[cfg(all(test, feature = "native-interop"))]
mod registry_tests;
#[cfg(test)]
mod native_resources_tests;

pub(crate) fn state_for_vm(providers: &'static providers::NativeRegistry) -> native_resources::NativeResourceState { native_resources::NativeResourceState::new(providers) }

pub(crate) mod providers;
pub(crate) mod module;
pub use module::{register_native_module, resolve_native_module};

#[cfg(any(feature = "native-interop", feature = "component-loading"))]
pub(crate) mod install;
#[cfg(feature = "native-interop")]
pub use install::{load_library, guess_register_symbol};
#[cfg(feature = "component-loading")]
pub use install::load_native_module;
mod native_call;
mod native_value;
pub(crate) use native_call::invoke_export;

fn resolve_native_module_entry(
    ctx: &crate::vm::VmContext,
    library: &str,
) -> anyhow::Result<crate::loader::linked_modules::NativeModuleEntry> {
    use crate::loader::native_library as native;
    native::resolve_module_entry(
        ctx.loader().native_loading(),
        library,
        #[cfg(any(feature = "native-interop", feature = "component-loading"))]
        || ctx.ext::<native::Libraries>(),
        #[cfg(any(feature = "native-interop", feature = "component-loading"))]
        || ctx.ext::<native::SearchPaths>().map(|paths| paths.0),
    )
}

fn resolve_native_symbol(
    ctx: &crate::vm::VmContext,
    library: &str,
    symbol: &str,
) -> anyhow::Result<*mut std::ffi::c_void> {
    use crate::loader::native_library as native;
    native::resolve_symbol(
        ctx.loader().native_loading(),
        library,
        symbol,
        #[cfg(any(feature = "native-interop", feature = "component-loading"))]
        || ctx.ext::<native::Libraries>(),
        #[cfg(any(feature = "native-interop", feature = "component-loading"))]
        || ctx.ext::<native::SearchPaths>().map(|paths| paths.0),
    )
}

#[cfg(test)]
mod qualified_call_tests;
