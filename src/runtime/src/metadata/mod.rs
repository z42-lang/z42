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
//! use z42::metadata::ThreadRuntimeState;
//! ```
pub mod ids;
pub(crate) mod types;
pub mod resolve;
pub mod dispatch;
mod function;
mod module;
mod sites;
#[cfg_attr(not(feature = "interp"), allow(dead_code))]
mod suspend_liveness;
pub(crate) use function::{block_position, protected_range};
pub use function::{Function, OwnerInitCell};
#[cfg_attr(not(feature = "interp"), allow(unused_imports))]
pub(crate) use suspend_liveness::is_suspend_builtin_name;
pub use module::Module;

pub use crate::zpkg::ir::CmpOp;
pub use z42_interp::SuperInstr;

#[cfg(all(test, z42_test_facade))]
mod runtime_tests;

pub(crate) mod reflection;
mod state;
pub use state::RuntimeState;
pub(crate) use state::{QueryCacheUsage, ThreadRuntimeState, TypeQueries};

pub mod statics;
pub mod builtins;
