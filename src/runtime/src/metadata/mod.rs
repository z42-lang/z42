//! VM-owned linked definitions, identities and execution caches.
//!
//! Registry assembly and reflection payloads are crate-internal; the identity,
//! dispatch, resolution, statics and builtin catalogs are the stable surface.
//! ```compile_fail
//! use z42::metadata::types;
//! ```
//! ```compile_fail
//! use z42::metadata::dispatch::ic;
//! ```
//! ```compile_fail
//! use z42::metadata::ids::func_table;
//! ```
//! ```compile_fail
//! use z42::metadata::ThreadMetadataState;
//! ```
pub mod ids;
pub(crate) mod types;
pub mod resolve;
pub mod dispatch;
mod function;
pub(crate) mod lowered_ir;
mod module;
pub(crate) mod private_imports;
pub(crate) mod private_dispatch;
pub(crate) mod private_binding;
pub(crate) use private_dispatch::declaration_owner_name;
mod sites;
#[cfg_attr(not(feature = "interp"), allow(dead_code))]
mod suspend_liveness;
pub(crate) use function::{block_position, protected_range, ForwardShape};
pub use function::{Function, OwnerInitCell};
pub use module::Module;
pub(crate) use module::PrivateReference;

pub use crate::zpkg::ir::CmpOp;

#[cfg(test)]
mod runtime_tests;

pub(crate) mod reflection;
mod query_memo;
mod state;
pub use state::MetadataState;
pub(crate) use state::{CachedElemMode, QueryCacheUsage, RetiredLookups, ThreadMetadataState, TypeQueries};

pub mod statics;
pub mod builtin_catalog;
