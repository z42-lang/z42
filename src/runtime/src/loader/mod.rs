//! Package loading, dependency discovery and load-context lifetime.
//!
//! Public C registration entries are re-exported at the domain root while `ffi` stays private:
//! ```
//! use std::ffi::c_char;
//! use z42::loader::{linked::NativeSymbolResolver, z42_native_register_shared, z42_native_register_static};
//! let _: unsafe extern "C" fn(*const c_char, Option<NativeSymbolResolver>) -> u32 =
//!     z42_native_register_static;
//! let _: unsafe extern "C" fn(*const c_char, Option<NativeSymbolResolver>) -> u32 =
//!     z42_native_register_shared;
//! ```
//! ```compile_fail
//! use z42::loader::ffi::z42_native_register_static;
//! ```
pub mod package;
pub mod locate;
pub mod lazy;
mod package_identity;
pub mod contexts;
pub mod availability;
pub use package::DecodedProgram;
pub use locate::{extract_import_namespaces, resolve_dependency, resolve_namespace};
pub use locate::namespace_index::ZpkgCandidate;
pub use lazy::LazyLoader;

mod context_gc;
pub mod fusion_inputs;

mod state;
pub use state::LoaderState;

pub mod image_cache;
pub mod native;
pub mod linked;
#[cfg(any(feature = "native-interop", feature = "component-loading"))]
pub(crate) mod code;
pub(crate) mod native_paths;

mod runtime;
pub use runtime::RuntimeLoader;
pub(crate) use runtime::ModuleLoadObserver;

mod decode;
mod dependency_candidates;
mod eager;
mod file_resolver;
pub use file_resolver::{FileKind, FileResolver};
mod prelude;
pub(crate) mod program;
pub(crate) use program::{prepare_program_availability, prepare_startup, StartupPackages};
pub use decode::{decode_program_file, decode_program_bytes, build_block_indices};
pub(crate) use decode::{configured_fusion, decode_program_bytes_cached, FUSION_INPUTS};

mod native_policy;
pub use native_policy::NativeLoading;
pub use image_cache::{ImageCache, content_id};
pub use package::merge::merge_modules;
pub(crate) use native_policy::NativeOrigin;

// C ABI declarations: src/runtime/include/z42_native.h, included by z42.h.
mod ffi;
pub use ffi::{z42_native_register_shared, z42_native_register_static};

#[cfg(test)]
pub(crate) mod test_support;
