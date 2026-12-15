//! Register-based bytecode interpreter backend.
//! Execution control, instruction adapters and register frames are owned separately.

#[cfg(test)]
pub(crate) mod call_probe;
pub mod engine;
pub(crate) mod frame;
pub(crate) mod ops;
mod resume;
pub(crate) mod run;

pub(crate) use run::{run, run_returning};
