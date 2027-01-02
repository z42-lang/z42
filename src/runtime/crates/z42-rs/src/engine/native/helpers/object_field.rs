//! Field access helpers (`FieldGet` / `FieldSet` IC miss slow paths) parameterized over [`NativeEngineRuntime`].

use core::ffi::c_void;

use z42_abi::component::ComponentStatus;
use z42_abi::types::{AbiStr, AbiValue, ThreadHandle};
use crate::engine::layout::NativeFrame;

use crate::engine::native::engine::NativeEngineRuntime;
use crate::engine::native::frame::{frame_regs, frame_regs_mut};

use super::{reg_ref, report_internal};

pub unsafe extern "C" fn jit_field_get<R: NativeEngineRuntime>(
    frame: *mut NativeFrame,
    ctx: ThreadHandle,
    dst: u32,
    obj: u32,
    field_name_ptr: *const u8,
    field_name_len: usize,
    ic_ptr: *const c_void,
) -> u8 {
    R::on_field_helper();
    let rt = unsafe { R::from_thread(ctx) };
    let svc = rt.services();
    let regs = unsafe { frame_regs(frame) };
    let recv = match reg_ref(regs, obj) {
        Ok(v) => v,
        Err(msg) => return unsafe { report_internal(svc, ctx, &msg) },
    };
    let field = AbiStr {
        ptr: field_name_ptr,
        len: field_name_len,
    };
    let mut out = AbiValue::NULL;
    let st = unsafe { (svc.object.field_get)(ctx, rt.module(), ic_ptr, recv, field, &mut out) };
    if st == ComponentStatus::OK {
        unsafe { frame_regs_mut(frame)[dst as usize] = out };
        0
    } else {
        1
    }
}

pub unsafe extern "C" fn jit_field_set<R: NativeEngineRuntime>(
    frame: *mut NativeFrame,
    ctx: ThreadHandle,
    obj: u32,
    field_name_ptr: *const u8,
    field_name_len: usize,
    val: u32,
    ic_ptr: *const c_void,
) -> u8 {
    R::on_field_helper();
    let rt = unsafe { R::from_thread(ctx) };
    let svc = rt.services();
    let regs = unsafe { frame_regs(frame) };
    let (recv, value) = match (reg_ref(regs, obj), reg_ref(regs, val)) {
        (Ok(r), Ok(v)) => (r, v),
        (Err(m), _) | (_, Err(m)) => return unsafe { report_internal(svc, ctx, &m) },
    };
    let field = AbiStr {
        ptr: field_name_ptr,
        len: field_name_len,
    };
    let st = unsafe { (svc.object.field_set)(ctx, rt.module(), ic_ptr, recv, field, value) };
    u8::from(st != ComponentStatus::OK)
}
