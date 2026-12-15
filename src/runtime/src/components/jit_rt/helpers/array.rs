//! Array allocation, element access, length — thin adapters over
//! [`crate::exec::ops::object`] (shared with the interpreter): register read/write plus
//! mapping `OpError` to the pending-exception channel ([`super::raise`]).

use crate::object::{ElemType, ElemTypeInfo};
use crate::object::Value;
use crate::components::jit_rt::runtime::frame::JitFrame;
use crate::vm::VmContext;
use super::{raise, vm_ctx_ref};
use crate::exec::ops::scalar::{array_literal_values, reg_ref};

// A missing operand is an internal frame error, not a managed array exception.
macro_rules! checked {
    ($ctx:expr, $operand:expr) => {
        match $operand {
            Ok(value) => value,
            Err(error) => {
                super::record_internal_failure(vm_ctx_ref($ctx), error);
                return 1;
            }
        }
    };
}

/// Generic allocations resolve the element from the current method arguments or receiver.
pub(crate) unsafe extern "C" fn jit_array_new(
    frame: *mut JitFrame, ctx: *const VmContext,
    dst: u32, size: u32, elem_tag: u8,
    // the instruction's interned element-type handle (`ElemType::as_raw`) —
    // non-erased array reflection, no name allocation.
    et: *const ElemTypeInfo,
    tp_index: i32, tp_kind: u8, owner_ptr: *const u8, owner_len: usize,
) -> u8 {
    let element_type = ElemType::from_raw(et);
    let frame = &mut *frame;
    let len = *checked!(ctx, reg_ref(&frame.regs, size));
    checked!(ctx, reg_ref(&frame.regs, dst));
    let element_type = crate::exec::ops::object::array_elem_for_activation(
        vm_ctx_ref(ctx), element_type, frame.method_type_args, || frame.regs.first(),
    );
    let (tp_prim, bound) = match (tp_kind, usize::try_from(tp_index)) {
        (1, Ok(index)) => crate::exec::ops::object::method_type_param_array_args(frame.method_type_args, index),
        (2, Ok(index)) => {
            let owner = (owner_len != 0).then(|| std::str::from_utf8_unchecked(std::slice::from_raw_parts(owner_ptr, owner_len)));
            crate::exec::ops::object::class_type_param_array_args(vm_ctx_ref(ctx), frame.regs.first(), index, owner)
        }
        _ => (None, None),
    };
    let r = crate::exec::ops::object::array_new(
        vm_ctx_ref(ctx), &len, elem_tag, element_type, tp_kind != 0, tp_prim, bound, None::<fn() -> u32>);
    match r {
        Ok(arr) => { frame.regs[dst as usize] = arr; 0 }
        Err(e) => raise(ctx, e),
    }
}

pub(crate) unsafe extern "C" fn jit_array_new_lit(
    frame: *mut JitFrame, ctx: *const VmContext,
    dst: u32, elems_ptr: *const u32, elem_cnt: usize,
    et: *const ElemTypeInfo,
) -> u8 {
    let elems = std::slice::from_raw_parts(elems_ptr, elem_cnt);
    let frame = &mut *frame;
    let regs = &frame.regs;
    let vals = checked!(ctx, array_literal_values(regs, elems));
    checked!(ctx, reg_ref(regs, dst));
    let element_type = crate::exec::ops::object::array_elem_for_activation(
        vm_ctx_ref(ctx), ElemType::from_raw(et), frame.method_type_args, || regs.first(),
    );
    let r = crate::exec::ops::object::array_new_lit(vm_ctx_ref(ctx), vals, element_type, None::<fn() -> u32>);
    match r {
        Ok(arr) => { frame.regs[dst as usize] = arr; 0 }
        Err(e) => raise(ctx, e),
    }
}

/// Packed-array fast path data (`int[]` / `long[]` / `double[]`): writes the element
/// buffer base, length and slot width (4/8). Anything else — non-packed backing,
/// stack array, non-array, null — writes width 0 = "no fast path", and the inline
/// code falls back to `jit_array_get` / `jit_array_set`, which raise the same
/// exception the interpreter does. **Never throws**; used both by the loop-invariant
/// hoist (once in the entry block) and per access. GC-safe: arrays are fixed-length
/// and the collector is non-moving, so the buffer stays put for the frame.
pub(crate) unsafe extern "C" fn jit_array_data_opt(
    frame: *mut JitFrame, _ctx: *const VmContext,
    arr: u32, out_ptr: *mut *const Value, out_len: *mut i64, out_width: *mut i64,
) {
    let regs = &(*frame).regs;
    let (ptr, len, width) = crate::object::packed_array_data(regs.get(arr as usize).unwrap_or(&Value::Null));
    *out_ptr = ptr as *const Value;
    *out_len = len;
    *out_width = width;
}

/// Reference-read fast path data (REF / MIXED arrays, object model R3): writes the element
/// buffer base, length and stride (8 = REF words, 16 = MIXED cells, tag word first). Anything
/// else — packed / struct / frozen / stack arrays, non-array, null — writes stride 0 = "no fast
/// path" and the inline code calls `jit_array_get`. **Never throws** (hoist + per access).
pub(crate) unsafe extern "C" fn jit_array_ref_data_opt(
    frame: *mut JitFrame, _ctx: *const VmContext,
    arr: u32, out_ptr: *mut *const u8, out_len: *mut i64, out_stride: *mut i64,
) {
    let regs = &(*frame).regs;
    let (ptr, len, stride) = crate::object::reference_array_data(regs.get(arr as usize).unwrap_or(&Value::Null));
    *out_ptr = ptr;
    *out_len = len;
    *out_stride = stride;
}

pub(crate) unsafe extern "C" fn jit_array_get(
    frame: *mut JitFrame, ctx: *const VmContext,
    dst: u32, arr: u32, idx: u32, erased: u8,
) -> u8 {
    let regs = &(*frame).regs;
    let a = *checked!(ctx, reg_ref(regs, arr));
    let i = *checked!(ctx, reg_ref(regs, idx));
    checked!(ctx, reg_ref(regs, dst));
    // A value-struct element becomes a `StructRefHeap` handle in the transient arena,
    // stamped with this frame's (lazily assigned) id.
    match crate::exec::ops::object::array_get(vm_ctx_ref(ctx), &a, &i, erased != 0, || super::struct_ops::frame_id_of(frame, ctx)) {
        Ok(v) => { (&mut (*frame).regs)[dst as usize] = v; 0 }
        Err(e) => raise(ctx, e),
    }
}

/// `ArraySet` helper (write barrier inside objops).
pub(crate) unsafe extern "C" fn jit_array_set(
    frame: *mut JitFrame, ctx: *const VmContext,
    arr: u32, idx: u32, val: u32,
) -> u8 {
    let regs = &(*frame).regs;
    let v = checked!(ctx, reg_ref(regs, val));
    let a = checked!(ctx, reg_ref(regs, arr));
    let i = checked!(ctx, reg_ref(regs, idx));
    match crate::exec::ops::object::array_set(vm_ctx_ref(ctx), a, i, v) {
        Ok(()) => 0,
        Err(e) => raise(ctx, e),
    }
}

pub(crate) unsafe extern "C" fn jit_array_len(
    frame: *mut JitFrame, ctx: *const VmContext,
    dst: u32, arr: u32,
) -> u8 {
    let frame = &mut *frame;
    let a = *checked!(ctx, reg_ref(&frame.regs, arr));
    checked!(ctx, reg_ref(&frame.regs, dst));
    match crate::exec::ops::object::array_len(vm_ctx_ref(ctx), &a) {
        Ok(n) => { frame.regs[dst as usize] = Value::I64(n); 0 }
        Err(e) => raise(ctx, e),
    }
}

#[cfg(test)]
#[path = "array_tests.rs"]
mod array_tests;
