//! Core implementation of [`z42_abi::services::DispatchService`].

use core::ffi::c_void;
use std::sync::atomic::{AtomicU32, Ordering};

use z42_abi::component::{ApiHeader, ComponentInterface, ComponentStatus};
use z42_abi::ir::IrFunction;
use z42_abi::layout::NativeFrame;
use z42_abi::services::{AbiJitFuncInfo, AbiLoweredIr, DispatchService, PinOpKind};
use z42_abi::types::{
    AbiCallArgs, AbiExecOutcome, AbiOpaqueSpan, AbiStr, AbiValue, FuncHandle, ModuleHandle,
    ThreadHandle,
};

use crate::exec::args::CallArgs;
use crate::exec::ir_lower::lookup::{fn_of, id_of_func, CompileLookup};
use crate::exec::ops::scalar::reg_ref;
use crate::exec::ops::vcall::{resolve_frame_vcall, VCallTarget};
use crate::exec::outcome::ExecOutcome;
use crate::exec::type_param_env::TypeParamEnv;
use crate::metadata::dispatch::{vcall_ic_hit as core_vcall_ic_hit, VCallIC};
use crate::metadata::{Function, Module};
use crate::object::tokens::UNRESOLVED;
use crate::object::Value;
use crate::vm::VmContext;

use super::{
    abi_str, abi_to_val, active_module, baked_str, decode_call_args, encode_outcome, lazy_frame_id,
    module_ref, native_regs, native_regs_mut, opaque_mta, raise_op_error, raised_into_status,
    record_internal_error, val_to_abi, vm_ref,
};

unsafe extern "C" fn fn_by_id(
    thread: ThreadHandle,
    module: ModuleHandle,
    fn_id: u32,
    out_func: *mut FuncHandle,
) -> ComponentStatus {
    let Some(ctx) = (unsafe { vm_ref(thread) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(module) = (unsafe { module_ref(module) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(out_func) = (unsafe { out_func.as_mut() }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    match fn_of(ctx, module, fn_id as usize) {
        Some(f) => {
            *out_func = (f as *const Function).cast::<c_void>();
            ComponentStatus::OK
        }
        None => {
            *out_func = core::ptr::null();
            ComponentStatus::UNAVAILABLE
        }
    }
}

unsafe extern "C" fn fn_id_of_func(
    thread: ThreadHandle,
    module: ModuleHandle,
    func: FuncHandle,
    out_fn_id: *mut u32,
) -> ComponentStatus {
    let Some(ctx) = (unsafe { vm_ref(thread) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(module) = (unsafe { module_ref(module) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(func) = (unsafe { func.cast::<Function>().as_ref() }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(out_fn_id) = (unsafe { out_fn_id.as_mut() }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    match id_of_func(ctx, module, func) {
        Some(id) => {
            *out_fn_id = id as u32;
            ComponentStatus::OK
        }
        None => {
            *out_fn_id = UNRESOLVED;
            ComponentStatus::UNAVAILABLE
        }
    }
}

unsafe extern "C" fn fn_id_by_name(
    thread: ThreadHandle,
    module: ModuleHandle,
    name: AbiStr,
    out_fn_id: *mut u32,
) -> ComponentStatus {
    let Some(ctx) = (unsafe { vm_ref(thread) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(module) = (unsafe { module_ref(module) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(out_fn_id) = (unsafe { out_fn_id.as_mut() }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(name_str) = (unsafe { abi_str(name) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    match crate::exec::ops::call::callback_id(ctx, module, name_str) {
        Some(id) => {
            *out_fn_id = id as u32;
            ComponentStatus::OK
        }
        None => {
            *out_fn_id = UNRESOLVED;
            ComponentStatus::UNAVAILABLE
        }
    }
}

unsafe extern "C" fn object_tostring_fn_id(
    thread: ThreadHandle,
    module: ModuleHandle,
    obj: AbiValue,
    out_fn_id: *mut u32,
) -> ComponentStatus {
    let Some(ctx) = (unsafe { vm_ref(thread) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(module) = (unsafe { module_ref(module) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(out_fn_id) = (unsafe { out_fn_id.as_mut() }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let val = abi_to_val(obj);
    if let Value::Object(rc) = val {
        let type_desc = rc.clone_type_desc();
        if let Some(&slot) = type_desc.vtable_index.get("ToString") {
            let func_name = &type_desc.vtable[slot].1;
            if let Some(id) = crate::exec::ops::call::callback_id(ctx, module, func_name.as_str()) {
                *out_fn_id = id as u32;
                return ComponentStatus::OK;
            }
        }
    }
    *out_fn_id = UNRESOLVED;
    ComponentStatus::UNAVAILABLE
}

unsafe extern "C" fn prepare_jit_unit(
    thread: ThreadHandle,
    module: ModuleHandle,
    func: FuncHandle,
    out_info: *mut AbiJitFuncInfo,
) -> ComponentStatus {
    let Some(ctx) = (unsafe { vm_ref(thread) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(module) = (unsafe { module_ref(module) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(func) = (unsafe { func.cast::<Function>().as_ref() }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(out_info) = (unsafe { out_info.as_mut() }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    if func.resolved.get().is_none() {
        crate::metadata::resolve::resolve_function_tokens(func, module, &ctx.resolve_services());
    }
    if crate::exec::ir_lower::unsupported::jit_unsupported_reason(func).is_some() {
        return ComponentStatus::UNAVAILABLE;
    }
    let forward = crate::exec::forward::forward_of(ctx, module, func).unwrap_or(UNRESOLVED);
    let has_direct_field_reader = crate::exec::forward::direct_reader_site(func).is_some();
    let max_reg = (func.reg_file_len() as usize).saturating_sub(1) as u32;
    *out_info = AbiJitFuncInfo {
        max_reg,
        param_count: func.param_count as u32,
        forward_token: forward,
        has_direct_field_reader: u8::from(has_direct_field_reader),
        _pad: [0; 3],
        call_init_ready_ptr: (&func.call_init_ready as *const AtomicU32).cast::<c_void>(),
        barrier_epoch_ptr: ctx.core().runtime().cctors.barrier_epoch_ptr().cast::<c_void>(),
    };
    ComponentStatus::OK
}

unsafe extern "C" fn lower_for_jit(
    thread: ThreadHandle,
    module: ModuleHandle,
    func: FuncHandle,
    out_lowered: *mut AbiLoweredIr,
) -> ComponentStatus {
    let Some(ctx) = (unsafe { vm_ref(thread) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(module) = (unsafe { module_ref(module) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(func) = (unsafe { func.cast::<Function>().as_ref() }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(out_lowered) = (unsafe { out_lowered.as_mut() }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let max_r = (func.reg_file_len() as usize).saturating_sub(1);
    let lookup = CompileLookup { vm: ctx, module };
    match crate::exec::ir_lower::lower_function(func, max_r, &lookup) {
        Ok(lowered) => {
            let boxed = Box::new(lowered);
            let ir = boxed.as_ir();
            *out_lowered = AbiLoweredIr {
                handle: Box::into_raw(boxed).cast::<c_void>(),
                ir,
            };
            ComponentStatus::OK
        }
        Err(_) => ComponentStatus::UNAVAILABLE,
    }
}

unsafe extern "C" fn drop_lowered_ir(handle: *mut c_void) {
    if !handle.is_null() {
        // SAFETY: produced by `lower_for_jit` via `Box::into_raw(Box<LoweredFunction>)`.
        unsafe {
            drop(Box::from_raw(
                handle.cast::<crate::exec::ir_lower::LoweredFunction>(),
            ))
        };
    }
}

unsafe extern "C" fn prepare_function(
    thread: ThreadHandle,
    module: ModuleHandle,
    func: FuncHandle,
    out_ir: *mut *const IrFunction,
) -> ComponentStatus {
    let Some(ctx) = (unsafe { vm_ref(thread) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(module) = (unsafe { module_ref(module) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(func) = (unsafe { func.cast::<Function>().as_ref() }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(out_ir) = (unsafe { out_ir.as_mut() }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let cached = func
        .lowered_ir
        .get_or_init(|| crate::exec::ir_lower::lower_function_for_interp(ctx, module, func));
    *out_ir = cached.ir_ptr();
    ComponentStatus::OK
}

unsafe extern "C" fn bind_callee(
    thread: ThreadHandle,
    module: ModuleHandle,
    name: AbiStr,
    argc: usize,
    ic_ptr: *const c_void,
    out_func: *mut FuncHandle,
    out_fn_id: *mut u32,
) -> ComponentStatus {
    let Some(ctx) = (unsafe { vm_ref(thread) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(module) = (unsafe { module_ref(module) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(out_func) = (unsafe { out_func.as_mut() }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(out_fn_id) = (unsafe { out_fn_id.as_mut() }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let name_str = unsafe { abi_str(name) }.unwrap_or("<invalid>");
    let site = unsafe { ic_ptr.cast::<AtomicU32>().as_ref() };
    let mut holder: Option<std::sync::Arc<Function>> = None;
    match crate::exec::ops::call::bind_callee(ctx, module, name_str, argc, site, &mut holder) {
        Ok((callee, id)) => {
            *out_func = (callee as *const Function).cast::<c_void>();
            *out_fn_id = id.map_or(UNRESOLVED, |i| i as u32);
            ComponentStatus::OK
        }
        Err(exc) => {
            ctx.exec().set_exception(exc);
            ComponentStatus::THROWN
        }
    }
}

fn check_barriers_impl(ctx: &VmContext, module: &Module, callee: &Function) -> Option<Value> {
    if let Err(msg) = ctx.initialization().ensure_module_inits(Some(&callee.name)) {
        return Some(crate::exec::make_type_init_exception(ctx, module, &msg));
    }
    if let Err(msg) = ctx
        .initialization()
        .ensure_callee_owner_init(&callee.name, &callee.owner_init)
    {
        return Some(crate::exec::make_type_init_exception(ctx, module, &msg));
    }
    None
}

unsafe extern "C" fn run_call_barriers(
    thread: ThreadHandle,
    module: ModuleHandle,
    func: FuncHandle,
    check_ambiguity: u8,
) -> ComponentStatus {
    let Some(ctx) = (unsafe { vm_ref(thread) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(module) = (unsafe { module_ref(module) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(callee) = (unsafe { func.cast::<Function>().as_ref() }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    if check_ambiguity != 0 {
        if let Some(exc) =
            crate::exec::symbol_resolution::ambiguous_function_exception(ctx, module, &callee.name)
        {
            ctx.exec().set_exception(exc);
            return ComponentStatus::THROWN;
        }
    }
    let epoch = ctx.core().runtime().cctors.barrier_epoch_acquire();
    if ctx.initialization().module_init_gate_open() || ctx.initialization().any_cctor_pending() {
        if let Some(exc) = check_barriers_impl(ctx, module, callee) {
            ctx.exec().set_exception(exc);
            return ComponentStatus::THROWN;
        }
    }
    if ctx.initialization().callee_barrier_settled(&callee.owner_init) {
        callee.call_init_ready.store(epoch, Ordering::Release);
    }
    ComponentStatus::OK
}

unsafe extern "C" fn call_forward(
    thread: ThreadHandle,
    module: ModuleHandle,
    wrapper_func: FuncHandle,
    forward_token: u32,
    has_this: u8,
    this_val: AbiValue,
    regs_ptr: *const AbiValue,
    regs_len: usize,
    arg_indices_ptr: *const u32,
    arg_indices_len: usize,
    out_val: *mut AbiValue,
) -> ComponentStatus {
    let Some(ctx) = (unsafe { vm_ref(thread) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(module) = (unsafe { module_ref(module) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(wrapper) = (unsafe { wrapper_func.cast::<Function>().as_ref() }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(out_val) = (unsafe { out_val.as_mut() }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let regs: &[Value] = if regs_ptr.is_null() || regs_len == 0 {
        &[]
    } else {
        unsafe { core::slice::from_raw_parts(regs_ptr.cast::<Value>(), regs_len) }
    };
    let arg_regs: &[u32] = if arg_indices_ptr.is_null() || arg_indices_len == 0 {
        &[]
    } else {
        unsafe { core::slice::from_raw_parts(arg_indices_ptr, arg_indices_len) }
    };
    let this_opt = (has_this != 0).then(|| abi_to_val(this_val));
    match crate::exec::forward::run_folded(
        ctx,
        wrapper,
        forward_token,
        this_opt,
        regs,
        arg_regs,
        || module,
    ) {
        Ok(Some(v)) => {
            *out_val = val_to_abi(v);
            ComponentStatus::OK
        }
        Ok(None) => {
            *out_val = AbiValue::NULL;
            ComponentStatus::OK
        }
        Err(f) => raised_into_status(ctx, f.raise(ctx, module, wrapper)),
    }
}

unsafe extern "C" fn call_forward_unary(
    thread: ThreadHandle,
    module: ModuleHandle,
    wrapper_func: FuncHandle,
    forward_token: u32,
    this_val: *const AbiValue,
    out_val: *mut AbiValue,
) -> ComponentStatus {
    let Some(ctx) = (unsafe { vm_ref(thread) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(module) = (unsafe { module_ref(module) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(wrapper) = (unsafe { wrapper_func.cast::<Function>().as_ref() }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(this_ref) = (unsafe { this_val.as_ref() }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(out_val) = (unsafe { out_val.as_mut() }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    match crate::exec::forward::run_folded(
        ctx,
        wrapper,
        forward_token,
        Some(abi_to_val(*this_ref)),
        &[],
        &[],
        || module,
    ) {
        Ok(Some(v)) => {
            *out_val = val_to_abi(v);
            ComponentStatus::OK
        }
        Ok(None) => {
            *out_val = AbiValue::NULL;
            ComponentStatus::OK
        }
        Err(f) => raised_into_status(ctx, f.raise(ctx, module, wrapper)),
    }
}

unsafe extern "C" fn try_direct_field_read(
    thread: ThreadHandle,
    func: FuncHandle,
    regs_ptr: *const AbiValue,
    regs_len: usize,
    arg_indices_ptr: *const u32,
    arg_indices_len: usize,
    out_hit: *mut u8,
    out_val: *mut AbiValue,
) -> ComponentStatus {
    let Some(ctx) = (unsafe { vm_ref(thread) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(callee) = (unsafe { func.cast::<Function>().as_ref() }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(out_hit) = (unsafe { out_hit.as_mut() }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(out_val) = (unsafe { out_val.as_mut() }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let regs: &[Value] = if regs_ptr.is_null() || regs_len == 0 {
        &[]
    } else {
        unsafe { core::slice::from_raw_parts(regs_ptr.cast::<Value>(), regs_len) }
    };
    let arg_regs: &[u32] = if arg_indices_ptr.is_null() || arg_indices_len == 0 {
        &[]
    } else {
        unsafe { core::slice::from_raw_parts(arg_indices_ptr, arg_indices_len) }
    };
    if let Some(value) = crate::exec::forward::try_jit_direct_field_read(ctx, callee, regs, arg_regs) {
        *out_hit = 1;
        *out_val = val_to_abi(value);
    } else {
        *out_hit = 0;
        *out_val = AbiValue::NULL;
    }
    ComponentStatus::OK
}

#[cfg(test)]
thread_local! {
    static VCALL_SLOW_HITS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(crate) fn vcall_slow_hits() -> u64 {
    VCALL_SLOW_HITS.with(|c| c.get())
}

#[inline]
#[allow(clippy::too_many_arguments)]
unsafe fn invoke_vcall_local(
    frame: *mut NativeFrame,
    ctx: &VmContext,
    module: &Module,
    dst: u32,
    func: &Function,
    id: Option<usize>,
    this_val: Value,
    arg_regs: &[u32],
    mta: &[String],
) -> u8 {
    let regs = unsafe { native_regs(frame) };
    // `[Native]` extern wrappers (e.g. boxed struct `GetHashCode`, `string.CharAt`) never
    // execute compiled machine code — fold directly in Core with 0 cross-DSO hops.
    if mta.is_empty() && arg_regs.len() + 1 == func.param_count {
        if let Some(fwd_id) = crate::exec::forward::forward_of(ctx, module, func) {
            return match crate::exec::forward::run_folded(
                ctx,
                func,
                fwd_id,
                Some(this_val),
                regs,
                arg_regs,
                || module,
            ) {
                Ok(v) => {
                    if let Some(slot) = unsafe { native_regs_mut(frame) }.get_mut(dst as usize) {
                        *slot = v.unwrap_or(Value::Null);
                    }
                    0
                }
                Err(f) => {
                    let _ = raised_into_status(ctx, f.raise(ctx, module, func));
                    1
                }
            };
        }
    }
    let args = CallArgs::Receiver {
        receiver: this_val,
        regs,
        indices: arg_regs,
    };
    let result = if let Some(fn_id) = id {
        if let Some(tier) = crate::exec::current_tier(ctx)
            .and_then(crate::exec::TierApi::backend::<crate::exec::engine::OptimizingTier>)
        {
            tier.invoke_from_jit(ctx, fn_id, &args, mta)
        } else {
            None
        }
    } else {
        None
    };
    let outcome = match result {
        Some(res) => res,
        None => crate::exec::invoke_args(ctx, module, func, args, mta),
    };
    match outcome {
        Ok(ExecOutcome::Returned(ret)) => {
            if let Some(slot) = unsafe { native_regs_mut(frame) }.get_mut(dst as usize) {
                *slot = ret.unwrap_or(Value::Null);
            }
            0
        }
        Ok(ExecOutcome::Suspended) => {
            let regs_mut = unsafe { native_regs_mut(frame) };
            if regs_mut
                .get(dst as usize)
                .is_none_or(|v| !matches!(v, Value::StructRef { .. }))
            {
                if let Some(slot) = regs_mut.get_mut(dst as usize) {
                    *slot = Value::Null;
                }
            }
            0
        }
        Ok(ExecOutcome::Thrown(exc)) => {
            ctx.exec().set_exception(exc);
            1
        }
        Err(err) => {
            let _ = record_internal_error(ctx, err);
            1
        }
    }
}

#[inline(always)]
#[allow(clippy::too_many_arguments)]
unsafe fn vcall_frame_impl(
    frame: *mut NativeFrame,
    thread: ThreadHandle,
    dst: u32,
    obj: u32,
    method_ptr: *const u8,
    method_len: usize,
    args_ptr: *const u32,
    argc: usize,
    ic_ptr: *const c_void,
    caller_offset: u32,
    mta: &[String],
) -> u8 {
    #[cfg(test)]
    VCALL_SLOW_HITS.with(|c| c.set(c.get().wrapping_add(1)));
    let Some(ctx) = (unsafe { vm_ref(thread) }) else {
        return 4;
    };
    let Some(module) = active_module(ctx) else {
        let _ = record_internal_error(ctx, anyhow::anyhow!("VCall: missing active module"));
        return 4;
    };
    ctx.exec().set_top_frame_pc(caller_offset);

    let regs = unsafe { native_regs(frame) };
    let obj_val = match reg_ref(regs, obj) {
        Ok(v) => *v,
        Err(err) => {
            return super::status_to_frame_rc(raise_op_error(ctx, Some(module), err.into()));
        }
    };
    let arg_regs: &[u32] = if args_ptr.is_null() || argc == 0 {
        &[]
    } else {
        unsafe { core::slice::from_raw_parts(args_ptr, argc) }
    };
    let ic = unsafe { ic_ptr.cast::<VCallIC>().as_ref() };

    if let Some(id) = core_vcall_ic_hit(ic, &obj_val) {
        if let Some(func) = fn_of(ctx, module, id) {
            if argc == 0 && mta.is_empty() {
                if let Some(value) = crate::exec::forward::try_field_read_cached(
                    ctx,
                    func,
                    &obj_val,
                    ic.map(|site| &site.field_reader),
                ) {
                    unsafe { native_regs_mut(frame)[dst as usize] = value };
                    return 0;
                }
            }
            return unsafe {
                invoke_vcall_local(frame, ctx, module, dst, func, Some(id), obj_val, arg_regs, mta)
            };
        }
    }

    let method = unsafe { baked_str(method_ptr, method_len) };
    let caller_mta = unsafe { opaque_mta((*frame).method_type_args) };
    let recv_ref = regs.first();
    let resolved = match resolve_frame_vcall(
        ctx, module, &obj_val, method, argc, ic, caller_mta, recv_ref,
    ) {
        Ok(r) => r,
        Err(err) if matches!(obj_val, Value::Null) => {
            ctx.exec().set_exception(Value::Str(err.to_string().into()));
            return 1;
        }
        Err(err) => {
            return super::status_to_frame_rc(raise_op_error(ctx, Some(module), err.into()));
        }
    };

    match resolved.target {
        VCallTarget::Immediate(v) => {
            unsafe { native_regs_mut(frame)[dst as usize] = v };
            0
        }
        VCallTarget::StructValueEq => {
            let Some(&other_reg) = arg_regs.first() else {
                let _ = record_internal_error(
                    ctx,
                    anyhow::anyhow!("StructValueEq missing argument"),
                );
                return 4;
            };
            let other = match reg_ref(regs, other_reg) {
                Ok(v) => v,
                Err(err) => {
                    return super::status_to_frame_rc(raise_op_error(ctx, Some(module), err.into()));
                }
            };
            match crate::exec::ops::object::struct_value_eq(ctx, &resolved.this, other) {
                Ok(eq) => {
                    unsafe { native_regs_mut(frame)[dst as usize] = Value::Bool(eq) };
                    0
                }
                Err(err) => {
                    super::status_to_frame_rc(raise_op_error(ctx, Some(module), err.into()))
                }
            }
        }
        VCallTarget::Thrown(exc) => {
            ctx.exec().set_exception(exc);
            1
        }
        VCallTarget::Local { func, id } => {
            if argc == 0 && mta.is_empty() {
                let reader_ic =
                    ic.filter(|_| id.is_some() && core_vcall_ic_hit(ic, &obj_val) == id);
                if let Some(value) = crate::exec::forward::try_field_read_cached(
                    ctx,
                    func,
                    &resolved.this,
                    reader_ic.map(|site| &site.field_reader),
                ) {
                    unsafe { native_regs_mut(frame)[dst as usize] = value };
                    return 0;
                }
            }
            unsafe {
                invoke_vcall_local(
                    frame,
                    ctx,
                    module,
                    dst,
                    func,
                    id,
                    resolved.this,
                    arg_regs,
                    mta,
                )
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
unsafe extern "C" fn vcall_frame(
    frame: *mut NativeFrame,
    thread: ThreadHandle,
    dst: u32,
    obj: u32,
    method_ptr: *const u8,
    method_len: usize,
    args_ptr: *const u32,
    argc: usize,
    ic_ptr: *const c_void,
    caller_offset: u32,
) -> u8 {
    unsafe {
        vcall_frame_impl(
            frame,
            thread,
            dst,
            obj,
            method_ptr,
            method_len,
            args_ptr,
            argc,
            ic_ptr,
            caller_offset,
            &[],
        )
    }
}

#[allow(clippy::too_many_arguments)]
unsafe extern "C" fn vcall_mta_frame(
    frame: *mut NativeFrame,
    thread: ThreadHandle,
    dst: u32,
    obj: u32,
    method_ptr: *const u8,
    method_len: usize,
    args_ptr: *const u32,
    argc: usize,
    ic_ptr: *const c_void,
    caller_offset: u32,
    mta_ptr: *const c_void,
    mta_len: usize,
) -> u8 {
    let site_mta: &[String] = if mta_ptr.is_null() || mta_len == 0 {
        &[]
    } else {
        unsafe { core::slice::from_raw_parts(mta_ptr.cast::<String>(), mta_len) }
    };
    let bound: Vec<String>;
    let effective = if site_mta
        .iter()
        .any(|s| crate::zpkg::index::type_param_markers::has_markers(s))
    {
        if let Some(ctx) = unsafe { vm_ref(thread) } {
            let caller_mta = unsafe { opaque_mta((*frame).method_type_args) };
            let recv0 = unsafe { native_regs(frame) }.first();
            let env = TypeParamEnv::new(caller_mta, recv0);
            bound = site_mta.iter().map(|s| env.substitute(ctx, s)).collect();
            &bound[..]
        } else {
            site_mta
        }
    } else {
        site_mta
    };
    unsafe {
        vcall_frame_impl(
            frame,
            thread,
            dst,
            obj,
            method_ptr,
            method_len,
            args_ptr,
            argc,
            ic_ptr,
            caller_offset,
            effective,
        )
    }
}

#[allow(clippy::too_many_arguments)]
unsafe extern "C" fn vcall_interp(
    frame: *mut NativeFrame,
    thread: ThreadHandle,
    module: ModuleHandle,
    dst: u32,
    obj: u32,
    method: AbiStr,
    args_ptr: *const u32,
    argc: usize,
    ic_ptr: *const c_void,
    caller_offset: u32,
    mta: AbiOpaqueSpan,
    out_callee: *mut FuncHandle,
    out_this: *mut AbiValue,
) -> u8 {
    let Some(ctx) = (unsafe { vm_ref(thread) }) else {
        return 4;
    };
    let Some(module) = (unsafe { module_ref(module) }).or_else(|| active_module(ctx)) else {
        let _ = record_internal_error(ctx, anyhow::anyhow!("VCall: missing active module"));
        return 4;
    };
    ctx.exec().set_top_frame_pc(caller_offset);

    let regs = unsafe { native_regs(frame) };
    let obj_val = match reg_ref(regs, obj) {
        Ok(v) => *v,
        Err(err) => {
            let _ = record_internal_error(ctx, err);
            return 4;
        }
    };
    let arg_regs: &[u32] = if args_ptr.is_null() || argc == 0 {
        &[]
    } else {
        unsafe { core::slice::from_raw_parts(args_ptr, argc) }
    };
    let mta_slice = unsafe { opaque_mta(mta) };
    let ic = unsafe { ic_ptr.cast::<VCallIC>().as_ref() };

    // Fast path 1: zero-arg non-generic field-reader cache hit.
    let reader_site = (argc == 0 && mta_slice.is_empty()).then(|| ic.map(|c| &c.field_reader)).flatten();
    if let (Some(site), Value::Object(object)) = (reader_site, obj_val) {
        if let Some(loc) = site.reader_location(object.type_desc().id.0) {
            let borrowed = object.borrow();
            if let Some(access) = borrowed.access_at(loc) {
                unsafe { native_regs_mut(frame)[dst as usize] = borrowed.load_access(access) };
                return 0;
            }
        }
    }

    let handle_local = |func: &Function,
                        id: Option<usize>,
                        this_val: Value,
                        cache_reader: Option<&crate::metadata::dispatch::FieldICEntry>|
     -> u8 {
        if mta_slice.is_empty() {
            if argc == 0 {
                if let Some(val) =
                    crate::exec::forward::try_field_read_cached(ctx, func, &this_val, cache_reader)
                {
                    unsafe { native_regs_mut(frame)[dst as usize] = val };
                    return 0;
                }
            }
            if argc + 1 == func.param_count {
                if let Some(fid) = crate::exec::forward::forward_of(ctx, module, func) {
                    return match crate::exec::forward::run_folded(
                        ctx,
                        func,
                        fid,
                        Some(this_val),
                        regs,
                        arg_regs,
                        || module,
                    ) {
                        Ok(ret) => {
                            unsafe {
                                native_regs_mut(frame)[dst as usize] = ret.unwrap_or(Value::Null)
                            };
                            0
                        }
                        Err(f) => super::status_to_frame_rc(raised_into_status(
                            ctx,
                            f.raise(ctx, module, func),
                        )),
                    };
                }
            }
        }
        #[cfg(not(feature = "jit"))]
        let _ = id;
        // Speculative optimizing-tier handoff (skipped if any arg is `Value::Ref`).
        #[cfg(feature = "jit")]
        if let Some(site_id) = id {
            if let Some(tier) = crate::exec::current_tier(ctx) {
                let has_ref = matches!(this_val, Value::Ref { .. })
                    || arg_regs
                        .iter()
                        .any(|&r| matches!(regs.get(r as usize), Some(Value::Ref { .. })));
                if !has_ref {
                    if let Some(res) = tier.invoke(
                        ctx,
                        crate::exec::TierTarget::Site(site_id),
                        CallArgs::Receiver {
                            receiver: this_val,
                            regs,
                            indices: arg_regs,
                        },
                        mta_slice,
                    ) {
                        return match res {
                            Ok(ExecOutcome::Returned(ret)) => {
                                unsafe {
                                    native_regs_mut(frame)[dst as usize] =
                                        ret.unwrap_or(Value::Null)
                                };
                                0
                            }
                            Ok(ExecOutcome::Suspended) => {
                                let dst_slot = unsafe { &mut native_regs_mut(frame)[dst as usize] };
                                if !matches!(dst_slot, Value::StructRef { .. }) {
                                    *dst_slot = Value::Null;
                                }
                                0
                            }
                            Ok(ExecOutcome::Thrown(exc)) => {
                                ctx.exec().set_exception(exc);
                                1
                            }
                            Err(err) => {
                                let _ = record_internal_error(ctx, err);
                                4
                            }
                        };
                    }
                }
            }
        }
        if let Some(slot) = unsafe { out_callee.as_mut() } {
            *slot = (func as *const Function).cast::<c_void>();
        }
        if let Some(slot) = unsafe { out_this.as_mut() } {
            *slot = val_to_abi(this_val);
        }
        3
    };

    // Fast path 2: VCallIC monomorphic/polymorphic hit.
    if let Some(id) = core_vcall_ic_hit(ic, &obj_val) {
        if let Some(func) = fn_of(ctx, module, id) {
            return handle_local(func, Some(id), obj_val, reader_site);
        }
    }

    // Slow path: full virtual dispatch resolution.
    let method_str = unsafe { baked_str(method.ptr, method.len) };
    let caller_mta = unsafe { opaque_mta((*frame).method_type_args) };
    let recv_ref = regs.first();
    let resolved = match resolve_frame_vcall(
        ctx, module, &obj_val, method_str, argc, ic, caller_mta, recv_ref,
    ) {
        Ok(r) => r,
        Err(err) if matches!(obj_val, Value::Null) => {
            ctx.exec().set_exception(Value::Str(err.to_string().into()));
            return 4;
        }
        Err(err) => {
            return super::status_to_frame_rc(raise_op_error(ctx, Some(module), err.into()));
        }
    };

    match resolved.target {
        VCallTarget::Immediate(v) => {
            unsafe { native_regs_mut(frame)[dst as usize] = v };
            0
        }
        VCallTarget::StructValueEq => {
            let Some(&other_reg) = arg_regs.first() else {
                let _ = record_internal_error(
                    ctx,
                    anyhow::anyhow!("StructValueEq missing argument"),
                );
                return 4;
            };
            let other = match reg_ref(regs, other_reg) {
                Ok(v) => v,
                Err(err) => {
                    let _ = record_internal_error(ctx, err);
                    return 4;
                }
            };
            match crate::exec::ops::object::struct_value_eq(ctx, &resolved.this, other) {
                Ok(eq) => {
                    unsafe { native_regs_mut(frame)[dst as usize] = Value::Bool(eq) };
                    0
                }
                Err(err) => {
                    let _ = record_internal_error(ctx, err);
                    4
                }
            }
        }
        VCallTarget::Thrown(exc) => {
            ctx.exec().set_exception(exc);
            1
        }
        VCallTarget::Local { func, id } => {
            let cache_reader =
                reader_site.filter(|_| id.is_some() && core_vcall_ic_hit(ic, &obj_val) == id);
            handle_local(func, id, resolved.this, cache_reader)
        }
    }
}

unsafe extern "C" fn decode_indirect(
    thread: ThreadHandle,
    module: ModuleHandle,
    target: AbiValue,
    out_fn_id: *mut u32,
    out_has_env: *mut u8,
    out_env: *mut AbiValue,
) -> ComponentStatus {
    let Some(ctx) = (unsafe { vm_ref(thread) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(out_fn_id) = (unsafe { out_fn_id.as_mut() }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(out_has_env) = (unsafe { out_has_env.as_mut() }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(out_env) = (unsafe { out_env.as_mut() }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let module_opt = unsafe { module_ref(module) }.or_else(|| ctx.module().map(|m| &**m));
    let v = abi_to_val(target);
    match crate::exec::ops::call::indirect_target(&v) {
        Ok((id, env_opt)) => {
            *out_fn_id = id.0;
            match env_opt {
                Some(env) => {
                    *out_has_env = 1;
                    *out_env = val_to_abi(env);
                }
                None => {
                    *out_has_env = 0;
                    *out_env = AbiValue::NULL;
                }
            }
            ComponentStatus::OK
        }
        Err(err) => raise_op_error(ctx, module_opt, err),
    }
}

unsafe extern "C" fn try_indirect_boxed(
    thread: ThreadHandle,
    module: ModuleHandle,
    fn_id: u32,
    frame_id_ptr: *mut u32,
    has_env: u8,
    env_val: AbiValue,
    regs_ptr: *const AbiValue,
    regs_len: usize,
    arg_indices_ptr: *const u32,
    arg_indices_len: usize,
    caller_offset: u32,
    out_handled: *mut u8,
    out_outcome: *mut AbiExecOutcome,
) -> ComponentStatus {
    let Some(ctx) = (unsafe { vm_ref(thread) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(module) = (unsafe { module_ref(module) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(out_handled) = (unsafe { out_handled.as_mut() }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(out_outcome) = (unsafe { out_outcome.as_mut() }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(function) = fn_of(ctx, module, fn_id as usize) else {
        *out_handled = 0;
        return ComponentStatus::OK;
    };
    let regs: &[Value] = if regs_ptr.is_null() || regs_len == 0 {
        &[]
    } else {
        unsafe { core::slice::from_raw_parts(regs_ptr.cast::<Value>(), regs_len) }
    };
    let user_regs: &[u32] = if arg_indices_ptr.is_null() || arg_indices_len == 0 {
        &[]
    } else {
        unsafe { core::slice::from_raw_parts(arg_indices_ptr, arg_indices_len) }
    };
    let has_env_bool = has_env != 0;
    let count = arg_indices_len + usize::from(has_env_bool);
    let needs_special = crate::exec::indirect_return::needs_boxed_return(function, count)
        || crate::exec::indirect_return::has_caller_return_slot(function, count)
        || user_regs.iter().enumerate().any(|(position, &index)| {
            regs.get(index as usize).is_some_and(|value| {
                crate::exec::indirect_return::has_declared_boxed_argument(
                    function,
                    position + usize::from(has_env_bool),
                    value,
                )
            })
        });
    if !needs_special {
        *out_handled = 0;
        return ComponentStatus::OK;
    }

    let mut values = Vec::with_capacity(count);
    if has_env_bool {
        values.push(abi_to_val(env_val));
    }
    for &index in user_regs {
        match reg_ref(regs, index) {
            Ok(v) => values.push(*v),
            Err(err) => {
                *out_handled = 1;
                return raise_op_error(ctx, Some(module), err.into());
            }
        }
    }
    ctx.exec().set_top_frame_pc(caller_offset);
    let frame_id = unsafe { lazy_frame_id(ctx, frame_id_ptr) };
    *out_handled = 1;
    match crate::exec::indirect_return::invoke(ctx, module, function, fn_id as usize, frame_id, values)
    {
        Ok(outcome) => {
            *out_outcome = encode_outcome(outcome);
            ComponentStatus::OK
        }
        Err(err) => record_internal_error(ctx, err),
    }
}

#[cfg(feature = "interp")]
#[cold]
fn capture_native_suspend(
    ctx: &VmContext,
    dst: u32,
    name: &str,
    args: &[u32],
    regs: &[Value],
    mta: &[String],
) -> ComponentStatus {
    use crate::exec::async_cont::{capture_frame, Suspension};
    use crate::zpkg::ir::Instruction;

    let save = || -> anyhow::Result<()> {
        let Some((func_ptr, stamp)) = ctx.exec().top_vm_frame_site() else {
            anyhow::bail!("JIT {name}: missing top VmFrame");
        };
        let Some(func) = (unsafe { func_ptr.as_ref() }) else {
            anyhow::bail!("JIT {name}: null Function pointer on VmFrame");
        };
        let suspension = match name {
            "__async_suspend" => Suspension::Call(args),
            "__await_task" => Suspension::AwaitTask,
            _ => anyhow::bail!("JIT: unexpected suspension at {name}"),
        };
        let mut found = None;
        if !args.is_empty() {
            for (block, instruction) in func.suspend_sites() {
                if let Instruction::Builtin(site) = &func.blocks[block].instructions[instruction] {
                    if site.dst == dst && site.name == name && std::ptr::eq(&*site.args, args) {
                        found = Some((block, instruction));
                        break;
                    }
                }
            }
        }
        let Some((block, instruction)) = found else {
            anyhow::bail!(
                "JIT {name}: could not locate suspend builtin for dst %{dst} in `{}`",
                func.name
            );
        };
        capture_frame(ctx, func, block, instruction, stamp, dst, suspension, regs, mta)
    };
    match save() {
        Ok(()) => ComponentStatus::SUSPENDED,
        Err(err) => {
            crate::exec::outcome::discard_suspension(ctx);
            record_internal_error(ctx, err)
        }
    }
}

unsafe extern "C" fn exec_builtin_frame(
    frame: *mut NativeFrame,
    thread: ThreadHandle,
    dst: u32,
    builtin_id: u32,
    name_ptr: *const u8,
    name_len: usize,
    args_ptr: *const u32,
    argc: usize,
) -> u8 {
    let Some(ctx) = (unsafe { vm_ref(thread) }) else {
        return 4;
    };
    let regs = unsafe { native_regs(frame) };
    let arg_regs: &[u32] = if args_ptr.is_null() || argc == 0 {
        &[]
    } else {
        unsafe { core::slice::from_raw_parts(args_ptr, argc) }
    };
    #[cfg(feature = "interp")]
    if ctx.exec().has_async_cont() {
        let raw_name = unsafe { baked_str(name_ptr, name_len) };
        if raw_name == "__async_suspend" {
            let mta_slice = unsafe { opaque_mta((*frame).method_type_args) };
            return match capture_native_suspend(ctx, dst, raw_name, arg_regs, regs, mta_slice) {
                ComponentStatus::SUSPENDED => 2,
                other => super::status_to_frame_rc(other),
            };
        }
    }

    let lookup_name = if builtin_id != UNRESOLVED {
        ""
    } else {
        unsafe { baked_str(name_ptr, name_len) }
    };
    match crate::exec::builtins::invoke_builtin(ctx, builtin_id, lookup_name, None, regs, arg_regs) {
        Ok(Some(v)) => {
            #[cfg(feature = "interp")]
            if ctx.exec().has_async_cont() {
                let raw_name = unsafe { baked_str(name_ptr, name_len) };
                if raw_name == "__await_task" {
                    let mta_slice = unsafe { opaque_mta((*frame).method_type_args) };
                    return match capture_native_suspend(
                        ctx, dst, raw_name, arg_regs, regs, mta_slice,
                    ) {
                        ComponentStatus::SUSPENDED => 2,
                        other => super::status_to_frame_rc(other),
                    };
                }
            }
            unsafe { native_regs_mut(frame)[dst as usize] = v };
            0
        }
        Ok(None) => 0,
        Err(err) => {
            let Some(m) = active_module(ctx) else {
                let _ = record_internal_error(ctx, anyhow::anyhow!("{err:?}"));
                return 4;
            };
            let who = if lookup_name.is_empty() {
                ctx.core().runtime().builtins.name(builtin_id, "?")
            } else {
                lookup_name
            };
            super::status_to_frame_rc(raised_into_status(
                ctx,
                crate::exec::builtin_abi::raise(ctx, m, who, *err, &[]),
            ))
        }
    }
}

#[allow(clippy::too_many_arguments)]
unsafe extern "C" fn call_native(
    thread: ThreadHandle,
    module: ModuleHandle,
    mod_name: AbiStr,
    type_name: AbiStr,
    symbol: AbiStr,
    regs_ptr: *const AbiValue,
    regs_len: usize,
    arg_indices_ptr: *const u32,
    arg_indices_len: usize,
    out_val: *mut AbiValue,
) -> ComponentStatus {
    let Some(ctx) = (unsafe { vm_ref(thread) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(out_val) = (unsafe { out_val.as_mut() }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let provider = unsafe { abi_str(mod_name) }.unwrap_or("<invalid>");
    let ty_name = unsafe { abi_str(type_name) }.unwrap_or("");
    let sym = unsafe { abi_str(symbol) }.unwrap_or("<invalid>");
    let regs: &[Value] = if regs_ptr.is_null() || regs_len == 0 {
        &[]
    } else {
        unsafe { core::slice::from_raw_parts(regs_ptr.cast::<Value>(), regs_len) }
    };
    let arg_regs: &[u32] = if arg_indices_ptr.is_null() || arg_indices_len == 0 {
        &[]
    } else {
        unsafe { core::slice::from_raw_parts(arg_indices_ptr, arg_indices_len) }
    };
    if ty_name.is_empty() {
        return match crate::exec::builtins::invoke_module(ctx, provider, sym, regs, arg_regs) {
            Ok(Some(v)) => {
                *out_val = val_to_abi(v);
                ComponentStatus::OK
            }
            Ok(None) => ComponentStatus::UNAVAILABLE,
            Err(err) => {
                let Some(m) = (unsafe { module_ref(module) }).or_else(|| ctx.module().map(|m| &**m))
                else {
                    return record_internal_error(ctx, anyhow::anyhow!("{err:?}"));
                };
                raised_into_status(
                    ctx,
                    crate::exec::builtin_abi::raise(ctx, m, &format!("{provider}::{sym}"), *err, &[]),
                )
            }
        };
    }
    #[cfg(feature = "native-interop")]
    {
        ctx.counters()
            .native_calls
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        ctx.emit_native_call_entered(provider, ty_name, sym);
        let services = match crate::exec::native::services(ctx) {
            Ok(s) => s,
            Err(err) => return record_internal_error(ctx, err),
        };
        match (services.call)(ctx, provider, ty_name, sym, regs, arg_regs) {
            Ok(val) => {
                *out_val = val_to_abi(val);
                ComponentStatus::OK
            }
            Err(crate::exec::native::NativeCallError::InvalidMarshal(message)) => {
                let Some(m) =
                    (unsafe { module_ref(module) }).or_else(|| ctx.module().map(|m| &**m))
                else {
                    return record_internal_error(ctx, anyhow::anyhow!("{message}"));
                };
                match crate::exec::exception::make_stdlib_exception(
                    ctx,
                    m,
                    "Std.InvalidMarshalException",
                    message,
                ) {
                    Ok(exc) => {
                        ctx.exec().set_exception(exc);
                        ComponentStatus::THROWN
                    }
                    Err(err) => record_internal_error(ctx, err),
                }
            }
            Err(crate::exec::native::NativeCallError::Internal(err)) => {
                record_internal_error(ctx, err)
            }
        }
    }
    #[cfg(not(feature = "native-interop"))]
    {
        record_internal_error(
            ctx,
            anyhow::anyhow!(
                "native interop opcode encountered in a build with `native-interop` feature disabled"
            ),
        )
    }
}

unsafe extern "C" fn call_native_vtable(thread: ThreadHandle, vtable_slot: u32) -> ComponentStatus {
    let Some(ctx) = (unsafe { vm_ref(thread) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    #[cfg(feature = "native-interop")]
    let msg = format!(
        "CallNativeVtable not yet implemented (spec C5 / impl-source-generator): slot={vtable_slot}"
    );
    #[cfg(not(feature = "native-interop"))]
    let msg = {
        let _ = vtable_slot;
        "native interop opcode encountered in a build with `native-interop` feature disabled"
            .to_owned()
    };
    record_internal_error(ctx, anyhow::anyhow!(msg))
}

unsafe extern "C" fn pin_op(
    thread: ThreadHandle,
    module: ModuleHandle,
    op: PinOpKind,
    frame_id_ptr: *mut u32,
    val: AbiValue,
    out_val: *mut AbiValue,
) -> ComponentStatus {
    let Some(ctx) = (unsafe { vm_ref(thread) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    #[cfg(feature = "native-interop")]
    {
        let module_opt = unsafe { module_ref(module) }.or_else(|| ctx.module().map(|m| &**m));
        let v = abi_to_val(val);
        match op {
            PinOpKind::PinPtr => {
                let Some(out_val) = (unsafe { out_val.as_mut() }) else {
                    return ComponentStatus::INVALID_ARGUMENT;
                };
                let fid = unsafe { lazy_frame_id(ctx, frame_id_ptr) };
                let view = match v {
                    Value::Str(s) => ctx.exec().alloc_pinned_view(
                        fid,
                        crate::object::PinnedViewData {
                            ptr: s.as_ptr() as u64,
                            len: s.len() as u64,
                            kind: crate::object::PinSourceKind::Str,
                        },
                        Value::Str(s),
                        None,
                    ),
                    Value::Array(arr) => {
                        let arr_ref = arr.borrow();
                        let bytes: Vec<u8> = if let Some(b) = arr_ref.byte_snapshot() {
                            b
                        } else {
                            let n_elems = arr_ref.len();
                            let mut out = Vec::with_capacity(n_elems);
                            let mut invalid: Option<(usize, String)> = None;
                            for i in 0..n_elems {
                                match arr_ref.get_boxed(i) {
                                    Value::I64(n) if (0..=255).contains(&n) => out.push(n as u8),
                                    other => {
                                        invalid = Some((i, format!("{other:?}")));
                                        break;
                                    }
                                }
                            }
                            if let Some((i, o)) = invalid {
                                let msg =
                                    format!("PinPtr Array element {i} not a u8 in 0..=255: {o}");
                                let Some(m) = module_opt else {
                                    return record_internal_error(ctx, anyhow::anyhow!("{msg}"));
                                };
                                return match crate::exec::exception::make_stdlib_exception(
                                    ctx,
                                    m,
                                    "Std.InvalidMarshalException",
                                    msg,
                                ) {
                                    Ok(exc) => {
                                        ctx.exec().set_exception(exc);
                                        ComponentStatus::THROWN
                                    }
                                    Err(err) => record_internal_error(ctx, err),
                                };
                            }
                            out
                        };
                        let len = bytes.len() as u64;
                        let buf: Box<[u8]> = bytes.into_boxed_slice();
                        let services = match crate::exec::native::services(ctx) {
                            Ok(s) => s,
                            Err(err) => return record_internal_error(ctx, err),
                        };
                        let ptr = match (services.pin_owned_buffer)(ctx, buf) {
                            Ok(p) => p,
                            Err(err) => return record_internal_error(ctx, err),
                        };
                        let release_on_core = services.release_owned_buffer_on_core;
                        let core_weak = std::sync::Arc::downgrade(ctx.core());
                        let cleanup: crate::exec::call::transient_arena::PinCleanup =
                            Box::new(move || {
                                if let Some(core) = core_weak.upgrade() {
                                    let _ = release_on_core(&core, ptr);
                                }
                            });
                        ctx.exec().alloc_pinned_view(
                            fid,
                            crate::object::PinnedViewData {
                                ptr,
                                len,
                                kind: crate::object::PinSourceKind::ArrayU8,
                            },
                            Value::Array(arr),
                            Some(cleanup),
                        )
                    }
                    other => {
                        let msg = format!(
                            "PinPtr source must be String or Array<u8>, got {:?}",
                            other
                        );
                        let Some(m) = module_opt else {
                            return record_internal_error(ctx, anyhow::anyhow!("{msg}"));
                        };
                        return match crate::exec::exception::make_stdlib_exception(
                            ctx,
                            m,
                            "Std.InvalidMarshalException",
                            msg,
                        ) {
                            Ok(exc) => {
                                ctx.exec().set_exception(exc);
                                ComponentStatus::THROWN
                            }
                            Err(err) => record_internal_error(ctx, err),
                        };
                    }
                };
                *out_val = val_to_abi(view);
                ComponentStatus::OK
            }
            PinOpKind::UnpinPtr => match v {
                Value::PinnedView { idx, frame_id } => {
                    let view = match ctx.exec().release_pinned_view(idx, frame_id) {
                        Ok(pv) => pv,
                        Err(err) => return record_internal_error(ctx, err),
                    };
                    if view.kind == crate::object::PinSourceKind::ArrayU8 {
                        let services = match crate::exec::native::services(ctx) {
                            Ok(s) => s,
                            Err(err) => return record_internal_error(ctx, err),
                        };
                        if let Err(err) = (services.release_owned_buffer)(ctx, view.ptr) {
                            return record_internal_error(ctx, err);
                        }
                    }
                    ComponentStatus::OK
                }
                other => record_internal_error(
                    ctx,
                    anyhow::anyhow!(
                        "UnpinPtr expects PinnedView (compiler-emitted UnpinPtr should always pair with a prior PinPtr); got {:?}",
                        other
                    ),
                ),
            },
        }
    }
    #[cfg(not(feature = "native-interop"))]
    {
        let _ = (module, op, frame_id_ptr, val, out_val);
        record_internal_error(
            ctx,
            anyhow::anyhow!(
                "native interop opcode encountered in a build with `native-interop` feature disabled"
            ),
        )
    }
}

unsafe extern "C" fn tier_osr_threshold(thread: ThreadHandle) -> u32 {
    #[cfg(feature = "jit")]
    {
        let Some(ctx) = (unsafe { vm_ref(thread) }) else {
            return 0;
        };
        crate::exec::current_tier(ctx).map_or(0, |tier| tier.osr_threshold)
    }
    #[cfg(not(feature = "jit"))]
    {
        let _ = thread;
        0
    }
}

unsafe extern "C" fn try_tier_invoke(
    thread: ThreadHandle,
    target_kind: z42_abi::types::AbiTierTargetKind,
    site_id: usize,
    func: FuncHandle,
    args: *const AbiCallArgs,
    mta: AbiOpaqueSpan,
    out_outcome: *mut AbiExecOutcome,
) -> z42_abi::types::AbiTryStatus {
    #[cfg(feature = "jit")]
    {
        let Some(ctx) = (unsafe { vm_ref(thread) }) else {
            return z42_abi::types::AbiTryStatus::Fallthrough;
        };
        let Some(tier) = crate::exec::current_tier(ctx) else {
            return z42_abi::types::AbiTryStatus::Fallthrough;
        };
        let Some(out_outcome) = (unsafe { out_outcome.as_mut() }) else {
            return z42_abi::types::AbiTryStatus::Fallthrough;
        };
        let call_args = if args.is_null() {
            CallArgs::Values(&[])
        } else {
            let Some(decoded) = (unsafe { decode_call_args(args) }) else {
                return z42_abi::types::AbiTryStatus::Fallthrough;
            };
            decoded
        };
        let target = match target_kind {
            z42_abi::types::AbiTierTargetKind::SiteId => crate::exec::TierTarget::Site(site_id),
            z42_abi::types::AbiTierTargetKind::ExistingFunc => {
                let Some(f) = (unsafe { func.cast::<Function>().as_ref() }) else {
                    return z42_abi::types::AbiTryStatus::Fallthrough;
                };
                crate::exec::TierTarget::Existing(f)
            }
        };
        let mta_slice = unsafe { opaque_mta(mta) };
        match tier.invoke(ctx, target, call_args, mta_slice) {
            Some(Ok(outcome)) => {
                *out_outcome = encode_outcome(outcome);
                z42_abi::types::AbiTryStatus::Handled
            }
            Some(Err(err)) => {
                let _ = record_internal_error(ctx, err);
                *out_outcome = AbiExecOutcome::INTERNAL_ERROR;
                z42_abi::types::AbiTryStatus::Handled
            }
            None => z42_abi::types::AbiTryStatus::Fallthrough,
        }
    }
    #[cfg(not(feature = "jit"))]
    {
        let _ = (thread, target_kind, site_id, func, args, mta, out_outcome);
        z42_abi::types::AbiTryStatus::Fallthrough
    }
}

unsafe extern "C" fn try_tier_osr(
    thread: ThreadHandle,
    func: FuncHandle,
    loop_header: usize,
    state: *const z42_abi::types::AbiOsrState,
    out_outcome: *mut AbiExecOutcome,
) -> z42_abi::types::AbiTryStatus {
    #[cfg(feature = "jit")]
    {
        let Some(ctx) = (unsafe { vm_ref(thread) }) else {
            return z42_abi::types::AbiTryStatus::Fallthrough;
        };
        let Some(tier) = crate::exec::current_tier(ctx) else {
            return z42_abi::types::AbiTryStatus::Fallthrough;
        };
        let Some(func) = (unsafe { func.cast::<Function>().as_ref() }) else {
            return z42_abi::types::AbiTryStatus::Fallthrough;
        };
        let Some(state) = (unsafe { state.as_ref() }) else {
            return z42_abi::types::AbiTryStatus::Fallthrough;
        };
        let Some(out_outcome) = (unsafe { out_outcome.as_mut() }) else {
            return z42_abi::types::AbiTryStatus::Fallthrough;
        };
        #[cfg(test)]
        {
            crate::exec::engine::osr_trace::record(
                crate::exec::engine::osr_trace::Event::Request {
                    header: loop_header,
                    back_edges: tier.osr_threshold,
                },
            );
        }
        let regs: &[Value] = if state.regs_ptr.is_null() || state.regs_len == 0 {
            &[]
        } else {
            unsafe { core::slice::from_raw_parts(state.regs_ptr.cast::<Value>(), state.regs_len) }
        };
        let mta_slice = unsafe { opaque_mta(state.method_type_args) };
        match tier.osr(
            ctx,
            func,
            loop_header,
            crate::exec::OsrState {
                regs,
                method_type_args: mta_slice,
                frame_id: state.frame_id,
                has_ref_writebacks: state.has_ref_writebacks != 0,
            },
        ) {
            Some(Ok(outcome)) => {
                *out_outcome = encode_outcome(outcome);
                z42_abi::types::AbiTryStatus::Handled
            }
            Some(Err(err)) => {
                let _ = record_internal_error(ctx, err);
                *out_outcome = AbiExecOutcome::INTERNAL_ERROR;
                z42_abi::types::AbiTryStatus::Handled
            }
            None => z42_abi::types::AbiTryStatus::Fallthrough,
        }
    }
    #[cfg(not(feature = "jit"))]
    {
        let _ = (thread, func, loop_header, state, out_outcome);
        z42_abi::types::AbiTryStatus::Fallthrough
    }
}

unsafe extern "C" fn invoke_baseline(
    thread: ThreadHandle,
    module: ModuleHandle,
    func: FuncHandle,
    args: *const AbiCallArgs,
    mta: AbiOpaqueSpan,
    out_outcome: *mut AbiExecOutcome,
) -> ComponentStatus {
    let Some(ctx) = (unsafe { vm_ref(thread) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(module) = (unsafe { module_ref(module) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(func) = (unsafe { func.cast::<Function>().as_ref() }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(out_outcome) = (unsafe { out_outcome.as_mut() }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let call_args = if args.is_null() {
        CallArgs::Values(&[])
    } else {
        let Some(decoded) = (unsafe { decode_call_args(args) }) else {
            return ComponentStatus::INVALID_ARGUMENT;
        };
        decoded
    };
    let mta_slice = unsafe { opaque_mta(mta) };
    match crate::exec::invoke_args(ctx, module, func, call_args, mta_slice) {
        Ok(outcome) => {
            *out_outcome = encode_outcome(outcome);
            ComponentStatus::OK
        }
        Err(err) => record_internal_error(ctx, err),
    }
}

unsafe extern "C" fn invoke_cold_call(
    thread: ThreadHandle,
    module: ModuleHandle,
    func: FuncHandle,
    args: *const AbiCallArgs,
    mta: AbiOpaqueSpan,
    check_ambiguity: u8,
    run_barriers: u8,
    out_outcome: *mut AbiExecOutcome,
) -> ComponentStatus {
    let Some(ctx) = (unsafe { vm_ref(thread) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(module) = (unsafe { module_ref(module) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(callee) = (unsafe { func.cast::<Function>().as_ref() }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(out_outcome) = (unsafe { out_outcome.as_mut() }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    if check_ambiguity != 0 {
        if let Some(exc) =
            crate::exec::symbol_resolution::ambiguous_function_exception(ctx, module, &callee.name)
        {
            *out_outcome = AbiExecOutcome::thrown(val_to_abi(exc));
            return ComponentStatus::OK;
        }
    }
    if run_barriers != 0 {
        if let Some(exc) = check_barriers_impl(ctx, module, callee) {
            *out_outcome = AbiExecOutcome::thrown(val_to_abi(exc));
            return ComponentStatus::OK;
        }
    }
    let call_args = if args.is_null() {
        CallArgs::Values(&[])
    } else {
        let Some(decoded) = (unsafe { decode_call_args(args) }) else {
            return ComponentStatus::INVALID_ARGUMENT;
        };
        decoded
    };
    let mta_slice = unsafe { opaque_mta(mta) };
    // Try cold `[Native]` wrapper fold and direct field reader when non-generic.
    if mta_slice.is_empty() {
        match call_args {
            CallArgs::Registers { regs, indices } => {
                if indices.len() == callee.param_count {
                    if let Some(id) = crate::exec::forward::forward_of(ctx, module, callee) {
                        return match crate::exec::forward::run_folded(
                            ctx,
                            callee,
                            id,
                            None,
                            regs,
                            indices,
                            || module,
                        ) {
                            Ok(v) => {
                                *out_outcome = match v {
                                    Some(val) => AbiExecOutcome::returned(val_to_abi(val)),
                                    None => AbiExecOutcome::VOID,
                                };
                                ComponentStatus::OK
                            }
                            Err(f) => {
                                let st = raised_into_status(ctx, f.raise(ctx, module, callee));
                                if st == ComponentStatus::THROWN {
                                    let exc = ctx.exec().take_exception().unwrap_or(Value::Null);
                                    *out_outcome = AbiExecOutcome::thrown(val_to_abi(exc));
                                    ComponentStatus::OK
                                } else {
                                    *out_outcome = AbiExecOutcome::INTERNAL_ERROR;
                                    ComponentStatus::ERROR
                                }
                            }
                        };
                    }
                }
                if let Some(v) =
                    crate::exec::forward::try_jit_direct_field_read(ctx, callee, regs, indices)
                {
                    *out_outcome = AbiExecOutcome::returned(val_to_abi(v));
                    return ComponentStatus::OK;
                }
            }
            CallArgs::Receiver {
                receiver,
                regs,
                indices,
            } => {
                if indices.len() + 1 == callee.param_count {
                    if let Some(id) = crate::exec::forward::forward_of(ctx, module, callee) {
                        return match crate::exec::forward::run_folded(
                            ctx,
                            callee,
                            id,
                            Some(receiver),
                            regs,
                            indices,
                            || module,
                        ) {
                            Ok(v) => {
                                *out_outcome = match v {
                                    Some(val) => AbiExecOutcome::returned(val_to_abi(val)),
                                    None => AbiExecOutcome::VOID,
                                };
                                ComponentStatus::OK
                            }
                            Err(f) => {
                                let st = raised_into_status(ctx, f.raise(ctx, module, callee));
                                if st == ComponentStatus::THROWN {
                                    let exc = ctx.exec().take_exception().unwrap_or(Value::Null);
                                    *out_outcome = AbiExecOutcome::thrown(val_to_abi(exc));
                                    ComponentStatus::OK
                                } else {
                                    *out_outcome = AbiExecOutcome::INTERNAL_ERROR;
                                    ComponentStatus::ERROR
                                }
                            }
                        };
                    }
                }
            }
            CallArgs::Values(_) => {}
        }
    }
    match crate::exec::invoke_args(ctx, module, callee, call_args, mta_slice) {
        Ok(outcome) => {
            *out_outcome = encode_outcome(outcome);
            ComponentStatus::OK
        }
        Err(err) => record_internal_error(ctx, err),
    }
}

pub(super) static SERVICE: DispatchService = DispatchService {
    header: ApiHeader::of::<DispatchService>(DispatchService::VERSION),
    fn_by_id,
    fn_id_of_func,
    fn_id_by_name,
    object_tostring_fn_id,
    prepare_jit_unit,
    lower_for_jit,
    drop_lowered_ir,
    prepare_function,
    bind_callee,
    run_call_barriers,
    call_forward,
    call_forward_unary,
    try_direct_field_read,
    vcall_frame,
    vcall_mta_frame,
    vcall_interp,
    decode_indirect,
    try_indirect_boxed,
    exec_builtin_frame,
    call_native,
    call_native_vtable,
    pin_op,
    tier_osr_threshold,
    try_tier_invoke,
    try_tier_osr,
    invoke_baseline,
    invoke_cold_call,
};
