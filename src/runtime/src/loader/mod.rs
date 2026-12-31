//! Package loading, dependency discovery and load-context lifetime.
//!
//! Public C registration entries are re-exported at the domain root while `ffi` and internal modules stay private:
//! ```
//! use std::ffi::c_char;
//! use z42::loader::{NativeModuleEntry, z42_native_register_shared, z42_native_register_static};
//! let _: unsafe extern "C" fn(*const c_char, Option<NativeModuleEntry>) -> u32 =
//!     z42_native_register_static;
//! let _: unsafe extern "C" fn(*const c_char, Option<NativeModuleEntry>) -> u32 =
//!     z42_native_register_shared;
//! ```
//! ```
//! use z42::loader::{
//!     build_block_indices, decode_program_bytes, decode_program_file, merge_modules,
//!     DecodedProgram, FileKind, FileResolver, ImageCache, NativeLoading, ZpkgCandidate,
//! };
//! let _ = (build_block_indices, decode_program_bytes, merge_modules);
//! let _: NativeLoading = NativeLoading::default();
//! let _ = FileKind::Zpkg;
//! let _: Option<&dyn FileResolver> = None;
//! let _: Option<DecodedProgram> = None;
//! let _: Option<ImageCache> = None;
//! let _: Option<ZpkgCandidate> = None;
//! ```
//! ```compile_fail
//! use z42::loader::ffi::z42_native_register_static;
//! ```
//! ```compile_fail
//! use z42::loader::package::DecodedProgram;
//! ```
//! ```compile_fail
//! use z42::loader::native_library::Libraries;
//! ```
//! ```compile_fail
//! use z42::loader::contexts::ContextRegistry;
//! ```
//! ```compile_fail
//! use z42::loader::lazy::LazyLoader;
//! ```
pub(crate) mod package;
pub(crate) mod locate;
pub(crate) mod lazy;
mod package_identity;
pub(crate) mod contexts;
pub(crate) mod availability;
pub use package::DecodedProgram;
pub use locate::{extract_import_namespaces, resolve_dependency, resolve_namespace};
pub use locate::namespace_index::ZpkgCandidate;
pub use lazy::LazyLoader;

mod context_gc;

mod state;
pub use state::LoaderState;

pub(crate) mod image_cache;
pub(crate) mod native_library;
pub(crate) mod linked_modules;
pub use linked_modules::NativeModuleEntry;
#[cfg(any(feature = "native-interop", feature = "component-loading"))]
pub(crate) mod code;
pub(crate) mod native_paths;

mod runtime;
pub use runtime::RuntimeLoader;
pub(crate) use runtime::{LoaderHooks, ReflectionScope};

mod decode;
mod dependency_candidates;
mod eager;
mod file_resolver;
pub use file_resolver::{FileKind, FileResolver};
mod prelude;
pub(crate) mod program;
pub(crate) use program::{prepare_program_availability, prepare_startup, StartupPackages};
pub use decode::{decode_program_file, decode_program_bytes, build_block_indices};
pub(crate) use decode::decode_program_bytes_cached;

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

/// Both suffixes use the same compiled image format and package name.
fn compiled_stem(file: &str) -> Option<&str> {
    file.strip_suffix(".zbin").or_else(|| file.strip_suffix(".zpkg"))
}

fn compiled_name(package: &str, path: Option<&str>) -> String {
    let suffix = if path.is_some_and(|p| p.ends_with(".zbin")) { "zbin" } else { "zpkg" };
    format!("{package}.{suffix}")
}
