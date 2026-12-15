//! Function entry, activation lifetime, instruction loop and exception unwinding.
mod entry;
pub(in crate::components::bindings) mod exec_support;
mod exec_body_cold;

use super::frame::Frame;
use super::ops::{self, exec_instr};
use crate::metadata::{Function, Module};
use crate::object::Value;
use crate::vm::VmContext;
use anyhow::Result;
use crate::exec::outcome::ExecOutcome;
use exec_body_cold::{instruction_exit, label_target, locate_error, transfer};
use z42_interp::unwind::{Origin, Unwind};
pub use entry::{run, run_returning};
pub(crate) use exec_support::{exec_function, exec_function_with_type_args, exec_function_from_regs, exec_function_from_receiver_regs};
use exec_support::{enter_frame, try_osr, run_ref_writebacks, find_handler};

pub(crate) type ResumeEntry = z42_interp::resume::ResumeEntry<Value>;

pub(crate) fn resume_function_body(
    ctx: &VmContext,
    module: &Module,
    func: &Function,
    mut frame: Frame,
    entry: ResumeEntry,
) -> Result<ExecOutcome> {
    // A delivered value is already in the register file. A throw lives only in
    // ResumeEntry until dispatch installs it in the catch register or propagates it.
    let thrown_root = match &entry {
        ResumeEntry::ThrowAt { thrown, .. } if thrown.is_heap_ref() => Some(ctx.heap().pin_all([*thrown])),
        _ => None,
    };
    let mut guard = enter_frame(ctx, func, &mut frame)?;
    let mut frame = guard.frame();
    crate::threads::safepoint::check_safepoint(ctx);
    #[cfg(feature = "debugger-hooks")]
    let debugger = crate::exec::engine::debugger_activation(ctx);
    if func.resolved.get().is_none() {
        crate::metadata::resolve::resolve_function_tokens(func, module, &ctx.resolve_services());
    }
    let (start_block, start_instr) = match entry {
        ResumeEntry::At { block_idx, instr_idx } => (block_idx, instr_idx),
        ResumeEntry::ThrowAt { block_idx, thrown } => {
            match transfer(ctx, module, func, &mut frame, Origin::Callee, block_idx, thrown)? {
                Unwind::Catch(target) => (target, 0),
                Unwind::Propagate(val) => return Ok(ExecOutcome::Thrown(val)),
            }
        }
    };
    drop(thrown_root);
    let outcome = {
        #[cfg(feature = "debugger-hooks")]
        if let Some(debugger) = debugger.as_ref() {
            execute_resumed::<true>(
                ctx,
                module,
                func,
                &mut frame,
                start_block,
                start_instr,
                Some((debugger.backend, debugger.thread)),
            )?
        } else {
            execute_resumed::<false>(ctx, module, func, &mut frame, start_block, start_instr, None)?
        }
        #[cfg(not(feature = "debugger-hooks"))]
        {
            execute_resumed::<false>(ctx, module, func, &mut frame, start_block, start_instr)?
        }
    };
    if matches!(outcome, ExecOutcome::Returned(None))
        && (func.method_flags & crate::zpkg::ir::METHOD_FLAG_SRET != 0)
    {
        let sret_val = frame.get(func.param_count as u32)?.clone();
        let (idx, owner) =
            crate::exec::ops::object::struct_leaf::as_struct_ref(&sret_val, "async resumed sret")?;
        let boxed = crate::exec::ops::structs::box_struct_slot(ctx, idx, owner)?;
        return Ok(ExecOutcome::Returned(Some(boxed)));
    }
    Ok(outcome)
}

#[inline(never)]
fn execute_resumed<const DEBUG: bool>(
    ctx: &VmContext,
    module: &Module,
    func: &Function,
    frame: &mut Frame,
    start_block: usize,
    start_instr: usize,
    #[cfg(feature = "debugger-hooks")] debugger: Option<(
        &dyn crate::exec::engine::DebuggerBackend,
        crate::exec::engine::DebugThread,
    )>,
) -> Result<ExecOutcome> {
    execute_blocks::<DEBUG>(
        ctx, module, func, frame, start_block, start_instr,
        #[cfg(feature = "debugger-hooks")]
        debugger,
    )
}

#[cold]
#[inline(never)]
fn resolve_tokens_cold(ctx: &VmContext, func: &Function, module: &Module) {
    crate::metadata::resolve::resolve_function_tokens(func, module, &ctx.resolve_services());
}

#[cfg_attr(not(debug_assertions), inline(always))]
#[cfg_attr(debug_assertions, inline(never))]
fn copy_in_ref_params(ctx: &VmContext, func: &Function, frame: &mut Frame) -> Result<()> {
    frame.bind_refs(func.param_count as usize, |value| match value {
        Value::Ref { idx, frame_id } => exec_body_cold::read_ref(ctx, idx, frame_id),
        _ => Ok(None),
    })
}

#[cold]
#[inline(never)]
fn block_out_of_range(block_idx: usize) -> anyhow::Error {
    anyhow::anyhow!("block index {block_idx} out of range")
}

#[cold]
#[inline(never)]
fn brcond_type_error(other: &Value) -> anyhow::Error {
    anyhow::anyhow!("BrCond expects bool, got {:?}", other)
}

fn exec_function_body(ctx: &VmContext, module: &Module, func: &Function, mut frame: Frame) -> Result<ExecOutcome> {
    // Spec impl-ref-out-in-runtime (Decision R2 architecture E): entry copy-in — each
    // param register holding a `Value::Ref` is replaced by the underlying value (so no
    // instruction handler sees a `Ref`), its kind kept for the exit copy-out. Must run
    // before `enter_frame` (see `read_ref`).
    copy_in_ref_params(ctx, func, &mut frame)?;

    // Enrol `frame` as GC root + stack-trace row; the guard pops it on every exit
    // path. `enter_frame` also runs the (fatal) stack-overflow check, after the push.
    let mut guard = enter_frame(ctx, func, &mut frame)?;
    let mut frame = guard.frame();

    crate::threads::safepoint::check_safepoint(ctx);
    #[cfg(feature = "debugger-hooks")]
    let debugger = crate::exec::engine::debugger_activation(ctx);

    if func.resolved.get().is_none() {
        resolve_tokens_cold(ctx, func, module);
    }

    #[cfg(feature = "debugger-hooks")]
    if let Some(debugger) = debugger.as_ref() {
        return execute_blocks::<true>(
            ctx, module, func, &mut frame, 0, 0, Some((debugger.backend, debugger.thread)),
        );
    }
    execute_blocks::<false>(
        ctx,
        module,
        func,
        &mut frame,
        0, 0,
        #[cfg(feature = "debugger-hooks")]
        None,
    )
}

// Specialize the dispatch loop so the ordinary path contains no debugger
// probes, even when the runtime was built with debugger support.
#[inline(always)]
fn execute_blocks<const DEBUG: bool>(
    ctx: &VmContext,
    module: &Module,
    func: &Function,
    frame: &mut Frame,
    block_idx: usize,
    start_instr: usize,
    #[cfg(feature = "debugger-hooks")] debugger: Option<(
        &dyn crate::exec::engine::DebuggerBackend,
        crate::exec::engine::DebugThread,
    )>,
) -> Result<ExecOutcome> {
    let step = z42_interp::activation::activation::<DEBUG, _>(func, if DEBUG { &[] } else { super::baseline::tails(func) }, Activation::<DEBUG> {
        ctx, module, func, frame, resolved: func.resolved.get(),
        #[cfg(feature = "debugger-hooks")] debugger,
    });
    // The desktop component drives the entry frame. Nested calls already
    // execute inside its activation: inline the same loop without crossing
    // the C boundary again on every recursive call.
    #[cfg(feature = "external-interp")]
    if ctx.exec().frame_stack_depth() == 1 {
        let driver = ctx.core().execution_bindings().interpreter.get()
            .ok_or_else(|| anyhow::anyhow!("interpreter component not attached"))?;
        // SAFETY: the VM retains the provider lease for this synchronous activation.
        return unsafe { z42_interp::driver::dispatch(
            &driver.api, block_idx, start_instr, step, driver.slices && !DEBUG,
        ) }.ok_or_else(|| anyhow::anyhow!("interpreter returned without completing the activation"))?;
    }
    z42_interp::dispatch(block_idx, start_instr, step)
}

struct Activation<'vm, 'frame, 'args, const DEBUG: bool> {
    ctx: &'vm VmContext,
    module: &'vm Module,
    func: &'vm Function,
    frame: &'frame mut Frame<'args>,
    resolved: Option<&'vm crate::metadata::resolve::ResolvedTokens>,
    #[cfg(feature = "debugger-hooks")]
    debugger: Option<(&'vm dyn crate::exec::engine::DebuggerBackend, crate::exec::engine::DebugThread)>,
}

impl<const DEBUG: bool> z42_interp::activation::Host for Activation<'_, '_, '_, DEBUG> {
    type Value = Value;
    type Outcome = ExecOutcome;
    type Error = anyhow::Error;

    fn bad_block(&self, block: usize) -> anyhow::Error { block_out_of_range(block) }
    fn locate(&self, error: anyhow::Error, block: usize, pc: usize) -> anyhow::Error {
        locate_error(error, self.func, block, pc)
    }
    #[allow(unused_variables)]
    fn probe(&self, block: usize, pc: usize) {
        #[cfg(feature = "debugger-hooks")]
        {
            let (backend, thread) = self.debugger.expect("debug execution requires an attached backend");
            crate::exec::engine::probe_debugger(self.ctx, backend, thread, self.func, &self.frame.regs, block as u32, pc as u32);
        }
    }
    #[inline(always)]
    fn instruction(&mut self, block: usize, pc: usize, op: &crate::zpkg::Instruction) -> Result<Option<Value>> {
        exec_instr::exec_instr(self.ctx, self.module, self.frame, self.func, self.resolved, block, pc, op)
    }
    fn exit(&mut self, block: &mut usize, value: Value) -> Result<Option<ExecOutcome>> {
        instruction_exit(self.ctx, self.module, self.func, self.frame, block, value)
    }
    #[inline]
    fn compare(&self, op: crate::metadata::CmpOp, a: u32, b: u32, unsigned: bool) -> Result<bool> {
        if unsigned { ops::eval_cmp_u64(op, &self.frame.regs, a, b) }
        else { ops::eval_cmp(op, &self.frame.regs, a, b) }
    }
    fn set_bool(&mut self, dst: u32, value: bool) { self.frame.set(dst, Value::Bool(value)); }
    fn get_i64(&self, reg: u32) -> Option<i64> {
        match self.frame.regs.get(reg as usize) { Some(Value::I64(x)) => Some(*x), _ => None }
    }
    fn set_i64(&mut self, dst: u32, value: i64) { self.frame.set(dst, Value::I64(value)); }
    fn condition(&self, reg: u32) -> Result<bool> {
        match self.frame.get(reg)? {
            Value::Bool(b) => Ok(*b),
            other => Err(brcond_type_error(other)),
        }
    }
    fn label(&self, label: &str) -> Result<usize> { label_target(self.func, label) }
    fn finish(&mut self, result: Option<u32>) -> Result<ExecOutcome> {
        let value = result.map(|reg| self.frame.get(reg).copied()).transpose()?;
        run_ref_writebacks(self.frame, self.ctx)?;
        Ok(ExecOutcome::Returned(value))
    }
    fn throw(&mut self, block: &mut usize, reg: u32) -> Result<Option<ExecOutcome>> {
        let value = *self.frame.get(reg)?;
        Ok(transfer(self.ctx, self.module, self.func, self.frame, Origin::Explicit, *block, value)?.apply(block, ExecOutcome::Thrown))
    }
    fn backedge(&mut self, target: usize) -> Option<Result<ExecOutcome>> {
        crate::threads::safepoint::check_safepoint(self.ctx);
        try_osr::<DEBUG>(self.ctx, self.frame, self.func, target)
    }
}
