//! Object type tests, casts, conversions, static fields, and generic `default(T)` / `typeof(T)` helpers.

use core::ffi::c_void;

use z42_abi::component::ComponentStatus;
use z42_abi::types::{AbiOpaqueSpan, AbiStr, AbiValue, ThreadHandle};
use z42_rs::engine::layout::{NativeFrame, VmLayout};
use z42_rs::engine::services::TypeOpKind;

use crate::engine::NativeEngineRuntime;
use crate::frame::{frame_recv0, frame_regs, frame_regs_mut};
use crate::ic::JitTypeCheckIc;

use super::{reg_ref, report_internal};

pub unsafe extern "C" fn jit_typeof<R: NativeEngineRuntime>(
    frame: *mut NativeFrame,
    ctx: ThreadHandle,
    dst: u32,
    type_name_ptr: *const u8,
    type_name_len: usize,
    type_args_ptr: *const c_void,
    type_args_count: usize,
) {
    let rt = unsafe { R::from_thread(ctx) };
    let mut out = AbiValue::NULL;
    let _ = unsafe {
        (rt.services().object.type_op)(
            ctx,
            rt.module(),
            TypeOpKind::Typeof,
            core::ptr::null(),
            AbiValue::NULL,
            AbiValue::NULL,
            AbiStr {
                ptr: type_name_ptr,
                len: type_name_len,
            },
            AbiOpaqueSpan {
                ptr: type_args_ptr,
                len: type_args_count,
            },
            (*frame).method_type_args,
            frame_recv0(frame),
            core::ptr::null_mut(),
            0,
            &mut out,
        )
    };
    unsafe { frame_regs_mut(frame)[dst as usize] = out };
}

pub unsafe extern "C" fn jit_default_of<R: NativeEngineRuntime>(
    frame: *mut NativeFrame,
    ctx: ThreadHandle,
    dst: u32,
    param_index: u32,
) -> u8 {
    let rt = unsafe { R::from_thread(ctx) };
    let mut out = AbiValue::NULL;
    let st = unsafe {
        (rt.services().object.type_op)(
            ctx,
            rt.module(),
            TypeOpKind::DefaultOf,
            core::ptr::null(),
            AbiValue::NULL,
            AbiValue::NULL,
            AbiStr::EMPTY,
            AbiOpaqueSpan::EMPTY,
            (*frame).method_type_args,
            frame_recv0(frame),
            core::ptr::null_mut(),
            param_index,
            &mut out,
        )
    };
    if st == ComponentStatus::OK {
        unsafe { frame_regs_mut(frame)[dst as usize] = out };
        0
    } else {
        1
    }
}

pub unsafe extern "C" fn jit_method_type_arg<R: NativeEngineRuntime>(
    frame: *mut NativeFrame,
    ctx: ThreadHandle,
    dst: u32,
    param_index: u32,
) {
    let rt = unsafe { R::from_thread(ctx) };
    let mut out = AbiValue::NULL;
    let _ = unsafe {
        (rt.services().object.type_op)(
            ctx,
            rt.module(),
            TypeOpKind::MethodTypeArg,
            core::ptr::null(),
            AbiValue::NULL,
            AbiValue::NULL,
            AbiStr::EMPTY,
            AbiOpaqueSpan::EMPTY,
            (*frame).method_type_args,
            core::ptr::null(),
            core::ptr::null_mut(),
            param_index,
            &mut out,
        )
    };
    unsafe { frame_regs_mut(frame)[dst as usize] = out };
}

pub unsafe extern "C" fn jit_load_method_witness<R: NativeEngineRuntime>(
    frame: *mut NativeFrame,
    ctx: ThreadHandle,
    dst: u32,
    slot: u32,
) -> u8 {
    let rt = unsafe { R::from_thread(ctx) };
    let mut out = AbiValue::NULL;
    let st = unsafe {
        (rt.services().object.type_op)(
            ctx,
            rt.module(),
            TypeOpKind::LoadMethodWitness,
            core::ptr::null(),
            AbiValue::NULL,
            AbiValue::NULL,
            AbiStr::EMPTY,
            AbiOpaqueSpan::EMPTY,
            (*frame).method_type_args,
            core::ptr::null(),
            core::ptr::null_mut(),
            slot,
            &mut out,
        )
    };
    if st == ComponentStatus::OK {
        unsafe { frame_regs_mut(frame)[dst as usize] = out };
        0
    } else {
        1
    }
}

pub unsafe extern "C" fn jit_method_default<R: NativeEngineRuntime>(
    frame: *mut NativeFrame,
    ctx: ThreadHandle,
    dst: u32,
    param_index: u32,
) {
    let rt = unsafe { R::from_thread(ctx) };
    let mut out = AbiValue::NULL;
    let _ = unsafe {
        (rt.services().object.type_op)(
            ctx,
            rt.module(),
            TypeOpKind::MethodDefault,
            core::ptr::null(),
            AbiValue::NULL,
            AbiValue::NULL,
            AbiStr::EMPTY,
            AbiOpaqueSpan::EMPTY,
            (*frame).method_type_args,
            core::ptr::null(),
            core::ptr::null_mut(),
            param_index,
            &mut out,
        )
    };
    unsafe { frame_regs_mut(frame)[dst as usize] = out };
}

pub unsafe extern "C" fn jit_convert<R: NativeEngineRuntime>(
    frame: *mut NativeFrame,
    ctx: ThreadHandle,
    dst: u32,
    src: u32,
    to_tag: u32,
) -> u8 {
    let rt = unsafe { R::from_thread(ctx) };
    let svc = rt.services();
    let regs = unsafe { frame_regs(frame) };
    let val = match reg_ref(regs, src) {
        Ok(v) => v,
        Err(msg) => return unsafe { report_internal(svc, ctx, &msg) },
    };
    let mut out = AbiValue::NULL;
    let st = unsafe {
        (svc.object.type_op)(
            ctx,
            rt.module(),
            TypeOpKind::ConvertFallback,
            core::ptr::null(),
            val,
            AbiValue::NULL,
            AbiStr::EMPTY,
            AbiOpaqueSpan::EMPTY,
            AbiOpaqueSpan::EMPTY,
            core::ptr::null(),
            core::ptr::null_mut(),
            to_tag,
            &mut out,
        )
    };
    if st == ComponentStatus::OK {
        unsafe { frame_regs_mut(frame)[dst as usize] = out };
        0
    } else {
        1
    }
}

pub unsafe extern "C" fn jit_is_instance<R: NativeEngineRuntime>(
    frame: *mut NativeFrame,
    ctx: ThreadHandle,
    dst: u32,
    obj: u32,
    cls_ptr: *const u8,
    cls_len: usize,
    key: *const c_void,
) {
    let rt = unsafe { R::from_thread(ctx) };
    let val = unsafe { frame_regs(frame) }[obj as usize];
    let mut out = AbiValue::from_bool(false);
    let _ = unsafe {
        (rt.services().object.type_op)(
            ctx,
            rt.module(),
            TypeOpKind::IsInstance,
            key,
            val,
            AbiValue::NULL,
            AbiStr {
                ptr: cls_ptr,
                len: cls_len,
            },
            AbiOpaqueSpan::EMPTY,
            (*frame).method_type_args,
            frame_recv0(frame),
            core::ptr::null_mut(),
            0,
            &mut out,
        )
    };
    unsafe { frame_regs_mut(frame)[dst as usize] = out };
}

#[inline]
unsafe fn record_type_check_ic(
    layout: &VmLayout,
    ic_ptr: *const c_void,
    val: AbiValue,
    matched: bool,
) {
    if ic_ptr.is_null() || val.tag != z42_abi::types::value_tag::OBJECT {
        return;
    }
    let hdr = (val.payload & layout.obj_handle_addr_mask) as *const u8;
    if hdr.is_null() {
        return;
    }
    let td = unsafe { *(hdr.add(layout.obj_type_desc_offset as usize) as *const *const u8) };
    if td.is_null() {
        return;
    }
    let tid = unsafe { *(td.add(layout.obj_type_id_offset as usize) as *const u32) };
    if tid >= 0x7FFF_FFFF {
        return;
    }
    let ic = unsafe { &*ic_ptr.cast::<JitTypeCheckIc>() };
    let type_tag = unsafe { *hdr.add(layout.obj_type_tag_offset as usize) };
    if (type_tag & layout.str_ascii_bit) == 0 {
        ic.insert_plain(tid, matched);
        return;
    }
    let payload_len = unsafe { *(hdr.add(layout.arr_size_offset as usize) as *const u32) } as usize;
    if payload_len < 8 {
        return;
    }
    let meta_off = (layout.obj_fields_offset as usize) + payload_len - 8;
    let meta_ptr = unsafe { core::ptr::read_unaligned(hdr.add(meta_off) as *const u64) };
    if (meta_ptr & 1) == 0 {
        ic.insert_generic(tid, meta_ptr, matched);
    }
}

pub unsafe extern "C" fn jit_is_instance_ic<R: NativeEngineRuntime>(
    frame: *mut NativeFrame,
    ctx: ThreadHandle,
    obj: u32,
    cls_ptr: *const u8,
    cls_len: usize,
    key: *const c_void,
    ic_ptr: *const c_void,
) -> u8 {
    R::on_type_check_helper();
    let rt = unsafe { R::from_thread(ctx) };
    let svc = rt.services();
    let val = unsafe { frame_regs(frame) }[obj as usize];
    let mut out = AbiValue::from_bool(false);
    let _ = unsafe {
        (svc.object.type_op)(
            ctx,
            rt.module(),
            TypeOpKind::IsInstance,
            key,
            val,
            AbiValue::NULL,
            AbiStr {
                ptr: cls_ptr,
                len: cls_len,
            },
            AbiOpaqueSpan::EMPTY,
            (*frame).method_type_args,
            frame_recv0(frame),
            core::ptr::null_mut(),
            0,
            &mut out,
        )
    };
    let matched = out.payload != 0;
    unsafe { record_type_check_ic(&svc.layout, ic_ptr, val, matched) };
    u8::from(matched)
}

pub unsafe extern "C" fn jit_as_cast_checked<R: NativeEngineRuntime>(
    frame: *mut NativeFrame,
    ctx: ThreadHandle,
    dst: u32,
    obj: u32,
    cls_ptr: *const u8,
    cls_len: usize,
    key: *const c_void,
) -> u8 {
    let rt = unsafe { R::from_thread(ctx) };
    let svc = rt.services();
    let regs = unsafe { frame_regs(frame) };
    let val = match reg_ref(regs, obj) {
        Ok(v) => v,
        Err(msg) => return unsafe { report_internal(svc, ctx, &msg) },
    };
    let mut out = AbiValue::NULL;
    let st = unsafe {
        (svc.object.type_op)(
            ctx,
            rt.module(),
            TypeOpKind::AsCast,
            key,
            val,
            AbiValue::NULL,
            AbiStr {
                ptr: cls_ptr,
                len: cls_len,
            },
            AbiOpaqueSpan::EMPTY,
            (*frame).method_type_args,
            frame_recv0(frame),
            &mut (*frame).frame_id,
            0,
            &mut out,
        )
    };
    if st == ComponentStatus::OK {
        unsafe { frame_regs_mut(frame)[dst as usize] = out };
        0
    } else {
        1
    }
}

#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn jit_as_cast_ic<R: NativeEngineRuntime>(
    frame: *mut NativeFrame,
    ctx: ThreadHandle,
    dst: u32,
    obj: u32,
    cls_ptr: *const u8,
    cls_len: usize,
    key: *const c_void,
    ic_ptr: *const c_void,
) -> u8 {
    R::on_type_check_helper();
    let rt = unsafe { R::from_thread(ctx) };
    let svc = rt.services();
    let regs = unsafe { frame_regs(frame) };
    let val = match reg_ref(regs, obj) {
        Ok(v) => v,
        Err(msg) => return unsafe { report_internal(svc, ctx, &msg) },
    };
    let mut out = AbiValue::NULL;
    let st = unsafe {
        (svc.object.type_op)(
            ctx,
            rt.module(),
            TypeOpKind::AsCast,
            key,
            val,
            AbiValue::NULL,
            AbiStr {
                ptr: cls_ptr,
                len: cls_len,
            },
            AbiOpaqueSpan::EMPTY,
            (*frame).method_type_args,
            frame_recv0(frame),
            &mut (*frame).frame_id,
            0,
            &mut out,
        )
    };
    if st == ComponentStatus::OK {
        if out.tag == z42_abi::types::value_tag::NULL {
            unsafe { record_type_check_ic(&svc.layout, ic_ptr, val, false) };
        } else if out.tag == val.tag && out.payload == val.payload {
            unsafe { record_type_check_ic(&svc.layout, ic_ptr, val, true) };
        }
        unsafe { frame_regs_mut(frame)[dst as usize] = out };
        0
    } else {
        1
    }
}

pub unsafe extern "C" fn jit_static_get<R: NativeEngineRuntime>(
    frame: *mut NativeFrame,
    ctx: ThreadHandle,
    dst: u32,
    field_id: u32,
    field_ptr: *const u8,
    field_len: usize,
) -> i32 {
    R::on_static_helper();
    let rt = unsafe { R::from_thread(ctx) };
    let mut out = AbiValue::NULL;
    let st = unsafe {
        (rt.services().object.static_get)(
            ctx,
            rt.module(),
            field_id,
            AbiStr {
                ptr: field_ptr,
                len: field_len,
            },
            &mut out,
        )
    };
    if st == ComponentStatus::OK {
        unsafe { frame_regs_mut(frame)[dst as usize] = out };
        0
    } else {
        1
    }
}

pub unsafe extern "C" fn jit_static_set<R: NativeEngineRuntime>(
    frame: *mut NativeFrame,
    ctx: ThreadHandle,
    field_id: u32,
    val: u32,
    field_ptr: *const u8,
    field_len: usize,
) -> i32 {
    R::on_static_helper();
    let rt = unsafe { R::from_thread(ctx) };
    let svc = rt.services();
    let regs = unsafe { frame_regs(frame) };
    let v = match reg_ref(regs, val) {
        Ok(x) => x,
        Err(msg) => return unsafe { report_internal(svc, ctx, &msg) } as i32,
    };
    let st = unsafe {
        (svc.object.static_set)(
            ctx,
            rt.module(),
            field_id,
            AbiStr {
                ptr: field_ptr,
                len: field_len,
            },
            v,
        )
    };
    i32::from(st != ComponentStatus::OK)
}
