//! String construction, concatenation, formatting, and equality service entry points.

use z42_abi::component::ComponentStatus;
use z42_abi::types::{AbiStr, AbiValue, ModuleHandle, ThreadHandle};

use crate::exec::ops::{const_string, convert, stringify};
use crate::object::value::format::{with_value_str, with_value_str_u64};
use crate::object::Value;
use crate::vm::VmContext;

use super::super::{abi_str, abi_to_val, module_ref, raise_op_error, val_to_abi, vm_ref};

#[cold]

fn stringify_error(ctx: &VmContext, module: Option<&crate::metadata::Module>, err: anyhow::Error) -> ComponentStatus {
    match stringify::thrown(err) {
        Ok(value) => {
            ctx.exec().set_exception(value);
            ComponentStatus::THROWN
        }
        Err(internal) => raise_op_error(ctx, module, internal.into()),
    }
}

pub(super) unsafe extern "C" fn const_str(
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
    let str_idx = super::super::aot_sites::resolve_const_str_idx(ctx, str_idx);
    match const_string::load(ctx, module, str_idx) {
        Some(s) => {
            *out_val = val_to_abi(Value::Str(s));
            ComponentStatus::OK
        }
        None => raise_op_error(ctx, Some(module), const_string::invalid_index(str_idx)),
    }
}

pub(super) unsafe extern "C" fn str_concat(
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
    let av = abi_to_val(a);
    let bv = abi_to_val(b);
    match stringify::concat_strings(ctx.heap(), &av, &bv) {
        Ok(v) => {
            *out_val = val_to_abi(v);
            ComponentStatus::OK
        }
        Err(err) => raise_op_error(ctx, ctx.module().map(|m| &**m), err.into()),
    }
}

pub(super) unsafe extern "C" fn str_add(
    thread: ThreadHandle,
    module: ModuleHandle,
    a: AbiValue,
    b: AbiValue,
    u64_flags: u8,
    out_val: *mut AbiValue,
) -> ComponentStatus {
    let Some(ctx) = (unsafe { vm_ref(thread) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(out_val) = (unsafe { out_val.as_mut() }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let module_opt = unsafe { module_ref(module) }.or_else(|| ctx.module().map(|m| &**m));
    let av = abi_to_val(a);
    let bv = abi_to_val(b);
    let res = match (&av, &bv) {
        (Value::Str(sa), Value::Str(sb)) => Ok(Value::Str(ctx.heap().alloc_str_concat2(sa, sb))),
        (Value::Str(sa), other) => {
            let unsigned = (u64_flags & 2) != 0 && matches!(other, Value::I64(_));
            let m = stringify::needs_module(other).then_some(module_opt).flatten();
            stringify::concat_scalar(ctx, m, *sa, other, unsigned, false).map(Value::Str)
        }
        (other, Value::Str(sb)) => {
            let unsigned = (u64_flags & 1) != 0 && matches!(other, Value::I64(_));
            let m = stringify::needs_module(other).then_some(module_opt).flatten();
            stringify::concat_scalar(ctx, m, *sb, other, unsigned, true).map(Value::Str)
        }
        _ => Err(anyhow::anyhow!("str_add: expected at least one Str operand")),
    };
    match res {
        Ok(v) => {
            *out_val = val_to_abi(v);
            ComponentStatus::OK
        }
        Err(err) => stringify_error(ctx, module_opt, err),
    }
}

pub(super) unsafe extern "C" fn to_str(
    thread: ThreadHandle,
    module: ModuleHandle,
    val: AbiValue,
    u64_src: u8,
    out_val: *mut AbiValue,
) -> ComponentStatus {
    let Some(ctx) = (unsafe { vm_ref(thread) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(out_val) = (unsafe { out_val.as_mut() }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let v = abi_to_val(val);
    let heap = ctx.heap();
    if u64_src != 0 && matches!(v, Value::I64(_)) {
        *out_val = val_to_abi(Value::Str(with_value_str_u64(&v, |t| heap.alloc_str(t))));
        return ComponentStatus::OK;
    }
    let module_opt = unsafe { module_ref(module) }.or_else(|| ctx.module().map(|m| &**m));
    if stringify::needs_module(&v) {
        if let Some(m) = module_opt {
            match stringify::obj_to_gc_str(ctx, m, &v) {
                Ok(s) => {
                    *out_val = val_to_abi(Value::Str(s));
                    return ComponentStatus::OK;
                }
                Err(err) => return stringify_error(ctx, Some(m), err),
            }
        }
    }
    *out_val = val_to_abi(Value::Str(with_value_str(&v, |t| heap.alloc_str(t))));
    ComponentStatus::OK
}

pub(super) unsafe extern "C" fn alloc_str(
    thread: ThreadHandle,
    text: AbiStr,
    out_val: *mut AbiValue,
) -> ComponentStatus {
    let Some(ctx) = (unsafe { vm_ref(thread) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(out_val) = (unsafe { out_val.as_mut() }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(s) = (unsafe { abi_str(text) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    *out_val = val_to_abi(Value::Str(ctx.heap().alloc_str(s)));
    ComponentStatus::OK
}

pub(super) unsafe extern "C" fn str_eq(a: AbiValue, b: AbiValue) -> u8 {
    let av = abi_to_val(a);
    let bv = abi_to_val(b);
    match (&av, &bv) {
        (Value::Str(sa), Value::Str(sb)) => u8::from(sa == sb),
        _ => u8::from(convert::numeric_eq(&av, &bv)),
    }
}
