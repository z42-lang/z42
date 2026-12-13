//! Function entry, activation lifetime, instruction loop and exception unwinding.
mod entry;
pub(in crate::exec::interp) mod exec_support;
mod exec_body_cold;

use super::frame::Frame;
use super::ops::{self, exec_instr};
use crate::metadata::{Function, Module, SuperInstr};
use crate::{zpkg::{BranchTargets, Terminator}, object::Value};
use crate::vm::VmContext;
use anyhow::Result;
use crate::exec::outcome::ExecOutcome;
use exec_body_cold::{callee_threw, copy_in_ref_param, label_target, locate_error, throw_here, Unwind};
pub use entry::{run, run_returning};
pub(crate) use exec_support::{exec_function, exec_function_with_type_args, exec_function_from_regs, exec_function_from_receiver_regs};
use exec_support::{enter_frame, try_osr, run_ref_writebacks, fire_exception_thrown, fire_exception_caught, find_handler};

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
    if start_instr == 0 {
        return execute_blocks::<DEBUG>(
            ctx,
            module,
            func,
            frame,
            start_block,
            #[cfg(feature = "debugger-hooks")]
            debugger,
        );
    }
    let resolved = func.resolved.get();
    let mut block_idx = start_block;
    let block = match func.blocks.get(block_idx) {
        Some(b) => b,
        None => return Err(block_out_of_range(block_idx)),
    };
    // A partial resume may point at the terminator after the last instruction
    // already ran. Execute the exact suffix; the next block can fuse normally.
    let n_instr = block.instructions.len();
    let first_instr = start_instr.min(n_instr);
    for (offset, instr) in block.instructions[first_instr..n_instr].iter().enumerate() {
        let instr_idx = first_instr + offset;
        #[cfg(feature = "debugger-hooks")]
        if DEBUG {
            let (backend, thread) = debugger.expect("debug execution requires an attached backend");
            crate::exec::engine::probe_debugger(ctx, backend, thread, func, &frame.regs, block_idx as u32, instr_idx as u32);
        }
        match exec_instr::exec_instr(ctx, module, frame, func, resolved, block_idx, instr_idx, instr) {
            Ok(None) => {}
            Ok(Some(thrown_val)) => {
                if matches!(thrown_val, Value::Null) && ctx.exec().has_async_cont() {
                    return Ok(ExecOutcome::Suspended);
                }
                match callee_threw(ctx, module, func, frame, block_idx, thrown_val)? {
                    Unwind::Catch(target) => {
                        return execute_blocks::<DEBUG>(
                            ctx,
                            module,
                            func,
                            frame,
                            target,
                            #[cfg(feature = "debugger-hooks")]
                            debugger,
                        );
                    }
                    Unwind::Propagate(val) => return Ok(ExecOutcome::Thrown(val)),
                }
            }
            Err(e) => return Err(locate_error(e, func, block_idx, instr_idx)),
        }
    }
    if let Some(outcome) = step_block_tail::<DEBUG>(
        ctx,
        module,
        func,
        frame,
        block,
        None,
        n_instr,
        &mut block_idx,
        #[cfg(feature = "debugger-hooks")]
        debugger,
    )? {
        return Ok(outcome);
    }
    execute_blocks::<DEBUG>(
        ctx,
        module,
        func,
        frame,
        block_idx,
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
            ctx, module, func, &mut frame, 0, Some((debugger.backend, debugger.thread)),
        );
    }
    execute_blocks::<false>(
        ctx,
        module,
        func,
        &mut frame,
        0,
        #[cfg(feature = "debugger-hooks")]
        None,
    )
}

// Specialize the dispatch loop so the ordinary path contains no debugger
// probes, even when the runtime was built with debugger support.
#[cfg_attr(not(feature = "debugger-hooks"), inline(always))]
fn execute_blocks<const DEBUG: bool>(
    ctx: &VmContext,
    module: &Module,
    func: &Function,
    frame: &mut Frame,
    mut block_idx: usize,
    #[cfg(feature = "debugger-hooks")] debugger: Option<(
        &dyn crate::exec::engine::DebuggerBackend,
        crate::exec::engine::DebugThread,
    )>,
) -> Result<ExecOutcome> {
    // The resolved metadata is fixed for this activation.
    let resolved = func.resolved.get();
    'exec: loop {
        let block = match func.blocks.get(block_idx) {
            Some(b) => b,
            None => return Err(block_out_of_range(block_idx)),
        };

        let fused = if DEBUG { None } else { func.fused_tails.get(block_idx).and_then(|o| o.as_ref()) };
        let n_instr = block.instructions.len() - usize::from(fused.is_some());

        for (instr_idx, instr) in block.instructions[..n_instr].iter().enumerate() {
            #[cfg(feature = "debugger-hooks")]
            if DEBUG {
                let (backend, thread) = debugger.expect("debug execution requires an attached backend");
                crate::exec::engine::probe_debugger(ctx, backend, thread, func, &frame.regs, block_idx as u32, instr_idx as u32);
            }
            match exec_instr::exec_instr(ctx, module, frame, func, resolved, block_idx, instr_idx, instr) {
                Ok(None) => {}
                Ok(Some(thrown_val)) => {
                    if matches!(thrown_val, Value::Null) && ctx.exec().has_async_cont() {
                        return Ok(ExecOutcome::Suspended);
                    }
                    match callee_threw(ctx, module, func, frame, block_idx, thrown_val)? {
                        Unwind::Catch(target) => { block_idx = target; continue 'exec; }
                        Unwind::Propagate(val) => return Ok(ExecOutcome::Thrown(val)),
                    }
                }
                Err(e) => return Err(locate_error(e, func, block_idx, instr_idx)),
            }
        }

        #[cfg(not(debug_assertions))]
        {
            if let Some(tail) = fused {
                if let Some(outcome) = step_fused::<DEBUG>(ctx, module, func, frame, tail, &mut block_idx)? {
                    return Ok(outcome);
                }
                continue 'exec;
            }

            #[cfg(feature = "debugger-hooks")]
            if DEBUG {
                let (backend, thread) = debugger.expect("debug execution requires an attached backend");
                crate::exec::engine::probe_debugger(ctx, backend, thread, func, &frame.regs, block_idx as u32, n_instr as u32);
            }
            match &block.terminator {
                Terminator::Ret { reg: None } => {
                    run_ref_writebacks(frame, ctx)?;
                    return Ok(ExecOutcome::Returned(None));
                }
                Terminator::Ret { reg: Some(r) } => {
                    let ret_val = frame.get(*r)?.clone();
                    run_ref_writebacks(frame, ctx)?;
                    return Ok(ExecOutcome::Returned(Some(ret_val)));
                }
                Terminator::Br { label } => {
                    let target = match func.branch_targets.get(block_idx) {
                        Some(BranchTargets::Br(t)) => *t,
                        _ => label_target(&func.block_index, label)?,
                    };
                    if target <= block_idx {
                        crate::threads::safepoint::check_safepoint(ctx);
                        if let Some(outcome) = try_osr::<DEBUG>(ctx, frame, func, target) {
                            return outcome;
                        }
                    }
                    block_idx = target;
                }
                Terminator::BrCond { cond, true_label, false_label } => {
                    let go_true = match frame.get(*cond)? {
                        Value::Bool(b) => *b,
                        other => return Err(brcond_type_error(other)),
                    };
                    let target = match func.branch_targets.get(block_idx) {
                        Some(BranchTargets::BrCond(t, f)) => if go_true { *t } else { *f },
                        _ => label_target(&func.block_index, if go_true { true_label } else { false_label })?,
                    };
                    if target <= block_idx {
                        crate::threads::safepoint::check_safepoint(ctx);
                        if let Some(outcome) = try_osr::<DEBUG>(ctx, frame, func, target) {
                            return outcome;
                        }
                    }
                    block_idx = target;
                }
                Terminator::Throw { reg } => {
                    let val = frame.get(*reg)?.clone();
                    match throw_here(ctx, module, func, frame, block_idx, val)? {
                        Unwind::Catch(target) => block_idx = target,
                        Unwind::Propagate(val) => return Ok(ExecOutcome::Thrown(val)),
                    }
                }
            }
        }

        #[cfg(debug_assertions)]
        if let Some(outcome) = step_block_tail::<DEBUG>(
            ctx,
            module,
            func,
            frame,
            block,
            fused,
            n_instr,
            &mut block_idx,
            #[cfg(feature = "debugger-hooks")]
            debugger,
        )? {
            return Ok(outcome);
        }
    }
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
                if matches!(thrown, Value::Null) && ctx.exec().has_async_cont() {
                    return Ok(Some(ExecOutcome::Suspended));
                }
                return match callee_threw(ctx, module, func, frame, *block_idx, thrown)? {
                    Unwind::Catch(handler) => { *block_idx = handler; Ok(None) }
                    Unwind::Propagate(value) => Ok(Some(ExecOutcome::Thrown(value))),
                };
            }
            target
        }
    };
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
    match &block.terminator {
        Terminator::Ret { reg: None } => {
            run_ref_writebacks(frame, ctx)?;
            Ok(Some(ExecOutcome::Returned(None)))
        }
        Terminator::Ret { reg: Some(r) } => {
            let ret_val = frame.get(*r)?.clone();
            run_ref_writebacks(frame, ctx)?;
            Ok(Some(ExecOutcome::Returned(Some(ret_val))))
        }
        Terminator::Br { label } => {
            let target = match func.branch_targets.get(cur_block) {
                Some(BranchTargets::Br(t)) => *t,
                _ => label_target(&func.block_index, label)?,
            };
            if target <= cur_block {
                crate::threads::safepoint::check_safepoint(ctx);
                if let Some(outcome) = try_osr::<DEBUG>(ctx, frame, func, target) {
                    return outcome.map(Some);
                }
            }
            *block_idx = target;
            Ok(None)
        }
        Terminator::BrCond { cond, true_label, false_label } => {
            let go_true = match frame.get(*cond)? {
                Value::Bool(b) => *b,
                other => return Err(brcond_type_error(other)),
            };
            let target = match func.branch_targets.get(cur_block) {
                Some(BranchTargets::BrCond(t, f)) => if go_true { *t } else { *f },
                _ => label_target(&func.block_index, if go_true { true_label } else { false_label })?,
            };
            if target <= cur_block {
                crate::threads::safepoint::check_safepoint(ctx);
                if let Some(outcome) = try_osr::<DEBUG>(ctx, frame, func, target) {
                    return outcome.map(Some);
                }
            }
            *block_idx = target;
            Ok(None)
        }
        Terminator::Throw { reg } => {
            let val = frame.get(*reg)?.clone();
            match throw_here(ctx, module, func, frame, cur_block, val)? {
                Unwind::Catch(target) => {
                    *block_idx = target;
                    Ok(None)
                }
                Unwind::Propagate(val) => Ok(Some(ExecOutcome::Thrown(val))),
            }
        }
    }
}
