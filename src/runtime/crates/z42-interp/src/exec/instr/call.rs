//! Call-class instruction handlers (`Call`, `Builtin`, `CallIndirect`, `ObjNew`, `VCall`).

use core::ffi::c_void;
use std::sync::atomic::{AtomicU32, Ordering};

use z42_abi::component::ComponentStatus;
use z42_rs::engine::ir::{IrAuxSite, IrFunction, IrInsn, IR_METHOD_FLAG_SRET};
use z42_abi::types::{
    value_tag, AbiCallArgs, AbiExecOutcome, AbiOpaqueSpan, AbiOutcomeKind, AbiStr,
    AbiTierTargetKind, AbiTryStatus, AbiU32Span, AbiValue, FuncHandle, ModuleHandle, ThreadHandle,
};

use crate::exec::{
    exec_ctor_from_regs, exec_function_from_receiver_regs, exec_function_from_regs, frame_call_failed,
    locate_error, report_error, take_exception_or_fatal,
};
use crate::runtime::frame::{BoundMtaGuard, InterpFrame};
use crate::runtime::{BaselineEngine, PreparedPlan};

use super::{get_reg, StepResult};

#[cold]
#[inline(never)]
pub(super) unsafe fn handle_call_suspended(
    engine: &BaselineEngine,
    thread: ThreadHandle,
    caller_func: FuncHandle,
    ir: &IrFunction,
    frame: &mut InterpFrame,
    block_idx: usize,
    instr_idx: usize,
    dst: u32,
) -> StepResult {
    let blocks = unsafe { ir.blocks() };
    let insns = unsafe { ir.insns() };
    let aux_sites = unsafe { ir.aux_sites() };
    let next_is_legacy = blocks.get(block_idx).is_some_and(|blk| {
        let next_local = instr_idx + 1;
        if next_local >= blk.insns_len as usize {
            return false;
        }
        let abs_idx = (blk.insns_start as usize) + next_local;
        if let Some(IrInsn::Builtin { site, .. }) = insns.get(abs_idx) {
            if let Some(IrAuxSite::Builtin { name, .. }) = aux_sites.get(*site as usize) {
                let s = unsafe { name.as_str() };
                return s == "__async_suspend" || s == "__sync_await";
            }
        }
        false
    });
    if next_is_legacy {
        if frame
            .regs()
            .get(dst as usize)
            .is_none_or(|v| v.tag != value_tag::STRUCT_REF)
        {
            frame.set(dst, AbiValue::NULL);
        }
        return StepResult::Continue;
    }
    let st = unsafe {
        (engine.services.frame.capture_suspend)(
            thread,
            caller_func,
            block_idx as u32,
            instr_idx as u32,
            dst,
            2,
            core::ptr::null(),
            0,
            frame.regs().as_ptr(),
            frame.regs().len(),
            frame.native.method_type_args,
            frame.ref_writebacks.as_ptr(),
            frame.ref_writebacks.len(),
        )
    };
    if st == ComponentStatus::SUSPENDED {
        StepResult::Suspended
    } else {
        StepResult::InternalError
    }
}

#[allow(clippy::too_many_arguments)]
#[inline(always)]
pub(in crate::exec) fn apply_call_outcome(
    engine: &BaselineEngine,
    thread: ThreadHandle,
    caller_func: FuncHandle,
    ir: &IrFunction,
    frame: &mut InterpFrame,
    block_idx: usize,
    instr_idx: usize,
    dst: u32,
    outcome: AbiExecOutcome,
) -> StepResult {
    match outcome.kind {
        AbiOutcomeKind::ReturnedVoid => {
            frame.set(dst, AbiValue::NULL);
            StepResult::Continue
        }
        AbiOutcomeKind::ReturnedValue => {
            frame.set(dst, outcome.value);
            StepResult::Continue
        }
        AbiOutcomeKind::Suspended => unsafe {
            handle_call_suspended(engine, thread, caller_func, ir, frame, block_idx, instr_idx, dst)
        },
        AbiOutcomeKind::Thrown => StepResult::Thrown(outcome.value),
        AbiOutcomeKind::InternalError => StepResult::InternalError,
    }
}

#[allow(clippy::too_many_arguments)]
#[inline]
pub(super) unsafe fn exec_call<const DEBUG: bool>(
    engine: &BaselineEngine,
    thread: ThreadHandle,
    module: ModuleHandle,
    caller_func: FuncHandle,
    ir: &IrFunction,
    frame: &mut InterpFrame,
    block_idx: usize,
    instr_idx: usize,
    dst: u32,
    fname: AbiStr,
    args: AbiU32Span,
    site_mta: AbiOpaqueSpan,
    has_forwarded_mta: u8,
    baked_method_id: u32,
    token_ptr: *const c_void,
    linear_offset: u32,
) -> StepResult {
    let mut mta_guard_handle: *mut c_void = core::ptr::null_mut();
    let effective_mta = if has_forwarded_mta != 0 {
        let mut bound = site_mta;
        let st = unsafe {
            (engine.services.object.bind_forwarded_mta)(
                thread,
                site_mta,
                frame.native.method_type_args,
                frame.recv0_ptr(),
                &mut mta_guard_handle,
                &mut bound,
            )
        };
        if st != ComponentStatus::OK {
            return unsafe {
                take_exception_or_fatal(engine, thread, caller_func, block_idx, instr_idx, st)
            };
        }
        bound
    } else {
        site_mta
    };
    let _mta_guard = BoundMtaGuard::new(engine.services.object.drop_bound_mta, mta_guard_handle);

    let unresolved = engine.services.layout.unresolved_token;
    let token = if !token_ptr.is_null() {
        unsafe { &*token_ptr.cast::<AtomicU32>() }.load(Ordering::Relaxed)
    } else {
        baked_method_id
    };
    let args_slice = unsafe { args.as_slice() };

    let cached = if token == unresolved { None } else {
        unsafe { engine.plan_by_fn_id(thread, module, token) }
    };
    let (target_plan, callee_id) = if let Some(plan) = cached {
        (plan, Some(token as usize))
    } else {
        let _pc = unsafe { crate::runtime::frame::TopPcGuard::new(&engine.services, thread, linear_offset) };
        match unsafe {
            bind_call_slow(engine, thread, module, fname, args, token_ptr, frame, dst,
                caller_func, ir, block_idx, instr_idx)
        } {
            Ok(pair) => pair,
            Err(res) => return res,
        }
    };

    // Fast path: barriers settled & no symbol ambiguity -> zero Core FFI!
    if !unsafe { target_plan.call_barriers_clear() } {
        let _pc = unsafe { crate::runtime::frame::TopPcGuard::new(&engine.services, thread, linear_offset) };
        let st = unsafe {
            (engine.services.dispatch.run_call_barriers)(thread, module, target_plan.func, 1)
        };
        if st != ComponentStatus::OK {
            return unsafe {
                take_exception_or_fatal(engine, thread, caller_func, block_idx, instr_idx, st)
            };
        }
    }

    if effective_mta.len == 0 {
        if target_plan.has_direct_field_reader != 0 {
            let _pc = unsafe { crate::runtime::frame::TopPcGuard::new(&engine.services, thread, linear_offset) };
            let mut hit: u8 = 0;
            let mut out = AbiValue::NULL;
            let st = unsafe {
                (engine.services.dispatch.try_direct_field_read)(
                    thread,
                    target_plan.func,
                    frame.regs().as_ptr(),
                    frame.regs().len(),
                    args.ptr,
                    args.len,
                    &mut hit,
                    &mut out,
                )
            };
            if st != ComponentStatus::OK {
                return unsafe {
                    take_exception_or_fatal(engine, thread, caller_func, block_idx, instr_idx, st)
                };
            }
            if hit != 0 {
                frame.set(dst, out);
                return StepResult::Continue;
            }
        }
        if target_plan.forward_token != unresolved
            && args_slice.len() == target_plan.param_count as usize
        {
            let _pc = unsafe { crate::runtime::frame::TopPcGuard::new(&engine.services, thread, linear_offset) };
            let mut out = AbiValue::NULL;
            let st = if args_slice.len() == 1 {
                let arg0 = match frame.get(args_slice[0]) {
                    Ok(v) => v,
                    Err(msg) => {
                        unsafe { locate_error(engine, thread, caller_func, block_idx, instr_idx, &msg) };
                        return StepResult::InternalError;
                    }
                };
                unsafe {
                    (engine.services.dispatch.call_forward_unary)(
                        thread,
                        module,
                        target_plan.func,
                        target_plan.forward_token,
                        &arg0,
                        &mut out,
                    )
                }
            } else {
                let req = z42_rs::engine::services::AbiCallForwardReq {
                    wrapper_func: target_plan.func,
                    forward_token: target_plan.forward_token,
                    has_this: 0,
                    _pad: [0; 3],
                    this_val: AbiValue::NULL,
                    regs_ptr: frame.regs().as_ptr(),
                    regs_len: frame.regs().len(),
                    arg_indices_ptr: args.ptr,
                    arg_indices_len: args.len,
                };
                unsafe { (engine.services.dispatch.call_forward)(thread, module, &req, &mut out) }
            };
            if st == ComponentStatus::OK {
                frame.set(dst, out);
                return StepResult::Continue;
            }
            if st == ComponentStatus::SUSPENDED {
                return unsafe {
                    handle_call_suspended(
                        engine, thread, caller_func, ir, frame, block_idx, instr_idx, dst,
                    )
                };
            }
            return unsafe {
                take_exception_or_fatal(engine, thread, caller_func, block_idx, instr_idx, st)
            };
        }
    }

    // Speculative tier-up into optimizing engine (1 inline null check when JIT is not active).
    if unsafe { engine.services.has_optimizing_engine(thread) } {
        if let Some(id) = callee_id {
            let has_ref = args_slice
                .iter()
                .any(|&r| frame.regs().get(r as usize).is_some_and(|v| v.tag == value_tag::REF));
            if !has_ref {
                let _pc = unsafe { crate::runtime::frame::TopPcGuard::new(&engine.services, thread, linear_offset) };
                let call_args = AbiCallArgs::registers(
                    frame.regs().as_ptr(),
                    frame.regs().len(),
                    args.ptr,
                    args.len,
                );
                let mut out = AbiExecOutcome::VOID;
                let st = unsafe {
                    (engine.services.dispatch.try_tier_invoke)(
                        thread,
                        AbiTierTargetKind::SiteId,
                        id,
                        core::ptr::null(),
                        &call_args,
                        effective_mta,
                        &mut out,
                    )
                };
                if st == AbiTryStatus::Handled {
                    return apply_call_outcome(
                        engine, thread, caller_func, ir, frame, block_idx, instr_idx, dst, out,
                    );
                }
            }
        }
    }

    // Keep resolution, barriers and tiering ahead of fusion. The caller owns
    // the roots and polls the normal Call safepoint on Continue.
    if !DEBUG && effective_mta.len == 0 {
        if let Some(ret) = target_plan.scalar_return.as_deref() {
            if let Some(value) = ret.evaluate(frame.regs(), args_slice) {
                frame.set(dst, value);
                return StepResult::Continue;
            }
        }
    }
    if let Some(site) = target_plan.append.as_deref() {
        if !DEBUG && effective_mta.len == 0
            && unsafe {
                site.try_append(&engine.services.layout, frame.regs(), args_slice)
            }
        {
            frame.set(dst, AbiValue::NULL);
            return StepResult::Continue;
        }
    }
    if let Some(site) = target_plan.index_get.as_deref() {
        if !DEBUG && effective_mta.len == 0 {
            if let Some(value) =
                unsafe { site.try_get(&engine.services.layout, frame.regs(), args_slice) }
            {
                frame.set(dst, value);
                return StepResult::Continue;
            }
        }
    }
    let outcome = unsafe {
        exec_function_from_regs(
            engine,
            thread,
            module,
            target_plan,
            frame.regs(),
            args_slice,
            effective_mta,
            linear_offset,
        )
    };
    apply_call_outcome(engine, thread, caller_func, ir, frame, block_idx, instr_idx, dst, outcome)
}

#[cold]
#[inline(never)]
unsafe fn bind_call_slow<'a>(
    engine: &'a BaselineEngine,
    thread: ThreadHandle,
    module: ModuleHandle,
    fname: AbiStr,
    args: AbiU32Span,
    token_ptr: *const c_void,
    frame: &mut InterpFrame,
    dst: u32,
    caller_func: FuncHandle,
    ir: &IrFunction,
    block_idx: usize,
    instr_idx: usize,
) -> Result<(&'a PreparedPlan, Option<usize>), StepResult> {
    let mut func: FuncHandle = core::ptr::null();
    let mut fn_id: u32 = engine.services.layout.unresolved_token;
    let st = unsafe {
        (engine.services.dispatch.bind_callee)(
            thread, module, fname, args.len, token_ptr, &mut func, &mut fn_id,
        )
    };
    if st == ComponentStatus::UNAVAILABLE && !func.is_null() {
        let call = AbiCallArgs::registers(frame.regs().as_ptr(), frame.regs().len(), args.ptr, args.len);
        let mut out = AbiExecOutcome::VOID;
        let status = unsafe {
            (engine.services.dispatch.invoke_cold_call)(
                thread, module, func, &call, AbiOpaqueSpan::EMPTY, 0, 1, &mut out,
            )
        };
        if status != ComponentStatus::OK { return Err(StepResult::InternalError); }
        return Err(apply_call_outcome(engine, thread, caller_func, ir, frame, block_idx, instr_idx, dst, out));
    }
    if st != ComponentStatus::OK || func.is_null() {
        return Err(unsafe { take_exception_or_fatal(engine, thread, core::ptr::null(), 0, 0, st) });
    }
    let Some(plan) = (unsafe { engine.plan_of(thread, module, func) }) else {
        unsafe { report_error(engine, thread, "failed to prepare bound callee IR") };
        return Err(StepResult::InternalError);
    };
    let id = (fn_id != engine.services.layout.unresolved_token).then_some(fn_id as usize);
    Ok((plan, id))
}

#[allow(clippy::too_many_arguments)]
#[inline(never)]
pub(super) unsafe fn exec_builtin(
    engine: &BaselineEngine,
    thread: ThreadHandle,
    func: FuncHandle,
    ir: &IrFunction,
    frame: &mut InterpFrame,
    block_idx: usize,
    instr_idx: usize,
    dst: u32,
    name: AbiStr,
    args: AbiU32Span,
    builtin_id: u32,
) -> StepResult {
    let name_str = unsafe { name.as_str() };
    let is_async_suspend = name_str == "__async_suspend";
    if is_async_suspend || name_str == "__sync_await" {
        if !unsafe { engine.services.has_async_cont(thread) } {
            if args.len == 1 && !args.ptr.is_null() {
                let src = unsafe { *args.ptr };
                if dst != src {
                    let v = frame
                        .regs()
                        .get(src as usize)
                        .copied()
                        .unwrap_or(AbiValue::NULL);
                    frame.set(dst, v);
                }
                return StepResult::Continue;
            }
        } else if is_async_suspend {
            let st = unsafe {
                (engine.services.frame.capture_suspend)(
                    thread,
                    func,
                    block_idx as u32,
                    instr_idx as u32,
                    dst,
                    0,
                    args.ptr,
                    args.len,
                    frame.regs().as_ptr(),
                    frame.regs().len(),
                    frame.native.method_type_args,
                    frame.ref_writebacks.as_ptr(),
                    frame.ref_writebacks.len(),
                )
            };
            return if st == ComponentStatus::SUSPENDED {
                StepResult::Suspended
            } else {
                StepResult::InternalError
            };
        }
    }

    frame.ensure_reg(dst);
    let rc = unsafe {
        (engine.services.dispatch.exec_builtin_frame)(
            &mut frame.native,
            thread,
            dst,
            builtin_id,
            name.ptr,
            name.len,
            args.ptr,
            args.len,
        )
    };
    if rc == 0 {
        if name_str == "__await_task" && unsafe { engine.services.has_async_cont(thread) } {
            let st = unsafe {
                (engine.services.frame.capture_suspend)(
                    thread,
                    func,
                    block_idx as u32,
                    instr_idx as u32,
                    dst,
                    1,
                    args.ptr,
                    args.len,
                    frame.regs().as_ptr(),
                    frame.regs().len(),
                    frame.native.method_type_args,
                    frame.ref_writebacks.as_ptr(),
                    frame.ref_writebacks.len(),
                )
            };
            return if st == ComponentStatus::SUSPENDED {
                StepResult::Suspended
            } else {
                StepResult::InternalError
            };
        }
        StepResult::Continue
    } else if rc == 2 {
        if name_str == "__await_task" || name_str == "__async_suspend" {
            StepResult::Suspended
        } else {
            unsafe {
                handle_call_suspended(engine, thread, func, ir, frame, block_idx, instr_idx, dst)
            }
        }
    } else {
        unsafe { frame_call_failed(engine, thread, func, block_idx, instr_idx, rc) }
    }
}

#[allow(clippy::too_many_arguments)]
#[inline]
pub(super) unsafe fn exec_call_indirect(
    engine: &BaselineEngine,
    thread: ThreadHandle,
    module: ModuleHandle,
    caller_func: FuncHandle,
    ir: &IrFunction,
    frame: &mut InterpFrame,
    block_idx: usize,
    instr_idx: usize,
    dst: u32,
    callee: u32,
    args: AbiU32Span,
    linear_offset: u32,
) -> StepResult {
    let target = get_reg!(engine, thread, caller_func, block_idx, instr_idx, frame, callee);
    let args_slice = unsafe { args.as_slice() };

    // Fast path for non-capturing `FuncRef` delegates: skips `set_top_frame_pc`,
    // `decode_indirect`, and `try_indirect_boxed` (3 Core FFI calls) when the callee is
    // non-sret, arity matches exactly (no caller return slot), and no arg is a `BoxedStruct`.
    if target.tag == value_tag::FUNC_REF {
        let fn_id = target.payload as u32;
        if fn_id != engine.services.layout.unresolved_token {
            if let Some(target_plan) = unsafe { engine.plan_by_fn_id(thread, module, fn_id) } {
                let no_sret = (target_plan.method_flags & IR_METHOD_FLAG_SRET) == 0;
                let exact_arity = args_slice.len() == target_plan.param_count as usize;
                let no_boxed_arg = !args_slice.iter().any(|&r| {
                    frame
                        .regs()
                        .get(r as usize)
                        .is_some_and(|v| v.tag == value_tag::BOXED_STRUCT)
                });
                if no_sret
                    && exact_arity
                    && no_boxed_arg
                    && !unsafe { engine.services.has_optimizing_engine(thread) }
                {
                    let outcome = unsafe {
                        exec_function_from_regs(
                            engine,
                            thread,
                            module,
                            target_plan,
                            frame.regs(),
                            args_slice,
                            AbiOpaqueSpan::EMPTY,
                            linear_offset,
                        )
                    };
                    return apply_call_outcome(
                        engine, thread, caller_func, ir, frame, block_idx, instr_idx, dst, outcome,
                    );
                }
            }
        }
    }

    let _pc = unsafe { crate::runtime::frame::TopPcGuard::new(&engine.services, thread, linear_offset) };
    let mut fn_id: u32 = engine.services.layout.unresolved_token;
    let mut has_env: u8 = 0;
    let mut env_val = AbiValue::NULL;
    if target.tag == value_tag::FUNC_REF && target.payload as u32 != engine.services.layout.unresolved_token {
        fn_id = target.payload as u32;
    } else {
        let st = unsafe {
            (engine.services.dispatch.decode_indirect)(
                thread,
                module,
                target,
                &mut fn_id,
                &mut has_env,
                &mut env_val,
            )
        };
        if st != ComponentStatus::OK {
            return unsafe {
                take_exception_or_fatal(engine, thread, caller_func, block_idx, instr_idx, st)
            };
        }
    }

    // Check special indirect-return / boxed-argument protocol first.
    let mut handled: u8 = 0;
    let mut boxed_outcome = AbiExecOutcome::VOID;
    let boxed_req = z42_rs::engine::services::AbiIndirectBoxedReq {
        fn_id,
        has_env,
        _pad: [0; 3],
        caller_offset: linear_offset,
        _pad2: 0,
        frame_id_ptr: &mut frame.native.frame_id,
        env_val,
        regs_ptr: frame.regs().as_ptr(),
        regs_len: frame.regs().len(),
        arg_indices_ptr: args.ptr,
        arg_indices_len: args.len,
    };
    let st = unsafe {
        (engine.services.dispatch.try_indirect_boxed)(
            thread,
            module,
            &boxed_req,
            &mut handled,
            &mut boxed_outcome,
        )
    };
    if st != ComponentStatus::OK {
        return unsafe {
            take_exception_or_fatal(engine, thread, caller_func, block_idx, instr_idx, st)
        };
    }
    if handled != 0 {
        return apply_call_outcome(
            engine,
            thread,
            caller_func,
            ir,
            frame,
            block_idx,
            instr_idx,
            dst,
            boxed_outcome,
        );
    }

    if unsafe { engine.services.has_optimizing_engine(thread) } {
        let has_ref = args_slice
            .iter()
            .any(|&r| frame.regs().get(r as usize).is_some_and(|v| v.tag == value_tag::REF));
        if !has_ref {
            let call_args = if has_env != 0 {
                AbiCallArgs::receiver(
                    env_val,
                    frame.regs().as_ptr(),
                    frame.regs().len(),
                    args.ptr,
                    args.len,
                )
            } else {
                AbiCallArgs::registers(
                    frame.regs().as_ptr(),
                    frame.regs().len(),
                    args.ptr,
                    args.len,
                )
            };
            let mut out = AbiExecOutcome::VOID;
            let st = unsafe {
                (engine.services.dispatch.try_tier_invoke)(
                    thread,
                    AbiTierTargetKind::SiteId,
                    fn_id as usize,
                    core::ptr::null(),
                    &call_args,
                    AbiOpaqueSpan::EMPTY,
                    &mut out,
                )
            };
            if st == AbiTryStatus::Handled {
                return apply_call_outcome(
                    engine, thread, caller_func, ir, frame, block_idx, instr_idx, dst, out,
                );
            }
        }
    }

    let Some(target_plan) = (unsafe { engine.plan_by_fn_id(thread, module, fn_id) }) else {
        unsafe {
            locate_error(
                engine,
                thread,
                caller_func,
                block_idx,
                instr_idx,
                &format!("function id {fn_id} is not registered"),
            );
        }
        return StepResult::InternalError;
    };
    let outcome = if has_env != 0 {
        unsafe {
            exec_function_from_receiver_regs(
                engine,
                thread,
                module,
                target_plan,
                env_val,
                frame.regs(),
                args_slice,
                AbiOpaqueSpan::EMPTY,
                u32::MAX,
            )
        }
    } else {
        unsafe {
            exec_function_from_regs(
                engine,
                thread,
                module,
                target_plan,
                frame.regs(),
                args_slice,
                AbiOpaqueSpan::EMPTY,
                u32::MAX,
            )
        }
    };
    apply_call_outcome(engine, thread, caller_func, ir, frame, block_idx, instr_idx, dst, outcome)
}

#[allow(clippy::too_many_arguments)]
#[inline(never)]
pub(super) unsafe fn exec_obj_new<const DEBUG: bool>(
    engine: &BaselineEngine,
    thread: ThreadHandle,
    module: ModuleHandle,
    caller_func: FuncHandle,
    frame: &mut InterpFrame,
    block_idx: usize,
    instr_idx: usize,
    dst: u32,
    class_name: AbiStr,
    ctor_name: AbiStr,
    args: AbiU32Span,
    object_args_raw: *const c_void,
    site_ptr: *const c_void,
    ctor_known: u8,
    stack_alloc: u8,
) -> StepResult {
    frame.ensure_reg(dst);
    let flags = (ctor_known & 1) | ((stack_alloc & 1) << 1);
    let mut ctor: FuncHandle = core::ptr::null();
    let mut obj = AbiValue::NULL;
    let req = z42_rs::engine::services::AbiObjNewReq {
        dst,
        ctor_known: flags,
        _pad: [0; 3],
        cls_ptr: class_name.ptr,
        cls_len: class_name.len,
        ctor_ptr: ctor_name.ptr,
        ctor_len: ctor_name.len,
        args_ptr: args.ptr,
        argc: args.len,
        type_args: object_args_raw,
        site_ptr,
    };
    let rc = unsafe {
        (engine.services.object.obj_new_interp)(
            &mut frame.native,
            thread,
            module,
            &req,
            &mut ctor,
            &mut obj,
        )
    };
    match rc {
        0 => StepResult::Continue,
        3 => unsafe {
            run_interp_ctor::<DEBUG>(
                engine, thread, module, caller_func, frame, block_idx, instr_idx, dst, args, ctor, obj,
            )
        },
        other => unsafe { frame_call_failed(engine, thread, caller_func, block_idx, instr_idx, other) },
    }
}

/// Bytecode slow path for `BcOp::ObjNew`: runs `obj_new_interp`, executes any handed-off
/// constructor, and returns `(step, resolved_ctor_plan, ctorless_candidate)` so the caller
/// can warm its `ObjNewFastSlot` when running without an optimizing tier.
#[allow(clippy::too_many_arguments)]
#[cold]
#[inline(never)]
pub(crate) unsafe fn exec_obj_new_for_bc(
    engine: &BaselineEngine,
    thread: ThreadHandle,
    module: ModuleHandle,
    caller_func: FuncHandle,
    frame: &mut InterpFrame,
    block_idx: usize,
    instr_idx: usize,
    dst: u32,
    class_name: AbiStr,
    ctor_name: AbiStr,
    args: AbiU32Span,
    object_args_raw: *const c_void,
    site_ptr: *const c_void,
    ctor_known: u8,
    stack_alloc: u8,
) -> (StepResult, Option<*const PreparedPlan>, bool) {
    frame.ensure_reg(dst);
    let flags = (ctor_known & 1) | ((stack_alloc & 1) << 1);
    let mut ctor: FuncHandle = core::ptr::null();
    let mut obj = AbiValue::NULL;
    let req = z42_rs::engine::services::AbiObjNewReq {
        dst,
        ctor_known: flags,
        _pad: [0; 3],
        cls_ptr: class_name.ptr,
        cls_len: class_name.len,
        ctor_ptr: ctor_name.ptr,
        ctor_len: ctor_name.len,
        args_ptr: args.ptr,
        argc: args.len,
        type_args: object_args_raw,
        site_ptr,
    };
    let rc = unsafe {
        (engine.services.object.obj_new_interp)(
            &mut frame.native,
            thread,
            module,
            &req,
            &mut ctor,
            &mut obj,
        )
    };
    match rc {
        0 => {
            let ctorless = args.len == 0 && unsafe { ctor_name.as_str() } != "@default";
            (StepResult::Continue, None, ctorless)
        }
        3 => {
            let Some(plan) = (unsafe { engine.plan_of(thread, module, ctor) }) else {
                unsafe {
                    locate_error(
                        engine,
                        thread,
                        caller_func,
                        block_idx,
                        instr_idx,
                        "failed to prepare constructor IR",
                    );
                }
                return (StepResult::InternalError, None, false);
            };
            let plan_ptr: *const PreparedPlan = plan;
            let step = unsafe {
                run_interp_ctor_plan::<false>(
                    engine, thread, module, caller_func, frame, block_idx, instr_idx, dst, args,
                    plan, obj,
                )
            };
            let cache = matches!(step, StepResult::Continue).then_some(plan_ptr);
            (step, cache, false)
        }
        other => (
            unsafe { frame_call_failed(engine, thread, caller_func, block_idx, instr_idx, other) },
            None,
            false,
        ),
    }
}

/// No safepoints until the caller roots the receiver. A miss can replay
/// earlier stores: they only set primitive fields on an unpublished object
/// and the body never reads them. Keep all barrier decisions in fast_mem.
pub(crate) unsafe fn try_receiver_stores(
    engine: &BaselineEngine,
    plan: &PreparedPlan,
    obj: AbiValue,
    regs: &[AbiValue],
    args: &[u32],
) -> bool {
    if !args.iter().all(|&r| regs.get(r as usize).is_some_and(|v| {
        matches!(v.tag, value_tag::I64 | value_tag::F64 | value_tag::BOOL | value_tag::NULL)
    })) {
        return false;
    }
    let ir = unsafe { plan.ir() };
    for insn in unsafe { ir.insns() } {
        if let IrInsn::FieldSet { val, ic_ptr, .. } = *insn {
            let value = if val < plan.param_count {
                regs[args[val as usize - 1] as usize]
            } else {
                AbiValue::NULL
            };
            if !unsafe { super::fast_mem::try_inline_field_set(&engine.services.layout, ir, obj, value, ic_ptr) } {
                return false;
            }
        }
    }
    true
}

/// Finish an `ObjNew` handed back by `obj_new_interp`: run the constructor on `obj`, then
/// publish `obj` to `dst`. `dst` is written only afterwards because it may alias an argument
/// register, and a throwing constructor leaves it untouched.
#[allow(clippy::too_many_arguments)]
#[inline(never)]
unsafe fn run_interp_ctor<const DEBUG: bool>(
    engine: &BaselineEngine,
    thread: ThreadHandle,
    module: ModuleHandle,
    caller_func: FuncHandle,
    frame: &mut InterpFrame,
    block_idx: usize,
    instr_idx: usize,
    dst: u32,
    args: AbiU32Span,
    ctor: FuncHandle,
    obj: AbiValue,
) -> StepResult {
    let Some(plan) = (unsafe { engine.plan_of(thread, module, ctor) }) else {
        unsafe {
            locate_error(
                engine,
                thread,
                caller_func,
                block_idx,
                instr_idx,
                "failed to prepare constructor IR",
            );
        }
        return StepResult::InternalError;
    };
    unsafe {
        run_interp_ctor_plan::<DEBUG>(
            engine, thread, module, caller_func, frame, block_idx, instr_idx, dst, args, plan, obj,
        )
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn run_interp_ctor_plan<const DEBUG: bool>(
    engine: &BaselineEngine,
    thread: ThreadHandle,
    module: ModuleHandle,
    caller_func: FuncHandle,
    frame: &mut InterpFrame,
    block_idx: usize,
    instr_idx: usize,
    dst: u32,
    args: AbiU32Span,
    plan: &PreparedPlan,
    obj: AbiValue,
) -> StepResult {
    let args_slice = unsafe { args.as_slice() };
    if !DEBUG && plan.stores_only && args_slice.len() + 1 == plan.param_count as usize
        && unsafe { try_receiver_stores(engine, plan, obj, frame.regs(), args_slice) }
    {
        // Publish the only root before polling. The destination can alias an argument.
        frame.set(dst, obj);
        unsafe { engine.services.check_safepoint(thread) };
        return StepResult::Continue;
    }
    let outcome =
        unsafe { exec_ctor_from_regs(engine, thread, module, plan, obj, frame.regs(), args_slice) };
    match outcome.kind {
        AbiOutcomeKind::ReturnedVoid | AbiOutcomeKind::ReturnedValue => {
            frame.set(dst, obj);
            StepResult::Continue
        }
        AbiOutcomeKind::Thrown => StepResult::Thrown(outcome.value),
        AbiOutcomeKind::InternalError => StepResult::InternalError,
        AbiOutcomeKind::Suspended => unsafe {
            (engine.services.frame.reject_suspension)(thread, AbiStr::from_str("constructor"));
            frame_call_failed(engine, thread, caller_func, block_idx, instr_idx, 1)
        },
    }
}

#[allow(clippy::too_many_arguments)]
#[cold]
#[inline(never)]
pub(super) unsafe fn exec_vcall_slow(
    engine: &BaselineEngine,
    thread: ThreadHandle,
    module: ModuleHandle,
    caller_func: FuncHandle,
    ir: &IrFunction,
    frame: &mut InterpFrame,
    block_idx: usize,
    instr_idx: usize,
    dst: u32,
    obj: u32,
    method: AbiStr,
    args: AbiU32Span,
    site_mta: AbiOpaqueSpan,
    has_forwarded_mta: u8,
    ic_ptr: *const c_void,
    linear_offset: u32,
) -> StepResult {
    let mut mta_guard_handle: *mut c_void = core::ptr::null_mut();
    let effective_mta = if has_forwarded_mta != 0 {
        let mut bound = site_mta;
        let st = unsafe {
            (engine.services.object.bind_forwarded_mta)(
                thread,
                site_mta,
                frame.native.method_type_args,
                frame.recv0_ptr(),
                &mut mta_guard_handle,
                &mut bound,
            )
        };
        if st != ComponentStatus::OK {
            return unsafe {
                take_exception_or_fatal(engine, thread, caller_func, block_idx, instr_idx, st)
            };
        }
        bound
    } else {
        site_mta
    };
    let _mta_guard = BoundMtaGuard::new(engine.services.object.drop_bound_mta, mta_guard_handle);

    frame.ensure_reg(dst);
    let mut callee: FuncHandle = core::ptr::null();
    let mut this_val = AbiValue::NULL;
    let rc = unsafe {
        (engine.services.dispatch.vcall_interp)(
            &mut frame.native,
            thread,
            module,
            dst,
            obj,
            method,
            args.ptr,
            args.len,
            ic_ptr,
            linear_offset,
            effective_mta,
            &mut callee,
            &mut this_val,
        )
    };
    match rc {
        0 => StepResult::Continue,
        2 => unsafe {
            handle_call_suspended(engine, thread, caller_func, ir, frame, block_idx, instr_idx, dst)
        },
        3 => {
            let Some(target_plan) = (unsafe { engine.plan_of(thread, module, callee) }) else {
                unsafe {
                    locate_error(
                        engine,
                        thread,
                        caller_func,
                        block_idx,
                        instr_idx,
                        "failed to prepare VCall target IR",
                    );
                }
                return StepResult::InternalError;
            };
            let args_slice = unsafe { args.as_slice() };
            let outcome = unsafe {
                exec_function_from_receiver_regs(
                    engine,
                    thread,
                    module,
                    target_plan,
                    this_val,
                    frame.regs(),
                    args_slice,
                    effective_mta,
                    u32::MAX,
                )
            };
            apply_call_outcome(
                engine, thread, caller_func, ir, frame, block_idx, instr_idx, dst, outcome,
            )
        }
        other => unsafe { frame_call_failed(engine, thread, caller_func, block_idx, instr_idx, other) },
    }
}
