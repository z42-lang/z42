//! Core implementation of [`z42_abi::services::DispatchService`].

use core::ffi::c_void;
use std::sync::atomic::AtomicU32;

use z42_abi::component::{ApiHeader, ComponentInterface, ComponentStatus};
use z42_abi::ir::IrFunction;
use z42_abi::services::{DispatchService, PinOpKind};
use z42_abi::types::{
    AbiCallArgs, AbiExecOutcome, AbiOpaqueSpan, AbiStr, AbiValue, FuncHandle, ModuleHandle,
    ThreadHandle,
};

use crate::metadata::{Function, Module};
use crate::object::Value;

use super::{
    abi_str, abi_to_val, decode_call_args, encode_outcome, module_ref, record_internal_error,
    val_to_abi, vm_ref,
};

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
    if func.resolved.get().is_none() {
        crate::metadata::resolve::resolve_function_tokens(func, module, &ctx.resolve_services());
    }
    *out_ir = core::ptr::null();
    ComponentStatus::UNAVAILABLE
}

unsafe extern "C" fn resolve_call(
    thread: ThreadHandle,
    module: ModuleHandle,
    site_fn_id: u32,
    token_ptr: *const c_void,
    func_name: AbiStr,
    out_func: *mut FuncHandle,
    out_module: *mut ModuleHandle,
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
    let Some(out_module) = (unsafe { out_module.as_mut() }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    if site_fn_id != crate::object::tokens::UNRESOLVED {
        if let Some(target) = crate::metadata::dispatch::fn_by_id(ctx.funcs(), module, site_fn_id) {
            *out_func = (target as *const Function).cast::<c_void>();
            *out_module = (module as *const Module).cast::<c_void>();
            return ComponentStatus::OK;
        }
    }
    let Some(name) = (unsafe { abi_str(func_name) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let token = unsafe { token_ptr.cast::<AtomicU32>().as_ref() };
    if let Some((idx, f)) = module.function_row(name) {
        if let Some(slot) = token {
            slot.store(idx as u32, std::sync::atomic::Ordering::Relaxed);
        }
        *out_func = (f as *const Function).cast::<c_void>();
        *out_module = (module as *const Module).cast::<c_void>();
        return ComponentStatus::OK;
    }
    *out_func = core::ptr::null();
    *out_module = core::ptr::null();
    ComponentStatus::UNAVAILABLE
}

unsafe extern "C" fn resolve_vcall(
    thread: ThreadHandle,
    module: ModuleHandle,
    _ic_ptr: *const c_void,
    obj: AbiValue,
    method_name: AbiStr,
    _argc: usize,
    out_func: *mut FuncHandle,
    out_module: *mut ModuleHandle,
) -> ComponentStatus {
    let Some(_ctx) = (unsafe { vm_ref(thread) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(_module) = (unsafe { module_ref(module) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(out_func) = (unsafe { out_func.as_mut() }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(out_module) = (unsafe { out_module.as_mut() }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let _ = (abi_to_val(obj), unsafe { abi_str(method_name) });
    *out_func = core::ptr::null();
    *out_module = core::ptr::null();
    ComponentStatus::UNAVAILABLE
}

fn raise_builtin_err(
    ctx: &crate::vm::VmContext,
    module: Option<&Module>,
    label: &str,
    err: crate::exec::builtin_abi::BuiltinError,
) -> ComponentStatus {
    let Some(m) = module else {
        return record_internal_error(ctx, anyhow::Error::new(err));
    };
    match crate::exec::builtin_abi::raise(ctx, m, label, err, &[]) {
        crate::exec::builtin_abi::Raised::Throw(exc) => {
            ctx.exec().set_exception(exc);
            ComponentStatus::THROWN
        }
        crate::exec::builtin_abi::Raised::Fatal(e) | crate::exec::builtin_abi::Raised::Raw(e) => {
            ctx.exec().set_exception(Value::Str(e.to_string().into()));
            ComponentStatus::ERROR
        }
    }
}

unsafe extern "C" fn call_builtin(
    thread: ThreadHandle,
    module: ModuleHandle,
    _builtin_id: u32,
    name: AbiStr,
    args_ptr: *const AbiValue,
    args_len: usize,
    out_val: *mut AbiValue,
) -> ComponentStatus {
    let Some(ctx) = (unsafe { vm_ref(thread) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(out_val) = (unsafe { out_val.as_mut() }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(name) = (unsafe { abi_str(name) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let args: &[Value] = if args_len == 0 {
        &[]
    } else if args_ptr.is_null() {
        return ComponentStatus::INVALID_ARGUMENT;
    } else {
        unsafe { core::slice::from_raw_parts(args_ptr.cast::<Value>(), args_len) }
    };
    match crate::exec::builtins::exec_builtin(ctx, name, args) {
        Ok(Some(v)) => {
            *out_val = val_to_abi(v);
            ComponentStatus::OK
        }
        Ok(None) => {
            *out_val = AbiValue::NULL;
            ComponentStatus::OK
        }
        Err(err) => match err.downcast::<crate::exec::builtin_abi::BuiltinError>() {
            Ok(berr) => raise_builtin_err(ctx, unsafe { module_ref(module) }, name, berr),
            Err(other) => record_internal_error(ctx, other),
        },
    }
}

unsafe extern "C" fn call_native(
    thread: ThreadHandle,
    module: ModuleHandle,
    mod_name: AbiStr,
    symbol: AbiStr,
    args_ptr: *const AbiValue,
    args_len: usize,
    out_val: *mut AbiValue,
) -> ComponentStatus {
    let Some(ctx) = (unsafe { vm_ref(thread) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(out_val) = (unsafe { out_val.as_mut() }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(provider) = (unsafe { abi_str(mod_name) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(symbol) = (unsafe { abi_str(symbol) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let args: &[Value] = if args_len == 0 {
        &[]
    } else if args_ptr.is_null() {
        return ComponentStatus::INVALID_ARGUMENT;
    } else {
        unsafe { core::slice::from_raw_parts(args_ptr.cast::<Value>(), args_len) }
    };
    let indices: Vec<u32> = (0..args.len() as u32).collect();
    match crate::exec::builtins::invoke_module(ctx, provider, symbol, args, &indices) {
        Ok(Some(v)) => {
            *out_val = val_to_abi(v);
            ComponentStatus::OK
        }
        Ok(None) => {
            *out_val = AbiValue::NULL;
            ComponentStatus::OK
        }
        Err(err) => raise_builtin_err(
            ctx,
            unsafe { module_ref(module) },
            &format!("{provider}::{symbol}"),
            *err,
        ),
    }
}

unsafe extern "C" fn pin_op(
    _thread: ThreadHandle,
    _op: PinOpKind,
    _frame_id: u32,
    _val: AbiValue,
    out_val: *mut AbiValue,
) -> ComponentStatus {
    if let Some(out) = unsafe { out_val.as_mut() } {
        *out = AbiValue::NULL;
    }
    ComponentStatus::UNAVAILABLE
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
    let Some(call_args) = (unsafe { decode_call_args(args) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(out_outcome) = (unsafe { out_outcome.as_mut() }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let mta_slice: &[String] = if mta.ptr.is_null() || mta.len == 0 {
        &[]
    } else {
        unsafe { core::slice::from_raw_parts(mta.ptr.cast::<String>(), mta.len) }
    };
    match crate::exec::invoke_args(ctx, module, func, call_args, mta_slice) {
        Ok(outcome) => {
            *out_outcome = encode_outcome(outcome);
            ComponentStatus::OK
        }
        Err(err) => {
            *out_outcome = AbiExecOutcome::INTERNAL_ERROR;
            record_internal_error(ctx, err)
        }
    }
}

pub(super) static SERVICE: DispatchService = DispatchService {
    header: ApiHeader::of::<DispatchService>(DispatchService::VERSION),
    prepare_function,
    resolve_call,
    resolve_vcall,
    call_builtin,
    call_native,
    pin_op,
    invoke_baseline,
};
