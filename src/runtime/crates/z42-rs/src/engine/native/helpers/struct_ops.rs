//! Value-type struct helpers parameterized over [`NativeEngineRuntime`].

use z42_abi::component::ComponentStatus;
use z42_abi::types::{AbiStr, AbiU16Span, AbiValue, ThreadHandle};
use crate::engine::layout::NativeFrame;

use crate::engine::native::engine::NativeEngineRuntime;
use crate::engine::native::frame::{frame_regs, frame_regs_mut};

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

pub unsafe extern "C" fn jit_load_local_addr<R: NativeEngineRuntime>(
    frame: *mut NativeFrame,
    ctx: ThreadHandle,
    dst: u32,
    slot: u32,
) -> u8 {
    let rt = unsafe { R::from_thread(ctx) };
    let svc = rt.services();
    let regs = unsafe { frame_regs(frame) };
    if let Err(m) = reg_ref(regs, slot).and_then(|_| reg_ref(regs, dst)) {
        return unsafe { report_internal(svc, ctx, &m) };
    }
    let mut out = AbiValue::NULL;
    let st = unsafe {
        let mut req = crate::engine::services::AbiRefOpReq::new(
            crate::engine::services::RefOpKind::LoadLocalAddr,
            &mut (*frame).frame_id,
        );
        req.slot_or_idx = slot;
        (svc.structs.ref_op)(ctx, rt.module(), &req, &mut out)
    };
    if st == ComponentStatus::OK {
        unsafe { frame_regs_mut(frame)[dst as usize] = out };
        0
    } else {
        super::status_to_jit_rc(st)
    }
}

pub unsafe extern "C" fn jit_load_elem_addr<R: NativeEngineRuntime>(
    frame: *mut NativeFrame,
    ctx: ThreadHandle,
    dst: u32,
    arr: u32,
    idx: u32,
    caller_offset: u32,
) -> u8 {
    let rt = unsafe { R::from_thread(ctx) };
    let svc = rt.services();
    let regs = unsafe { frame_regs(frame) };
    let (av, iv) = match (reg_ref(regs, arr), reg_ref(regs, idx), reg_ref(regs, dst)) {
        (Ok(a), Ok(i), Ok(_)) => (a, i),
        (Err(m), _, _) | (_, Err(m), _) | (_, _, Err(m)) => {
            return unsafe { report_internal(svc, ctx, &m) }
        }
    };
    let _pc = unsafe { crate::engine::native::frame::TopPcGuard::new(svc, ctx, caller_offset) };
    let mut out = AbiValue::NULL;
    let st = unsafe {
        let mut req = crate::engine::services::AbiRefOpReq::new(
            crate::engine::services::RefOpKind::LoadElemAddr,
            &mut (*frame).frame_id,
        );
        req.a = av;
        req.b = iv;
        (svc.structs.ref_op)(ctx, rt.module(), &req, &mut out)
    };
    if st == ComponentStatus::OK {
        unsafe { frame_regs_mut(frame)[dst as usize] = out };
        0
    } else {
        super::status_to_jit_rc(st)
    }
}

pub unsafe extern "C" fn jit_load_field_addr<R: NativeEngineRuntime>(
    frame: *mut NativeFrame,
    ctx: ThreadHandle,
    dst: u32,
    obj: u32,
    name_ptr: *const u8,
    name_len: u64,
    caller_offset: u32,
) -> u8 {
    let rt = unsafe { R::from_thread(ctx) };
    let svc = rt.services();
    let regs = unsafe { frame_regs(frame) };
    let ov = match (reg_ref(regs, obj), reg_ref(regs, dst)) {
        (Ok(o), Ok(_)) => o,
        (Err(m), _) | (_, Err(m)) => return unsafe { report_internal(svc, ctx, &m) },
    };
    let _pc = unsafe { crate::engine::native::frame::TopPcGuard::new(svc, ctx, caller_offset) };
    let mut out = AbiValue::NULL;
    let st = unsafe {
        let mut req = crate::engine::services::AbiRefOpReq::new(
            crate::engine::services::RefOpKind::LoadFieldAddr,
            &mut (*frame).frame_id,
        );
        req.a = ov;
        req.name = AbiStr {
            ptr: name_ptr,
            len: name_len as usize,
        };
        (svc.structs.ref_op)(ctx, rt.module(), &req, &mut out)
    };
    if st == ComponentStatus::OK {
        unsafe { frame_regs_mut(frame)[dst as usize] = out };
        0
    } else {
        super::status_to_jit_rc(st)
    }
}

pub unsafe extern "C" fn jit_pin_ptr<R: NativeEngineRuntime>(
    frame: *mut NativeFrame,
    ctx: ThreadHandle,
    dst: u32,
    src: u32,
    caller_offset: u32,
) -> u8 {
    let rt = unsafe { R::from_thread(ctx) };
    let svc = rt.services();
    let regs = unsafe { frame_regs(frame) };
    let sv = match (reg_ref(regs, src), reg_ref(regs, dst)) {
        (Ok(s), Ok(_)) => s,
        (Err(m), _) | (_, Err(m)) => return unsafe { report_internal(svc, ctx, &m) },
    };
    let _pc = unsafe { crate::engine::native::frame::TopPcGuard::new(svc, ctx, caller_offset) };
    let mut out = AbiValue::NULL;
    let st = unsafe {
        (svc.dispatch.pin_op)(
            ctx,
            rt.module(),
            crate::engine::services::PinOpKind::PinPtr,
            &mut (*frame).frame_id,
            sv,
            &mut out,
        )
    };
    if st == ComponentStatus::OK {
        unsafe { frame_regs_mut(frame)[dst as usize] = out };
        0
    } else {
        super::status_to_jit_rc(st)
    }
}

pub unsafe extern "C" fn jit_unpin_ptr<R: NativeEngineRuntime>(
    frame: *mut NativeFrame,
    ctx: ThreadHandle,
    view: u32,
    caller_offset: u32,
) -> u8 {
    let rt = unsafe { R::from_thread(ctx) };
    let svc = rt.services();
    let regs = unsafe { frame_regs(frame) };
    let vv = match reg_ref(regs, view) {
        Ok(v) => v,
        Err(m) => return unsafe { report_internal(svc, ctx, &m) },
    };
    let _pc = unsafe { crate::engine::native::frame::TopPcGuard::new(svc, ctx, caller_offset) };
    let st = unsafe {
        (svc.dispatch.pin_op)(
            ctx,
            rt.module(),
            crate::engine::services::PinOpKind::UnpinPtr,
            &mut (*frame).frame_id,
            vv,
            core::ptr::null_mut(),
        )
    };
    if st == ComponentStatus::OK {
        0
    } else {
        super::status_to_jit_rc(st)
    }
}

