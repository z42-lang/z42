//! Core implementation of [`z42_rs::engine::services::ArrayService`].

use core::ffi::c_void;

use z42_abi::component::{ApiHeader, ComponentInterface, ComponentStatus};
use z42_rs::engine::layout::NativeFrame;
use z42_rs::engine::services::ArrayService;
use z42_abi::types::{AbiValue, ThreadHandle};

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

unsafe extern "C" fn array_new(
    thread: ThreadHandle,
    req: *const z42_rs::engine::services::AbiArrayNewReq,
    out_val: *mut AbiValue,
) -> ComponentStatus {
    let Some(ctx) = (unsafe { vm_ref(thread) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(req) = (unsafe { req.as_ref() }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(out_val) = (unsafe { out_val.as_mut() }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let z42_rs::engine::services::AbiArrayNewReq {
        size_val,
        elem_tag,
        stack_alloc,
        tp_kind,
        _pad: _,
        tp_index,
        frame_id_ptr,
        elem_type_raw,
        owner,
        mta,
        recv0,
    } = *req;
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

unsafe extern "C" fn array_new_lit(
    thread: ThreadHandle,
    req: *const z42_rs::engine::services::AbiArrayNewLitReq,
    out_val: *mut AbiValue,
) -> ComponentStatus {
    let Some(ctx) = (unsafe { vm_ref(thread) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(req) = (unsafe { req.as_ref() }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(out_val) = (unsafe { out_val.as_mut() }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let z42_rs::engine::services::AbiArrayNewLitReq {
        regs_ptr,
        regs_len,
        elems_ptr,
        elems_len,
        stack_alloc,
        _pad: _,
        frame_id_ptr,
        elem_type_raw,
        mta,
        recv0,
    } = *req;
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

#[cold]
unsafe fn resolve_zeroed_array_desc(
    ctx: &crate::vm::VmContext,
    elem_type_raw: *const c_void,
    elem_tag: u8,
) -> Option<&'static crate::object::ArrayDesc> {
    use crate::object::{default_value_for_tag, ArrayMode, ElemKind};
    if elem_type_raw.is_null() {
        return None;
    }
    let raw_et = unsafe { ElemType::from_raw(elem_type_raw.cast::<ElemTypeInfo>()) };
    if raw_et.has_type_param_markers() {
        return None;
    }
    let kind = match crate::exec::ops::object::array::elem_mode(ctx, raw_et, false) {
        crate::exec::ops::object::array::ElemMode::Kind(k) => k,
        crate::exec::ops::object::array::ElemMode::Struct(_) => return None,
    };
    let fill = default_value_for_tag(elem_tag);
    let zero = match (kind, &fill) {
        (ElemKind::Bytes | ElemKind::I32 | ElemKind::I64, Value::I64(0)) => true,
        (ElemKind::Chars, Value::Char('\0')) => true,
        (ElemKind::Bool, Value::Bool(false)) => true,
        (ElemKind::F64, Value::F64(f)) => f.to_bits() == 0,
        (ElemKind::Ref | ElemKind::Mixed, Value::Null) => true,
        _ => false,
    };
    if !zero {
        return None;
    }
    Some(raw_et.array_desc(ArrayMode::of_kind(kind), 0))
}

unsafe extern "C" fn array_new_zeroed_fast(
    thread: ThreadHandle,
    len: i64,
    elem_type_raw: *const c_void,
    elem_tag: u8,
    desc_cache: *const c_void,
    out_val: *mut AbiValue,
) -> u8 {
    use std::sync::atomic::{AtomicPtr, Ordering};
    if len < 0 {
        return 1;
    }
    let Some(ctx) = (unsafe { vm_ref(thread) }) else {
        return 1;
    };
    let Some(slot) = (unsafe {
        desc_cache
            .cast::<AtomicPtr<crate::object::ArrayDesc>>()
            .as_ref()
    }) else {
        return 1;
    };
    let mut desc_ptr = slot.load(Ordering::Acquire);
    if desc_ptr.is_null() {
        let Some(desc) = (unsafe { resolve_zeroed_array_desc(ctx, elem_type_raw, elem_tag) }) else {
            return 1;
        };
        desc_ptr = (desc as *const crate::object::ArrayDesc).cast_mut();
        slot.store(desc_ptr, Ordering::Release);
    }
    // SAFETY: `desc_ptr` points to a `'static` `ArrayDesc` interned by `ElemType::array_desc`.
    let desc = unsafe { &*desc_ptr };
    let arr = if let Some(arr_ref) = ctx.heap().alloc_array_tlab_fast(desc, len as usize) {
        Value::Array(arr_ref)
    } else {
        let slow = ctx
            .heap()
            .alloc_array_with_zero_from(desc, len as usize, None, 0, &mut |_| {});
        if matches!(slow, Value::Null) {
            return 1;
        }
        slow
    };
    let Some(out_val) = (unsafe { out_val.as_mut() }) else {
        return 1;
    };
    *out_val = val_to_abi(arr);
    0
}

unsafe extern "C" fn str_from_utf8_fast(
    thread: ThreadHandle,
    arr_payload: u64,
    offset: i64,
    count: i64,
    out_val: *mut AbiValue,
) -> u8 {
    const STACK_LIMIT: usize = 256;
    if offset < 0 || count < 0 {
        return 1;
    }
    let Some(ctx) = (unsafe { vm_ref(thread) }) else {
        return 1;
    };
    let arr_val = AbiValue {
        tag: z42_abi::types::value_tag::ARRAY,
        _pad: [0; 7],
        payload: arr_payload,
    };
    let Value::Array(arr_ref) = abi_to_val(arr_val) else {
        return 1;
    };
    let src = arr_ref.borrow();
    if src.mode() != crate::object::ArrayMode::Bytes {
        return 1;
    }
    let (Ok(start), Ok(len)) = (usize::try_from(offset), usize::try_from(count)) else {
        return 1;
    };
    let Some(end) = start.checked_add(len) else {
        return 1;
    };
    if end > src.len() {
        return 1;
    }
    let s = if len == 0 {
        unsafe { ctx.heap().alloc_str_tlab_fast(b"", true) }
            .unwrap_or_else(|| ctx.heap().alloc_str_known_ascii("", true))
    } else if len <= STACK_LIMIT {
        let mut stack = std::mem::MaybeUninit::<[u8; STACK_LIMIT]>::uninit();
        // SAFETY: `copy_byte_range` initializes all `len` bytes of `slice` before we read it.
        let slice = unsafe { std::slice::from_raw_parts_mut(stack.as_mut_ptr().cast::<u8>(), len) };
        if !src.copy_byte_range(start, slice) {
            return 1;
        }
        let is_ascii = slice.is_ascii();
        if !is_ascii && std::str::from_utf8(slice).is_err() {
            return 1;
        }
        // SAFETY: validated above (ASCII is valid UTF-8, non-ASCII passed `from_utf8`).
        if let Some(fast) = unsafe { ctx.heap().alloc_str_tlab_fast(slice, is_ascii) } {
            fast
        } else {
            let text = unsafe { std::str::from_utf8_unchecked(slice) };
            ctx.heap().alloc_str_known_ascii(text, is_ascii)
        }
    } else {
        let Some(bytes) = src.byte_range(start, len) else {
            return 1;
        };
        let is_ascii = bytes.is_ascii();
        if !is_ascii && std::str::from_utf8(&bytes).is_err() {
            return 1;
        }
        // SAFETY: validated above.
        if let Some(fast) = unsafe { ctx.heap().alloc_str_tlab_fast(&bytes, is_ascii) } {
            fast
        } else {
            let text = unsafe { std::str::from_utf8_unchecked(&bytes) };
            ctx.heap().alloc_str_known_ascii(text, is_ascii)
        }
    };
    let Some(out_val) = (unsafe { out_val.as_mut() }) else {
        return 1;
    };
    *out_val = val_to_abi(Value::Str(s));
    0
}

unsafe extern "C" fn array_set_ref_fast(
    thread: ThreadHandle,
    arr_payload: u64,
    idx: usize,
    val: AbiValue,
) -> u8 {
    let Some(ctx) = (unsafe { vm_ref(thread) }) else {
        return 1;
    };
    let arr_val = AbiValue {
        tag: z42_abi::types::value_tag::ARRAY,
        _pad: [0; 7],
        payload: arr_payload,
    };
    let Value::Array(arr_ref) = abi_to_val(arr_val) else {
        return 1;
    };
    {
        let a = arr_ref.borrow();
        if a.mode() != crate::object::ArrayMode::Ref || idx >= a.len() {
            return 1;
        }
    }
    let v = abi_to_val(val);
    crate::object::store_array_element(ctx.heap(), &arr_ref, idx, &v);
    0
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
    array_new_zeroed_fast,
    str_from_utf8_fast,
    array_len,
    array_set_ref_fast,
    packed_data_frame,
    ref_data_frame,
};
