//! Direct call binding, barriers, native forwarders, field-reader folding, and indirect call decoding.

use core::ffi::c_void;
use std::sync::atomic::Ordering;

use z42_abi::component::ComponentStatus;
use z42_abi::types::{AbiExecOutcome, AbiStr, AbiValue, FuncHandle, ModuleHandle, ThreadHandle};

use crate::exec::ir_lower::lookup::fn_of;
use crate::metadata::{Function, Module};
use crate::object::tokens::UNRESOLVED;
use crate::object::Value;
use crate::vm::VmContext;

use crate::exec::services::{
    abi_str, abi_to_val, encode_outcome, lazy_frame_id, module_ref, raise_op_error,
    raised_into_status, record_internal_error, reg_ref, val_to_abi, vm_ref,
};

pub(super) unsafe extern "C" fn bind_callee(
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
    // The caller cannot prepare a local plan or cache a foreign row number.
    let Ok(imported) = module.private_call(name_str) else { return ComponentStatus::INVALID_ARGUMENT };
    if let Some((call, _)) = imported {
        let callee = call.function();
        *out_func = (callee as *const Function).cast();
        *out_fn_id = UNRESOLVED;
        return ComponentStatus::UNAVAILABLE;
    }
    if module.private.is_some()
        && module.function_row(name_str).is_none()
        && crate::metadata::private_dispatch::is_host_stdlib_symbol(module, name_str)
    {
        if let Some(host) = ctx.module() {
            let mut holder: Option<std::sync::Arc<Function>> = None;
            return match crate::exec::ops::call::bind_callee(ctx, &host, name_str, argc, None, &mut holder) {
                Ok((callee, _)) => {
                    *out_func = (callee as *const Function).cast::<c_void>();
                    *out_fn_id = UNRESOLVED;
                    ComponentStatus::UNAVAILABLE
                }
                Err(exc) => {
                    ctx.exec().set_exception(exc);
                    ComponentStatus::THROWN
                }
            };
        }
    }
    let site = unsafe { crate::exec::services::aot_sites::resolve_method_token(ctx, module, ic_ptr) };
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

pub(super) fn check_barriers_impl(ctx: &VmContext, module: &Module, callee: &Function) -> Option<Value> {
    if module.private.is_some() {
        let owner = crate::metadata::declaration_owner_name(&callee.name)?;
        return ctx.initialization().ensure_private_init(module, owner).err();
    }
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

pub(super) unsafe extern "C" fn run_call_barriers(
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
    // Private barriers must not depend on the host registry's pending count,
    // or publish host readiness while a private initializer is re-entering.
    if module.private.is_some() {
        if let Some(exc) = check_barriers_impl(ctx, module, callee) {
            ctx.exec().set_exception(exc);
            return ComponentStatus::THROWN;
        }
        return ComponentStatus::OK;
    }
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

pub(super) unsafe extern "C" fn call_forward(
    thread: ThreadHandle,
    module: ModuleHandle,
    req: *const z42_rs::engine::services::AbiCallForwardReq,
    out_val: *mut AbiValue,
) -> ComponentStatus {
    let Some(ctx) = (unsafe { vm_ref(thread) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(module) = (unsafe { module_ref(module) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(req) = (unsafe { req.as_ref() }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let z42_rs::engine::services::AbiCallForwardReq {
        wrapper_func,
        forward_token,
        has_this,
        _pad: _,
        this_val,
        regs_ptr,
        regs_len,
        arg_indices_ptr,
        arg_indices_len,
    } = *req;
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
            #[cfg(feature = "interp")]
            if ctx.exec().has_async_cont() {
                return ComponentStatus::SUSPENDED;
            }
            *out_val = val_to_abi(v);
            ComponentStatus::OK
        }
        Ok(None) => {
            #[cfg(feature = "interp")]
            if ctx.exec().has_async_cont() {
                return ComponentStatus::SUSPENDED;
            }
            *out_val = AbiValue::NULL;
            ComponentStatus::OK
        }
        Err(f) => raised_into_status(ctx, f.raise(ctx, module, wrapper)),
    }
}

pub(super) unsafe extern "C" fn call_forward_unary(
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
            #[cfg(feature = "interp")]
            if ctx.exec().has_async_cont() {
                return ComponentStatus::SUSPENDED;
            }
            *out_val = val_to_abi(v);
            ComponentStatus::OK
        }
        Ok(None) => {
            #[cfg(feature = "interp")]
            if ctx.exec().has_async_cont() {
                return ComponentStatus::SUSPENDED;
            }
            *out_val = AbiValue::NULL;
            ComponentStatus::OK
        }
        Err(f) => raised_into_status(ctx, f.raise(ctx, module, wrapper)),
    }
}

pub(super) unsafe extern "C" fn try_direct_field_read(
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


pub(super) unsafe extern "C" fn decode_indirect(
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

pub(super) unsafe extern "C" fn try_indirect_boxed(
    thread: ThreadHandle,
    module: ModuleHandle,
    req: *const z42_rs::engine::services::AbiIndirectBoxedReq,
    out_handled: *mut u8,
    out_outcome: *mut AbiExecOutcome,
) -> ComponentStatus {
    let Some(ctx) = (unsafe { vm_ref(thread) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(module) = (unsafe { module_ref(module) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(req) = (unsafe { req.as_ref() }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let z42_rs::engine::services::AbiIndirectBoxedReq {
        fn_id,
        has_env,
        _pad: _,
        caller_offset,
        _pad2: _,
        frame_id_ptr,
        env_val,
        regs_ptr,
        regs_len,
        arg_indices_ptr,
        arg_indices_len,
    } = *req;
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
    struct ResetTopPc<'a>(&'a VmContext);
    impl Drop for ResetTopPc<'_> {
        fn drop(&mut self) {
            self.0.exec().set_top_frame_pc(crate::exec::frames::PC_UNSET);
        }
    }
    ctx.exec().set_top_frame_pc(caller_offset);
    let _reset_pc = ResetTopPc(ctx);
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
