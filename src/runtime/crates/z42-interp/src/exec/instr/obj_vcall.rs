//! Object instantiation (`ObjNew`) and cold virtual dispatch (`VCall`) instruction handlers.

use core::ffi::c_void;

use z42_abi::component::ComponentStatus;
use z42_abi::types::{
    value_tag, AbiOpaqueSpan, AbiOutcomeKind, AbiStr, AbiU32Span, AbiValue, FuncHandle,
    ModuleHandle, ThreadHandle,
};
use z42_rs::engine::ir::IrFunction;

use crate::exec::{
    exec_ctor_from_regs, exec_function_from_receiver_regs, frame_call_failed, locate_error,
    take_exception_or_fatal,
};
use crate::runtime::frame::{BoundMtaGuard, InterpFrame};
use crate::runtime::{BaselineEngine, PreparedPlan};

use super::call::{apply_call_outcome, handle_call_suspended};
use super::StepResult;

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
                engine, thread, module, caller_func, frame, block_idx, instr_idx, dst, args, ctor,
                obj,
            )
        },
        other => unsafe {
            frame_call_failed(engine, thread, caller_func, block_idx, instr_idx, other)
        },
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
    stores: &[(u32, *const c_void)],
    obj: AbiValue,
    regs: &[AbiValue],
    args: &[u32],
) -> bool {
    if !args.iter().all(|&r| {
        regs.get(r as usize).is_some_and(|v| {
            matches!(
                v.tag,
                value_tag::I64
                    | value_tag::F64
                    | value_tag::BOOL
                    | value_tag::CHAR
                    | value_tag::NULL
            )
        })
    }) {
        return false;
    }
    let ir = unsafe { plan.ir() };
    for &(src, ic_ptr) in stores {
        let value = if src == 0 {
            AbiValue::NULL
        } else {
            regs[args[src as usize - 1] as usize]
        };
        if !unsafe {
            crate::exec::fast_mem::try_inline_field_set(
                &engine.services.layout,
                ir,
                obj,
                value,
                ic_ptr,
            )
        } {
            return false;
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
    if !DEBUG && args_slice.len() + 1 == plan.param_count as usize {
        if let Some(stores) = plan.ctor_stores.as_deref() {
            if unsafe { try_receiver_stores(engine, plan, stores, obj, frame.regs(), args_slice) } {
                // Publish the only root before polling. The destination can alias an argument.
                frame.set(dst, obj);
                unsafe { engine.services.check_safepoint(thread) };
                return StepResult::Continue;
            }
        }
    }
    let outcome = unsafe {
        exec_ctor_from_regs(engine, thread, module, plan, obj, frame.regs(), args_slice)
    };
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
    let req = z42_rs::engine::services::AbiVCallReq {
        dst,
        obj,
        caller_offset: linear_offset,
        _pad: 0,
        method,
        args_ptr: args.ptr,
        argc: args.len,
        ic_ptr,
        mta: effective_mta,
    };
    let rc = unsafe {
        (engine.services.dispatch.vcall_interp)(
            &mut frame.native,
            thread,
            module,
            &req,
            &mut callee,
            &mut this_val,
        )
    };
    match rc {
        0 => StepResult::Continue,
        2 => unsafe {
            handle_call_suspended(
                engine,
                thread,
                caller_func,
                ir,
                frame,
                block_idx,
                instr_idx,
                dst,
            )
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
                engine,
                thread,
                caller_func,
                ir,
                frame,
                block_idx,
                instr_idx,
                dst,
                outcome,
            )
        }
        other => unsafe {
            frame_call_failed(engine, thread, caller_func, block_idx, instr_idx, other)
        },
    }
}
