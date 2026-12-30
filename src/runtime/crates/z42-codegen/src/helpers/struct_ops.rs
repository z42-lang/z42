//! Value-type struct helpers parameterized over [`NativeEngineRuntime`].

use z42_abi::component::ComponentStatus;
use z42_abi::types::{AbiStr, AbiU16Span, AbiValue, ThreadHandle};
use z42_rs::engine::layout::NativeFrame;

use crate::engine::NativeEngineRuntime;
use crate::frame::{frame_regs, frame_regs_mut};

use super::{reg_ref, report_internal};

pub unsafe extern "C" fn jit_method_struct_alloc<R: NativeEngineRuntime>(
    frame: *mut NativeFrame,
    ctx: ThreadHandle,
    dst: u32,
    param_index: u32,
) -> u8 {
    let rt = unsafe { R::from_thread(ctx) };
    let mut out = AbiValue::NULL;
    let st = unsafe {
        (rt.services().structs.method_struct_alloc)(
            ctx,
            rt.module(),
            &mut (*frame).frame_id,
            (*frame).method_type_args,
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

pub unsafe extern "C" fn jit_struct_copy_dynamic<R: NativeEngineRuntime>(
    frame: *mut NativeFrame,
    ctx: ThreadHandle,
    dst: u32,
    src: u32,
) -> u8 {
    let rt = unsafe { R::from_thread(ctx) };
    let svc = rt.services();
    let regs = unsafe { frame_regs(frame) };
    let (d, s) = match (reg_ref(regs, dst), reg_ref(regs, src)) {
        (Ok(d), Ok(s)) => (d, s),
        (Err(m), _) | (_, Err(m)) => return unsafe { report_internal(svc, ctx, &m) },
    };
    let st = unsafe { (svc.structs.struct_copy_dynamic)(ctx, rt.module(), d, s) };
    u8::from(st != ComponentStatus::OK)
}

#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn jit_struct_field_get_prim<R: NativeEngineRuntime>(
    frame: *mut NativeFrame,
    ctx: ThreadHandle,
    dst: u32,
    base: u32,
    root_ptr: *const u8,
    root_len: u64,
    path_ptr: *const u16,
    path_len: u64,
    kind: u8,
    cache_ptr: *const core::ffi::c_void,
) -> u8 {
    let rt = unsafe { R::from_thread(ctx) };
    let svc = rt.services();
    let regs = unsafe { frame_regs(frame) };
    let base_val = match (reg_ref(regs, base), reg_ref(regs, dst)) {
        (Ok(b), Ok(_)) => b,
        (Err(m), _) | (_, Err(m)) => return unsafe { report_internal(svc, ctx, &m) },
    };
    let mut out = AbiValue::NULL;
    let st = unsafe {
        (svc.structs.struct_field_get_prim)(
            ctx,
            base_val,
            AbiStr {
                ptr: root_ptr,
                len: root_len as usize,
            },
            AbiU16Span {
                ptr: path_ptr,
                len: path_len as usize,
            },
            kind,
            cache_ptr,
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
pub unsafe extern "C" fn jit_struct_field_set_prim<R: NativeEngineRuntime>(
    frame: *mut NativeFrame,
    ctx: ThreadHandle,
    base: u32,
    root_ptr: *const u8,
    root_len: u64,
    path_ptr: *const u16,
    path_len: u64,
    kind: u8,
    cache_ptr: *const core::ffi::c_void,
    val: u32,
) -> u8 {
    let rt = unsafe { R::from_thread(ctx) };
    let svc = rt.services();
    let regs = unsafe { frame_regs(frame) };
    let (base_val, val_v) = match (reg_ref(regs, base), reg_ref(regs, val)) {
        (Ok(b), Ok(v)) => (b, v),
        (Err(m), _) | (_, Err(m)) => return unsafe { report_internal(svc, ctx, &m) },
    };
    let st = unsafe {
        (svc.structs.struct_field_set_prim)(
            ctx,
            base_val,
            AbiStr {
                ptr: root_ptr,
                len: root_len as usize,
            },
            AbiU16Span {
                ptr: path_ptr,
                len: path_len as usize,
            },
            kind,
            cache_ptr,
            val_v,
        )
    };
    u8::from(st != ComponentStatus::OK)
}
