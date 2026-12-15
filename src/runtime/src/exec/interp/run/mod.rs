//! Function entry, activation lifetime, instruction loop and exception unwinding.
mod entry;
pub(in crate::exec::interp) mod exec_support;
mod exec_body_cold;

use super::frame::Frame;
use super::ops::{self, exec_instr};
use crate::metadata::{Function, Module, SuperInstr};
use crate::object::Value;
use z42_interp::BlockExit;
use crate::vm::VmContext;
use anyhow::Result;
use crate::exec::outcome::ExecOutcome;
use exec_body_cold::{callee_threw, copy_in_ref_param, instruction_exit, label_target, locate_error, throw_here, Unwind};
pub use entry::{run, run_returning};
pub(crate) use exec_support::{exec_function, exec_function_with_type_args, exec_function_from_regs, exec_function_from_receiver_regs};
use exec_support::{enter_frame, try_osr, run_ref_writebacks, find_handler};

pub(crate) enum ResumeEntry {
    /// Resume execution immediately at `(block_idx, instr_idx)` (`dst_reg` already filled).
    At { block_idx: usize, instr_idx: usize },
    /// Resume into exception handler dispatch for `thrown` at `block_idx`.
    ThrowAt { block_idx: usize, thrown: Value },
}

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
    let _frame_guard = enter_frame(ctx, func, &mut frame)?;
    crate::threads::safepoint::check_safepoint(ctx);
    #[cfg(feature = "debugger-hooks")]
    let debugger = crate::exec::engine::debugger_activation(ctx);
    if func.resolved.get().is_none() {
        crate::metadata::resolve::resolve_function_tokens(func, module, &ctx.resolve_services());
    }
    let (start_block, start_instr) = match entry {
        ResumeEntry::At { block_idx, instr_idx } => (block_idx, instr_idx),
        ResumeEntry::ThrowAt { block_idx, thrown } => {
            match callee_threw(ctx, module, func, &mut frame, block_idx, thrown)? {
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
    for i in 0..(func.param_count as usize).min(frame.regs.len()) {
        if let Value::Ref { idx, frame_id } = frame.regs[i] {
            copy_in_ref_param(ctx, frame, i, idx, frame_id)?;
        }
    }
    Ok(())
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
    // before `enter_frame` (see `copy_in_ref_param`).
    copy_in_ref_params(ctx, func, &mut frame)?;

    // Enrol `frame` as GC root + stack-trace row; the guard pops it on every exit
    // path. `enter_frame` also runs the (fatal) stack-overflow check, after the push.
    let _frame_guard = enter_frame(ctx, func, &mut frame)?;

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
    // The resolved metadata is fixed for this activation.
    let resolved = func.resolved.get();
    let step = |mut pc: usize, offset: usize| {
        match execute_block::<DEBUG>(
            ctx, module, func, frame, resolved, &mut pc, offset,
            #[cfg(feature = "debugger-hooks")]
            debugger,
        ) {
            Ok(None) => Ok(pc),
            Ok(Some(done)) => Err(Ok(done)),
            Err(err) => Err(Err(err)),
        }
    };
    // A registered component drives the entry frame. Nested calls already
    // execute inside its activation: inline the same loop without crossing
    // the C boundary again on every recursive call.
    #[cfg(feature = "component-interp")]
    if ctx.exec().frame_stack_depth() == 1 {
        if let Some(driver) = ctx.core().exec().engines.interpreter.get() {
            return dynamic_dispatch(&driver.api, block_idx, start_instr, step, driver.slices && !DEBUG);
        }
        #[cfg(feature = "external-interp")]
        anyhow::bail!("interpreter component not attached");
    }
    z42_interp::dispatch(block_idx, start_instr, step)
}

// The component controls the PC. Frame references and errors stay on the Core
// stack. Even an unexpected host panic must not unwind across the C boundary.
#[cfg(any(feature = "component-interp", all(test, z42_test_facade)))]
fn dynamic_dispatch<F>(
    api: &z42_abi::component::InterpreterApi, pc: usize, offset: usize, step: F, slices: bool,
) -> Result<ExecOutcome>
where F: FnMut(usize, usize) -> Result<usize, Result<ExecOutcome>> {
    use std::panic::{catch_unwind, AssertUnwindSafe};
    use z42_abi::component::INTERP_STOP;
    struct Activation<F> {
        step: F,
        result: Option<std::thread::Result<Result<ExecOutcome>>>,
    }
    unsafe extern "C" fn block<F, const SLICES: bool>(ptr: *mut std::ffi::c_void, pc: usize, offset: usize) -> usize
    where F: FnMut(usize, usize) -> Result<usize, Result<ExecOutcome>> {
        // SAFETY: execute borrows this activation synchronously and exclusively.
        let state = unsafe { &mut *ptr.cast::<Activation<F>>() };
        state.result = Some(match catch_unwind(AssertUnwindSafe(|| {
            if SLICES {
                z42_interp::dispatch_slice(pc, offset, &mut state.step)
            } else {
                (state.step)(pc, offset)
            }
        })) {
            Ok(Ok(next)) => return next,
            Ok(Err(result)) => Ok(result),
            Err(panic) => Err(panic),
        });
        INTERP_STOP
    }
    let mut state = Activation { step, result: None };
    // Select once per frame. Keep the normal loop separate from the
    // single-block callback used by old drivers and debugging sessions.
    let callback: z42_abi::component::InterpBlock = if slices {
        block::<F, true>
    } else {
        block::<F, false>
    };
    // SAFETY: the validated table is leased for this VM. No pointer escapes.
    unsafe { (api.execute)((&mut state as *mut Activation<F>).cast(), pc, offset, callback) };
    match state.result {
        Some(Ok(result)) => result,
        Some(Err(panic)) => std::panic::resume_unwind(panic),
        None => anyhow::bail!("interpreter returned without completing the activation"),
    }
}

// Inline both callers so a normal block entry specializes start_instr to zero.
#[inline(always)]
fn execute_block<const DEBUG: bool>(
    ctx: &VmContext,
    module: &Module,
    func: &Function,
    frame: &mut Frame,
    resolved: Option<&crate::metadata::resolve::ResolvedTokens>,
    next_block: &mut usize,
    start_instr: usize,
    #[cfg(feature = "debugger-hooks")] debugger: Option<(
        &dyn crate::exec::engine::DebuggerBackend,
        crate::exec::engine::DebugThread,
    )>,
) -> Result<Option<ExecOutcome>> {
    let block_idx = *next_block;
    let block = func.blocks.get(block_idx).ok_or_else(|| block_out_of_range(block_idx))?;
    let (range, fused) = z42_interp::dispatch_range::<DEBUG>(block, &func.fused_tails, block_idx, start_instr);
    let first = range.start;
    let end = range.end;
    for (offset, instr) in block.instructions[range].iter().enumerate() {
        let instr_idx = first + offset;
        #[cfg(feature = "debugger-hooks")]
        if DEBUG {
            let (backend, thread) = debugger.expect("debug execution requires an attached backend");
            crate::exec::engine::probe_debugger(ctx, backend, thread, func, &frame.regs, block_idx as u32, instr_idx as u32);
        }
        match exec_instr::exec_instr(ctx, module, frame, func, resolved, block_idx, instr_idx, instr) {
            Ok(None) => {}
            Ok(Some(value)) => {
                return instruction_exit(ctx, module, func, frame, next_block, value);
            }
            Err(e) => return Err(locate_error(e, func, block_idx, instr_idx)),
        }
    }
    step_block_tail::<DEBUG>(
        ctx, module, func, frame, block, fused, end, next_block,
        #[cfg(feature = "debugger-hooks")]
        debugger,
    )
}

/// Commit the tail's result before a back-edge can hand the frame to OSR.
#[cfg_attr(not(debug_assertions), inline(always))]
fn step_fused<const DEBUG: bool>(
    ctx: &VmContext, module: &Module, func: &Function, frame: &mut Frame,
    tail: &SuperInstr, block_idx: &mut usize,
) -> Result<Option<ExecOutcome>> {
    let target = match *tail {
        SuperInstr::CmpBr { op, a, b, dst, t_blk, f_blk, typed, unsigned } => {
            let cond = if typed {
                ops::eval_cmp_i64(op, &frame.regs, a, b, unsigned)
            } else if unsigned {
                ops::eval_cmp_u64(op, &frame.regs, a, b)?
            } else {
                ops::eval_cmp(op, &frame.regs, a, b)?
            };
            frame.set(dst, Value::Bool(cond));
            if cond { t_blk } else { f_blk }
        }
        SuperInstr::AddBr { dst, a, b, target } => {
            if let (Some(Value::I64(x)), Some(Value::I64(y))) =
                (frame.regs.get(a as usize), frame.regs.get(b as usize))
            {
                frame.set(dst, Value::I64(x.wrapping_add(*y)));
            } else if let Some(thrown) = exec_body_cold::retry_add(ctx, module, func, frame, *block_idx)? {
                return instruction_exit(ctx, module, func, frame, block_idx, thrown);
            }
            target
        }
    };
    take_branch::<DEBUG>(ctx, frame, func, block_idx, target)
}

/// Poll and offer OSR only on back-edges, after the branch operands are committed.
#[inline(always)]
fn take_branch<const DEBUG: bool>(
    ctx: &VmContext, frame: &mut Frame, func: &Function, block_idx: &mut usize, target: usize,
) -> Result<Option<ExecOutcome>> {
    if target <= *block_idx {
        crate::threads::safepoint::check_safepoint(ctx);
        if let Some(outcome) = try_osr::<DEBUG>(ctx, frame, func, target) {
            return outcome.map(Some);
        }
    }
    *block_idx = target;
    Ok(None)
}

#[allow(clippy::too_many_arguments)]
#[cfg_attr(not(debug_assertions), inline(always))]
#[cfg_attr(debug_assertions, inline(never))]
fn step_block_tail<const DEBUG: bool>(
    ctx: &VmContext,
    module: &Module,
    func: &Function,
    frame: &mut Frame,
    block: &crate::zpkg::BasicBlock,
    fused: Option<&SuperInstr>,
    #[allow(unused_variables)] n_instr: usize,
    block_idx: &mut usize,
    #[cfg(feature = "debugger-hooks")] debugger: Option<(
        &dyn crate::exec::engine::DebuggerBackend,
        crate::exec::engine::DebugThread,
    )>,
) -> Result<Option<ExecOutcome>> {
    let cur_block = *block_idx;
    if let Some(tail) = fused {
        return step_fused::<DEBUG>(ctx, module, func, frame, tail, block_idx);
    }

    #[cfg(feature = "debugger-hooks")]
    if DEBUG {
        let (backend, thread) = debugger.expect("debug execution requires an attached backend");
        crate::exec::engine::probe_debugger(ctx, backend, thread, func, &frame.regs, cur_block as u32, n_instr as u32);
    }
    let exit = z42_interp::decode_exit(
        &block.terminator, &func.branch_targets, cur_block,
        |cond| match frame.get(cond)? {
            Value::Bool(b) => Ok(*b),
            other => Err(brcond_type_error(other)),
        },
        |label| label_target(func, label),
    )?;
    match exit {
        BlockExit::ReturnVoid => {
            run_ref_writebacks(frame, ctx)?;
            Ok(Some(ExecOutcome::Returned(None)))
        }
        BlockExit::Return(reg) => {
            let value = *frame.get(reg)?;
            run_ref_writebacks(frame, ctx)?;
            Ok(Some(ExecOutcome::Returned(Some(value))))
        }
        BlockExit::Branch(target) => take_branch::<DEBUG>(ctx, frame, func, block_idx, target),
        BlockExit::Throw(reg) => {
            let val = *frame.get(reg)?;
            Ok(throw_here(ctx, module, func, frame, cur_block, val)?.apply(block_idx))
        }
    }
}
