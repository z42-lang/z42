//! Array allocation, element access, length, and raw data pointer helpers inside `z42-jit`.

use core::ffi::c_void;

use z42_abi::component::ComponentStatus;
use z42_rs::engine::layout::NativeFrame;
use z42_abi::types::{AbiValue, ThreadHandle};

use crate::runtime::frame::{frame_recv0, frame_regs, frame_regs_mut};
use crate::runtime::services::jit_rt;

use super::{reg_ref, report_internal};

pub(crate) unsafe extern "C" fn jit_array_new_lit(
    frame: *mut NativeFrame,
    ctx: ThreadHandle,
    dst: u32,
    elems_ptr: *const u32,
    elem_cnt: usize,
    et: *const c_void,
) -> u8 {
    let rt = unsafe { jit_rt(ctx) };
    let regs = unsafe { frame_regs(frame) };
    if let Err(msg) = reg_ref(regs, dst) {
        return unsafe { report_internal(rt, ctx, &msg) };
    }
    let mut out = AbiValue::NULL;
    let st = unsafe {
        let req = z42_rs::engine::services::AbiArrayNewLitReq {
            regs_ptr: regs.as_ptr(),
            regs_len: regs.len(),
            elems_ptr,
            elems_len: elem_cnt,
            stack_alloc: 0,
            _pad: [0; 7],
            frame_id_ptr: &mut (*frame).frame_id,
            elem_type_raw: et,
            mta: (*frame).method_type_args,
            recv0: frame_recv0(frame),
        };
        (rt.services.array.array_new_lit)(ctx, &req, &mut out)
    };
    if st == ComponentStatus::OK {
        unsafe { frame_regs_mut(frame)[dst as usize] = out };
        0
    } else {
        1
    }
}

pub(crate) unsafe extern "C" fn jit_array_len(
    frame: *mut NativeFrame,
    ctx: ThreadHandle,
    dst: u32,
    arr: u32,
) -> u8 {
    let rt = unsafe { jit_rt(ctx) };
    let regs = unsafe { frame_regs(frame) };
    let a = match (reg_ref(regs, arr), reg_ref(regs, dst)) {
        (Ok(a), Ok(_)) => a,
        (Err(m), _) | (_, Err(m)) => return unsafe { report_internal(rt, ctx, &m) },
    };
    let mut len: i64 = 0;
    let st = unsafe { (rt.services.array.array_len)(ctx, a, &mut len) };
    if st == ComponentStatus::OK {
        unsafe { frame_regs_mut(frame)[dst as usize] = AbiValue::from_i64(len) };
        0
    } else {
        1
    }
}
