//! Interop-owned per-VM buffers and optional Tier 1 native ABI support.
//! Buffer pinning is available on every target. External type registration,
//! libffi dispatch and dynamic loading require `native-interop`.
mod state;
pub use state::{pin_owned_buffer, release_owned_buffer, pinned_owned_buffer_count};
#[cfg(feature = "native-interop")]
pub use state::{register_native_type, resolve_native_type, native_type_count};

#[cfg(feature = "native-interop")]
mod tier1;

#[cfg(feature = "native-interop")]
pub use tier1::{dispatch, error, exports, marshal, registry};
#[cfg(feature = "native-interop")]
pub use registry::{MethodEntry, RegisteredType};
#[cfg(feature = "native-interop")]
pub(crate) use tier1::call::call_registered;
#[cfg(feature = "native-interop")]
pub(crate) use tier1::error::install_native_panic_forwarder;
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
