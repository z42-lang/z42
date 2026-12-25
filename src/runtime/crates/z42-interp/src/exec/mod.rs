//! Function invocation, async resume, dispatch loop, superinstructions, OSR, and unwinding.

mod fast_mem;
mod instr;
pub(crate) mod bytecode;

use z42_abi::component::ComponentStatus;
use z42_rs::engine::ir::{IrTerm, IR_METHOD_FLAG_SRET};
use z42_rs::engine::scalar::{eval_cmp_i64, eval_cmp_primitive, CmpOp, ScalarError};
use z42_rs::engine::services::RefOpKind;
use z42_abi::types::{
    value_tag, AbiCallArgs, AbiExecOutcome, AbiOpaqueSpan, AbiOsrState, AbiOutcomeKind, AbiStr,
    AbiTierTargetKind, AbiTryStatus, AbiValue, FuncHandle, ModuleHandle, ThreadHandle,
};

use crate::fusion::SuperInsn;
use crate::runtime::frame::{FrameGuard, InterpFrame};
use crate::runtime::{BaselineEngine, PreparedPlan};

use self::instr::{exec_instr, StepResult};

/// Entry point called by Core's `BaselineEngineApi::invoke`.
pub(crate) unsafe fn invoke_entry(
    engine: &BaselineEngine,
    thread: ThreadHandle,
    module: ModuleHandle,
    func: FuncHandle,
    args: *const AbiCallArgs,
    mta: AbiOpaqueSpan,
) -> AbiExecOutcome {
    // Mixed-mode invariant backstop: if an optimizing tier is installed and `func`
    // is already compiled (and no arg is a `Ref`), run native code directly.
    if unsafe { engine.services.has_optimizing_engine(thread) } {
        if let Some(outcome) = unsafe { try_native_existing(engine, thread, func, args, mta) } {
            return outcome;
        }
    }
    let Some(plan) = (unsafe { engine.plan_of(thread, module, func) }) else {
        unsafe { report_error(engine, thread, "failed to prepare function IR for baseline engine") };
        return AbiExecOutcome::INTERNAL_ERROR;
    };
    let ir = unsafe { plan.ir() };
    unsafe {
        InterpFrame::with_call_args(
            || engine.services.reg_slab(thread),
            args,
            ir.max_reg,
            mta,
            |frame| exec_function_body(engine, thread, module, plan, frame, u32::MAX),
        )
    }
    .unwrap_or_else(|msg| {
        unsafe { report_error(engine, thread, &msg) };
        AbiExecOutcome::INTERNAL_ERROR
    })
}

/// Entry point called by Core's `BaselineEngineApi::resume_frame`.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn resume_entry(
    engine: &BaselineEngine,
    thread: ThreadHandle,
    module: ModuleHandle,
    func: FuncHandle,
    restored_regs: &[AbiValue],
    refs: &[z42_abi::types::AbiRefWriteback],
    frame_id: u32,
    mta: AbiOpaqueSpan,
    start_block: usize,
    start_instr: usize,
    is_throw: bool,
    thrown_val: AbiValue,
) -> AbiExecOutcome {
    let Some(plan) = (unsafe { engine.plan_of(thread, module, func) }) else {
        unsafe { report_error(engine, thread, "failed to prepare function IR for async resume") };
        return AbiExecOutcome::INTERNAL_ERROR;
    };
    let ir = unsafe { plan.ir() };
    let mut frame = InterpFrame::from_restored(
        || unsafe { engine.services.reg_slab(thread) },
        restored_regs,
        ir.max_reg,
        frame_id,
        mta,
    );
    frame.ref_writebacks.extend_from_slice(refs);
    // Keep thrown_val rooted in thread exception slot while pushing frame if needed.
    if is_throw {
        unsafe { (engine.services.frame.set_exception)(thread, thrown_val) };
    }
    let frame_guard = match unsafe {
        FrameGuard::enter(
            &engine.services.frame,
            engine.services.frame_stack_ptr(thread),
            thread,
            func,
            &mut frame,
            u32::MAX,
        )
    } {
        Ok(g) => g,
        Err(()) => return AbiExecOutcome::INTERNAL_ERROR,
    };
    unsafe { engine.services.check_safepoint(thread) };
    let (entry_block, entry_instr) = if is_throw {
        let mut exc = thrown_val;
        let _ = unsafe { (engine.services.frame.take_exception)(thread, &mut exc) };
        match unsafe { callee_threw(engine, thread, module, plan, &mut frame, start_block, exc) } {
            Ok(Unwind::Catch(target)) => (target, 0),
            Ok(Unwind::Propagate(val)) => return AbiExecOutcome::thrown(val),
            Err(()) => return AbiExecOutcome::INTERNAL_ERROR,
        }
    } else {
        (start_block, start_instr)
    };

    let outcome = if frame_guard.dbg_active {
        unsafe {
            execute_blocks::<true>(
                engine,
                thread,
                module,
                plan,
                &mut frame,
                entry_block,
                entry_instr,
            )
        }
    } else if entry_instr == 0 {
        if let Some(program) = plan.program() {
            unsafe { program.execute(engine, thread, module, plan, &mut frame, entry_block) }
        } else {
            unsafe {
                execute_blocks::<false>(
                    engine,
                    thread,
                    module,
                    plan,
                    &mut frame,
                    entry_block,
                    0,
                )
            }
        }
    } else {
        unsafe {
            execute_blocks::<false>(
                engine,
                thread,
                module,
                plan,
                &mut frame,
                entry_block,
                entry_instr,
            )
        }
    };

    // If a resumed async sret function completed normally with void, box its hidden
    // sret struct slot BEFORE `frame_guard` drops and truncates the frame arena.
    if outcome.kind == AbiOutcomeKind::ReturnedVoid && (ir.method_flags & IR_METHOD_FLAG_SRET) != 0 {
        let sret_val = match frame.get(ir.param_count) {
            Ok(v) => v,
            Err(msg) => {
                unsafe { report_error(engine, thread, &msg) };
                return AbiExecOutcome::INTERNAL_ERROR;
            }
        };
        if sret_val.tag != value_tag::STRUCT_REF {
            unsafe {
                report_error(
                    engine,
                    thread,
                    &format!("async resumed sret expected StructRef, got tag {}", sret_val.tag),
                );
            }
            return AbiExecOutcome::INTERNAL_ERROR;
        }
        let slot_idx = sret_val.payload as u32;
        let owner_fid = (sret_val.payload >> 32) as u32;
        let mut boxed = AbiValue::NULL;
        let st = unsafe {
            (engine.services.structs.box_struct_slot)(thread, slot_idx, owner_fid, &mut boxed)
        };
        if st != ComponentStatus::OK {
            return AbiExecOutcome::INTERNAL_ERROR;
        }
        return AbiExecOutcome::returned(boxed);
    }

    outcome
}

/// Fast internal interp -> interp direct call from caller registers (zero Core FFI).
#[allow(clippy::too_many_arguments)]
#[inline]
pub(crate) unsafe fn exec_function_from_regs(
    engine: &BaselineEngine,
    thread: ThreadHandle,
    module: ModuleHandle,
    plan: &PreparedPlan,
    caller_regs: &[AbiValue],
    arg_indices: &[u32],
    mta: AbiOpaqueSpan,
    caller_pc: u32,
) -> AbiExecOutcome {
    let ir = unsafe { plan.ir() };
    InterpFrame::with_regs(
        || unsafe { engine.services.reg_slab(thread) },
        None,
        caller_regs,
        arg_indices,
        ir.max_reg,
        mta,
        |frame| unsafe { exec_function_body(engine, thread, module, plan, frame, caller_pc) },
    )
    .unwrap_or_else(|msg| {
        unsafe { report_error(engine, thread, &msg) };
        AbiExecOutcome::INTERNAL_ERROR
    })
}

/// Fast nested `Program::execute -> Program::execute` direct call (zero Core FFI frame push,
/// caller-batched safepoints, and `osr_threshold = 0` in pure-interpreter mode).
#[allow(clippy::too_many_arguments)]
#[inline(never)]
pub(crate) unsafe fn exec_function_from_regs_nested(
    engine: &BaselineEngine,
    thread: ThreadHandle,
    module: ModuleHandle,
    plan: &PreparedPlan,
    caller_regs: &[AbiValue],
    arg_indices: &[u32],
    caller_pc: u32,
    packed_sp: &mut u64,
) -> AbiExecOutcome {
    InterpFrame::with_regs_checked(
        || unsafe { engine.services.reg_slab(thread) },
        None,
        caller_regs,
        arg_indices,
        plan.max_reg,
        AbiOpaqueSpan::EMPTY,
        |frame, has_ref| unsafe {
            frame.osr_threshold = 0;
            exec_function_body_nested(
                engine, thread, module, plan, frame, caller_pc, has_ref, packed_sp,
            )
        },
    )
    .unwrap_or_else(|msg| {
        unsafe { report_error(engine, thread, &msg) };
        AbiExecOutcome::INTERNAL_ERROR
    })
}

/// Fast nested `Program::execute -> Program::execute` virtual/closure call with prepended
/// receiver (zero Core FFI frame push and caller-batched safepoints).
#[allow(clippy::too_many_arguments)]
#[inline(never)]
pub(crate) unsafe fn exec_function_from_receiver_regs_nested(
    engine: &BaselineEngine,
    thread: ThreadHandle,
    module: ModuleHandle,
    plan: &PreparedPlan,
    receiver: AbiValue,
    caller_regs: &[AbiValue],
    arg_indices: &[u32],
    caller_pc: u32,
    has_opt_engine: bool,
    packed_sp: &mut u64,
) -> AbiExecOutcome {
    InterpFrame::with_regs_checked(
        || unsafe { engine.services.reg_slab(thread) },
        Some(receiver),
        caller_regs,
        arg_indices,
        plan.max_reg,
        AbiOpaqueSpan::EMPTY,
        |frame, has_ref| unsafe {
            if !has_opt_engine {
                frame.osr_threshold = 0;
            }
            exec_function_body_nested(
                engine, thread, module, plan, frame, caller_pc, has_ref, packed_sp,
            )
        },
    )
    .unwrap_or_else(|msg| {
        unsafe { report_error(engine, thread, &msg) };
        AbiExecOutcome::INTERNAL_ERROR
    })
}

#[allow(clippy::too_many_arguments)]
#[inline(always)]
unsafe fn exec_function_body_nested(
    engine: &BaselineEngine,
    thread: ThreadHandle,
    module: ModuleHandle,
    plan: &PreparedPlan,
    frame: &mut InterpFrame,
    caller_pc: u32,
    has_ref: bool,
    packed_sp: &mut u64,
) -> AbiExecOutcome {
    if has_ref {
        frame.sync_native_regs();
        if !unsafe {
            copy_in_ref_params(engine, thread, module, plan.param_count as usize, frame)
        } {
            return AbiExecOutcome::INTERNAL_ERROR;
        }
    }

    let frame_guard = match unsafe {
        FrameGuard::enter_nested(&engine.services, thread, plan.func, frame, caller_pc)
    } {
        Ok(g) => g,
        Err(()) => return AbiExecOutcome::INTERNAL_ERROR,
    };

    if !frame_guard.dbg_active {
        if let Some(program) = plan.program() {
            frame.inherited_sp = *packed_sp;
            let outcome = unsafe { program.execute(engine, thread, module, plan, frame, 0) };
            *packed_sp = frame.inherited_sp;
            return outcome;
        }
    }
    if *packed_sp != 0 {
        unsafe { bytecode::flush_packed_safepoint(engine, thread, *packed_sp) };
        *packed_sp = 0;
    }
    if frame_guard.dbg_active {
        unsafe { execute_blocks::<true>(engine, thread, module, plan, frame, 0, 0) }
    } else {
        unsafe { execute_blocks::<false>(engine, thread, module, plan, frame, 0, 0) }
    }
}

/// Fast internal interp -> interp virtual/closure call with prepended receiver (zero Core FFI).
#[allow(clippy::too_many_arguments)]
#[inline]
pub(crate) unsafe fn exec_function_from_receiver_regs(
    engine: &BaselineEngine,
    thread: ThreadHandle,
    module: ModuleHandle,
    plan: &PreparedPlan,
    receiver: AbiValue,
    caller_regs: &[AbiValue],
    arg_indices: &[u32],
    mta: AbiOpaqueSpan,
    caller_pc: u32,
) -> AbiExecOutcome {
    let ir = unsafe { plan.ir() };
    InterpFrame::with_regs(
        || unsafe { engine.services.reg_slab(thread) },
        Some(receiver),
        caller_regs,
        arg_indices,
        ir.max_reg,
        mta,
        |frame| unsafe { exec_function_body(engine, thread, module, plan, frame, caller_pc) },
    )
    .unwrap_or_else(|msg| {
        unsafe { report_error(engine, thread, &msg) };
        AbiExecOutcome::INTERNAL_ERROR
    })
}

/// Run an interpreted constructor on a fresh `receiver` that no caller register holds yet.
/// The callee frame gets one slot past every IR register and argument that keeps `receiver`
/// scanned for the whole call, even where the body reuses register 0.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn exec_ctor_from_regs(
    engine: &BaselineEngine,
    thread: ThreadHandle,
    module: ModuleHandle,
    plan: &PreparedPlan,
    receiver: AbiValue,
    caller_regs: &[AbiValue],
    arg_indices: &[u32],
) -> AbiExecOutcome {
    let ir = unsafe { plan.ir() };
    let root_slot = (ir.max_reg as usize + 1).max(arg_indices.len() + 1);
    InterpFrame::with_regs(
        || unsafe { engine.services.reg_slab(thread) },
        Some(receiver),
        caller_regs,
        arg_indices,
        (root_slot + 1) as u32,
        AbiOpaqueSpan::EMPTY,
        |frame| unsafe {
            frame.sync_native_regs();
            frame.set(root_slot as u32, receiver);
            exec_function_body(engine, thread, module, plan, frame, u32::MAX)
        },
    )
    .unwrap_or_else(|msg| {
        unsafe { report_error(engine, thread, &msg) };
        AbiExecOutcome::INTERNAL_ERROR
    })
}

#[inline]
unsafe fn exec_function_body(
    engine: &BaselineEngine,
    thread: ThreadHandle,
    module: ModuleHandle,
    plan: &PreparedPlan,
    frame: &mut InterpFrame,
    caller_pc: u32,
) -> AbiExecOutcome {
    let ir = unsafe { plan.ir() };
    // Bind `native.regs` to `frame`'s final stack address BEFORE `copy_in_ref_params` reads
    // `frame.regs()` — inline frames construct with `AbiRegBuffer::EMPTY` until pinned here.
    frame.sync_native_regs();
    // Entry copy-in of `ref` / `out` params BEFORE pushing callee frame so `RefKind::Stack`
    // resolves against the caller's stack depth.
    if !unsafe { copy_in_ref_params(engine, thread, module, ir.param_count as usize, frame) } {
        return AbiExecOutcome::INTERNAL_ERROR;
    }

    let frame_guard = match unsafe {
        FrameGuard::enter(
            &engine.services.frame,
            engine.services.frame_stack_ptr(thread),
            thread,
            plan.func,
            frame,
            caller_pc,
        )
    } {
        Ok(g) => g,
        Err(()) => return AbiExecOutcome::INTERNAL_ERROR,
    };

    unsafe { engine.services.check_safepoint(thread) };
    if frame_guard.dbg_active {
        unsafe { execute_blocks::<true>(engine, thread, module, plan, frame, 0, 0) }
    } else if let Some(program) = plan.program() {
        unsafe { program.execute(engine, thread, module, plan, frame, 0) }
    } else {
        unsafe { execute_blocks::<false>(engine, thread, module, plan, frame, 0, 0) }
    }
}

#[cfg_attr(not(debug_assertions), inline(always))]
#[cfg_attr(debug_assertions, inline(never))]
unsafe fn copy_in_ref_params(
    engine: &BaselineEngine,
    thread: ThreadHandle,
    module: ModuleHandle,
    param_count: usize,
    frame: &mut InterpFrame,
) -> bool {
    let n = param_count.min(frame.regs().len());
    for i in 0..n {
        let v = frame.regs()[i];
        if v.tag == value_tag::REF {
            if !unsafe { copy_in_ref_param_cold(engine, thread, module, frame, i, v) } {
                return false;
            }
        }
    }
    true
}

#[cold]
#[inline(never)]
unsafe fn copy_in_ref_param_cold(
    engine: &BaselineEngine,
    thread: ThreadHandle,
    module: ModuleHandle,
    frame: &mut InterpFrame,
    reg: usize,
    ref_val: AbiValue,
) -> bool {
    let idx = ref_val.payload as u32;
    let mut ref_fid = (ref_val.payload >> 32) as u32;
    let mut deref_val = AbiValue::NULL;
    let st = unsafe {
        (engine.services.structs.ref_op)(
            thread,
            module,
            RefOpKind::CopyIn,
            &mut ref_fid,
            AbiValue::NULL,
            AbiValue::NULL,
            idx,
            AbiStr::EMPTY,
            &mut deref_val,
        )
    };
    if st != ComponentStatus::OK {
        return false;
    }
    frame.set(reg as u32, deref_val);
    frame.ref_writebacks.push(z42_abi::types::AbiRefWriteback { reg: reg as u32, idx, frame_id: ref_fid });
    true
}

#[inline(always)]
unsafe fn run_ref_writebacks(
    engine: &BaselineEngine,
    thread: ThreadHandle,
    module: ModuleHandle,
    frame: &InterpFrame,
) -> bool {
    if frame.ref_writebacks.is_empty() {
        return true;
    }
    unsafe { run_ref_writebacks_slow(engine, thread, module, frame) }
}

#[cold]
#[inline(never)]
unsafe fn run_ref_writebacks_slow(
    engine: &BaselineEngine,
    thread: ThreadHandle,
    module: ModuleHandle,
    frame: &InterpFrame,
) -> bool {
    for &z42_abi::types::AbiRefWriteback { reg, idx, frame_id: mut ref_fid } in &frame.ref_writebacks {
        let final_val = frame.regs().get(reg as usize).copied().unwrap_or(AbiValue::NULL);
        let st = unsafe {
            (engine.services.structs.ref_op)(
                thread,
                module,
                RefOpKind::WriteBack,
                &mut ref_fid,
                final_val,
                AbiValue::NULL,
                idx,
                AbiStr::EMPTY,
                core::ptr::null_mut(),
            )
        };
        if st != ComponentStatus::OK {
            return false;
        }
    }
    true
}

/// Share each dispatch loop between normal entry and async resume. Specializing on
/// `DEBUG` keeps debugger probes out of the normal loop without inlining either loop.
#[inline(never)]
unsafe fn execute_blocks<const DEBUG: bool>(
    engine: &BaselineEngine,
    thread: ThreadHandle,
    module: ModuleHandle,
    plan: &PreparedPlan,
    frame: &mut InterpFrame,
    mut block_idx: usize,
    mut start_instr: usize,
) -> AbiExecOutcome {
    let ir = unsafe { plan.ir() };
    let blocks = unsafe { ir.blocks() };
    let all_insns = unsafe { ir.insns() };
    let reg_types = unsafe { ir.reg_types() };

    loop {
        if !DEBUG && start_instr == 0 {
            if let Some(code) = plan.program() {
                return unsafe { code.execute(engine, thread, module, plan, frame, block_idx) };
            }
        }
        let Some(block) = blocks.get(block_idx) else {
            unsafe {
                report_error(
                    engine,
                    thread,
                    &format!("block index {block_idx} out of range"),
                );
            }
            return AbiExecOutcome::INTERNAL_ERROR;
        };
        let b_start = block.insns_start as usize;
        let b_len = block.insns_len as usize;
        let fused = if DEBUG {
            None
        } else {
            plan.fused_tails
                .get(block_idx)
                .and_then(Option::as_ref)
                .filter(|_| start_instr < b_len)
        };
        let run_end = if fused.is_some() { b_len - 1 } else { b_len };
        let mut ii = start_instr;
        start_instr = 0;

        while ii < run_end {
            if DEBUG {
                unsafe {
                    (engine.services.frame.probe_debugger)(
                        thread,
                        plan.func,
                        frame.regs().as_ptr(),
                        frame.regs().len(),
                        block_idx as u32,
                        ii as u32,
                    );
                }
            }
            let insn = &all_insns[b_start + ii];
            match unsafe {
                exec_instr::<DEBUG>(
                    engine,
                    thread,
                    module,
                    plan,
                    ir,
                    reg_types,
                    frame,
                    block_idx,
                    ii,
                    insn,
                )
            } {
                StepResult::Continue => {
                    ii += 1;
                }
                StepResult::Thrown(exc) => {
                    match unsafe { callee_threw(engine, thread, module, plan, frame, block_idx, exc) } {
                        Ok(Unwind::Catch(target)) => {
                            block_idx = target;
                            break;
                        }
                        Ok(Unwind::Propagate(val)) => return AbiExecOutcome::thrown(val),
                        Err(()) => return AbiExecOutcome::INTERNAL_ERROR,
                    }
                }
                StepResult::Suspended => return AbiExecOutcome::SUSPENDED,
                StepResult::InternalError => return AbiExecOutcome::INTERNAL_ERROR,
            }
        }
        // Check if we broke early due to a catch jump.
        if ii < run_end {
            continue;
        }

        if let Some(tail) = fused {
            match unsafe {
                step_fused::<DEBUG>(
                    engine,
                    thread,
                    module,
                    plan,
                    reg_types,
                    frame,
                    b_len - 1,
                    tail,
                    &mut block_idx,
                )
            } {
                TailResult::Next => continue,
                TailResult::Done(outcome) => return outcome,
            }
        }

        if DEBUG {
            unsafe {
                (engine.services.frame.probe_debugger)(
                    thread,
                    plan.func,
                    frame.regs().as_ptr(),
                    frame.regs().len(),
                    block_idx as u32,
                    b_len as u32,
                );
            }
        }

        match block.terminator {
            IrTerm::RetVoid => {
                if !unsafe { run_ref_writebacks(engine, thread, module, frame) } {
                    return AbiExecOutcome::INTERNAL_ERROR;
                }
                return AbiExecOutcome::VOID;
            }
            IrTerm::RetVal { reg } => {
                let val = match frame.get(reg) {
                    Ok(v) => v,
                    Err(msg) => {
                        unsafe { report_error(engine, thread, &msg) };
                        return AbiExecOutcome::INTERNAL_ERROR;
                    }
                };
                if !unsafe { run_ref_writebacks(engine, thread, module, frame) } {
                    return AbiExecOutcome::INTERNAL_ERROR;
                }
                return AbiExecOutcome::returned(val);
            }
            IrTerm::Br { target } => {
                if target == u32::MAX {
                    unsafe { report_error(engine, thread, "undefined block target") };
                    return AbiExecOutcome::INTERNAL_ERROR;
                }
                if let Some(outcome) =
                    unsafe { take_branch::<DEBUG>(engine, thread, plan, frame, &mut block_idx, target as usize) }
                {
                    return outcome;
                }
            }
            IrTerm::BrCond {
                cond,
                true_target,
                false_target,
            } => {
                let cval = match frame.get(cond) {
                    Ok(v) => v,
                    Err(msg) => {
                        unsafe { report_error(engine, thread, &msg) };
                        return AbiExecOutcome::INTERNAL_ERROR;
                    }
                };
                let Some(b) = cval.as_bool() else {
                    unsafe {
                        report_error(
                            engine,
                            thread,
                            &format!("BrCond expects bool, got tag {}", cval.tag),
                        );
                    }
                    return AbiExecOutcome::INTERNAL_ERROR;
                };
                let target = if b { true_target } else { false_target };
                if target == u32::MAX {
                    unsafe { report_error(engine, thread, "undefined block target") };
                    return AbiExecOutcome::INTERNAL_ERROR;
                }
                if let Some(outcome) =
                    unsafe { take_branch::<DEBUG>(engine, thread, plan, frame, &mut block_idx, target as usize) }
                {
                    return outcome;
                }
            }
            IrTerm::Throw { reg, linear_offset } => {
                let val = match frame.get(reg) {
                    Ok(v) => v,
                    Err(msg) => {
                        unsafe { report_error(engine, thread, &msg) };
                        return AbiExecOutcome::INTERNAL_ERROR;
                    }
                };
                match unsafe {
                    throw_here(engine, thread, module, plan, frame, block_idx, linear_offset, val)
                } {
                    Ok(Unwind::Catch(target)) => block_idx = target,
                    Ok(Unwind::Propagate(v)) => return AbiExecOutcome::thrown(v),
                    Err(()) => return AbiExecOutcome::INTERNAL_ERROR,
                }
            }
        }
    }
}

enum TailResult {
    Next,
    Done(AbiExecOutcome),
}

#[allow(clippy::too_many_arguments)]
#[cfg_attr(not(debug_assertions), inline(always))]
unsafe fn step_fused<const DEBUG: bool>(
    engine: &BaselineEngine,
    thread: ThreadHandle,
    module: ModuleHandle,
    plan: &PreparedPlan,
    reg_types: &[z42_rs::engine::ir::IrType],
    frame: &mut InterpFrame,
    last_idx: usize,
    tail: &SuperInsn,
    block_idx: &mut usize,
) -> TailResult {
    let target = match *tail {
        SuperInsn::CmpBr {
            op,
            a,
            b,
            dst,
            t_blk,
            f_blk,
            typed,
            unsigned,
        } => {
            let regs = frame.regs();
            let cond = if typed {
                let (Some(va), Some(vb)) = (regs.get(a as usize), regs.get(b as usize)) else {
                    let missing = if regs.get(a as usize).is_none() { a } else { b };
                    unsafe {
                        locate_error(
                            engine,
                            thread,
                            plan.func,
                            *block_idx,
                            last_idx,
                            &format!("undefined register %{missing}"),
                        );
                    }
                    return TailResult::Done(AbiExecOutcome::INTERNAL_ERROR);
                };
                if va.tag == value_tag::I64 && vb.tag == value_tag::I64 {
                    eval_cmp_i64(op, va.payload as i64, vb.payload as i64, unsigned)
                } else {
                    match unsafe { eval_cmp_val(engine, thread, module, frame, op, *va, *vb, unsigned) } {
                        Ok(c) => c,
                        Err(msg) => {
                            unsafe {
                                locate_error(engine, thread, plan.func, *block_idx, last_idx, &msg);
                            }
                            return TailResult::Done(AbiExecOutcome::INTERNAL_ERROR);
                        }
                    }
                }
            } else {
                let (va, vb) = match (frame.get(a), frame.get(b)) {
                    (Ok(x), Ok(y)) => (x, y),
                    (Err(m), _) | (_, Err(m)) => {
                        unsafe {
                            locate_error(engine, thread, plan.func, *block_idx, last_idx, &m);
                        }
                        return TailResult::Done(AbiExecOutcome::INTERNAL_ERROR);
                    }
                };
                match unsafe { eval_cmp_val(engine, thread, module, frame, op, va, vb, unsigned) } {
                    Ok(c) => c,
                    Err(msg) => {
                        unsafe {
                            locate_error(engine, thread, plan.func, *block_idx, last_idx, &msg);
                        }
                        return TailResult::Done(AbiExecOutcome::INTERNAL_ERROR);
                    }
                }
            };
            frame.set(dst, AbiValue::from_bool(cond));
            if cond { t_blk } else { f_blk }
        }
        SuperInsn::AddBr { dst, a, b, target } => {
            match unsafe {
                instr::exec_add(engine, thread, module, plan.func, reg_types, frame, *block_idx, last_idx, dst, a, b)
            } {
                StepResult::Continue => {}
                StepResult::Thrown(exc) => {
                    return match unsafe {
                        callee_threw(engine, thread, module, plan, frame, *block_idx, exc)
                    } {
                        Ok(Unwind::Catch(c)) => {
                            *block_idx = c;
                            TailResult::Next
                        }
                        Ok(Unwind::Propagate(v)) => TailResult::Done(AbiExecOutcome::thrown(v)),
                        Err(()) => TailResult::Done(AbiExecOutcome::INTERNAL_ERROR),
                    };
                }
                StepResult::Suspended => return TailResult::Done(AbiExecOutcome::SUSPENDED),
                StepResult::InternalError => {
                    return TailResult::Done(AbiExecOutcome::INTERNAL_ERROR)
                }
            }
            target
        }
    };
    if let Some(outcome) =
        unsafe { take_branch::<DEBUG>(engine, thread, plan, frame, block_idx, target) }
    {
        return TailResult::Done(outcome);
    }
    TailResult::Next
}

#[inline(always)]
unsafe fn take_branch<const DEBUG: bool>(
    engine: &BaselineEngine,
    thread: ThreadHandle,
    plan: &PreparedPlan,
    frame: &mut InterpFrame,
    block_idx: &mut usize,
    target: usize,
) -> Option<AbiExecOutcome> {
    if target <= *block_idx {
        unsafe { engine.services.check_safepoint(thread) };
        if !DEBUG && frame.osr_threshold != 0 {
            if frame.osr_threshold == crate::runtime::frame::OSR_THRESHOLD_UNSET {
                frame.osr_threshold = unsafe { init_osr_threshold_cold(engine, thread) };
            }
            if frame.osr_threshold != 0 {
                frame.back_edge_count = frame.back_edge_count.wrapping_add(1);
                if frame.back_edge_count == frame.osr_threshold {
                    if let Some(outcome) = unsafe { try_osr_cold(engine, thread, plan, frame, target) } {
                        return Some(outcome);
                    }
                    frame.osr_threshold = 0;
                }
            }
        }
    }
    *block_idx = target;
    None
}

#[cold]
#[inline(never)]
unsafe fn init_osr_threshold_cold(engine: &BaselineEngine, thread: ThreadHandle) -> u32 {
    if !unsafe { engine.services.has_optimizing_engine(thread) } {
        return 0;
    }
    unsafe { (engine.services.dispatch.tier_osr_threshold)(thread) }
}

#[cold]
#[inline(never)]
unsafe fn try_osr_cold(
    engine: &BaselineEngine,
    thread: ThreadHandle,
    plan: &PreparedPlan,
    frame: &mut InterpFrame,
    loop_header: usize,
) -> Option<AbiExecOutcome> {
    let state = AbiOsrState {
        regs_ptr: frame.regs().as_ptr(),
        regs_len: frame.regs().len(),
        method_type_args: frame.native.method_type_args,
        frame_id: frame.native.frame_id,
        has_ref_writebacks: u8::from(!frame.ref_writebacks.is_empty()),
        _pad: [0; 3],
    };
    let mut out = AbiExecOutcome::VOID;
    let status = unsafe {
        (engine.services.dispatch.try_tier_osr)(thread, plan.func, loop_header, &state, &mut out)
    };
    match status {
        AbiTryStatus::Handled => Some(out),
        AbiTryStatus::Fallthrough => None,
    }
}

#[cold]
#[inline(never)]
unsafe fn try_native_existing(
    engine: &BaselineEngine,
    thread: ThreadHandle,
    func: FuncHandle,
    args: *const AbiCallArgs,
    mta: AbiOpaqueSpan,
) -> Option<AbiExecOutcome> {
    if !args.is_null() {
        let a = unsafe { &*args };
        if a.receiver.tag == value_tag::REF {
            return None;
        }
        if !a.values_ptr.is_null() && a.values_len > 0 {
            let vals = unsafe { core::slice::from_raw_parts(a.values_ptr, a.values_len) };
            match a.kind {
                z42_abi::types::AbiCallArgsKind::Values => {
                    if vals.iter().any(|v| v.tag == value_tag::REF) {
                        return None;
                    }
                }
                z42_abi::types::AbiCallArgsKind::Registers
                | z42_abi::types::AbiCallArgsKind::Receiver => {
                    if !a.indices_ptr.is_null() && a.indices_len > 0 {
                        let idxs = unsafe { core::slice::from_raw_parts(a.indices_ptr, a.indices_len) };
                        if idxs
                            .iter()
                            .any(|&r| vals.get(r as usize).is_some_and(|v| v.tag == value_tag::REF))
                        {
                            return None;
                        }
                    }
                }
            }
        }
    }
    let mut out = AbiExecOutcome::VOID;
    let st = unsafe {
        (engine.services.dispatch.try_tier_invoke)(
            thread,
            AbiTierTargetKind::ExistingFunc,
            0,
            func,
            args,
            mta,
            &mut out,
        )
    };
    match st {
        AbiTryStatus::Handled => Some(out),
        AbiTryStatus::Fallthrough => None,
    }
}

/// Evaluate comparison over two [`AbiValue`]s, falling back to Core `ObjectService` for
/// string/boxed/interface/struct equality.
#[inline(always)]
pub(crate) unsafe fn eval_cmp_val(
    engine: &BaselineEngine,
    thread: ThreadHandle,
    module: ModuleHandle,
    frame: &mut InterpFrame,
    op: CmpOp,
    a: AbiValue,
    b: AbiValue,
    unsigned: bool,
) -> Result<bool, String> {
    match eval_cmp_primitive(op, a, b, unsigned) {
        Ok(res) => Ok(res),
        Err(ScalarError::FallbackToRuntime) => {
            unsafe { eval_eq_fallback_cold(engine, thread, module, frame, op, a, b) }
        }
        Err(_) => Err(format!(
            "cannot compare values of tags {} and {}",
            a.tag, b.tag
        )),
    }
}

#[cold]
#[inline(never)]
unsafe fn eval_eq_fallback_cold(
    engine: &BaselineEngine,
    thread: ThreadHandle,
    module: ModuleHandle,
    frame: &mut InterpFrame,
    op: CmpOp,
    a: AbiValue,
    b: AbiValue,
) -> Result<bool, String> {
    if a.tag == value_tag::STR && b.tag == value_tag::STR {
        let eq = unsafe { fast_mem::try_str_eq(&engine.services.layout, a, b) }
            .unwrap_or_else(|| unsafe { (engine.services.object.str_eq)(a, b) } != 0);
        return Ok(if matches!(op, CmpOp::Ne) { !eq } else { eq });
    }
    let mut out = AbiValue::NULL;
    let st = unsafe {
        (engine.services.object.type_op)(
            thread,
            module,
            z42_rs::engine::services::TypeOpKind::ValueEqFallback,
            core::ptr::null(),
            a,
            b,
            AbiStr::EMPTY,
            AbiOpaqueSpan::EMPTY,
            frame.native.method_type_args,
            frame.recv0_ptr(),
            &mut frame.native.frame_id,
            0,
            &mut out,
        )
    };
    if st != ComponentStatus::OK {
        return Err("value equality fallback failed".to_owned());
    }
    let eq = out.as_bool().unwrap_or(false);
    Ok(if matches!(op, CmpOp::Ne) { !eq } else { eq })
}

// ── Exception unwinding ─────────────────────────────────────────────────────

pub(crate) enum Unwind {
    Catch(usize),
    Propagate(AbiValue),
}

#[cold]
#[inline(never)]
pub(crate) unsafe fn callee_threw(
    engine: &BaselineEngine,
    thread: ThreadHandle,
    module: ModuleHandle,
    plan: &PreparedPlan,
    frame: &mut InterpFrame,
    block_idx: usize,
    val: AbiValue,
) -> Result<Unwind, ()> {
    unsafe { (engine.services.frame.populate_stack_trace)(thread, module, val) };
    unsafe { catch_or_propagate(engine, thread, module, plan, frame, block_idx, val, 1) }
}

#[cold]
#[inline(never)]
unsafe fn throw_here(
    engine: &BaselineEngine,
    thread: ThreadHandle,
    module: ModuleHandle,
    plan: &PreparedPlan,
    frame: &mut InterpFrame,
    block_idx: usize,
    linear_offset: u32,
    val: AbiValue,
) -> Result<Unwind, ()> {
    unsafe { (engine.services.frame.record_throw)(thread, module, val, linear_offset) };
    let mut stored = val;
    let _ = unsafe { (engine.services.frame.take_exception)(thread, &mut stored) };
    unsafe { catch_or_propagate(engine, thread, module, plan, frame, block_idx, stored, 0) }
}

#[cold]
#[inline(never)]
unsafe fn catch_or_propagate(
    engine: &BaselineEngine,
    thread: ThreadHandle,
    module: ModuleHandle,
    plan: &PreparedPlan,
    frame: &mut InterpFrame,
    block_idx: usize,
    val: AbiValue,
    frames_unwound: u32,
) -> Result<Unwind, ()> {
    // Fatal VM errors (e.g. stack overflow) bypass all catch handlers.
    if unsafe { (engine.services.frame.is_fatal)(thread) } != 0 {
        if !unsafe { run_ref_writebacks(engine, thread, module, frame) } {
            return Err(());
        }
        return Ok(Unwind::Propagate(val));
    }

    let ir = unsafe { plan.ir() };
    let exceptions = unsafe { ir.exceptions() };
    if !exceptions.is_empty() {
        let mut pending_installed = false;
        for row in exceptions {
            let b = block_idx as u32;
            if b < row.try_start_block || b >= row.try_end_block {
                continue;
            }
            let matched = if row.catch_type.is_null() || row.catch_type.is_empty() {
                true
            } else {
                if !pending_installed {
                    unsafe { (engine.services.frame.set_exception)(thread, val) };
                    pending_installed = true;
                }
                unsafe {
                    (engine.services.frame.match_catch_type)(
                        thread,
                        module,
                        row.catch_type,
                        row.catch_key_ptr,
                        frame.native.method_type_args,
                        frame.recv0_ptr(),
                    ) != 0
                }
            };
            if matched {
                if !pending_installed {
                    unsafe { (engine.services.frame.set_exception)(thread, val) };
                }
                let mut caught = val;
                unsafe { (engine.services.frame.install_catch)(thread, frames_unwound, &mut caught) };
                if row.catch_block == u32::MAX {
                    unsafe { report_error(engine, thread, "undefined catch block") };
                    return Err(());
                }
                frame.set(row.catch_reg, caught);
                return Ok(Unwind::Catch(row.catch_block as usize));
            }
        }
        if pending_installed {
            let mut dummy = AbiValue::NULL;
            let _ = unsafe { (engine.services.frame.take_exception)(thread, &mut dummy) };
        }
    }

    if !unsafe { run_ref_writebacks(engine, thread, module, frame) } {
        return Err(());
    }
    Ok(Unwind::Propagate(val))
}

#[cold]
#[inline(never)]
pub(crate) unsafe fn report_error(engine: &BaselineEngine, thread: ThreadHandle, msg: &str) {
    unsafe { (engine.services.frame.report_internal_error)(thread, AbiStr::from_str(msg)) };
}

#[cold]
#[inline(never)]
pub(crate) unsafe fn locate_error(
    engine: &BaselineEngine,
    thread: ThreadHandle,
    func: FuncHandle,
    block_idx: usize,
    instr_idx: usize,
    msg: &str,
) {
    unsafe {
        (engine.services.frame.locate_error)(
            thread,
            func,
            block_idx as u32,
            instr_idx as u32,
            AbiStr::from_str(msg),
        );
    }
}

/// Take pending exception from Core (`ComponentStatus::THROWN`) or return `InternalError` if fatal.
#[cold]
#[inline(never)]
pub(crate) unsafe fn take_exception_or_fatal(
    engine: &BaselineEngine,
    thread: ThreadHandle,
    func: FuncHandle,
    block_idx: usize,
    instr_idx: usize,
    status: ComponentStatus,
) -> StepResult {
    if status == ComponentStatus::SUSPENDED {
        return StepResult::Suspended;
    }
    if status == ComponentStatus::ERROR || unsafe { (engine.services.frame.is_fatal)(thread) } != 0 {
        return StepResult::InternalError;
    }
    let mut exc = AbiValue::NULL;
    if unsafe { (engine.services.frame.take_exception)(thread, &mut exc) } != 0 {
        return StepResult::Thrown(exc);
    }
    unsafe {
        locate_error(
            engine,
            thread,
            func,
            block_idx,
            instr_idx,
            &format!("service call failed with status {}", status.0),
        );
    }
    StepResult::InternalError
}

/// Helper for direct-bound `*_frame` calls returning `0 = ok, 1 = exception/error, 2 = suspended`.
#[cold]
#[inline(never)]
pub(crate) unsafe fn frame_call_failed(
    engine: &BaselineEngine,
    thread: ThreadHandle,
    func: FuncHandle,
    block_idx: usize,
    instr_idx: usize,
    rc: u8,
) -> StepResult {
    if rc == 2 {
        return StepResult::Suspended;
    }
    if rc == 4 || unsafe { (engine.services.frame.is_fatal)(thread) } != 0 {
        return StepResult::InternalError;
    }
    let mut exc = AbiValue::NULL;
    if unsafe { (engine.services.frame.take_exception)(thread, &mut exc) } != 0 {
        return StepResult::Thrown(exc);
    }
    unsafe {
        locate_error(
            engine,
            thread,
            func,
            block_idx,
            instr_idx,
            "native frame service failed without pending exception",
        );
    }
    StepResult::InternalError
}

/// Helper to surface a pure `ScalarError` (like `DivByZero`, `InvalidCast`, `NullUnbox`)
/// through Core's exception machinery or fatal location error.
#[cold]
#[inline(never)]
pub(crate) unsafe fn raise_scalar_error(
    engine: &BaselineEngine,
    thread: ThreadHandle,
    module: ModuleHandle,
    func: FuncHandle,
    block_idx: usize,
    instr_idx: usize,
    err: ScalarError,
    is_rem: bool,
) -> StepResult {
    match err {
        ScalarError::DivByZero => {
            unsafe { (engine.services.frame.raise_divide_by_zero)(thread, module, u8::from(is_rem)) };
            let mut exc = AbiValue::NULL;
            if unsafe { (engine.services.frame.take_exception)(thread, &mut exc) } != 0 {
                StepResult::Thrown(exc)
            } else {
                StepResult::InternalError
            }
        }
        _ => {
            let msg = match err {
                ScalarError::TypeMismatch => "type mismatch in arithmetic",
                ScalarError::InvalidCast => "invalid scalar cast",
                ScalarError::NullUnbox => "cannot unbox null value",
                ScalarError::InvalidUnicodeScalar => "invalid Unicode scalar value",
                ScalarError::UnknownTargetTag => "unknown conversion target tag",
                ScalarError::FallbackToRuntime | ScalarError::DivByZero => "scalar error",
            };
            unsafe { locate_error(engine, thread, func, block_idx, instr_idx, msg) };
            StepResult::InternalError
        }
    }
}
