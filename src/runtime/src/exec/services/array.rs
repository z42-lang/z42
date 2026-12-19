//! Core implementation of [`z42_rs::engine::services::ArrayService`].

use core::ffi::c_void;

use z42_abi::component::{ApiHeader, ComponentInterface, ComponentStatus};
use z42_rs::engine::layout::NativeFrame;
use z42_rs::engine::services::ArrayService;
use z42_abi::types::{AbiOpaqueSpan, AbiStr, AbiValue, ThreadHandle};

use crate::exec::ops::object as objops;
use crate::object::{ElemType, ElemTypeInfo, Value};

use super::{
    abi_str, abi_to_val, active_module, lazy_frame_id, native_regs, native_regs_mut, opaque_mta,
    raise_op_error, record_internal_error, reg_ref, val_to_abi, vm_ref,
};

fn array_literal_values<'a>(
    regs: &'a [Value],
    elems: &'a [u32],
) -> anyhow::Result<impl ExactSizeIterator<Item = Value> + 'a> {
    for &r in elems {
        let value = reg_ref(regs, r)?;
        debug_assert!(
            !matches!(value, Value::StackObject { .. } | Value::StackArray { .. }),
            "stack-alloc handle stored into an array literal — escape analysis unsound"
        );
    }
    Ok(elems.iter().map(|&r| regs[r as usize]))
}

#[allow(clippy::too_many_arguments)]
unsafe extern "C" fn array_new(
    thread: ThreadHandle,
    size_val: AbiValue,
    elem_tag: u8,
    stack_alloc: u8,
    frame_id_ptr: *mut u32,
    elem_type_raw: *const c_void,
    tp_index: i32,
    tp_kind: u8,
    owner: AbiStr,
    mta: AbiOpaqueSpan,
    recv0: *const AbiValue,
    out_val: *mut AbiValue,
) -> ComponentStatus {
    let Some(ctx) = (unsafe { vm_ref(thread) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(out_val) = (unsafe { out_val.as_mut() }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let raw_et = if elem_type_raw.is_null() {
        ElemType::empty()
    } else {
        unsafe { ElemType::from_raw(elem_type_raw.cast::<ElemTypeInfo>()) }
    };
    let mta_slice = unsafe { opaque_mta(mta) };
    let recv_ref = unsafe { recv0.cast::<Value>().as_ref() };
    let element_type = objops::array_elem_for_activation(ctx, raw_et, mta_slice, || recv_ref);
    let (tp_prim, bound) = match (tp_kind, usize::try_from(tp_index)) {
        (1, Ok(index)) => objops::method_type_param_array_args(mta_slice, index),
        (2, Ok(index)) => {
            let owner_opt = unsafe { abi_str(owner) }.filter(|s| !s.is_empty());
            objops::class_type_param_array_args(ctx, recv_ref, index, owner_opt)
        }
        _ => (None, None),
    };
    let len = abi_to_val(size_val);
    let stack_frame = (stack_alloc != 0 && crate::exec::stack_alloc::stack_alloc_enabled(ctx))
        .then(|| move || unsafe { lazy_frame_id(ctx, frame_id_ptr) });
    match objops::array_new(
        ctx,
        &len,
        elem_tag,
        element_type,
        tp_kind != 0,
        tp_prim,
        bound,
        stack_frame,
    ) {
        Ok(arr) => {
            *out_val = val_to_abi(arr);
            ComponentStatus::OK
        }
        Err(err) => raise_op_error(ctx, ctx.module().map(|m| &**m), err),
    }
}

#[allow(clippy::too_many_arguments)]
unsafe extern "C" fn array_new_lit(
    thread: ThreadHandle,
    regs_ptr: *const AbiValue,
    regs_len: usize,
    elems_ptr: *const u32,
    elems_len: usize,
    stack_alloc: u8,
    frame_id_ptr: *mut u32,
    elem_type_raw: *const c_void,
    mta: AbiOpaqueSpan,
    recv0: *const AbiValue,
    out_val: *mut AbiValue,
) -> ComponentStatus {
    let Some(ctx) = (unsafe { vm_ref(thread) }) else {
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
    let elems: &[u32] = if elems_ptr.is_null() || elems_len == 0 {
        &[]
    } else {
        unsafe { core::slice::from_raw_parts(elems_ptr, elems_len) }
    };
    let vals = match array_literal_values(regs, elems) {
        Ok(v) => v,
        Err(err) => return record_internal_error(ctx, err),
    };
    let raw_et = if elem_type_raw.is_null() {
        ElemType::empty()
    } else {
        unsafe { ElemType::from_raw(elem_type_raw.cast::<ElemTypeInfo>()) }
    };
    let mta_slice = unsafe { opaque_mta(mta) };
    let recv_ref = unsafe { recv0.cast::<Value>().as_ref() };
    let element_type = objops::array_elem_for_activation(ctx, raw_et, mta_slice, || recv_ref);
    let stack_frame = (stack_alloc != 0 && crate::exec::stack_alloc::stack_alloc_enabled(ctx))
        .then(|| move || unsafe { lazy_frame_id(ctx, frame_id_ptr) });
    match objops::array_new_lit(ctx, vals, element_type, stack_frame) {
        Ok(arr) => {
            *out_val = val_to_abi(arr);
            ComponentStatus::OK
        }
        Err(err) => raise_op_error(ctx, ctx.module().map(|m| &**m), err),
    }
}

unsafe extern "C" fn array_get(
    thread: ThreadHandle,
    arr: AbiValue,
    idx: AbiValue,
    erased: u8,
    frame_id_ptr: *mut u32,
    out_val: *mut AbiValue,
) -> ComponentStatus {
    let Some(ctx) = (unsafe { vm_ref(thread) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(out_val) = (unsafe { out_val.as_mut() }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let arr_val = abi_to_val(arr);
    let idx_val = abi_to_val(idx);
    match objops::array_get(ctx, &arr_val, &idx_val, erased != 0, || {
        unsafe { lazy_frame_id(ctx, frame_id_ptr) }
    }) {
        Ok(v) => {
            *out_val = val_to_abi(v);
            ComponentStatus::OK
        }
        Err(err) => raise_op_error(ctx, ctx.module().map(|m| &**m), err),
    }
}

unsafe extern "C" fn array_set(
    thread: ThreadHandle,
    arr: AbiValue,
    idx: AbiValue,
    val: AbiValue,
) -> ComponentStatus {
    let Some(ctx) = (unsafe { vm_ref(thread) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let arr_val = abi_to_val(arr);
    let idx_val = abi_to_val(idx);
    let val_v = abi_to_val(val);
    match objops::array_set(ctx, &arr_val, &idx_val, &val_v) {
        Ok(()) => ComponentStatus::OK,
        Err(err) => raise_op_error(ctx, ctx.module().map(|m| &**m), err),
    }
}

unsafe extern "C" fn array_get_frame(
    frame: *mut NativeFrame,
    thread: ThreadHandle,
    dst: u32,
    arr: u32,
    idx: u32,
    erased: u8,
) -> u8 {
    let Some(ctx) = (unsafe { vm_ref(thread) }) else {
        return 4;
    };
    let regs = unsafe { native_regs(frame) };
    let (Some(a), Some(i)) = (regs.get(arr as usize), regs.get(idx as usize)) else {
        let missing = if regs.get(arr as usize).is_none() { arr } else { idx };
        let _ = record_internal_error(ctx, anyhow::anyhow!("undefined register %{missing}"));
        return 4;
    };
    if regs.get(dst as usize).is_none() {
        let _ = record_internal_error(ctx, anyhow::anyhow!("undefined register %{dst}"));
        return 4;
    }
    match objops::array_get(ctx, a, i, erased != 0, || unsafe {
        lazy_frame_id(ctx, &mut (*frame).frame_id)
    }) {
        Ok(v) => {
            unsafe { native_regs_mut(frame)[dst as usize] = v };
            0
        }
        Err(err) => super::status_to_frame_rc(raise_op_error(ctx, active_module(ctx), err)),
    }
}

unsafe extern "C" fn array_set_frame(
    frame: *mut NativeFrame,
    thread: ThreadHandle,
    arr: u32,
    idx: u32,
    val: u32,
) -> u8 {
    let Some(ctx) = (unsafe { vm_ref(thread) }) else {
        return 4;
    };
    let regs = unsafe { native_regs(frame) };
    let (Some(a), Some(i), Some(v)) = (
        regs.get(arr as usize),
        regs.get(idx as usize),
        regs.get(val as usize),
    ) else {
        let missing = if regs.get(arr as usize).is_none() {
            arr
        } else if regs.get(idx as usize).is_none() {
            idx
        } else {
            val
        };
        let _ = record_internal_error(ctx, anyhow::anyhow!("undefined register %{missing}"));
        return 4;
    };
    match objops::array_set(ctx, a, i, v) {
        Ok(()) => 0,
        Err(err) => super::status_to_frame_rc(raise_op_error(ctx, active_module(ctx), err)),
    }
}

#[allow(clippy::too_many_arguments)]
unsafe extern "C" fn array_new_frame(
    frame: *mut NativeFrame,
    thread: ThreadHandle,
    dst: u32,
    size: u32,
    elem_tag: u8,
    elem_type_raw: *const c_void,
    tp_index: i32,
    tp_kind: u8,
    owner_ptr: *const u8,
    owner_len: usize,
) -> u8 {
    let Some(ctx) = (unsafe { vm_ref(thread) }) else {
        return 4;
    };
    let regs = unsafe { native_regs(frame) };
    let Some(len) = regs.get(size as usize) else {
        let _ = record_internal_error(ctx, anyhow::anyhow!("undefined register %{size}"));
        return 4;
    };
    if regs.get(dst as usize).is_none() {
        let _ = record_internal_error(ctx, anyhow::anyhow!("undefined register %{dst}"));
        return 4;
    }
    let raw_et = if elem_type_raw.is_null() {
        ElemType::empty()
    } else {
        unsafe { ElemType::from_raw(elem_type_raw.cast::<ElemTypeInfo>()) }
    };
    let mta_slice = unsafe { opaque_mta((*frame).method_type_args) };
    let recv_ref = regs.first();
    let element_type = objops::array_elem_for_activation(ctx, raw_et, mta_slice, || recv_ref);
    let (tp_prim, bound) = match (tp_kind, usize::try_from(tp_index)) {
        (1, Ok(index)) => objops::method_type_param_array_args(mta_slice, index),
        (2, Ok(index)) => {
            let owner = unsafe { super::baked_str(owner_ptr, owner_len) };
            let owner_opt = (!owner.is_empty()).then_some(owner);
            objops::class_type_param_array_args(ctx, recv_ref, index, owner_opt)
        }
        _ => (None, None),
    };
    match objops::array_new(
        ctx,
        len,
        elem_tag,
        element_type,
        tp_kind != 0,
        tp_prim,
        bound,
        None::<fn() -> u32>,
    ) {
        Ok(arr) => {
            unsafe { native_regs_mut(frame)[dst as usize] = arr };
            0
        }
        Err(err) => super::status_to_frame_rc(raise_op_error(ctx, active_module(ctx), err)),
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
    match objops::array_len(ctx, &arr_val) {
        Ok(n) => {
            *out_len = n;
            ComponentStatus::OK
        }
        Err(err) => raise_op_error(ctx, ctx.module().map(|m| &**m), err),
    }
}

unsafe extern "C" fn packed_data_frame(
    frame: *mut NativeFrame,
    _thread: ThreadHandle,
    arr: u32,
    out_ptr: *mut *const u8,
    out_len: *mut i64,
    out_width: *mut i64,
) {
    let regs = unsafe { native_regs(frame) };
    let arr_val = regs.get(arr as usize).unwrap_or(&Value::Null);
    let (ptr, len, width) = crate::object::packed_array_data(arr_val);
    if let Some(p) = unsafe { out_ptr.as_mut() } {
        *p = ptr;
    }
    if let Some(l) = unsafe { out_len.as_mut() } {
        *l = len;
    }
    if let Some(w) = unsafe { out_width.as_mut() } {
        *w = width;
    }
}

unsafe extern "C" fn ref_data_frame(
    frame: *mut NativeFrame,
    _thread: ThreadHandle,
    arr: u32,
    out_ptr: *mut *const u8,
    out_len: *mut i64,
    out_stride: *mut i64,
) {
    let regs = unsafe { native_regs(frame) };
    let arr_val = regs.get(arr as usize).unwrap_or(&Value::Null);
    let (ptr, len, stride) = crate::object::reference_array_data(arr_val);
    if let Some(p) = unsafe { out_ptr.as_mut() } {
        *p = ptr;
    }
    if let Some(l) = unsafe { out_len.as_mut() } {
        *l = len;
    }
    if let Some(s) = unsafe { out_stride.as_mut() } {
        *s = stride;
    }
}

pub(super) static SERVICE: ArrayService = ArrayService {
    header: ApiHeader::of::<ArrayService>(ArrayService::VERSION),
    array_new,
    array_new_lit,
    array_get,
    array_set,
    array_get_frame,
    array_set_frame,
    array_new_frame,
    array_len,
    packed_data_frame,
    ref_data_frame,
};
