//! Function invocation, async resume, dispatch loop, superinstructions, OSR, and unwinding.

mod error;
mod fast_binprim;
mod fast_mem;
mod fast_store;
mod fast_str;
mod instr;
mod ir_loop;
pub(crate) mod bytecode;

use z42_abi::component::ComponentStatus;
use z42_rs::engine::ir::IR_METHOD_FLAG_SRET;
use z42_rs::engine::scalar::CmpOp;
use z42_rs::engine::services::RefOpKind;
use z42_abi::types::{
    value_tag, AbiCallArgs, AbiExecOutcome, AbiOpaqueSpan, AbiOutcomeKind,
    AbiValue, FuncHandle, ModuleHandle, ThreadHandle,
};

use crate::runtime::frame::{FrameGuard, InterpFrame};
use crate::runtime::{BaselineEngine, PreparedPlan};

pub(crate) use self::error::{
    callee_threw, eval_cmp_val, frame_call_failed, locate_error, raise_scalar_error, report_error,
    take_exception_or_fatal, Unwind,
};
use self::error::throw_here;
use self::ir_loop::{execute_blocks, try_native_existing};
#[cfg(not(target_arch = "wasm32"))]
use self::ir_loop::{init_osr_threshold_cold, try_osr_cold};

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
            engine.services.reg_slab_ptr(thread),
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
    let mut frame = unsafe {
        InterpFrame::from_restored_fast(
            engine.services.reg_slab_ptr(thread),
            || engine.services.reg_slab(thread),
            restored_regs,
            ir.max_reg,
            frame_id,
            mta,
        )
    };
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
    } else if let Some((program, entry_pc)) = plan
        .program()
        .and_then(|p| p.pc_for(entry_block, entry_instr, ir).map(|pc| (p, pc)))
    {
        unsafe { program.execute_at(engine, thread, module, plan, &mut frame, entry_pc) }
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

    unsafe {
        finish_returning_outcome(
            engine,
            thread,
            module,
            frame_guard,
            &frame.ref_writebacks,
            outcome,
        )
    }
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
    unsafe {
        InterpFrame::with_regs_fast(
            engine.services.reg_slab_ptr(thread),
            || engine.services.reg_slab(thread),
            None,
            caller_regs,
            arg_indices,
            ir.max_reg,
            mta,
            |frame| exec_function_body(engine, thread, module, plan, frame, caller_pc),
        )
    }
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
    unsafe {
        InterpFrame::with_regs_checked_fast(
            engine.services.reg_slab_ptr(thread),
            || engine.services.reg_slab(thread),
            None,
            caller_regs,
            arg_indices,
            plan.max_reg,
            AbiOpaqueSpan::EMPTY,
            |frame, has_ref| {
                frame.osr_threshold = 0;
                exec_function_body_nested(
                    engine, thread, module, plan, frame, caller_pc, has_ref, packed_sp,
                )
            },
        )
    }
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
    unsafe {
        InterpFrame::with_regs_checked_fast(
            engine.services.reg_slab_ptr(thread),
            || engine.services.reg_slab(thread),
            Some(receiver),
            caller_regs,
            arg_indices,
            plan.max_reg,
            AbiOpaqueSpan::EMPTY,
            |frame, has_ref| {
                if !has_opt_engine {
                    frame.osr_threshold = 0;
                }
                exec_function_body_nested(
                    engine, thread, module, plan, frame, caller_pc, has_ref, packed_sp,
                )
            },
        )
    }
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

    let outcome = if !frame_guard.dbg_active {
        if let Some(program) = plan.program() {
            frame.inherited_sp = *packed_sp;
            let outcome = unsafe { program.execute(engine, thread, module, plan, frame, 0) };
            *packed_sp = frame.inherited_sp;
            return unsafe {
                finish_returning_outcome(
                    engine,
                    thread,
                    module,
                    frame_guard,
                    &frame.ref_writebacks,
                    outcome,
                )
            };
        }
        if *packed_sp != 0 {
            unsafe { bytecode::flush_packed_safepoint(engine, thread, *packed_sp) };
            *packed_sp = 0;
        }
        unsafe { execute_blocks::<false>(engine, thread, module, plan, frame, 0, 0) }
    } else {
        if *packed_sp != 0 {
            unsafe { bytecode::flush_packed_safepoint(engine, thread, *packed_sp) };
            *packed_sp = 0;
        }
        unsafe { execute_blocks::<true>(engine, thread, module, plan, frame, 0, 0) }
    };
    unsafe {
        finish_returning_outcome(
            engine,
            thread,
            module,
            frame_guard,
            &frame.ref_writebacks,
            outcome,
        )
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
    unsafe {
        InterpFrame::with_regs_fast(
            engine.services.reg_slab_ptr(thread),
            || engine.services.reg_slab(thread),
            Some(receiver),
            caller_regs,
            arg_indices,
            ir.max_reg,
            mta,
            |frame| exec_function_body(engine, thread, module, plan, frame, caller_pc),
        )
    }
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
    unsafe {
        InterpFrame::with_regs_fast(
            engine.services.reg_slab_ptr(thread),
            || engine.services.reg_slab(thread),
            Some(receiver),
            caller_regs,
            arg_indices,
            (root_slot + 1) as u32,
            AbiOpaqueSpan::EMPTY,
            |frame| {
                frame.set(root_slot as u32, receiver);
                exec_function_body(engine, thread, module, plan, frame, u32::MAX)
            },
        )
    }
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
    let outcome = if frame_guard.dbg_active {
        unsafe { execute_blocks::<true>(engine, thread, module, plan, frame, 0, 0) }
    } else if let Some(program) = plan.program() {
        unsafe { program.execute(engine, thread, module, plan, frame, 0) }
    } else {
        unsafe { execute_blocks::<false>(engine, thread, module, plan, frame, 0, 0) }
    };
    unsafe {
        finish_returning_outcome(
            engine,
            thread,
            module,
            frame_guard,
            &frame.ref_writebacks,
            outcome,
        )
    }
}

#[inline(always)]
unsafe fn finish_returning_outcome(
    engine: &BaselineEngine,
    thread: ThreadHandle,
    module: ModuleHandle,
    frame_guard: FrameGuard,
    writebacks: &[z42_abi::types::AbiRefWriteback],
    outcome: AbiExecOutcome,
) -> AbiExecOutcome {
    if outcome.kind == AbiOutcomeKind::ReturnedValue && outcome.value.tag == value_tag::REF {
        return unsafe {
            promote_return_ref_cold(engine, thread, module, frame_guard, writebacks, outcome.value)
        };
    }
    drop(frame_guard);
    outcome
}

#[cold]
#[inline(never)]
unsafe fn promote_return_ref_cold(
    engine: &BaselineEngine,
    thread: ThreadHandle,
    module: ModuleHandle,
    frame_guard: FrameGuard,
    writebacks: &[z42_abi::types::AbiRefWriteback],
    ret_val: AbiValue,
) -> AbiExecOutcome {
    let idx = ret_val.payload as u32;
    let mut ref_fid = (ret_val.payload >> 32) as u32;
    let mut stage_req = z42_rs::engine::services::AbiRefOpReq::new(RefOpKind::StageReturn, &mut ref_fid);
    stage_req.slot_or_idx = idx;
    stage_req.name = z42_abi::types::AbiStr {
        ptr: writebacks.as_ptr().cast::<u8>(),
        len: writebacks.len(),
    };
    let st = unsafe {
        (engine.services.structs.ref_op)(thread, module, &stage_req, core::ptr::null_mut())
    };
    drop(frame_guard);
    if st != ComponentStatus::OK {
        return AbiExecOutcome::INTERNAL_ERROR;
    }
    let mut promoted = AbiValue::NULL;
    let finish_req =
        z42_rs::engine::services::AbiRefOpReq::new(RefOpKind::FinishReturn, core::ptr::null_mut());
    let st2 = unsafe {
        (engine.services.structs.ref_op)(thread, module, &finish_req, &mut promoted)
    };
    if st2 != ComponentStatus::OK {
        return AbiExecOutcome::INTERNAL_ERROR;
    }
    AbiExecOutcome::returned(promoted)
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
    let mut req = z42_rs::engine::services::AbiRefOpReq::new(RefOpKind::CopyIn, &mut ref_fid);
    req.slot_or_idx = idx;
    let st = unsafe { (engine.services.structs.ref_op)(thread, module, &req, &mut deref_val) };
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
        let mut req = z42_rs::engine::services::AbiRefOpReq::new(RefOpKind::WriteBack, &mut ref_fid);
        req.slot_or_idx = idx;
        req.a = final_val;
        let st = unsafe {
            (engine.services.structs.ref_op)(thread, module, &req, core::ptr::null_mut())
        };
        if st != ComponentStatus::OK {
            return false;
        }
    }
    true
}
