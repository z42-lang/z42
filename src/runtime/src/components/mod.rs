//! Component protocol, provider loading and per-VM lifetime management.
//!
//! Public C registration entries are re-exported at the domain root while `ffi` stays private:
//! ```
//! use z42::components::{abi, z42_component_register_shared, z42_component_register_static};
//! let _: unsafe extern "C" fn(abi::ComponentId, Option<abi::ComponentInit>) -> abi::ComponentStatus =
//!     z42_component_register_static;
//! let _: unsafe extern "C" fn(abi::ComponentId, Option<abi::ComponentInit>) -> abi::ComponentStatus =
//!     z42_component_register_shared;
//! ```
//! ```compile_fail
//! use z42::components::ffi::z42_component_register_static;
//! ```
pub mod abi;
#[doc(hidden)]
pub mod bridge;
pub(crate) mod api;
mod catalog;
mod instance;
mod options;
mod static_factories;
mod backends;
#[cfg(feature = "interp")]
pub(crate) mod interp;
#[cfg(feature = "jit")]
pub(crate) mod jit_rt;
mod backend_library;
mod profiling;
mod profiler_cabi;
#[cfg(feature = "debugger-hooks")]
mod debugger_cabi;

mod execution_roles;
#[cfg(test)] mod capability_api_tests;
#[cfg(test)] mod component_tests;
#[cfg(test)] mod backend_tests;

#[cfg(test)] mod profiling_tests;
#[cfg(test)] mod profiler_cabi_tests;

// C ABI declarations: src/runtime/include/z42_components.h, included by z42.h.
mod ffi;
pub use ffi::{z42_component_register_shared, z42_component_register_static};
#[cfg(not(feature = "static-embedding"))]
pub use ffi::z42_linked_components_init;
