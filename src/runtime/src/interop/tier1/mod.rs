//! Native type registration, C ABI exports and libffi dispatch.

pub use crate::exec::native::NativeCallError;

pub(crate) mod call;
pub mod dispatch;
pub mod error;
pub(super) mod ffi;

/// Original Tier 1 export paths for existing Rust consumers.
pub mod exports {
    pub use crate::exec::VmGuard;
    pub use super::ffi::{z42_last_error, z42_register_type, z42_resolve_type, z42_set_panic_message};
}
pub mod marshal;
pub mod registry;

#[cfg(test)]
mod dispatch_tests;
#[cfg(test)]
mod marshal_tests;
#[cfg(test)]
mod registry_tests;
