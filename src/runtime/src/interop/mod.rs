//! Per-VM native resources, module calls and optional native type registration.
//! Buffer pinning is available on every target. External type registration,
//! libffi dispatch and dynamic loading require `native-interop`.
//!
//! ```
//! # #[cfg(feature = "native-interop")] {
//! use std::ffi::c_char;
//! use z42::interop::{z42_last_error, z42_register_type, z42_resolve_type,
//!     z42_set_panic_message, Z42Error, Z42TypeDescriptor_v1, Z42TypeRef};
//! let _: unsafe extern "C" fn(*const Z42TypeDescriptor_v1) -> Z42TypeRef = z42_register_type;
//! let _: unsafe extern "C" fn(*const c_char, *const c_char) -> Z42TypeRef = z42_resolve_type;
//! let _: extern "C" fn() -> Z42Error = z42_last_error;
//! let _: extern "C" fn(*const c_char) = z42_set_panic_message;
//! # }
//! ```
//! ```compile_fail
//! use z42::interop::ffi::z42_last_error;
//! ```
mod state;
pub use state::{pin_owned_buffer, release_owned_buffer, pinned_owned_buffer_count};
#[cfg(feature = "native-interop")]
pub use state::{register_native_type, resolve_native_type, native_type_count};

// Keep the original public module name for consumers that import the C entries directly.
#[cfg(feature = "native-interop")]
#[path = "ffi.rs"]
pub mod exports;
#[cfg(feature = "native-interop")]
pub use exports::{z42_last_error, z42_register_type, z42_resolve_type, z42_set_panic_message};
#[cfg(feature = "native-interop")]
pub use z42_abi::{Z42Error, Z42TypeDescriptor_v1, Z42TypeRef};

#[cfg(feature = "native-interop")]
pub mod dispatch;
#[cfg(feature = "native-interop")]
pub mod error;
#[cfg(feature = "native-interop")]
pub mod marshal;
#[cfg(feature = "native-interop")]
pub mod registry;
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
mod state_tests;

pub(crate) fn state_for_vm(providers: &'static providers::NativeRegistry) -> state::State { state::State::new(providers) }

pub mod providers;
pub mod module;
pub use module::{register_native_module, resolve_native_module};

#[cfg(any(feature = "native-interop", feature = "component-loading"))]
pub mod install;
#[cfg(feature = "native-interop")]
pub use install::{load_library, guess_register_symbol};
#[cfg(feature = "component-loading")]
pub use install::load_native_module;
mod native_call;
mod native_value;
pub(crate) use native_call::invoke_export;

fn resolve_native_symbol(
    ctx: &crate::vm::VmContext,
    library: &str,
    symbol: &str,
) -> anyhow::Result<*mut std::ffi::c_void> {
    use crate::loader::native;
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
