//! Standalone z42 baseline bytecode interpreter component (`z42-interp`).
//!
//! Uses `z42-abi` for the component contract and `z42-rs` for shared engine types
//! and operations. Neither Core nor `z42-zpkg` is linked into the interpreter.
//! Exposes [`z42_interp_init`] providing [`z42_abi::component::BaselineEngineApi`]
//! and executes Core-lowered flat [`z42_rs::engine::ir::IrFunction`] blocks using Core's
//! domain-scoped C ABI `*Service` tables and inline [`z42_rs::engine::scalar`] operations.

pub mod component;
mod exec;
pub mod fusion;
mod runtime;
mod scalar_return;

pub use component::z42_interp_init;
pub use fusion::SuperInsn;
