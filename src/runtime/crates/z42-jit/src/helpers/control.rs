//! Exception-flow, safepoint, and stack-overflow helpers inside `z42-jit`.

use core::ffi::c_void;

use z42_rs::engine::layout::NativeFrame;
use z42_abi::types::{AbiStr, AbiValue, ThreadHandle};

use crate::runtime::frame::{frame_recv0, frame_regs, frame_regs_mut};
use crate::runtime::services::jit_rt;

pub(crate) unsafe extern "C" fn jit_throw(
    frame: *mut NativeFrame,
    ctx: ThreadHandle,
    reg: u32,
    throw_offset: u32,
) {
    let rt = unsafe { jit_rt(ctx) };
    let v = unsafe { frame_regs(frame) }
        .get(reg as usize)
        .copied()
        .unwrap_or(AbiValue::NULL);
    unsafe { (rt.services.frame.record_throw)(ctx, rt.module, v, throw_offset) };
}

pub(crate) unsafe extern "C" fn jit_install_catch(
    frame: *mut NativeFrame,
    ctx: ThreadHandle,
    catch_reg: u32,
) {
    let rt = unsafe { jit_rt(ctx) };
    let mut exc = AbiValue::NULL;
    unsafe { (rt.services.frame.install_catch)(ctx, 1, &mut exc) };
    if let Some(slot) = unsafe { frame_regs_mut(frame) }.get_mut(catch_reg as usize) {
        *slot = exc;
    }
}

pub(crate) unsafe extern "C" fn jit_install_local_catch(
    frame: *mut NativeFrame,
    ctx: ThreadHandle,
    catch_reg: u32,
) {
    let rt = unsafe { jit_rt(ctx) };
    let mut exc = AbiValue::NULL;
    unsafe { (rt.services.frame.install_catch)(ctx, 0, &mut exc) };
    if let Some(slot) = unsafe { frame_regs_mut(frame) }.get_mut(catch_reg as usize) {
        *slot = exc;
    }
}

pub(crate) unsafe extern "C" fn jit_match_catch_type(
    frame: *mut NativeFrame,
    ctx: ThreadHandle,
    target_ptr: *const u8,
    target_len: i64,
    key: *const c_void,
) -> i8 {
    if target_len < 0 {
        return 0;
    }
    let rt = unsafe { jit_rt(ctx) };
    let target = AbiStr {
        ptr: target_ptr,
        len: target_len as usize,
    };
    let mta = unsafe { (*frame).method_type_args };
    let recv0 = unsafe { frame_recv0(frame) };
    unsafe { (rt.services.frame.match_catch_type)(ctx, rt.module, target, key, mta, recv0) as i8 }
}

pub(crate) unsafe extern "C" fn jit_check_safepoint_slow(
    _frame: *mut NativeFrame,
    ctx: ThreadHandle,
    pc: u32,
) {
    let rt = unsafe { jit_rt(ctx) };
    let _pc = unsafe { crate::runtime::frame::TopPcGuard::new(rt, ctx, pc) };
    unsafe { (rt.services.frame.check_safepoint_slow)(ctx) };
    unsafe { rt.sample_tier2_at_safepoint(ctx) };
}

pub(crate) unsafe extern "C" fn jit_stack_overflow(frame: *mut NativeFrame, ctx: ThreadHandle) {
    // Stack overflow aborts before prologue local nulling; clear regs.len so GC during
    // `StackOverflowException` allocation never scans uninitialized local slots.
    if !frame.is_null() {
        unsafe { (*frame).regs.len = 0 };
    }
    let rt = unsafe { jit_rt(ctx) };
    unsafe { (rt.services.frame.report_stack_overflow)(ctx) };
}

pub(crate) unsafe extern "C" fn jit_fatal_pending(
    _frame: *mut NativeFrame,
    ctx: ThreadHandle,
) -> i8 {
    let rt = unsafe { jit_rt(ctx) };
    unsafe { (rt.services.frame.is_fatal)(ctx) as i8 }
}
