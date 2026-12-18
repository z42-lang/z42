//! Standalone z42 baseline bytecode interpreter component (`z42-interp`).
//!
//! Depends exclusively on [`z42_abi`]: never links `z42` Core or `z42-zpkg`.
//! Exposes [`z42_interp_init`] providing [`z42_abi::component::BaselineEngineApi`]
//! and executes Core-lowered flat [`z42_abi::ir::IrFunction`] blocks using Core's
//! domain-scoped C ABI `*Service` tables and inline [`z42_abi::scalar`] operations.

pub mod component;
mod exec;
pub mod fusion;
mod integer;
mod runtime;
mod scalar_return;

pub use component::z42_interp_init;
pub use fusion::SuperInsn;
