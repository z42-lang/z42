//! Cold `IrFunction` walker used only when debugger probes (`DEBUG = true`) are active,
//! after `reclaim_program` frees a JIT-compiled function's `Program`, or on oversized/malformed IR,
//! plus OSR / existing-tier cold entry helpers.

use z42_abi::types::{
    value_tag, AbiCallArgs, AbiExecOutcome, AbiOpaqueSpan, AbiOsrState, AbiTierTargetKind,
    AbiTryStatus, FuncHandle, ModuleHandle, ThreadHandle,
};
use z42_rs::engine::ir::IrTerm;

use crate::runtime::frame::InterpFrame;
use crate::runtime::{BaselineEngine, PreparedPlan};

use super::error::{callee_threw, report_error, throw_here, Unwind};
use super::instr::{exec_instr, StepResult};
use super::run_ref_writebacks;

/// Cold instruction-by-instruction walker over Core's authoritative [`z42_rs::engine::ir::IrFunction`].
/// Normal execution runs through [`super::bytecode::Program::execute`].
#[cold]
#[inline(never)]
pub(super) unsafe fn execute_blocks<const DEBUG: bool>(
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
        let mut ii = start_instr;
        start_instr = 0;

        while ii < b_len {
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
        if ii < b_len {
            continue;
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
pub(super) unsafe fn init_osr_threshold_cold(engine: &BaselineEngine, thread: ThreadHandle) -> u32 {
    if !unsafe { engine.services.has_optimizing_engine(thread) } {
        return 0;
    }
    unsafe { (engine.services.dispatch.tier_osr_threshold)(thread) }
}

#[cold]
#[inline(never)]
pub(super) unsafe fn try_osr_cold(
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
pub(super) unsafe fn try_native_existing(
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
