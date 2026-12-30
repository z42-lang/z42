//! Domain service for strings, object allocation, fields, statics, type ops, and closures.

mod alloc;
mod string;

use core::ffi::c_void;

use z42_abi::component::{ApiHeader, ComponentInterface, ComponentStatus};
use z42_abi::types::{AbiOpaqueSpan, AbiStr, AbiValue, ModuleHandle, ThreadHandle};
use z42_rs::engine::services::{ObjectService, TypeOpKind};

use crate::exec::ops::{cast, convert, object as objops};
use crate::exec::type_param_env::{
    class_default_value, method_default_value, method_type_value, TypeParamEnv,
};
use crate::object::tokens::{FnId, TypeKeyCell, UNRESOLVED};
use crate::object::Value;

use super::{
    abi_str, abi_to_val, lazy_frame_id, module_ref, opaque_mta, raise_op_error, val_to_abi, vm_ref,
};

use alloc::{
    obj_new_ctorless_fast, obj_new_direct_probe, obj_new_frame, obj_new_interp,
    obj_new_plain_alloc_fast,
};
use string::{alloc_str, const_str, str_add, str_concat, str_eq, to_str};

unsafe extern "C" fn field_get(
    thread: ThreadHandle,
    module: ModuleHandle,
    ic_ptr: *const c_void,
    obj: AbiValue,
    field_name: AbiStr,
    out_val: *mut AbiValue,
) -> ComponentStatus {
    let Some(ctx) = (unsafe { vm_ref(thread) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(out_val) = (unsafe { out_val.as_mut() }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let name = unsafe { abi_str(field_name) }.unwrap_or("<invalid>");
    let m_opt = unsafe { module_ref(module) };
    let ic = unsafe { super::aot_sites::resolve_field_ic(ctx, m_opt, ic_ptr) };
    let recv = abi_to_val(obj);
    match objops::field_get(ctx, &recv, name, ic) {
        Ok(v) => {
            *out_val = val_to_abi(v);
            ComponentStatus::OK
        }
        Err(err) => {
            let m = m_opt.or_else(|| ctx.module().map(|m| &**m));
            raise_op_error(ctx, m, err)
        }
    }
}

unsafe extern "C" fn field_set(
    thread: ThreadHandle,
    module: ModuleHandle,
    ic_ptr: *const c_void,
    obj: AbiValue,
    field_name: AbiStr,
    val: AbiValue,
) -> ComponentStatus {
    let Some(ctx) = (unsafe { vm_ref(thread) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let name = unsafe { abi_str(field_name) }.unwrap_or("<invalid>");
    let m_opt = unsafe { module_ref(module) };
    let ic = unsafe { super::aot_sites::resolve_field_ic(ctx, m_opt, ic_ptr) };
    let recv = abi_to_val(obj);
    let value = abi_to_val(val);
    match objops::field_set(ctx, &recv, name, &value, ic) {
        Ok(()) => ComponentStatus::OK,
        Err(err) => {
            let m = m_opt.or_else(|| ctx.module().map(|m| &**m));
            raise_op_error(ctx, m, err)
        }
    }
}

unsafe extern "C" fn static_get(
    thread: ThreadHandle,
    module: ModuleHandle,
    field_id: u32,
    field_name: AbiStr,
    out_val: *mut AbiValue,
) -> ComponentStatus {
    let Some(ctx) = (unsafe { vm_ref(thread) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(module) = (unsafe { module_ref(module) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(out_val) = (unsafe { out_val.as_mut() }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let name = unsafe { abi_str(field_name) }.unwrap_or("<invalid>");
    let id = (field_id != UNRESOLVED).then_some(field_id);
    match objops::static_get(ctx, module, name, id) {
        Ok(v) => {
            *out_val = val_to_abi(v);
            ComponentStatus::OK
        }
        Err(err) => raise_op_error(ctx, Some(module), err),
    }
}

unsafe extern "C" fn static_set(
    thread: ThreadHandle,
    module: ModuleHandle,
    field_id: u32,
    field_name: AbiStr,
    val: AbiValue,
) -> ComponentStatus {
    let Some(ctx) = (unsafe { vm_ref(thread) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(module) = (unsafe { module_ref(module) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let name = unsafe { abi_str(field_name) }.unwrap_or("<invalid>");
    let id = (field_id != UNRESOLVED).then_some(field_id);
    let value = abi_to_val(val);
    match objops::static_set(ctx, module, name, id, value) {
        Ok(()) => ComponentStatus::OK,
        Err(err) => raise_op_error(ctx, Some(module), err),
    }
}

unsafe extern "C" fn type_op(
    thread: ThreadHandle,
    module: ModuleHandle,
    op: TypeOpKind,
    site_ptr: *const c_void,
    val: AbiValue,
    aux_val: AbiValue,
    target_name: AbiStr,
    type_args: AbiOpaqueSpan,
    mta: AbiOpaqueSpan,
    recv0: *const AbiValue,
    frame_id_ptr: *mut u32,
    arg_u32: u32,
    out_val: *mut AbiValue,
) -> ComponentStatus {
    let Some(ctx) = (unsafe { vm_ref(thread) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(out_val) = (unsafe { out_val.as_mut() }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let mta_slice = unsafe { opaque_mta(mta) };
    let recv_ref = unsafe { recv0.cast::<Value>().as_ref() };
    let module_opt = unsafe { module_ref(module) }.or_else(|| ctx.module().map(|m| &**m));

    match op {
        TypeOpKind::ValueEqFallback => {
            let a = abi_to_val(val);
            let b = abi_to_val(aux_val);
            *out_val = AbiValue::from_bool(convert::numeric_eq(&a, &b));
            ComponentStatus::OK
        }
        TypeOpKind::ConvertFallback => {
            let v = abi_to_val(val);
            match convert::convert_value(v, arg_u32 as u8) {
                Ok(res) => {
                    *out_val = val_to_abi(res);
                    ComponentStatus::OK
                }
                Err(err) => raise_op_error(ctx, module_opt, err),
            }
        }
        TypeOpKind::IsInstance => {
            let Some(m) = module_opt else {
                return ComponentStatus::INVALID_ARGUMENT;
            };
            let class_name = unsafe { abi_str(target_name) }.unwrap_or("<invalid>");
            let fallback_key = TypeKeyCell::default();
            let key = unsafe { super::aot_sites::resolve_type_key(ctx, site_ptr) }
                .unwrap_or(&fallback_key);
            let dynamic = cast::bind_target(ctx, class_name, key, mta_slice, || recv_ref);
            let v = abi_to_val(val);
            let ok = TypeParamEnv::new(mta_slice, recv_ref)
                .exact_generic_match(ctx, &v, class_name, dynamic.as_deref())
                .unwrap_or_else(|| cast::is_instance(ctx, m, &v, class_name, key, dynamic.as_deref()));
            *out_val = AbiValue::from_bool(ok);
            ComponentStatus::OK
        }
        TypeOpKind::AsCast => {
            let Some(m) = module_opt else {
                return ComponentStatus::INVALID_ARGUMENT;
            };
            let class_name = unsafe { abi_str(target_name) }.unwrap_or("<invalid>");
            let fallback_key = TypeKeyCell::default();
            let key = unsafe { super::aot_sites::resolve_type_key(ctx, site_ptr) }
                .unwrap_or(&fallback_key);
            let dynamic = cast::bind_target(ctx, class_name, key, mta_slice, || recv_ref);
            let v = abi_to_val(val);
            if let Some(matches) = TypeParamEnv::new(mta_slice, recv_ref)
                .exact_generic_match(ctx, &v, class_name, dynamic.as_deref())
            {
                *out_val = val_to_abi(if matches { v } else { Value::Null });
                return ComponentStatus::OK;
            }
            match cast::as_cast(ctx, m, v, class_name, key, dynamic.as_deref(), || unsafe {
                lazy_frame_id(ctx, frame_id_ptr)
            }) {
                Ok(res) => {
                    *out_val = val_to_abi(res);
                    ComponentStatus::OK
                }
                Err(err) => raise_op_error(ctx, Some(m), err.into()),
            }
        }
        TypeOpKind::Typeof => {
            let name = unsafe { abi_str(target_name) }.unwrap_or("<invalid>");
            let ta_slice = unsafe { super::aot_sites::resolve_typeof_args(ctx, type_args) };
            let env = TypeParamEnv::new(mta_slice, recv_ref);
            *out_val = val_to_abi(env.reflect_type(ctx, name, ta_slice));
            ComponentStatus::OK
        }
        TypeOpKind::DefaultOf => {
            let result = recv_ref.map_or(Value::Null, |recv| {
                class_default_value(ctx, recv, arg_u32 as usize, None)
            });
            *out_val = val_to_abi(result);
            ComponentStatus::OK
        }
        TypeOpKind::MethodTypeArg => {
            *out_val = val_to_abi(method_type_value(ctx, mta_slice, arg_u32 as usize));
            ComponentStatus::OK
        }
        TypeOpKind::LoadMethodWitness => {
            let Some(m) = module_opt else {
                return ComponentStatus::INVALID_ARGUMENT;
            };
            match crate::exec::ops::call::load_method_witness(ctx, m, mta_slice, arg_u32 as usize) {
                Ok(v) => {
                    *out_val = val_to_abi(v);
                    ComponentStatus::OK
                }
                Err(thrown) => {
                    ctx.exec().set_exception(thrown);
                    ComponentStatus::THROWN
                }
            }
        }
        TypeOpKind::MethodDefault => {
            *out_val = val_to_abi(method_default_value(ctx, mta_slice, arg_u32 as usize));
            ComponentStatus::OK
        }
    }
}

unsafe extern "C" fn bind_forwarded_mta(
    thread: ThreadHandle,
    site_mta: AbiOpaqueSpan,
    caller_mta: AbiOpaqueSpan,
    recv0: *const AbiValue,
    out_handle: *mut *mut c_void,
    out_bound: *mut AbiOpaqueSpan,
) -> ComponentStatus {
    let Some(ctx) = (unsafe { vm_ref(thread) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(out_handle) = (unsafe { out_handle.as_mut() }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(out_bound) = (unsafe { out_bound.as_mut() }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let mta = unsafe { super::aot_sites::resolve_call_mta(ctx, site_mta) };
    if !mta
        .iter()
        .any(|s| crate::zpkg::index::type_param_markers::has_markers(s))
    {
        *out_handle = core::ptr::null_mut();
        *out_bound = super::opaque_mta_span(mta);
        return ComponentStatus::OK;
    }
    let caller_slice = unsafe { opaque_mta(caller_mta) };
    let recv_ref = unsafe { recv0.cast::<Value>().as_ref() };
    let env = TypeParamEnv::new(caller_slice, recv_ref);
    let bound: Vec<std::sync::Arc<str>> = mta
        .iter()
        .map(|s| std::sync::Arc::from(env.substitute(ctx, s)))
        .collect();
    let boxed = Box::new(bound);
    *out_bound = AbiOpaqueSpan {
        ptr: boxed.as_ptr().cast::<c_void>(),
        len: boxed.len(),
    };
    *out_handle = Box::into_raw(boxed).cast::<c_void>();
    ComponentStatus::OK
}

unsafe extern "C" fn drop_bound_mta(handle: *mut c_void) {
    if !handle.is_null() {
        // SAFETY: produced by `bind_forwarded_mta` via `Box::into_raw(Box<Vec<Arc<str>>>)`.
        unsafe { drop(Box::from_raw(handle.cast::<Vec<std::sync::Arc<str>>>())) };
    }
}

unsafe extern "C" fn load_fn(
    thread: ThreadHandle,
    module: ModuleHandle,
    baked_id: u32,
    token_ptr: *const c_void,
    fn_name: AbiStr,
    out_val: *mut AbiValue,
) -> ComponentStatus {
    let Some(ctx) = (unsafe { vm_ref(thread) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(module) = (unsafe { module_ref(module) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(out_val) = (unsafe { out_val.as_mut() }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let fn_id = if baked_id != UNRESOLVED {
        FnId(baked_id)
    } else {
        let name = unsafe { abi_str(fn_name) }.unwrap_or("<invalid>");
        let tok = unsafe { super::aot_sites::resolve_fn_ref_token(ctx, module, token_ptr) };
        match crate::exec::ops::call::fn_ref_id(ctx, module, name, tok) {
            Ok(id) => id,
            Err(exc) => {
                ctx.exec().set_exception(exc);
                return ComponentStatus::THROWN;
            }
        }
    };
    *out_val = val_to_abi(Value::FuncRef(fn_id));
    ComponentStatus::OK
}

unsafe extern "C" fn mk_closure(
    thread: ThreadHandle,
    module: ModuleHandle,
    baked_id: u32,
    token_ptr: *const c_void,
    fn_name: AbiStr,
    regs_ptr: *const AbiValue,
    regs_len: usize,
    cap_indices_ptr: *const u32,
    cap_indices_len: usize,
    out_val: *mut AbiValue,
) -> ComponentStatus {
    let Some(ctx) = (unsafe { vm_ref(thread) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(module) = (unsafe { module_ref(module) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(out_val) = (unsafe { out_val.as_mut() }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let name = unsafe { abi_str(fn_name) }.unwrap_or("<invalid>");
    let fn_id = if baked_id != UNRESOLVED {
        FnId(baked_id)
    } else {
        let tok = unsafe { super::aot_sites::resolve_fn_ref_token(ctx, module, token_ptr) };
        match crate::exec::ops::call::fn_ref_id(ctx, module, name, tok) {
            Ok(id) => id,
            Err(exc) => {
                ctx.exec().set_exception(exc);
                return ComponentStatus::THROWN;
            }
        }
    };
    let regs: &[Value] = if regs_ptr.is_null() || regs_len == 0 {
        &[]
    } else {
        unsafe { core::slice::from_raw_parts(regs_ptr.cast::<Value>(), regs_len) }
    };
    let caps: &[u32] = if cap_indices_ptr.is_null() || cap_indices_len == 0 {
        &[]
    } else {
        unsafe { core::slice::from_raw_parts(cap_indices_ptr, cap_indices_len) }
    };
    match crate::exec::ops::call::make_closure_from_regs(ctx, module, name, fn_id, regs, caps) {
        Ok(val) => {
            *out_val = val_to_abi(val);
            ComponentStatus::OK
        }
        Err(err) => raise_op_error(ctx, Some(module), err),
    }
}

pub(super) static SERVICE: ObjectService = ObjectService {
    header: ApiHeader::of::<ObjectService>(ObjectService::VERSION),
    const_str,
    str_concat,
    str_add,
    to_str,
    alloc_str,
    str_eq,
    obj_new_frame,
    obj_new_ctorless_fast,
    obj_new_plain_alloc_fast,
    obj_new_direct_probe,
    obj_new_interp,
    field_get,
    field_set,
    static_get,
    static_set,
    type_op,
    bind_forwarded_mta,
    drop_bound_mta,
    load_fn,
    mk_closure,
};
