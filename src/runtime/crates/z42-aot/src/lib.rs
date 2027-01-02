//! `z42-aot` — Ahead-of-Time native execution runtime component for the z42 VM
//! (pure C ABI, zero Cranelift, zero linkage against `z42` Core).

pub mod component;
mod runtime;

pub use component::z42_aot_init;
