//! Unified runtime library. Optional execution backends live in independent crates.
//!
//! The executable uses a process C entry; CLI Rust implementation stays private:
//! ```compile_fail
//! use z42::host::cli::run_from;
//! ```
//! ```compile_fail
//! use z42::cli;
//! ```
//! ```compile_fail
//! use z42::host::entry_api::RuntimeEntry;
//! ```
//!
//! Backend path discovery is private to component management.
//! ```compile_fail
//! use z42::components::backend_library::resolve;
//! ```
//!
//! Core library builtin adapters and async task runtime stay crate-private:
//! ```compile_fail
//! use z42::corelib;
//! ```
//! ```compile_fail
//! use z42::corelib::net::tcp::TcpState;
//! ```
//! ```compile_fail
//! use z42::tasks;
//! ```
extern crate self as z42;
pub use z42_zpkg as zpkg;
#[cfg(feature = "cli")]
pub(crate) mod tracing {
    macro_rules! log_event {
        ($level:ident, $($tt:tt)*) => {{
            let level = crate::diagnostics::log_filter::LogLevel::$level;
            if crate::diagnostics::log_filter::log_enabled(level, module_path!()) {
                crate::diagnostics::log_filter::log_emit(level, module_path!(), format_args!($($tt)*));
            }
        }};
    }
    #[allow(unused_macros)]
    macro_rules! log_trace { ($($tt:tt)*) => { crate::tracing::log_event!(Trace, $($tt)*) }; }
    #[allow(unused_macros)]
    macro_rules! log_debug { ($($tt:tt)*) => { crate::tracing::log_event!(Debug, $($tt)*) }; }
    #[allow(unused_macros)]
    macro_rules! log_info  { ($($tt:tt)*) => { crate::tracing::log_event!(Info,  $($tt)*) }; }
    #[allow(unused_macros)]
    macro_rules! log_warn  { ($($tt:tt)*) => { crate::tracing::log_event!(Warn,  $($tt)*) }; }
    #[allow(unused_macros)]
    macro_rules! log_error { ($($tt:tt)*) => { crate::tracing::log_event!(Error, $($tt)*) }; }
    #[allow(unused_imports)]
    pub(crate) use log_event;
    #[allow(unused_imports)]
    pub(crate) use log_trace as trace;
    #[allow(unused_imports)]
    pub(crate) use log_debug as debug;
    #[allow(unused_imports)]
    pub(crate) use log_info as info;
    #[allow(unused_imports)]
    pub(crate) use log_warn as warn;
    #[allow(unused_imports)]
    pub(crate) use log_error as error;
}
#[cfg(not(feature = "cli"))]
pub(crate) mod tracing {
    macro_rules! noop {
        ($($tt:tt)*) => {
            if false {
                let _ = format_args!($($tt)*);
            }
        };
    }
    #[allow(unused_imports)]
    pub(crate) use noop as trace;
    #[allow(unused_imports)]
    pub(crate) use noop as debug;
    #[allow(unused_imports)]
    pub(crate) use noop as info;
    #[allow(unused_imports)]
    pub(crate) use noop as warn;
    #[allow(unused_imports)]
    pub(crate) use noop as error;
}
#[cfg(feature = "cli")]
mod cli;
#[doc(hidden)]
pub mod vm;
#[doc(hidden)]
pub mod exec;
pub(crate) mod tasks;
#[doc(hidden)]
pub mod loader;
#[doc(hidden)]
pub mod metadata;
#[doc(hidden)]
pub mod diagnostics;
#[doc(hidden)]
pub mod threads;
#[doc(hidden)]
pub mod object;
#[doc(hidden)]
pub mod gc;
#[doc(hidden)]
pub mod pal;
pub(crate) mod corelib;
#[doc(hidden)]
pub mod interop;
pub mod host;
#[doc(hidden)]
pub mod config;
/// Same-build component contracts; VM management remains crate-private.
#[doc(hidden)]
pub mod components;

#[cfg(all(feature = "shared-core", any(feature = "mimalloc-alloc", feature = "dhat-heap")))]
compile_error!("shared-core runtime packs require the system allocator; custom allocators belong to a final static host");


// Final Core linkage composition. Entries are borrowed only on first module use;
// recording a function pointer must not run the module's descriptor or VM callbacks.
pub(crate) const LINKED_NATIVE_MODULES: &[(&str, z42_abi::module::Z42NativeModuleEntryFn)] = &[
    #[cfg(feature = "repl")]
    ("z42_repl", z42_repl::z42_repl_module),
    #[cfg(feature = "bundled-compression")]
    ("z42_compression", z42_compression::z42_compression_module),
];
