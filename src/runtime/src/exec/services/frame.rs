//! Core implementation of [`z42_abi::services::FrameService`].

use std::mem::ManuallyDrop;

use z42_abi::component::{ApiHeader, ComponentInterface, ComponentStatus};
use z42_abi::services::{AbiRegBuffer, FrameService};
use z42_abi::types::{AbiCallArgs, AbiValue, FuncHandle, ThreadHandle};

use crate::exec::frames::VmFrame;
use crate::metadata::Function;
use crate::object::Value;

use super::{abi_to_val, decode_call_args, record_internal_error, val_to_abi, vm_ref};

unsafe extern "C" fn prepare_regs(
    thread: ThreadHandle,
    min_len: usize,
    args: *const AbiCallArgs,
    out_buf: *mut AbiRegBuffer,
) -> ComponentStatus {
    let Some(ctx) = (unsafe { vm_ref(thread) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(out_buf) = (unsafe { out_buf.as_mut() }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(call_args) = (unsafe { decode_call_args(args) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let regs = match ctx.exec().prepare_registers(min_len, call_args) {
        Ok(regs) => regs,
        Err(err) => return record_internal_error(ctx, err),
    };
    let mut md = ManuallyDrop::new(regs);
    *out_buf = AbiRegBuffer {
        ptr: md.as_mut_ptr().cast::<AbiValue>(),
        len: md.len(),
        cap: md.capacity(),
    };
    ComponentStatus::OK
}

unsafe extern "C" fn recycle_regs(thread: ThreadHandle, buf: AbiRegBuffer) {
    let Some(ctx) = (unsafe { vm_ref(thread) }) else {
        return;
    };
    if buf.ptr.is_null() && buf.cap == 0 {
        return;
    }
    // SAFETY: `buf` was returned by `prepare_regs` on this Core's allocator and is no longer rooted.
    let regs = unsafe { Vec::from_raw_parts(buf.ptr.cast::<Value>(), buf.len, buf.cap) };
    ctx.exec().recycle_registers(regs);
}

unsafe extern "C" fn push_frame(
    thread: ThreadHandle,
    func: FuncHandle,
    regs_buf: *const AbiRegBuffer,
) -> ComponentStatus {
    let Some(ctx) = (unsafe { vm_ref(thread) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    if func.is_null() || regs_buf.is_null() {
        return ComponentStatus::INVALID_ARGUMENT;
    }
    crate::exec::push_frame(ctx, VmFrame::new_abi(func.cast::<Function>(), regs_buf));
    ComponentStatus::OK
}

unsafe extern "C" fn pop_frame(thread: ThreadHandle) {
    if let Some(ctx) = unsafe { vm_ref(thread) } {
        ctx.exec().pop_frame();
    }
}

unsafe extern "C" fn next_frame_id(thread: ThreadHandle) -> u32 {
    match unsafe { vm_ref(thread) } {
        Some(ctx) => ctx.exec().next_frame_id(),
        None => 0,
    }
}

unsafe extern "C" fn check_safepoint_slow(thread: ThreadHandle) {
    if let Some(ctx) = unsafe { vm_ref(thread) } {
        crate::threads::safepoint::check_safepoint_slow(ctx);
    }
}

unsafe extern "C" fn report_stack_overflow(thread: ThreadHandle) {
    if let Some(ctx) = unsafe { vm_ref(thread) } {
        let err = crate::exec::stack_guard::overflow(ctx);
        ctx.exec().set_exception(Value::Str(err.to_string().into()));
    }
}

unsafe extern "C" fn is_fatal(thread: ThreadHandle) -> u8 {
    match unsafe { vm_ref(thread) } {
        Some(ctx) => u8::from(crate::exec::stack_guard::is_fatal(ctx)),
        None => 0,
    }
}

unsafe extern "C" fn set_exception(thread: ThreadHandle, exc: AbiValue) {
    if let Some(ctx) = unsafe { vm_ref(thread) } {
        ctx.exec().set_exception(abi_to_val(exc));
    }
}

unsafe extern "C" fn take_exception(thread: ThreadHandle, out_exc: *mut AbiValue) -> u8 {
    let Some(ctx) = (unsafe { vm_ref(thread) }) else {
        return 0;
    };
    let Some(out_exc) = (unsafe { out_exc.as_mut() }) else {
        return 0;
    };
    match ctx.exec().take_exception() {
        Some(v) => {
            *out_exc = val_to_abi(v);
            1
        }
        None => 0,
    }
}

unsafe extern "C" fn probe_debugger(
    thread: ThreadHandle,
    func: FuncHandle,
    regs_ptr: *const AbiValue,
    regs_len: usize,
    block: u32,
    instr: u32,
) {
    #[cfg(feature = "debugger-hooks")]
    {
        let Some(ctx) = (unsafe { vm_ref(thread) }) else {
            return;
        };
        let Some(func) = (unsafe { func.cast::<Function>().as_ref() }) else {
            return;
        };
        let Some(backend) = crate::exec::engine::debugger_backend(ctx) else {
            return;
        };
        if !backend.is_enabled() {
            return;
        }
        let regs: &[Value] = if regs_ptr.is_null() || regs_len == 0 {
            &[]
        } else {
            unsafe { core::slice::from_raw_parts(regs_ptr.cast::<Value>(), regs_len) }
        };
        let debug_thread = crate::exec::engine::DebugThread {
            id: crate::exec::engine::DebugThreadId(ctx.threads().debug_id()),
            depth: ctx.exec().frame_stack_depth(),
        };
        crate::exec::engine::probe_debugger(ctx, backend, debug_thread, func, regs, block, instr);
    }
    #[cfg(not(feature = "debugger-hooks"))]
    {
        let _ = (thread, func, regs_ptr, regs_len, block, instr);
    }
}

pub(super) static SERVICE: FrameService = FrameService {
    header: ApiHeader::of::<FrameService>(FrameService::VERSION),
    prepare_regs,
    recycle_regs,
    push_frame,
    pop_frame,
    next_frame_id,
    check_safepoint_slow,
    report_stack_overflow,
    is_fatal,
    set_exception,
    take_exception,
    probe_debugger,
};
