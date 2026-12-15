//! The slow paths of the execution loop (`exec_function_body`), kept out of line so
//! they do not take registers / stack from the hot dispatch loop: `ref` / `out`
//! parameter copy-in, exception unwinding to a local handler, internal-error
//! location, and the label-map branch fallback. See the 「热循环布局」 note in
//! `exec_instr.rs`.

use crate::exec::outcome::ExecOutcome;
use crate::metadata::{Function, Module};
use crate::object::Value;
use crate::vm::VmContext;
use anyhow::{Context, Result};

use crate::exec::ops::references::deref_ref;
use super::{find_handler, run_ref_writebacks, Frame};

use z42_interp::unwind::{Origin, Unwind};

#[cold]
#[inline(never)]
pub(super) fn read_ref(ctx: &VmContext, idx: u32, frame_id: u32)
    -> Result<Option<(crate::object::RefKind, Value)>> {
    let kind = ctx.exec().ref_kind(idx, frame_id)?;
    let value = deref_ref(&kind, ctx)?;
    Ok(Some((kind, value)))
}

/// Only instruction results encode suspension as null plus a pending chain.
/// Explicit throws and injected resume exceptions never use that encoding.
#[cold]
#[inline(never)]
pub(super) fn instruction_exit(
    ctx: &VmContext, module: &Module, func: &Function, frame: &mut Frame,
    block_idx: &mut usize, value: Value,
) -> Result<Option<ExecOutcome>> {
    if matches!(value, Value::Null) && ctx.exec().has_async_cont() {
        return Ok(Some(ExecOutcome::Suspended));
    }
    Ok(transfer(ctx, module, func, frame, Origin::Callee, *block_idx, value)?.apply(block_idx, ExecOutcome::Thrown))
}

struct Fault<'a, 'args> {
    ctx: &'a VmContext,
    module: &'a Module,
    func: &'a Function,
    frame: &'a mut Frame<'args>,
}

impl z42_interp::unwind::Host<Value> for Fault<'_, '_> {
    type Error = anyhow::Error;

    fn record_throw(&self, block: usize, value: &Value) {
        let end = self.func.blocks.get(block).map_or(0, |b| b.instructions.len());
        let site = self.func.linear_offset(block as u32, end as u32);
        crate::exec::exception::record_throw(self.ctx, self.module, value, site);
    }

    fn ensure_trace(&self, value: &Value) {
        crate::exec::exception::populate_stack_trace(value, self.ctx, self.module);
    }

    fn find(&self, block: usize, value: &Value) -> Option<usize> {
        find_handler(self.ctx, self.func, block, &self.module.type_registry, value, self.frame.type_param_env())
    }

    fn catch(&mut self, index: usize, value: Value, unwound: u32) -> Result<usize> {
        let entry = &self.func.exception_table()[index];
        crate::exec::exception::record_catch(self.ctx, &value, unwound);
        self.frame.set(entry.catch_reg, value);
        label_target(self.func, &entry.catch_label)
    }

    fn write_back(&self) -> Result<()> {
        run_ref_writebacks(self.frame, self.ctx)
    }
}

pub(super) fn transfer(
    ctx: &VmContext, module: &Module, func: &Function, frame: &mut Frame,
    origin: Origin, block: usize, value: Value,
) -> Result<Unwind<Value>> {
    z42_interp::unwind::unwind(&mut Fault { ctx, module, func, frame }, origin, block, value)
}

/// An internal VM error from an instruction, with its source location. The cause is
/// inlined into the message ahead of the location (fix-vm-error-display-loses-cause):
/// `e.context(..)` would make the location the topmost message, and `Display` (`{e}`)
/// shows only that.
#[cold]
#[inline(never)]
pub(super) fn locate_error(e: anyhow::Error, func: &Function, block_idx: usize, instr_idx: usize) -> anyhow::Error {
    let (line, col) = crate::zpkg::debug::resolve_line(func.line_table(), block_idx as u32, instr_idx as u32);
    let loc_str = if col > 0 { format!("line {line}, col {col}") } else { format!("line {line}") };
    anyhow::anyhow!("{}\n  at {} ({})", e, func.name, loc_str)
}

/// A branch target by label — the fallback when `Function::branch_targets` was not
/// precomputed (hand-built test functions), and for catch labels.
#[cold]
#[inline(never)]
pub(super) fn label_target(func: &Function, label: &str) -> Result<usize> {
    crate::metadata::block_position(func, label).with_context(|| format!("undefined block `{label}`"))
}
