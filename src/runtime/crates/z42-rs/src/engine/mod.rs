//! `no_std` internal Tier 2 engine protocols, flat IR, runtime layout,
//! shared scalar/memory fast-path primitives, and domain service vtables.

pub mod append;
pub mod field_expr;
pub mod guarded_field;
pub mod guarded_hash;
mod guarded_hash_probe;
pub mod guarded_key;
pub mod index_get;
pub mod ir;
pub mod layout;
pub mod reg_slab;
pub mod scalar;
pub mod seg_table;
pub mod services;

#[cfg(feature = "native-rt")]
pub mod native;
