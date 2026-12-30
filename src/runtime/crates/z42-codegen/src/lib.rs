//! Shared Tier 0 native frame protocol, runtime helpers, IC layouts, and
//! optional Cranelift IR translator used by `z42-jit` and `z42-aot`.
//!
//! Runtime execution modules (`engine`, `services`, `frame`, `ic`, `ref_args`, `helpers`)
//! compile without Cranelift so `z42-aot` runs on Cranelift-free targets (such
//! as iOS devices). Enabling `feature = "cranelift"` exposes `imports`, `rodata`,
//! and `translate` for online JIT and offline AOT compilation.

pub mod engine;
pub mod frame;
pub mod helpers;
pub mod ic;
pub mod ref_args;
pub mod services;

#[cfg(feature = "cranelift")]
pub mod imports;
#[cfg(feature = "cranelift")]
pub mod rodata;
#[cfg(feature = "cranelift")]
pub mod translate;
