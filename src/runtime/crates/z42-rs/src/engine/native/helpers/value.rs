//! Value-shuffling and string-formatting helpers parameterized over [`NativeEngineRuntime`].

use z42_abi::component::ComponentStatus;
use z42_abi::types::{value_tag, AbiOpaqueSpan, AbiStr, AbiValue, ThreadHandle};
use crate::engine::layout::{NativeFrame, GET_BOOL_ERR};

use crate::engine::native::engine::NativeEngineRuntime;
use crate::engine::native::frame::{
    call_entry, frame_regs, frame_regs_mut, JitFrame, NativeOutcome, JIT_STATUS_INTERNAL_ERROR,
};

use super::{reg_ref, report_internal, status_to_jit_rc};

pub unsafe extern "C" fn jit_const_i32(
    frame: *mut NativeFrame,
    _ctx: ThreadHandle,
    dst: u32,
    val: i32,
) {
    unsafe { frame_regs_mut(frame)[dst as usize] = AbiValue::from_i64(val as i64) };
}

pub unsafe extern "C" fn jit_const_i64(
    frame: *mut NativeFrame,
    _ctx: ThreadHandle,
    dst: u32,
    val: i64,
) {
    unsafe { frame_regs_mut(frame)[dst as usize] = AbiValue::from_i64(val) };
}

pub unsafe extern "C" fn jit_const_f64(
    frame: *mut NativeFrame,
    _ctx: ThreadHandle,
    dst: u32,
    val: f64,
) {
    unsafe { frame_regs_mut(frame)[dst as usize] = AbiValue::from_f64(val) };
}

pub unsafe extern "C" fn jit_const_bool(
    frame: *mut NativeFrame,
    _ctx: ThreadHandle,
    dst: u32,
    val: u8,
) {
    unsafe { frame_regs_mut(frame)[dst as usize] = AbiValue::from_bool(val != 0) };
}

pub unsafe extern "C" fn jit_const_char(
    frame: *mut NativeFrame,
    _ctx: ThreadHandle,
    dst: u32,
    val: i32,
) {
    let ch = char::from_u32(val as u32).unwrap_or('\0');
    unsafe { frame_regs_mut(frame)[dst as usize] = AbiValue::from_char(ch) };
}

pub unsafe extern "C" fn jit_const_null(frame: *mut NativeFrame, _ctx: ThreadHandle, dst: u32) {
    unsafe { frame_regs_mut(frame)[dst as usize] = AbiValue::NULL };
}

pub unsafe extern "C" fn jit_const_str<R: NativeEngineRuntime>(
    frame: *mut NativeFrame,
    ctx: ThreadHandle,
    dst: u32,
    idx: u32,
) -> u8 {
    let rt = unsafe { R::from_thread(ctx) };
    let mut out = AbiValue::NULL;
    let st = unsafe { (rt.services().object.const_str)(ctx, rt.module(), idx, &mut out) };
    if st == ComponentStatus::OK {
        unsafe { frame_regs_mut(frame)[dst as usize] = out };
        0
    } else {
        1
    }
}

pub unsafe extern "C" fn jit_copy(
    frame: *mut NativeFrame,
    _ctx: ThreadHandle,
    dst: u32,
    src: u32,
) {
    let regs = unsafe { frame_regs_mut(frame) };
    let v = regs[src as usize];
    regs[dst as usize] = v;
}

pub unsafe extern "C" fn jit_str_concat<R: NativeEngineRuntime>(
    frame: *mut NativeFrame,
    ctx: ThreadHandle,
    dst: u32,
    a: u32,
    b: u32,
) -> u8 {
    let rt = unsafe { R::from_thread(ctx) };
    let svc = rt.services();
    let regs = unsafe { frame_regs(frame) };
    let (va, vb) = match (reg_ref(regs, a), reg_ref(regs, b), reg_ref(regs, dst)) {
        (Ok(x), Ok(y), Ok(_)) => (x, y),
        (Err(m), _, _) | (_, Err(m), _) | (_, _, Err(m)) => {
            return unsafe { report_internal(svc, ctx, &m) };
        }
    };
    let mut out = AbiValue::NULL;
    let st = unsafe { (svc.object.str_concat)(ctx, va, vb, &mut out) };
    if st == ComponentStatus::OK {
        unsafe { frame_regs_mut(frame)[dst as usize] = out };
        0
    } else {
        status_to_jit_rc(st)
    }
}

pub unsafe extern "C" fn jit_to_str_u64<R: NativeEngineRuntime>(
    ctx: ThreadHandle,
    psrc: *const AbiValue,
    pdst: *mut AbiValue,
) -> u8 {
    let rt = unsafe { R::from_thread(ctx) };
    let val = unsafe { *psrc };
    let st = unsafe { (rt.services().object.to_str)(ctx, rt.module(), val, 1, pdst) };
    status_to_jit_rc(st)
}

pub unsafe extern "C" fn jit_to_str<R: NativeEngineRuntime>(
    frame: *mut NativeFrame,
    ctx: ThreadHandle,
    dst: u32,
    src: u32,
) -> u8 {
    let rt = unsafe { R::from_thread(ctx) };
    let svc = rt.services();
    let module = rt.module();
    let regs = unsafe { frame_regs(frame) };
    let val = match (reg_ref(regs, src), reg_ref(regs, dst)) {
        (Ok(v), Ok(_)) => v,
        (Err(m), _) | (_, Err(m)) => return unsafe { report_internal(svc, ctx, &m) },
    };

    if val.tag == value_tag::OBJECT {
        let mut fn_id = svc.layout.unresolved_token;
        let st = unsafe { (svc.dispatch.object_tostring_fn_id)(ctx, module, val, &mut fn_id) };
        if st == ComponentStatus::OK && fn_id != svc.layout.unresolved_token {
            if let Some(entry) = rt.resolve_fn_by_id(ctx, fn_id as usize) {
                let outcome = JitFrame::with_values(
                    || unsafe { svc.reg_slab(ctx) },
                    entry.max_reg,
                    &[val],
                    0,
                    AbiOpaqueSpan::EMPTY,
                    |callee| unsafe { call_entry(rt, ctx, entry, callee) },
                );
                let ret = match outcome {
                    NativeOutcome::Returned(r) => r,
                    NativeOutcome::Suspended => {
                        unsafe {
                            (svc.frame.reject_suspension)(ctx, AbiStr::from_str("ToString"));
                        }
                        return JIT_STATUS_INTERNAL_ERROR;
                    }
                    NativeOutcome::Threw => return 1,
                    NativeOutcome::InternalError => return JIT_STATUS_INTERNAL_ERROR,
                };
                match ret {
                    Some(v) if v.tag == value_tag::STR => {
                        unsafe { frame_regs_mut(frame)[dst as usize] = v };
                        return 0;
                    }
                    Some(other) => {
                        let mut out = AbiValue::NULL;
                        let st2 = unsafe { (svc.object.to_str)(ctx, module, other, 0, &mut out) };
                        if st2 == ComponentStatus::OK {
                            unsafe { frame_regs_mut(frame)[dst as usize] = out };
                            return 0;
                        }
                        return status_to_jit_rc(st2);
                    }
                    None => {
                        let mut out = AbiValue::NULL;
                        let st2 =
                            unsafe { (svc.object.alloc_str)(ctx, AbiStr::EMPTY, &mut out) };
                        if st2 == ComponentStatus::OK {
                            unsafe { frame_regs_mut(frame)[dst as usize] = out };
                            return 0;
                        }
                        return status_to_jit_rc(st2);
                    }
                }
            }
        }
    }

    let mut out = AbiValue::NULL;
    let st = unsafe { (svc.object.to_str)(ctx, module, val, 0, &mut out) };
    if st == ComponentStatus::OK {
        unsafe { frame_regs_mut(frame)[dst as usize] = out };
        0
    } else {
        status_to_jit_rc(st)
    }
}

pub unsafe extern "C" fn jit_get_bool<R: NativeEngineRuntime>(
    frame: *mut NativeFrame,
    ctx: ThreadHandle,
    reg: u32,
) -> u8 {
    let regs = unsafe { frame_regs(frame) };
    match reg_ref(regs, reg) {
        Ok(v) => match v.as_bool() {
            Some(b) => u8::from(b),
            None => {
                let rt = unsafe { R::from_thread(ctx) };
                let _ = unsafe { report_internal(rt.services(), ctx, "BrCond: expected bool") };
                GET_BOOL_ERR
            }
        },
        Err(msg) => {
            let rt = unsafe { R::from_thread(ctx) };
            let _ = unsafe { report_internal(rt.services(), ctx, &msg) };
            GET_BOOL_ERR
        }
    }
}
