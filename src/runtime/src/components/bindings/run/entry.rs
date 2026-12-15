//! Public execution entry points.

use super::exec_function;
use crate::{metadata::{Function, Module}, object::Value, vm::VmContext};
use anyhow::Result;

/// Run a function and discard the ordinary return value.
pub fn run(ctx: &VmContext, module: &Module, func: &Function, args: &[Value]) -> Result<()> {
    run_returning(ctx, module, func, args).map(drop)
}

pub fn run_returning(
    ctx: &VmContext,
    module: &Module,
    func: &Function,
    args: &[Value],
) -> Result<Option<Value>> {
    crate::exec::outcome::diagnostic_entry(ctx, module, &func.name, || {
        exec_function(ctx, module, func, args)
    })
}
