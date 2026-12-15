//! Core implementation of [`z42_abi::services::ArrayService`].

use core::ffi::c_void;

use z42_abi::component::{ApiHeader, ComponentInterface, ComponentStatus};
use z42_abi::services::ArrayService;
use z42_abi::types::{AbiValue, ModuleHandle, ThreadHandle};

use crate::object::{ElemType, ElemTypeInfo, Value};

use super::{abi_to_val, module_ref, raise_op_error, val_to_abi, vm_ref};

unsafe extern "C" fn array_new(
    thread: ThreadHandle,
    module: ModuleHandle,
    elem_tag: u8,
    array_type_raw: *const c_void,
    len: i64,
    out_val: *mut AbiValue,
) -> ComponentStatus {
    let Some(ctx) = (unsafe { vm_ref(thread) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(out_val) = (unsafe { out_val.as_mut() }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let elem_type = unsafe { ElemType::from_raw(array_type_raw.cast::<ElemTypeInfo>()) };
    let len_val = Value::I64(len);
    match crate::exec::ops::object::array_new(
        ctx,
        &len_val,
        elem_tag,
        elem_type,
        false,
        None,
        None,
        None::<fn() -> u32>,
    ) {
        Ok(arr) => {
            *out_val = val_to_abi(arr);
            ComponentStatus::OK
        }
        Err(err) => raise_op_error(ctx, unsafe { module_ref(module) }, err),
    }
}

unsafe extern "C" fn array_new_lit(
    thread: ThreadHandle,
    module: ModuleHandle,
    array_type_raw: *const c_void,
    elems_ptr: *const AbiValue,
    elems_len: usize,
    out_val: *mut AbiValue,
) -> ComponentStatus {
    let Some(ctx) = (unsafe { vm_ref(thread) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(out_val) = (unsafe { out_val.as_mut() }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let elems: &[Value] = if elems_len == 0 {
        &[]
    } else if elems_ptr.is_null() {
        return ComponentStatus::INVALID_ARGUMENT;
    } else {
        unsafe { core::slice::from_raw_parts(elems_ptr.cast::<Value>(), elems_len) }
    };
    let elem_type = unsafe { ElemType::from_raw(array_type_raw.cast::<ElemTypeInfo>()) };
    match crate::exec::ops::object::array_new_lit(
        ctx,
        elems.iter().copied(),
        elem_type,
        None::<fn() -> u32>,
    ) {
        Ok(arr) => {
            *out_val = val_to_abi(arr);
            ComponentStatus::OK
        }
        Err(err) => raise_op_error(ctx, unsafe { module_ref(module) }, err),
    }
}

unsafe extern "C" fn array_get(
    thread: ThreadHandle,
    module: ModuleHandle,
    arr: AbiValue,
    idx: i64,
    erased: u8,
    out_val: *mut AbiValue,
) -> ComponentStatus {
    let Some(ctx) = (unsafe { vm_ref(thread) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(out_val) = (unsafe { out_val.as_mut() }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let arr_val = abi_to_val(arr);
    let idx_val = Value::I64(idx);
    match crate::exec::ops::object::array_get(
        ctx,
        &arr_val,
        &idx_val,
        erased != 0,
        || ctx.exec().next_frame_id(),
    ) {
        Ok(v) => {
            *out_val = val_to_abi(v);
            ComponentStatus::OK
        }
        Err(err) => raise_op_error(ctx, unsafe { module_ref(module) }, err),
    }
}

unsafe extern "C" fn array_set(
    thread: ThreadHandle,
    module: ModuleHandle,
    arr: AbiValue,
    idx: i64,
    val: AbiValue,
) -> ComponentStatus {
    let Some(ctx) = (unsafe { vm_ref(thread) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let arr_val = abi_to_val(arr);
    let idx_val = Value::I64(idx);
    let val = abi_to_val(val);
    match crate::exec::ops::object::array_set(ctx, &arr_val, &idx_val, &val) {
        Ok(()) => ComponentStatus::OK,
        Err(err) => raise_op_error(ctx, unsafe { module_ref(module) }, err),
    }
}

unsafe extern "C" fn array_len(
    thread: ThreadHandle,
    arr: AbiValue,
    out_len: *mut i64,
) -> ComponentStatus {
    let Some(ctx) = (unsafe { vm_ref(thread) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(out_len) = (unsafe { out_len.as_mut() }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let arr_val = abi_to_val(arr);
    match crate::exec::ops::object::array_len(ctx, &arr_val) {
        Ok(n) => {
            *out_len = n;
            ComponentStatus::OK
        }
        Err(err) => raise_op_error(ctx, None, err),
    }
}

unsafe extern "C" fn array_data_ptr(
    _thread: ThreadHandle,
    arr: AbiValue,
    want_ref: u8,
    out_ptr: *mut *mut u8,
    out_len: *mut usize,
) -> ComponentStatus {
    let Some(out_ptr) = (unsafe { out_ptr.as_mut() }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(out_len) = (unsafe { out_len.as_mut() }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let arr_val = abi_to_val(arr);
    let (ptr, len, stride) = if want_ref != 0 {
        crate::object::reference_array_data(&arr_val)
    } else {
        crate::object::packed_array_data(&arr_val)
    };
    if stride == 0 {
        *out_ptr = core::ptr::null_mut();
        *out_len = 0;
        return ComponentStatus::UNAVAILABLE;
    }
    *out_ptr = ptr.cast_mut();
    *out_len = len as usize;
    ComponentStatus::OK
}

pub(super) static SERVICE: ArrayService = ArrayService {
    header: ApiHeader::of::<ArrayService>(ArrayService::VERSION),
    array_new,
    array_new_lit,
    array_get,
    array_set,
    array_len,
    array_data_ptr,
};
