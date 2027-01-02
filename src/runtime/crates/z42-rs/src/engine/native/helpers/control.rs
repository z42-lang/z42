//! Exception-flow, safepoint, and stack-overflow helpers parameterized over [`NativeEngineRuntime`].

use core::ffi::c_void;

use z42_abi::types::{AbiStr, AbiValue, ThreadHandle};
use crate::engine::layout::NativeFrame;

use crate::engine::native::engine::NativeEngineRuntime;
use crate::engine::native::frame::{frame_recv0, frame_regs, frame_regs_mut, TopPcGuard};

pub unsafe extern "C" fn jit_throw<R: NativeEngineRuntime>(
    frame: *mut NativeFrame,
    ctx: ThreadHandle,
    reg: u32,
    throw_offset: u32,
) {
    let rt = unsafe { R::from_thread(ctx) };
    let v = unsafe { frame_regs(frame) }
        .get(reg as usize)
        .copied()
        .unwrap_or(AbiValue::NULL);
    unsafe { (rt.services().frame.record_throw)(ctx, rt.module(), v, throw_offset) };
}

pub unsafe extern "C" fn jit_install_catch<R: NativeEngineRuntime>(
    frame: *mut NativeFrame,
    ctx: ThreadHandle,
    catch_reg: u32,
) {
    let rt = unsafe { R::from_thread(ctx) };
    let mut exc = AbiValue::NULL;
    unsafe { (rt.services().frame.install_catch)(ctx, 1, &mut exc) };
    if let Some(slot) = unsafe { frame_regs_mut(frame) }.get_mut(catch_reg as usize) {
        *slot = exc;
    }
}

pub unsafe extern "C" fn jit_install_local_catch<R: NativeEngineRuntime>(
    frame: *mut NativeFrame,
    ctx: ThreadHandle,
    catch_reg: u32,
) {
    let rt = unsafe { R::from_thread(ctx) };
    let mut exc = AbiValue::NULL;
    unsafe { (rt.services().frame.install_catch)(ctx, 0, &mut exc) };
    if let Some(slot) = unsafe { frame_regs_mut(frame) }.get_mut(catch_reg as usize) {
        *slot = exc;
    }
}

pub unsafe extern "C" fn jit_match_catch_type<R: NativeEngineRuntime>(
    frame: *mut NativeFrame,
    ctx: ThreadHandle,
    target_ptr: *const u8,
    target_len: i64,
    key: *const c_void,
) -> i8 {
    if target_len < 0 {
        return 0;
    }
    let rt = unsafe { R::from_thread(ctx) };
    let target = AbiStr {
        ptr: target_ptr,
        len: target_len as usize,
    };
    let mta = unsafe { (*frame).method_type_args };
    let recv0 = unsafe { frame_recv0(frame) };
    unsafe {
        (rt.services().frame.match_catch_type)(ctx, rt.module(), target, key, mta, recv0) as i8
    }
}

pub unsafe extern "C" fn jit_check_safepoint_slow<R: NativeEngineRuntime>(
    _frame: *mut NativeFrame,
    ctx: ThreadHandle,
    pc: u32,
) {
    let rt = unsafe { R::from_thread(ctx) };
    let svc = rt.services();
    let _pc = unsafe { TopPcGuard::new(svc, ctx, pc) };
    unsafe { (svc.frame.check_safepoint_slow)(ctx) };
    unsafe { rt.sample_tier2_at_safepoint(ctx) };
}

pub unsafe extern "C" fn jit_stack_overflow<R: NativeEngineRuntime>(
    frame: *mut NativeFrame,
    ctx: ThreadHandle,
) {
    if !frame.is_null() {
        unsafe { (*frame).regs.len = 0 };
    }
    let rt = unsafe { R::from_thread(ctx) };
    unsafe { (rt.services().frame.report_stack_overflow)(ctx) };
}

pub unsafe extern "C" fn jit_fatal_pending<R: NativeEngineRuntime>(
    _frame: *mut NativeFrame,
    ctx: ThreadHandle,
) -> i8 {
    let rt = unsafe { R::from_thread(ctx) };
    unsafe { (rt.services().frame.is_fatal)(ctx) as i8 }
}
