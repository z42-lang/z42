//! Core implementation of [`z42_abi::services::ObjectService`].

use core::ffi::c_void;
use std::sync::atomic::AtomicU32;

use z42_abi::component::{ApiHeader, ComponentInterface, ComponentStatus};
use z42_abi::services::{ObjectService, TypeOpKind};
use z42_abi::types::{AbiOpaqueSpan, AbiStr, AbiValue, ModuleHandle, ThreadHandle};

use crate::exec::ops::object::OpError;
use crate::metadata::dispatch::{FieldIC, ObjNewSite};
use crate::object::tokens::{TypeKeyCell, UNRESOLVED};
use crate::object::{TypeArgs, TypeArgsInfo, Value};

use super::{
    abi_str, abi_to_val, module_ref, raise_op_error, record_internal_error, val_to_abi, vm_ref,
};

unsafe extern "C" fn const_str(
    thread: ThreadHandle,
    module: ModuleHandle,
    str_idx: u32,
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
    match crate::exec::ops::const_string::load(ctx, module, str_idx) {
        Some(s) => {
            *out_val = val_to_abi(Value::Str(s));
            ComponentStatus::OK
        }
        None => raise_op_error(
            ctx,
            Some(module),
            crate::exec::ops::const_string::invalid_index(str_idx),
        ),
    }
}

unsafe extern "C" fn str_concat(
    thread: ThreadHandle,
    a: AbiValue,
    b: AbiValue,
    out_val: *mut AbiValue,
) -> ComponentStatus {
    let Some(ctx) = (unsafe { vm_ref(thread) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(out_val) = (unsafe { out_val.as_mut() }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let va = abi_to_val(a);
    let vb = abi_to_val(b);
    match crate::exec::ops::stringify::concat_strings(ctx.heap(), &va, &vb) {
        Ok(v) => {
            *out_val = val_to_abi(v);
            ComponentStatus::OK
        }
        Err(err) => record_internal_error(ctx, err),
    }
}

unsafe extern "C" fn to_str(
    thread: ThreadHandle,
    module: ModuleHandle,
    val: AbiValue,
    u64_src: u8,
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
    let v = abi_to_val(val);
    if u64_src != 0 && matches!(v, Value::I64(_)) {
        let s = crate::object::value::format::with_value_str_u64(&v, |text| {
            ctx.heap().alloc_str(text)
        });
        *out_val = val_to_abi(Value::Str(s));
        return ComponentStatus::OK;
    }
    match crate::exec::ops::stringify::obj_to_gc_str(ctx, module, &v) {
        Ok(s) => {
            *out_val = val_to_abi(Value::Str(s));
            ComponentStatus::OK
        }
        Err(err) => match crate::exec::ops::stringify::thrown(err) {
            Ok(exc) => {
                ctx.exec().set_exception(exc);
                ComponentStatus::THROWN
            }
            Err(internal) => record_internal_error(ctx, internal),
        },
    }
}

unsafe extern "C" fn obj_new(
    thread: ThreadHandle,
    module: ModuleHandle,
    site_ptr: *const c_void,
    class_name: AbiStr,
    ctor_name: AbiStr,
    object_args_raw: *const c_void,
    args_ptr: *const AbiValue,
    args_len: usize,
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
    let Some(class_name) = (unsafe { abi_str(class_name) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(ctor_name) = (unsafe { abi_str(ctor_name) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let site = unsafe { site_ptr.cast::<ObjNewSite>().as_ref() };
    let td = match crate::exec::ops::obj_new::resolve_class(ctx, module, class_name, site) {
        Ok(td) => td,
        Err(exc) => {
            ctx.exec().set_exception(exc);
            return ComponentStatus::THROWN;
        }
    };
    let mut holder = None;
    let ctor = match crate::exec::ops::obj_new::prepare_ctor(
        ctx,
        module,
        &td,
        class_name,
        ctor_name,
        args_len + 1,
        !ctor_name.is_empty(),
        site,
        &mut holder,
    ) {
        Ok(ctor) => ctor,
        Err(exc) => {
            ctx.exec().set_exception(exc);
            return ComponentStatus::THROWN;
        }
    };
    let type_args = if object_args_raw.is_null() {
        TypeArgs::default()
    } else {
        unsafe { TypeArgs::from_raw(object_args_raw.cast::<TypeArgsInfo>()) }
    };
    let instance = match crate::exec::ops::obj_new::alloc_heap_instance(
        ctx, module, class_name, td, type_args,
    ) {
        Ok(val) => val,
        Err(exc) => {
            ctx.exec().set_exception(exc);
            return ComponentStatus::THROWN;
        }
    };
    if let Some((ctor_fn, _)) = ctor {
        let arg_slice: &[Value] = if args_len == 0 {
            &[]
        } else if args_ptr.is_null() {
            return ComponentStatus::INVALID_ARGUMENT;
        } else {
            unsafe { core::slice::from_raw_parts(args_ptr.cast::<Value>(), args_len) }
        };
        let mut call_args = Vec::with_capacity(args_len + 1);
        call_args.push(instance);
        call_args.extend_from_slice(arg_slice);
        match crate::exec::invoke(ctx, module, ctor_fn, &call_args) {
            Ok(crate::exec::outcome::ExecOutcome::Thrown(exc)) => {
                ctx.exec().set_exception(exc);
                return ComponentStatus::THROWN;
            }
            Ok(crate::exec::outcome::ExecOutcome::Suspended) => {
                return ComponentStatus::SUSPENDED;
            }
            Ok(crate::exec::outcome::ExecOutcome::Returned(_)) => {}
            Err(err) => return record_internal_error(ctx, err),
        }
    }
    *out_val = val_to_abi(instance);
    ComponentStatus::OK
}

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
    let Some(field_name) = (unsafe { abi_str(field_name) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let recv = abi_to_val(obj);
    let ic = unsafe { ic_ptr.cast::<FieldIC>().as_ref() };
    match crate::exec::ops::object::field_get(ctx, &recv, field_name, ic) {
        Ok(v) => {
            *out_val = val_to_abi(v);
            ComponentStatus::OK
        }
        Err(err) => raise_op_error(ctx, unsafe { module_ref(module) }, err),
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
    let Some(field_name) = (unsafe { abi_str(field_name) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let recv = abi_to_val(obj);
    let v = abi_to_val(val);
    let ic = unsafe { ic_ptr.cast::<FieldIC>().as_ref() };
    match crate::exec::ops::object::field_set(ctx, &recv, field_name, &v, ic) {
        Ok(()) => ComponentStatus::OK,
        Err(err) => raise_op_error(ctx, unsafe { module_ref(module) }, err),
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
    let Some(field_name) = (unsafe { abi_str(field_name) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let id = (field_id != UNRESOLVED).then_some(field_id);
    match crate::exec::ops::object::static_get(ctx, module, field_name, id) {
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
    let Some(field_name) = (unsafe { abi_str(field_name) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let id = (field_id != UNRESOLVED).then_some(field_id);
    match crate::exec::ops::object::static_set(ctx, module, field_name, id, abi_to_val(val)) {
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
    _type_args: AbiOpaqueSpan,
    mta: AbiOpaqueSpan,
    arg_u32: u32,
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
    let Some(target) = (unsafe { abi_str(target_name) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let mta_slice: &[String] = if mta.ptr.is_null() || mta.len == 0 {
        &[]
    } else {
        unsafe { core::slice::from_raw_parts(mta.ptr.cast::<String>(), mta.len) }
    };
    let v = abi_to_val(val);
    let aux = abi_to_val(aux_val);
    match op {
        TypeOpKind::ValueEqFallback => {
            *out_val = val_to_abi(Value::Bool(crate::exec::ops::scalar::numeric_eq(&v, &aux)));
            ComponentStatus::OK
        }
        TypeOpKind::ConvertFallback => {
            match crate::exec::ops::scalar::convert_value(v, arg_u32 as u8) {
                Ok(res) => {
                    *out_val = val_to_abi(res);
                    ComponentStatus::OK
                }
                Err(err) => raise_op_error(ctx, Some(module), err),
            }
        }
        TypeOpKind::IsInstance => {
            let fresh = TypeKeyCell::new();
            let key = unsafe { site_ptr.cast::<TypeKeyCell>().as_ref() }.unwrap_or(&fresh);
            let recv = (!matches!(aux, Value::Null)).then_some(&aux);
            let bound = crate::exec::ops::cast::bind_target(ctx, target, key, mta_slice, || recv);
            let matched = crate::exec::ops::cast::is_instance(
                ctx,
                module,
                &v,
                target,
                key,
                bound.as_deref(),
            );
            *out_val = val_to_abi(Value::Bool(matched));
            ComponentStatus::OK
        }
        TypeOpKind::AsCast => {
            let fresh = TypeKeyCell::new();
            let key = unsafe { site_ptr.cast::<TypeKeyCell>().as_ref() }.unwrap_or(&fresh);
            let recv = (!matches!(aux, Value::Null)).then_some(&aux);
            let bound = crate::exec::ops::cast::bind_target(ctx, target, key, mta_slice, || recv);
            match crate::exec::ops::cast::as_cast(
                ctx,
                module,
                v,
                target,
                key,
                bound.as_deref(),
                || ctx.exec().next_frame_id(),
            ) {
                Ok(res) => {
                    *out_val = val_to_abi(res);
                    ComponentStatus::OK
                }
                Err(err) => record_internal_error(ctx, err),
            }
        }
        TypeOpKind::LoadMethodWitness => {
            match crate::exec::ops::call::load_method_witness(ctx, module, mta_slice, arg_u32 as usize) {
                Ok(res) => {
                    *out_val = val_to_abi(res);
                    ComponentStatus::OK
                }
                Err(exc) => {
                    ctx.exec().set_exception(exc);
                    ComponentStatus::THROWN
                }
            }
        }
        TypeOpKind::Typeof
        | TypeOpKind::DefaultOf
        | TypeOpKind::MethodTypeArg
        | TypeOpKind::MethodDefault => raise_op_error(
            ctx,
            Some(module),
            OpError::internal(format!("ObjectService::type_op `{op:?}` requires full activation context")),
        ),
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
    if baked_id != UNRESOLVED {
        *out_val = val_to_abi(Value::FuncRef(crate::object::tokens::FnId(baked_id)));
        return ComponentStatus::OK;
    }
    let Some(name) = (unsafe { abi_str(fn_name) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let token = unsafe { token_ptr.cast::<AtomicU32>().as_ref() };
    match crate::exec::ops::call::fn_ref_id(ctx, module, name, token) {
        Ok(id) => {
            *out_val = val_to_abi(Value::FuncRef(id));
            ComponentStatus::OK
        }
        Err(exc) => {
            ctx.exec().set_exception(exc);
            ComponentStatus::THROWN
        }
    }
}

unsafe extern "C" fn mk_closure(
    thread: ThreadHandle,
    module: ModuleHandle,
    baked_id: u32,
    token_ptr: *const c_void,
    fn_name: AbiStr,
    captures_ptr: *const AbiValue,
    captures_len: usize,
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
    let name = unsafe { abi_str(fn_name) }.unwrap_or("");
    let fn_id = if baked_id != UNRESOLVED {
        crate::object::tokens::FnId(baked_id)
    } else {
        let token = unsafe { token_ptr.cast::<AtomicU32>().as_ref() };
        match crate::exec::ops::call::fn_ref_id(ctx, module, name, token) {
            Ok(id) => id,
            Err(exc) => {
                ctx.exec().set_exception(exc);
                return ComponentStatus::THROWN;
            }
        }
    };
    let caps: &[Value] = if captures_len == 0 {
        &[]
    } else if captures_ptr.is_null() {
        return ComponentStatus::INVALID_ARGUMENT;
    } else {
        unsafe { core::slice::from_raw_parts(captures_ptr.cast::<Value>(), captures_len) }
    };
    let cap_indices: Vec<u32> = (0..caps.len() as u32).collect();
    match crate::exec::ops::call::make_closure_from_regs(ctx, module, name, fn_id, caps, &cap_indices) {
        Ok(clos) => {
            *out_val = val_to_abi(clos);
            ComponentStatus::OK
        }
        Err(err) => raise_op_error(ctx, Some(module), err),
    }
}

pub(super) static SERVICE: ObjectService = ObjectService {
    header: ApiHeader::of::<ObjectService>(ObjectService::VERSION),
    const_str,
    str_concat,
    to_str,
    obj_new,
    field_get,
    field_set,
    static_get,
    static_set,
    type_op,
    load_fn,
    mk_closure,
};
