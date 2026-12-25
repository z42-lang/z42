//! Unified Rust interface layer sitting above the pure C API crate [`z42_abi`].
//!
//! - `engine` (`feature = "engine"`, `no_std`): internal Tier 2 engine protocols,
//!   flat IR, `VmLayout`, scalar/memory fast-path primitives, and `*Service` vtables.
//! - [`panic_hook`] (`no_std`): process-lifetime panic forwarding hook for `extern "C"` shims.
//! - `module` / `socket_error` (`feature = "std"`): authoring helpers for native modules
//!   and cross-platform Winsock/POSIX socket error mapping.
//! - `types` / `traits` / `native_helpers` + embedded proc macros (`feature = "types"`):
//!   ergonomic Rust type bindings and `#[z42_rs::builtins]` / `#[z42_rs::methods]` macros.
//!
//! `z42-rs` never depends on the VM implementation crate.

#![cfg_attr(not(feature = "std"), no_std)]

#[cfg(feature = "engine")]
extern crate alloc;

#[cfg(feature = "engine")]
pub mod engine;
pub mod panic_hook;

#[cfg(feature = "std")]
pub mod module;
#[cfg(feature = "std")]
pub mod socket_error;

#[cfg(feature = "types")]
pub mod native_helpers;
#[cfg(feature = "types")]
pub mod traits;
#[cfg(feature = "types")]
pub mod types;

/// One-stop import for users implementing native types.
#[cfg(feature = "types")]
pub mod prelude {
    pub use crate::traits::{Visitor, Z42Traceable, Z42Type};
    pub use crate::types::{Descriptor, Z42Args, Z42Error, Z42TypeRef, Z42Value};
    pub use ::z42_macros::{builtins, methods, module, trait_impl, Z42Type as DeriveZ42Type};
}

// Re-export embedded macros at crate root so users can `#[z42_rs::methods(...)]` /
// `#[z42_rs::builtins]` / `#[derive(z42_rs::Z42Type)]` without importing `z42_macros`.
#[cfg(feature = "types")]
pub use ::z42_macros::{builtins, methods, module, trait_impl, Z42Type};

pub use z42_abi;

/// Emit paired declaration-only (`invoke: None`) and backend (`invoke: Some`)
/// [`z42_abi::module::Z42NativeFunction`] descriptor tables from a single signature list.
/// Works in both `no_std` declaration-only and `std` backend builds.
#[macro_export]
macro_rules! native_descriptors {
    (
        decl: $decl:ident,
        impl: $impl_:ident,
        backend_cfg: $cfg:meta,
        entries: {
            $($entry:ident => ($name:literal, [$($parameter:expr),*], $result:expr, $flags:expr)),* $(,)?
        }
    ) => {
        static $decl: &[$crate::z42_abi::module::Z42NativeFunction] = &[$(
            $crate::z42_abi::module::Z42NativeFunction {
                name: $crate::z42_abi::module::Z42NativeText::new($name),
                parameters: $crate::z42_abi::module::Z42NativeParameters::new(&[$($parameter),*]),
                result: $result,
                flags: $flags,
                invoke: None,
            }
        ),*];
        #[$cfg]
        static $impl_: &[$crate::z42_abi::module::Z42NativeFunction] = &[$(
            $crate::z42_abi::module::Z42NativeFunction {
                name: $crate::z42_abi::module::Z42NativeText::new($name),
                parameters: $crate::z42_abi::module::Z42NativeParameters::new(&[$($parameter),*]),
                result: $result,
                flags: $flags,
                invoke: Some($entry),
            }
        ),*];
    };
    (
        impl: $impl_:ident,
        entries: {
            $($entry:ident => ($name:literal, [$($parameter:expr),*], $result:expr, $flags:expr)),* $(,)?
        }
    ) => {
        static $impl_: &[$crate::z42_abi::module::Z42NativeFunction] = &[$(
            $crate::z42_abi::module::Z42NativeFunction {
                name: $crate::z42_abi::module::Z42NativeText::new($name),
                parameters: $crate::z42_abi::module::Z42NativeParameters::new(&[$($parameter),*]),
                result: $result,
                flags: $flags,
                invoke: Some($entry),
            }
        ),*];
    };
}
