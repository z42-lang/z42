//! Function entry, activation lifetime, instruction loop and exception unwinding.
mod entry;
pub(in crate::exec::interp) mod exec_support;
mod exec_body_cold;

use super::frame::Frame;
use super::ops::{self, exec_instr};
use crate::metadata::{Function, Module};
use crate::{zpkg::{BranchTargets, Terminator}, object::Value};
use crate::vm::VmContext;
use anyhow::{bail, Context, Result};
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
            execute_blocks::<true>(
                ctx,
                module,
                func,
                &mut frame,
                start_block,
                start_instr,
                Some((debugger.backend, debugger.thread)),
            )?
        } else {
            execute_blocks::<false>(ctx, module, func, &mut frame, start_block, start_instr, None)?
        }
        #[cfg(not(feature = "debugger-hooks"))]
        {
            execute_blocks::<false>(ctx, module, func, &mut frame, start_block, start_instr)?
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

fn exec_function_body(ctx: &VmContext, module: &Module, func: &Function, mut frame: Frame) -> Result<ExecOutcome> {
    // Spec impl-ref-out-in-runtime (Decision R2 architecture E): entry copy-in — each
    // param register holding a `Value::Ref` is replaced by the underlying value (so no
    // instruction handler sees a `Ref`), its kind kept for the exit copy-out. Must run
    // before `enter_frame` (see `copy_in_ref_param`).
    for i in 0..(func.param_count as usize).min(frame.regs.len()) {
        if let Value::Ref { idx, frame_id } = frame.regs[i] {
            copy_in_ref_param(ctx, &mut frame, i, idx, frame_id)?;
        }
    }

    // Enrol `frame` as GC root + stack-trace row; the guard pops it on every exit
    // path. `enter_frame` also runs the (fatal) stack-overflow check, after the push.
    // The VM / heap thread-locals (`CURRENT_VM`, the ambient heap) are scoped by the
    // context while its stack is non-empty — the bottom frame's push installs them
    // (`exec/call/engine_guards.rs`), so a nested frame touches no thread-local.
    let _frame_guard = enter_frame(ctx, func, &mut frame)?;

    // add-gc-safepoint : every newly-entered z42 function immediately respects a
    // pending GC request — a worker thread spawned mid-collect parks here before touching any
    // roots.
    //
    // **fix-callee-entry-safepoint-drops-args **: this check used to sit at the
    // four `exec_function*` entry points, *before* the frame existed. The callee's arguments
    // live only in a caller-side temporary there — for `new T(..)` that temporary holds the
    // sole reference to the just-allocated receiver — so a collection at that point swept
    // values the mutator was still using. The frame is the thing that makes the callee's
    // registers a GC root, so the safepoint has to come after `push_frame`, never before.
    //
    // Nothing between `Frame::new` and this line can collect: the ref/out copy-in above only
    // reads, and `resolve_function_tokens` (which *can* run z42 static initialisers, and
    // therefore reach a safepoint) is deliberately below.
    crate::threads::safepoint::check_safepoint(ctx);
    #[cfg(feature = "debugger-hooks")]
    let debugger = crate::exec::engine::debugger_activation(ctx);

    // perf-lazy-resolve-tokens : populate this function's per-site dispatch caches
    // on first execution. `resolve_module` (host::LoadedProgram::run_entry) only walks the *entry* module; lazily
    // loaded packages (all of z42c.semantics / z42c.syntax during a self-compile) never pass
    // through it, so without this their VCall PIC / FieldIC / builtin-id / static-id /
    // call-token caches stay dead and every dispatch falls back to string hashing. One relaxed
    // atomic load on the hot path (already re-read by the instruction loop); the resolve body
    // runs once per function (OnceLock-gated). `module` is the entry module (invariant threaded
    // from `host::LoadedProgram::run_entry`), matching the runtime dispatch module so `method_tokens` indices stay
    // valid.
    //
    // Runs *after* the frame is enrolled (fix-callee-entry-safepoint-drops-args): it drains the
    // static-initialiser queue, which executes z42 code and so can reach a safepoint — with the
    // frame already a root, this callee's arguments survive that collection.
    if func.resolved.get().is_none() {
        // defer-class-initialization (T3): `resolve_function_tokens` 内部会在发布
        // `resolved` 之前排空「静态字段所属类」队列并跑完它们的初始化器，
        // 所以这里不需要再排空一次（放在那里才对并发安全，见 resolver.rs 的注释）。
        crate::metadata::resolve::resolve_function_tokens(func, module, &ctx.resolve_services());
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
        0,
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
    start_block: usize,
    mut start_instr: usize,
    #[cfg(feature = "debugger-hooks")] debugger: Option<(
        &dyn crate::exec::engine::DebuggerBackend,
        crate::exec::engine::DebugThread,
    )>,
) -> Result<ExecOutcome> {
    // The resolved metadata is fixed for this activation.
    let resolved = func.resolved.get();
    let mut block_idx = start_block;
    'exec: loop {
        let block = func
            .blocks
            .get(block_idx)
            .with_context(|| format!("block index {block_idx} out of range"))?;

        // interp-superinstr-fusion: if this block ends in a recognized fused tail
        // (v1: `cmp`+`BrCond` → `CmpBr`), run all-but-the-last instruction in the
        // loop below, then the fused step after it — skipping one instruction
        // dispatch + the bool reload per hot-loop iteration. Empty `fused_tails`
        // (hand-built test fns) ⇒ `None` ⇒ normal execution.
        let fused = func.fused_tails.get(block_idx).and_then(|o| o.as_ref());
        let fused = if DEBUG { None } else { fused };
        let n_instr = block.instructions.len() - if fused.is_some() { 1 } else { 0 };
        let first_instr = start_instr.min(n_instr);
        start_instr = 0;

        for (offset, instr) in block.instructions[first_instr..n_instr].iter().enumerate() {
            let instr_idx = first_instr + offset;
            #[cfg(feature = "debugger-hooks")]
            if DEBUG {
                let (backend, thread) = debugger.expect("debug execution requires an attached backend");
                crate::exec::engine::probe_debugger(ctx, backend, thread, func, &frame.regs, block_idx as u32, instr_idx as u32);
            }
            match exec_instr::exec_instr(ctx, module, frame, func, resolved, block_idx, instr_idx, instr) {
                Ok(None) => {}
                Ok(Some(exec_instr::InstrUnwind::Suspended)) => {
                    return Ok(ExecOutcome::Suspended);
                }
                Ok(Some(exec_instr::InstrUnwind::Thrown(thrown_val))) => {
                    // User exception from a callee: an unwind of exactly 1 frame (the callee)
                    // if a local handler catches it.
                    match callee_threw(ctx, module, func, frame, block_idx, thrown_val)? {
                        Unwind::Catch(target) => { block_idx = target; continue 'exec; }
                        Unwind::Propagate(val) => return Ok(ExecOutcome::Thrown(val)),
                    }
                }
                Err(e) => return Err(locate_error(e, func, block_idx, instr_idx)),
            }
        }

        // interp-superinstr-fusion: run the recognized fused tail in place of the
        // last instruction + terminator, using the SHARED `ops::eval_cmp` (same
        // primitive the standalone cmp handlers use). Preserves the back-edge
        // safepoint + OSR hand-off exactly as the `BrCond` terminator does.
        if let Some(crate::metadata::SuperInstr::CmpBr { op, a, b, dst, t_blk, f_blk, typed, unsigned }) = fused {
            // interp-typed-superinstr: `typed` ⇒ both operands statically integer →
            // unchecked i64 compare (no discriminant branch). Else the dynamic
            // `eval_cmp` (same primitive the standalone cmp handlers use).
            // fix-u64-semantics: `unsigned` ⇒ 任一侧静态 U64，typed 比较切 u64 位域。
            let cond = if *typed {
                ops::eval_cmp_i64(*op, &frame.regs, *a, *b, *unsigned)
            } else {
                ops::eval_cmp(*op, &frame.regs, *a, *b)?
            };
            frame.set(*dst, Value::Bool(cond)); // keep dst written — safe for any other reader
            let target = if cond { *t_blk } else { *f_blk };
            if target <= block_idx {
                crate::threads::safepoint::check_safepoint(ctx);
                if let Some(outcome) = try_osr::<DEBUG>(ctx, frame, func, target) {
                    return outcome;
                }
            }
            block_idx = target;
            continue 'exec;
        }

        #[cfg(feature = "debugger-hooks")]
        if DEBUG {
            let (backend, thread) = debugger.expect("debug execution requires an attached backend");
            crate::exec::engine::probe_debugger(ctx, backend, thread, func, &frame.regs, block_idx as u32, n_instr as u32);
        }
        match &block.terminator {
            Terminator::Ret { reg: None }      => {
                run_ref_writebacks(frame, ctx)?;
                return Ok(ExecOutcome::Returned(None));
            }
            Terminator::Ret { reg: Some(r) }   => {
                let ret_val = frame.get(*r)?.clone();
                run_ref_writebacks(frame, ctx)?;
                return Ok(ExecOutcome::Returned(Some(ret_val)));
            }
            Terminator::Br  { label }          => {
                // perf-vm-iteration: jump by pre-resolved index (no per-branch
                // SipHash on the label); fall back to the label map if the
                // targets weren't precomputed (hand-built test functions).
                let target = match func.branch_targets.get(block_idx) {
                    Some(BranchTargets::Br(t)) => *t,
                    _ => label_target(&func.block_index, label)?,
                };
                // add-gc-safepoint : backward branch heuristic
                // — block index decreasing is a loop back-edge. Check
                // safepoint so long-running loops park promptly.
                if target <= block_idx {
                    crate::threads::safepoint::check_safepoint(ctx);
                    // add-osr-loop-tiering: hot loop → hand off to native (OSR).
                    if let Some(outcome) = try_osr::<DEBUG>(ctx, frame, func, target) {
                        return outcome;
                    }
                }
                block_idx = target;
            }
            Terminator::BrCond { cond, true_label, false_label } => {
                let go_true = match frame.get(*cond)? {
                    Value::Bool(b) => *b,
                    other => bail!("BrCond expects bool, got {:?}", other),
                };
                let target = match func.branch_targets.get(block_idx) {
                    Some(BranchTargets::BrCond(t, f)) => if go_true { *t } else { *f },
                    _ => label_target(&func.block_index, if go_true { true_label } else { false_label })?,
                };
                if target <= block_idx {
                    crate::threads::safepoint::check_safepoint(ctx);
                    // add-osr-loop-tiering: hot loop → hand off to native (OSR).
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
}
