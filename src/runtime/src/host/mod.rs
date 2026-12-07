//! Shared Rust host services and C embedding adapters.
//!
//! Component management stays private to the VM. Ordinary hosts load and invoke programs.
//!
//! ```compile_fail
//! fn raw_context(program: &z42::host::LoadedProgram) {
//!     let _ = program.context();
//! }
//! ```
//! ```compile_fail
//! use z42::host::component_ids;
//! ```
//! ```compile_fail
//! use z42::host::component_interface;
//! ```
//! ```compile_fail
//! use z42::host::ComponentLease;
//! ```
//! ```compile_fail
//! use z42::host::ComponentOptions;
//! ```
//! ```compile_fail
//! use z42::host::BackendOptions;
//! ```
//! ```compile_fail
//! use z42::host::BackendSource;
//! ```
//! ```
//! use z42::host::{LoadOptions, LoadedProgram};
//! let mut request = LoadOptions::default();
//! let _ = LoadedProgram::load_bytes;
//! request.native.allow_runtime = false;
//! request.allow_profiling = false;
//! ```
//! ```compile_fail
//! use z42::vm::program::LoadedProgram;
//! ```
//! ```
//! use z42::host::{FileKind, FileResolver};
//! let _: Option<&dyn FileResolver> = None;
//! let _ = FileKind::Zpkg;
//! ```
//! ```compile_fail
//! use z42::host::LoadOptions;
//! let _ = LoadOptions::default().search_dirs;
//! ```
//! The directory of the loaded program is registered by `LoadedProgram::load_file`, not by the host:
//! ```compile_fail
//! use z42::host::LoadOptions;
//! let _ = LoadOptions::default().native.program_dirs;
//! ```
//! ```compile_fail
//! use z42::host::LoadOptions;
//! let _ = LoadOptions::default().native.with_program_directory(std::path::Path::new(""));
//! ```
//! ```compile_fail
//! use z42::host::LoadedProgram;
//! let _ = LoadedProgram::load_file_with_package_search;
//! ```
//! C handle consumers import the owning host API rather than implementation files:
//! ```
//! use z42::host::{Z42Host, Z42Module, Z42Entry};
//! let _: (*mut Z42Host, *mut Z42Module, *mut Z42Entry) =
//!     (std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut());
//! ```
//! ```compile_fail
//! use z42::host::entry::Z42Entry;
//! ```
//! ```compile_fail
//! use z42::host::VmContext;
//! ```
//! ```compile_fail
//! use z42::host::module::Z42Module;
//! ```
//! ```
//! use z42::host::{z42_host_last_error, z42_host_set_stdout_sink, Z42Error, Z42Host, Z42HostStatus, Z42WriteSink};
//! use std::ffi::c_void;
//! let _: unsafe extern "C" fn(*mut Z42Host, Z42WriteSink, *mut c_void) -> Z42HostStatus = z42_host_set_stdout_sink;
//! let _: unsafe extern "C" fn(*mut Z42Host) -> Z42Error = z42_host_last_error;
//! ```
mod abi_config;
mod ffi;
mod last_error;
mod marshal;
mod session;
#[cfg(feature = "jit-test-support")]
pub(crate) use session::first_loaded_program;

pub mod error;
/// Rust embedding handles and operations over the shared host session.
pub mod rust;

/// Process crash reporting for native and Rust hosts.
pub mod signal {
    /// Install the process fatal-signal reporter using the configured crash directory.
    pub fn install() {
        crate::diagnostics::install_crash_report(|| crate::config::runtime_config().crash_dir.as_deref());
    }
}

pub use crate::config::{RuntimeConfig, VmConfig};
pub use crate::diagnostics::{prepare_profiler, profiler_loaded, write_heap_snapshot};
pub use crate::loader::{FileKind, FileResolver};
pub use crate::metadata::Module;
pub use crate::object::Value;
pub use crate::pal::fs::Vfs;
pub use crate::vm::app_state::{program_args, set_program_args};
pub use crate::vm::program::{default_mode, execution_available, LoadOptions, LoadedProgram};
#[cfg(feature = "debugger-hooks")]
pub use crate::vm::program::{DebugRegisterValue, DebugRegisters, DebugStopReason, DebugThreadId, StepMode};
pub use crate::vm::VmExtensions;
pub use z42_zpkg::{image::PackageImage, ExecMode};
pub use ffi::install_vfs;
#[cfg(test)]
pub(crate) use ffi::assert_preserves_last_error;

// C embedding declarations: src/runtime/include/z42_host.h, included by z42.h.
pub use abi_config::{
    Z42ExecMode, Z42FileRequest, Z42FileResolverFn, Z42FileWriter, Z42HostConfig, Z42WriteSink,
    Z42_HOST_ABI_VERSION,
};
pub use error::Z42HostStatus;
pub use ffi::{
    Z42Entry, Z42Host, Z42Module, z42_file_write, z42_host_initialize, z42_host_invoke,
    z42_host_last_error, z42_host_load_bytes, z42_host_resolve_entry, z42_host_run_app,
    z42_host_set_stderr_sink, z42_host_set_stdout_sink, z42_host_shutdown,
};
pub use z42_abi::{Z42Error, Z42Value, Z42_VALUE_TAG_I64};

#[cfg(test)]
mod embedding_tests;
