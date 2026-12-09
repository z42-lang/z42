//! Public execution entry points.

#![allow(unused_imports)]
use super::*;
use crate::metadata::{Function, Module};
use crate::{
    zpkg::{BranchTargets, Terminator},
    object::Value,
};
use crate::vm::VmContext;
use anyhow::{bail, Context, Result};
use std::collections::HashMap;

// ── Public entry points ──────────────────────────────────────────────────────

/// Entry point: run a function with the given arguments.
pub fn run(ctx: &VmContext, module: &Module, func: &Function, args: &[Value]) -> Result<()> {
    let mut outcome = exec_function(ctx, module, func, args)?;
    if matches!(outcome, ExecOutcome::Suspended) {
        outcome = crate::exec::async_cont::block_on_continuation(ctx, module)?;
    }
    match outcome {
        ExecOutcome::Returned(_) => Ok(()),
        ExecOutcome::Thrown(val) => bail!("{}", crate::exec::exception::format_uncaught(&val, ctx, module)),
        ExecOutcome::Suspended => bail!("entry `{}` remained suspended", func.name),
    }
}

/// Variant of [`run`] that returns the function's return value (if any)
/// instead of discarding it. Used by integration tests and by embedders
/// that need the result of a script entry point. Mirrors `run` in every
/// other respect (errors, exception conversion).
pub fn run_returning(
    ctx: &VmContext,
    module: &Module,
    func: &Function,
    args: &[Value],
) -> Result<Option<Value>> {
    let mut outcome = exec_function(ctx, module, func, args)?;
    if matches!(outcome, ExecOutcome::Suspended) {
        outcome = crate::exec::async_cont::block_on_continuation(ctx, module)?;
    }
    match outcome {
        ExecOutcome::Returned(v) => Ok(v),
        ExecOutcome::Thrown(val) => bail!("{}", crate::exec::exception::format_uncaught(&val, ctx, module)),
        ExecOutcome::Suspended => bail!("entry `{}` remained suspended", func.name),
    }
}

// ── Frame ────────────────────────────────────────────────────────────────────
