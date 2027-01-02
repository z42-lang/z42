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
//! ```compile_fail
//! use z42::host::prepare_profiler;
//! ```
//! ```compile_fail
//! use z42::host::profiler_loaded;
//! ```
//! ```compile_fail
//! use z42::host::write_heap_snapshot;
//! ```
//! ```
//! use z42::host::{z42_host_last_error, z42_host_set_stdout_sink, Z42Error, Z42Host, Z42HostStatus, Z42WriteSinkFn};
//! use std::ffi::c_void;
//! let _: unsafe extern "C" fn(*mut Z42Host, Z42WriteSinkFn, *mut c_void) -> Z42HostStatus = z42_host_set_stdout_sink;
//! let _: unsafe extern "C" fn(*mut Z42Host) -> Z42Error = z42_host_last_error;
//! ```
mod c_config;
mod ffi;
mod desktop;
mod c_error;
mod c_marshal;
mod session;

pub mod error {
    //! Host ABI status codes returned to C callers (canonical definition in `z42_abi::host`).
    pub use z42_abi::host::Z42HostStatus;
}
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
pub use crate::loader::{FileKind, FileResolver};
pub use crate::metadata::Module;
pub use crate::object::Value;
pub use crate::pal::fs::Vfs;
pub use crate::vm::aot_compile::{compile_aot_package, AotCompileOptions, AotEmitKind};
pub use crate::vm::app_state::{program_args, set_program_args};
pub use crate::vm::program::{default_mode, execution_available, LoadOptions, LoadedProgram};
#[cfg(feature = "debugger-hooks")]
pub use crate::vm::program::{DebugRegisterValue, DebugRegisters, DebugStopReason, DebugThreadId, DebugStepMode};
pub use crate::vm::VmExtensions;
pub use z42_zpkg::{image::PackageImage, ExecMode};
#[cfg(test)]
pub(crate) use ffi::assert_preserves_last_error;

/// Replace the application's VFS for subsequent loads.
pub fn install_vfs(vfs: std::sync::Arc<dyn crate::pal::fs::Vfs>) -> Z42HostStatus {
    match session::current().and_then(|token| session::set_vfs(token, vfs)) {
        Ok(()) => {
            c_error::clear_error();
            Z42HostStatus::Ok
        }
        Err(failure) => c_error::set_error(failure.status, format!("install_vfs: {}", failure.message)),
    }
}

// C embedding declarations: src/runtime/include/z42_host.h, included by z42.h.
pub use z42_abi::host::{
    Z42BreakpointFn, Z42Entry, Z42EntryRef, Z42ExecMode, Z42FileRequest, Z42FileResolverFn,
    Z42FileWriter, Z42Host, Z42HostConfig, Z42HostRef, Z42HostStatus, Z42Module, Z42ModuleRef,
    Z42WriteSinkFn, Z42_FILE_KIND_RUNTIME_CONFIG, Z42_FILE_KIND_ZBC, Z42_FILE_KIND_ZPKG,
    Z42_FILE_STATUS_ERROR, Z42_FILE_STATUS_FOUND, Z42_FILE_STATUS_NOT_FOUND,
    Z42_HOST_ABI_VERSION, Z42_HOST_CONFIG_MIN_SIZE,
};
#[cfg(all(feature = "static-embedding", feature = "debugger-hooks"))]
pub use ffi::z42_host_add_breakpoint;
#[cfg(all(feature = "static-embedding", feature = "debugger-hooks", not(target_arch = "wasm32")))]
pub use ffi::z42_host_debug_connect;
pub use ffi::{
    z42_host_file_write, z42_host_initialize, z42_host_initialize_desktop, z42_host_invoke, z42_host_last_error,
    z42_host_load_bytes, z42_host_poll, z42_host_resolve_entry, z42_host_run_app,
    z42_host_set_stderr_sink, z42_host_set_stdout_sink, z42_host_shutdown,
};
pub use z42_abi::{Z42Error, Z42Value, Z42_VALUE_TAG_I64};

#[cfg(test)]
mod embedding_tests;
#[cfg(all(feature = "cli", feature = "debugger-hooks", not(target_arch = "wasm32")))]
pub(crate) mod debug_wire;
