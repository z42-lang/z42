//! `z42-aot` — Ahead-of-Time native execution engine and offline Cranelift object compiler
//! component for the z42 VM (pure C ABI, zero linkage against `z42` Core).

pub mod component;
#[cfg(feature = "compiler")]
pub mod offline;
mod runtime;

pub use component::z42_aot_init;
