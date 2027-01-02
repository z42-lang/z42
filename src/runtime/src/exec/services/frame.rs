//! Core implementation of [`z42_rs::engine::services::FrameService`].

use core::ffi::c_void;
use std::sync::atomic::Ordering;

use z42_abi::component::{ApiHeader, ComponentInterface, ComponentStatus};
use z42_abi::types::{AbiOpaqueSpan, AbiStr, AbiValue, FuncHandle, ModuleHandle, ThreadHandle};
use z42_rs::engine::services::{AbiCaptureSuspendReq, AbiRegBuffer, FrameService};

use crate::exec::frames::VmFrame;
use crate::exec::ops::object::OpError;
use crate::exec::type_param_env::TypeParamEnv;
use crate::metadata::Function;
use crate::object::tokens::TypeKeyCell;
use crate::object::Value;

use super::{
    abi_str, abi_to_val, module_ref, opaque_mta, raise_op_error, record_internal_error, val_to_abi,
    vm_ref,
};

unsafe extern "C" fn push_frame(
    thread: ThreadHandle,
    func: FuncHandle,
    regs_buf: *const AbiRegBuffer,
) -> ComponentStatus {
    let Some(ctx) = (unsafe { vm_ref(thread) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    crate::exec::push_frame(ctx, VmFrame::new_abi(func.cast::<Function>(), regs_buf));
    ComponentStatus::OK
}

unsafe extern "C" fn pop_frame(thread: ThreadHandle) {
    let Some(ctx) = (unsafe { vm_ref(thread) }) else {
        return;
    };
    ctx.exec().pop_frame();
}

unsafe extern "C" fn set_top_frame_pc(thread: ThreadHandle, pc: u32) {
    let Some(ctx) = (unsafe { vm_ref(thread) }) else {
        return;
    };
    ctx.exec().set_top_frame_pc(pc);
}

unsafe extern "C" fn next_frame_id(thread: ThreadHandle) -> u32 {
    let Some(ctx) = (unsafe { vm_ref(thread) }) else {
        return 0;
    };
    ctx.exec().next_frame_id()
}

unsafe extern "C" fn check_safepoint_slow(thread: ThreadHandle) {
    let Some(ctx) = (unsafe { vm_ref(thread) }) else {
        return;
    };
    crate::threads::safepoint::check_safepoint_slow(ctx);
}

unsafe extern "C" fn report_stack_overflow(thread: ThreadHandle) {
    let Some(ctx) = (unsafe { vm_ref(thread) }) else {
        return;
    };
    let err = crate::exec::stack_guard::overflow(ctx);
    ctx.exec().set_exception(Value::Str(err.to_string().into()));
}

unsafe extern "C" fn report_internal_error(thread: ThreadHandle, msg: AbiStr) {
    let Some(ctx) = (unsafe { vm_ref(thread) }) else {
        return;
    };
    let text = unsafe { abi_str(msg) }.unwrap_or("internal VM error");
    let fatal = crate::exec::stack_guard::fatal_error(ctx, text);
    ctx.exec().set_exception(Value::Str(fatal.to_string().into()));
}

unsafe extern "C" fn reject_suspension(thread: ThreadHandle, context: AbiStr) {
    let Some(ctx) = (unsafe { vm_ref(thread) }) else {
        return;
    };
    let where_str = unsafe { abi_str(context) }.unwrap_or("native");
    let err = crate::exec::outcome::reject_suspension(ctx, where_str);
    let _ = raise_op_error(ctx, ctx.module().map(|m| &**m), err.into());
}

unsafe extern "C" fn raise_divide_by_zero(thread: ThreadHandle, module: ModuleHandle, is_rem: u8) {
    let Some(ctx) = (unsafe { vm_ref(thread) }) else {
        return;
    };
    let module = unsafe { module_ref(module) }.or_else(|| ctx.module().map(|m| &**m));
    let op = if is_rem != 0 { "%" } else { "/" };
    let _ = raise_op_error(
        ctx,
        module,
        OpError::throw(
            crate::exec::ops::object::error::DIV_BY_ZERO_EXC,
            crate::exec::ops::object::error::div_by_zero_msg(op),
        ),
    );
}

unsafe extern "C" fn top_frame_reg_is_u64(thread: ThreadHandle, reg: u32) -> u8 {
    let Some(ctx) = (unsafe { vm_ref(thread) }) else {
        return 0;
    };
    let is_u64 = ctx.exec().top_vm_frame_site().is_some_and(|(func, _)| {
        unsafe { func.as_ref() }.is_some_and(|f| {
            f.reg_types.get(reg as usize).copied() == Some(crate::zpkg::IrType::U64)
        })
    });
    u8::from(is_u64)
}

unsafe extern "C" fn is_fatal(thread: ThreadHandle) -> u8 {
    let Some(ctx) = (unsafe { vm_ref(thread) }) else {
        return 0;
    };
    u8::from(crate::exec::stack_guard::is_fatal(ctx))
}

unsafe extern "C" fn set_exception(thread: ThreadHandle, exc: AbiValue) {
    let Some(ctx) = (unsafe { vm_ref(thread) }) else {
        return;
    };
    ctx.exec().set_exception(abi_to_val(exc));
}

unsafe extern "C" fn take_exception(thread: ThreadHandle, out_exc: *mut AbiValue) -> u8 {
    let Some(ctx) = (unsafe { vm_ref(thread) }) else {
        return 0;
    };
    let Some(out_exc) = (unsafe { out_exc.as_mut() }) else {
        return 0;
    };
    match ctx.exec().take_exception() {
        Some(exc) => {
            *out_exc = val_to_abi(exc);
            1
        }
        None => 0,
    }
}

unsafe extern "C" fn record_throw(
    thread: ThreadHandle,
    module: ModuleHandle,
    exc: AbiValue,
    throw_offset: u32,
) {
    let Some(ctx) = (unsafe { vm_ref(thread) }) else {
        return;
    };
    let Some(module) = (unsafe { module_ref(module) }) else {
        return;
    };
    let v = abi_to_val(exc);
    crate::exec::exception::record_throw(ctx, module, &v, throw_offset);
    ctx.exec().set_exception(v);
}

unsafe extern "C" fn install_catch(
    thread: ThreadHandle,
    frames_unwound: u32,
    out_exc: *mut AbiValue,
) {
    let Some(ctx) = (unsafe { vm_ref(thread) }) else {
        return;
    };
    let pending = ctx.exec().take_exception();
    if let Some(value) = &pending {
        crate::exec::exception::record_catch(ctx, value, frames_unwound);
    }
    if let Some(out) = unsafe { out_exc.as_mut() } {
        *out = pending.map_or(AbiValue::NULL, val_to_abi);
    }
}

unsafe extern "C" fn match_catch_type(
    thread: ThreadHandle,
    module: ModuleHandle,
    target: AbiStr,
    key_ptr: *const c_void,
    mta: AbiOpaqueSpan,
    recv0: *const AbiValue,
) -> u8 {
    let Some(ctx) = (unsafe { vm_ref(thread) }) else {
        return 0;
    };
    let Some(module) = (unsafe { module_ref(module) }) else {
        return 0;
    };
    let Some(target) = (unsafe { abi_str(target) }) else {
        return 0;
    };
    let fallback_key = TypeKeyCell::default();
    let key = unsafe { super::aot_sites::resolve_catch_key(ctx, key_ptr) }.unwrap_or(&fallback_key);
    let Some(exc) = ctx.exec().peek_exception() else {
        return 0;
    };
    let mta_slice = unsafe { opaque_mta(mta) };
    let recv_val = unsafe { recv0.cast::<Value>().as_ref() };
    let env = TypeParamEnv::new(mta_slice, recv_val);
    u8::from(crate::exec::ops::exception::matches_typed_catch(
        ctx,
        &module.type_registry,
        &exc,
        target,
        key,
        env,
    ))
}

unsafe extern "C" fn record_compile_stats(
    thread: ThreadHandle,
    compiled_delta: u64,
    elapsed_us: u64,
) {
    let Some(ctx) = (unsafe { vm_ref(thread) }) else {
        return;
    };
    let c = ctx.counters();
    if compiled_delta != 0 {
        c.jit_methods_compiled.fetch_add(compiled_delta, Ordering::Relaxed);
    }
    if elapsed_us != 0 {
        c.jit_compile_us_total.fetch_add(elapsed_us, Ordering::Relaxed);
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

unsafe extern "C" fn enter_interp_frame(
    thread: ThreadHandle,
    func: FuncHandle,
    regs_buf: *const AbiRegBuffer,
    caller_pc: u32,
    out_dbg_depth: *mut usize,
) -> u8 {
    let Some(ctx) = (unsafe { vm_ref(thread) }) else {
        return 3;
    };
    if caller_pc != u32::MAX {
        ctx.exec().set_top_frame_pc(caller_pc);
    }
    crate::exec::push_frame(ctx, VmFrame::new_abi(func.cast::<Function>(), regs_buf));
    if let Err(err) = crate::exec::stack_guard::check(ctx) {
        ctx.exec().set_exception(Value::Str(err.to_string().into()));
        return 2;
    }
    #[cfg(feature = "debugger-hooks")]
    {
        if let Some(backend) = crate::exec::engine::debugger_backend(ctx) {
            if backend.is_enabled() {
                let depth = ctx.exec().frame_stack_depth();
                if depth == 1 {
                    backend.execution_started(crate::exec::engine::DebugThreadId(
                        ctx.threads().debug_id(),
                    ));
                }
                if let Some(slot) = unsafe { out_dbg_depth.as_mut() } {
                    *slot = depth;
                }
                return 1;
            }
        }
    }
    #[cfg(not(feature = "debugger-hooks"))]
    let _ = out_dbg_depth;
    0
}

unsafe extern "C" fn populate_stack_trace(
    thread: ThreadHandle,
    module: ModuleHandle,
    exc: AbiValue,
) {
    let Some(ctx) = (unsafe { vm_ref(thread) }) else {
        return;
    };
    let Some(module) = (unsafe { module_ref(module) }).or_else(|| ctx.module().map(|m| &**m)) else {
        return;
    };
    let v = abi_to_val(exc);
    crate::exec::exception::populate_stack_trace(&v, ctx, module);
}

unsafe extern "C" fn debugger_leave(thread: ThreadHandle, depth: usize) {
    #[cfg(feature = "debugger-hooks")]
    {
        if depth != 1 {
            return;
        }
        let Some(ctx) = (unsafe { vm_ref(thread) }) else {
            return;
        };
        if let Some(backend) = crate::exec::engine::debugger_backend(ctx) {
            backend.execution_finished(crate::exec::engine::DebugThreadId(ctx.threads().debug_id()));
        }
    }
    #[cfg(not(feature = "debugger-hooks"))]
    {
        let _ = (thread, depth);
    }
}

unsafe extern "C" fn locate_error(
    thread: ThreadHandle,
    func: FuncHandle,
    block: u32,
    instr: u32,
    msg: AbiStr,
) {
    let Some(ctx) = (unsafe { vm_ref(thread) }) else {
        return;
    };
    let text = unsafe { abi_str(msg) }.unwrap_or("internal VM error");
    let formatted = if let Some(func) = unsafe { func.cast::<Function>().as_ref() } {
        let (line, col) = crate::zpkg::debug::resolve_line(func.line_table(), block, instr);
        let loc_str = if col > 0 {
            format!("line {line}, col {col}")
        } else {
            format!("line {line}")
        };
        format!("{text}\n  at {} ({loc_str})", func.name)
    } else {
        text.to_owned()
    };
    let fatal = crate::exec::stack_guard::fatal_error(ctx, &formatted);
    ctx.exec().set_exception(Value::Str(fatal.to_string().into()));
}

unsafe extern "C" fn capture_suspend(
    thread: ThreadHandle,
    func: FuncHandle,
    req: *const AbiCaptureSuspendReq,
) -> ComponentStatus {
    #[cfg(feature = "interp")]
    {
        let Some(ctx) = (unsafe { vm_ref(thread) }) else {
            return ComponentStatus::INVALID_ARGUMENT;
        };
        let Some(req) = (unsafe { req.as_ref() }) else {
            return ComponentStatus::INVALID_ARGUMENT;
        };
        let AbiCaptureSuspendReq {
            block,
            instr,
            dst,
            is_await_task,
            _pad: _,
            args_ptr,
            args_len,
            regs_ptr,
            regs_len,
            mta,
            refs,
            refs_len,
        } = *req;
        let func = if let Some(f) = unsafe { func.cast::<Function>().as_ref() } {
            f
        } else if let Some((func_ptr, _)) = ctx.exec().top_vm_frame_site() {
            let Some(f) = (unsafe { func_ptr.as_ref() }) else {
                return ComponentStatus::INVALID_ARGUMENT;
            };
            f
        } else {
            return ComponentStatus::INVALID_ARGUMENT;
        };
        let arg_regs: &[u32] = if args_ptr.is_null() || args_len == 0 {
            &[]
        } else {
            unsafe { core::slice::from_raw_parts(args_ptr, args_len) }
        };
        let regs: &[Value] = if regs_ptr.is_null() || regs_len == 0 {
            &[]
        } else {
            unsafe { core::slice::from_raw_parts(regs_ptr.cast::<Value>(), regs_len) }
        };
        let writebacks = if refs_len == 0 {
            &[]
        } else if refs.is_null() {
            return ComponentStatus::INVALID_ARGUMENT;
        } else {
            unsafe { core::slice::from_raw_parts(refs, refs_len) }
        };
        let mta_slice = unsafe { opaque_mta(mta) };
        let (suspension, stamp) = match is_await_task {
            1 => (crate::tasks::async_cont::Suspension::AwaitTask, u32::MAX),
            2 => (crate::tasks::async_cont::Suspension::DirectCall, u32::MAX),
            _ => {
                let pc = ctx.exec().top_vm_frame_site().map_or(u32::MAX, |(_, pc)| pc);
                (crate::tasks::async_cont::Suspension::Call(arg_regs), pc)
            }
        };
        let sanitized: smallvec::SmallVec<[Value; 32]>;
        let regs_to_capture: &[Value] = if is_await_task == 2 {
            let mask = func.jit_gc_root_mask();
            if (mask[0] & mask[1]) != u64::MAX && regs.len() <= 128 {
                sanitized = sanitize_direct_suspend_regs(regs, mask);
                &sanitized
            } else {
                regs
            }
        } else {
            regs
        };
        match crate::tasks::async_cont::capture_frame(
            ctx,
            func,
            block as usize,
            instr as usize,
            stamp,
            dst,
            suspension,
            regs_to_capture,
            mta_slice,
            writebacks,
        ) {
            Ok(()) => ComponentStatus::SUSPENDED,
            Err(err) => {
                crate::exec::outcome::discard_suspension(ctx);
                record_internal_error(ctx, err)
            }
        }
    }
    #[cfg(not(feature = "interp"))]
    {
        let _ = (thread, func, req);
        ComponentStatus::UNAVAILABLE
    }
}

unsafe extern "C" fn push_reg_slab_chunk(thread: ThreadHandle, min_slots: usize) -> u8 {
    let Some(ctx) = (unsafe { vm_ref(thread) }) else {
        return 2;
    };
    ctx.exec().push_reg_slab_chunk(min_slots)
}

unsafe extern "C" fn pop_reg_slab_chunk(thread: ThreadHandle) {
    if let Some(ctx) = unsafe { vm_ref(thread) } {
        ctx.exec().pop_reg_slab_chunk();
    }
}

unsafe extern "C" fn set_jit_gc_root_mask(func: FuncHandle, mask_lo: u64, mask_hi: u64) {
    if let Some(f) = unsafe { func.cast::<Function>().as_ref() } {
        f.set_jit_gc_root_mask(mask_lo, mask_hi);
    }
}

pub(super) fn sanitize_direct_suspend_regs(
    regs: &[Value],
    mask: [u64; 2],
) -> smallvec::SmallVec<[Value; 32]> {
    let [m0, m1] = mask;
    regs.iter()
        .enumerate()
        .map(|(r, v)| {
            let word = if r < 64 { m0 } else { m1 };
            let bit = 1u64 << (r & 63);
            if (word & bit) != 0
                || matches!(
                    v,
                    Value::I64(_) | Value::F64(_) | Value::Bool(_) | Value::Char(_)
                )
            {
                *v
            } else {
                Value::Null
            }
        })
        .collect()
}

pub(super) static SERVICE: FrameService = FrameService {
    header: ApiHeader::of::<FrameService>(FrameService::VERSION),
    push_frame,
    pop_frame,
    set_top_frame_pc,
    next_frame_id,
    check_safepoint_slow,
    report_stack_overflow,
    report_internal_error,
    reject_suspension,
    raise_divide_by_zero,
    top_frame_reg_is_u64,
    is_fatal,
    set_exception,
    take_exception,
    record_throw,
    install_catch,
    match_catch_type,
    record_compile_stats,
    probe_debugger,
    enter_interp_frame,
    populate_stack_trace,
    debugger_leave,
    locate_error,
    capture_suspend,
    push_reg_slab_chunk,
    pop_reg_slab_chunk,
    set_jit_gc_root_mask,
};
