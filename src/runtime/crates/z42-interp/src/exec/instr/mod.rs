//! Exhaustive 68-opcode `IrInsn` dispatcher for `z42-interp`.
//!
//! Call-class opcodes live in [`call`]; pure scalar/arith/cmp/string/convert leaf opcodes
//! live in [`leaf_scalar`]; heap/object/array/struct/ref/native/pin leaf opcodes live in
//! [`leaf_memory`].

pub(crate) mod call;
mod leaf_memory;
mod leaf_scalar;

use std::sync::atomic::{AtomicU32, AtomicU8, Ordering};

use z42_abi::component::ComponentStatus;
use z42_rs::engine::ir::{IrAuxSite, IrFunction, IrInsn, IrStrIntrinsic, IrType};
use z42_abi::types::{
    value_tag, AbiCallArgs, AbiExecOutcome, AbiTierTargetKind, AbiTryStatus, AbiValue,
    ModuleHandle, ThreadHandle,
};

use crate::runtime::frame::InterpFrame;
use crate::runtime::{BaselineEngine, PreparedPlan};

pub(super) use leaf_scalar::exec_add;

use super::{exec_function_from_receiver_regs, fast_mem, take_exception_or_fatal};
pub(in crate::exec) use call::apply_call_outcome;
use call::{
    exec_builtin, exec_call, exec_call_indirect, exec_obj_new, exec_vcall_slow,
    handle_call_suspended,
};

pub(crate) enum StepResult {
    Continue,
    Thrown(AbiValue),
    Suspended,
    InternalError,
}

#[allow(clippy::too_many_arguments)]
#[inline]
pub(in crate::exec) unsafe fn exec_call_site<const DEBUG: bool>(
    engine: &BaselineEngine,
    thread: ThreadHandle,
    module: ModuleHandle,
    plan: &PreparedPlan,
    ir: &IrFunction,
    frame: &mut InterpFrame,
    block_idx: usize,
    instr_idx: usize,
    dst: u32,
    site: u32,
) -> StepResult {
    let cs = unsafe { &ir.call_sites()[site as usize] };
    if cs.str_intrinsic != IrStrIntrinsic::None && cs.mta.len == 0 {
        let args_slice = unsafe { cs.args.as_slice() };
        let recv_ok = args_slice.first().and_then(|&r| frame.get(r).ok());
        let idx_ok = match cs.str_intrinsic {
            IrStrIntrinsic::Length | IrStrIntrinsic::ByteLength => Some(AbiValue::NULL),
            IrStrIntrinsic::CharAt | IrStrIntrinsic::IndexOf | IrStrIntrinsic::ByteAt => {
                args_slice.get(1).and_then(|&r| frame.get(r).ok())
            }
            IrStrIntrinsic::None | IrStrIntrinsic::FromUtf8 => None,
        };
        if let (Some(rv), Some(iv)) = (recv_ok, idx_ok) {
            if let Some(val) = unsafe {
                fast_mem::try_inline_str_intrinsic(
                    &engine.services.layout,
                    thread,
                    cs.str_intrinsic,
                    rv,
                    iv,
                    true,
                )
            } {
                frame.set(dst, val);
                unsafe { engine.services.check_safepoint(thread) };
                return StepResult::Continue;
            }
        }
    }
    if cs.mta.len == 0 && cs.args.len == 1 && !cs.direct_reader.entry.is_null() {
        let amb = unsafe {
            (&*cs.direct_reader.ambiguous.cast::<AtomicU8>()).load(Ordering::Relaxed)
        };
        if amb == 0 {
            let ready =
                unsafe { (&*cs.direct_reader.ready.cast::<AtomicU32>()).load(Ordering::Relaxed) };
            let epoch =
                unsafe { (&*cs.direct_reader.epoch.cast::<AtomicU32>()).load(Ordering::Relaxed) };
            if ready == epoch {
                let obj_reg = unsafe { *cs.args.ptr };
                if let Ok(ov) = frame.get(obj_reg) {
                    if let Some(val) = unsafe {
                        fast_mem::try_inline_field_get_mono(
                            &engine.services.layout,
                            ov,
                            cs.direct_reader.entry,
                        )
                    } {
                        frame.set(dst, val);
                        unsafe { engine.services.check_safepoint(thread) };
                        return StepResult::Continue;
                    }
                }
            }
        }
    }
    let res = unsafe {
        exec_call::<DEBUG>(
            engine,
            thread,
            module,
            plan.func,
            ir,
            frame,
            block_idx,
            instr_idx,
            dst,
            cs.func,
            cs.args,
            cs.mta,
            cs.has_forwarded_mta,
            cs.method_id,
            cs.token_ptr,
            cs.linear_offset,
        )
    };
    if matches!(res, StepResult::Continue) {
        unsafe { engine.services.check_safepoint(thread) };
    }
    res
}

#[allow(clippy::too_many_arguments)]
#[inline(never)]
pub(in crate::exec) unsafe fn exec_vcall_site(
    engine: &BaselineEngine,
    thread: ThreadHandle,
    module: ModuleHandle,
    plan: &PreparedPlan,
    ir: &IrFunction,
    frame: &mut InterpFrame,
    block_idx: usize,
    instr_idx: usize,
    dst: u32,
    obj: u32,
    site: u32,
    debug: bool,
) -> StepResult {
    let vs = unsafe { &ir.vcall_sites()[site as usize] };
    if vs.has_forwarded_mta == 0 && vs.mta.len == 0 {
        if let Ok(ov) = frame.get(obj) {
            if vs.str_intrinsic != IrStrIntrinsic::None {
                let args_slice = unsafe { vs.args.as_slice() };
                let idx_ok = match vs.str_intrinsic {
                    IrStrIntrinsic::Length | IrStrIntrinsic::ByteLength => Some(AbiValue::NULL),
                    IrStrIntrinsic::CharAt | IrStrIntrinsic::IndexOf | IrStrIntrinsic::ByteAt => {
                        args_slice.first().and_then(|&r| frame.get(r).ok())
                    }
                    IrStrIntrinsic::None | IrStrIntrinsic::FromUtf8 => None,
                };
                if let Some(iv) = idx_ok {
                    if let Some(val) = unsafe {
                        fast_mem::try_inline_str_intrinsic(
                            &engine.services.layout,
                            thread,
                            vs.str_intrinsic,
                            ov,
                            iv,
                            false,
                        )
                    } {
                        frame.set(dst, val);
                        return StepResult::Continue;
                    }
                }
            }
            if vs.args.len == 0 && ov.tag == value_tag::OBJECT && !vs.field_reader_entry_ptr.is_null()
            {
                if let Some(val) = unsafe {
                    fast_mem::try_inline_field_get_mono(
                        &engine.services.layout,
                        ov,
                        vs.field_reader_entry_ptr,
                    )
                } {
                    frame.set(dst, val);
                    return StepResult::Continue;
                }
            }
            if !vs.ic_ptr.is_null() {
                if let Some(fn_id) =
                    unsafe { z42_rs::engine::layout::try_inline_vcall_ic(&engine.services.layout, ov, vs.ic_ptr) }
                {
                    if let Some(target_plan) = unsafe { engine.plan_by_fn_id(thread, module, fn_id) }
                    {
                        if !debug
                            && ov.tag == value_tag::OBJECT
                            && vs.args.len == 1
                            && !vs.args.ptr.is_null()
                        {
                            if let Some(sr) = target_plan.scalar_return.as_deref() {
                                let arg_reg = unsafe { *vs.args.ptr };
                                if let Ok(av) = frame.get(arg_reg) {
                                    if av.tag == value_tag::I64 {
                                        if let Some(res) = sr.evaluate_vcall_i64(av.payload as i64) {
                                            frame.set(dst, AbiValue::from_i64(res));
                                            return StepResult::Continue;
                                        }
                                    }
                                }
                            }
                        }
                        let unresolved = engine.services.layout.unresolved_token;
                        if target_plan.has_direct_field_reader == 0
                            && target_plan.method_flags & z42_rs::engine::ir::IR_METHOD_FLAG_VCALL_FORWARD
                                == 0
                        {
                            if target_plan.forward_token != unresolved
                                && vs.args.len + 1 == target_plan.param_count as usize
                            {
                                let _pc = unsafe {
                                    crate::runtime::frame::TopPcGuard::new(
                                        &engine.services,
                                        thread,
                                        vs.linear_offset,
                                    )
                                };
                                let mut out = AbiValue::NULL;
                                let st = if vs.args.len == 0 {
                                    unsafe {
                                        (engine.services.dispatch.call_forward_unary)(
                                            thread,
                                            module,
                                            target_plan.func,
                                            target_plan.forward_token,
                                            &ov,
                                            &mut out,
                                        )
                                    }
                                } else {
                                    let req = z42_rs::engine::services::AbiCallForwardReq {
                                        wrapper_func: target_plan.func,
                                        forward_token: target_plan.forward_token,
                                        has_this: 1,
                                        _pad: [0; 3],
                                        this_val: ov,
                                        regs_ptr: frame.regs().as_ptr(),
                                        regs_len: frame.regs().len(),
                                        arg_indices_ptr: vs.args.ptr,
                                        arg_indices_len: vs.args.len,
                                    };
                                    unsafe {
                                        (engine.services.dispatch.call_forward)(
                                            thread,
                                            module,
                                            &req,
                                            &mut out,
                                        )
                                    }
                                };
                                if st == ComponentStatus::OK {
                                    frame.set(dst, out);
                                    return StepResult::Continue;
                                }
                                if st == ComponentStatus::SUSPENDED {
                                    return unsafe {
                                        handle_call_suspended(
                                            engine,
                                            thread,
                                            plan.func,
                                            ir,
                                            frame,
                                            block_idx,
                                            instr_idx,
                                            dst,
                                        )
                                    };
                                }
                                return unsafe {
                                    take_exception_or_fatal(
                                        engine,
                                        thread,
                                        plan.func,
                                        block_idx,
                                        instr_idx,
                                        st,
                                    )
                                };
                            }
                            let args_slice = unsafe { vs.args.as_slice() };
                            if unsafe { engine.services.has_optimizing_engine(thread) } {
                                let has_ref = ov.tag == value_tag::REF
                                    || args_slice.iter().any(|&r| {
                                        frame
                                            .regs()
                                            .get(r as usize)
                                            .is_some_and(|v| v.tag == value_tag::REF)
                                    });
                                if !has_ref {
                                    let _pc = unsafe {
                                        crate::runtime::frame::TopPcGuard::new(
                                            &engine.services,
                                            thread,
                                            vs.linear_offset,
                                        )
                                    };
                                    let call_args = AbiCallArgs::receiver(
                                        ov,
                                        frame.regs().as_ptr(),
                                        frame.regs().len(),
                                        vs.args.ptr,
                                        vs.args.len,
                                    );
                                    let mut out = AbiExecOutcome::VOID;
                                    let st = unsafe {
                                        (engine.services.dispatch.try_tier_invoke)(
                                            thread,
                                            AbiTierTargetKind::SiteId,
                                            fn_id as usize,
                                            core::ptr::null(),
                                            &call_args,
                                            vs.mta,
                                            &mut out,
                                        )
                                    };
                                    if st == AbiTryStatus::Handled {
                                        return apply_call_outcome(
                                            engine, thread, plan.func, ir, frame, block_idx,
                                            instr_idx, dst, out,
                                        );
                                    }
                                }
                            }
                            let outcome = unsafe {
                                exec_function_from_receiver_regs(
                                    engine,
                                    thread,
                                    module,
                                    target_plan,
                                    ov,
                                    frame.regs(),
                                    args_slice,
                                    vs.mta,
                                    vs.linear_offset,
                                )
                            };
                            return apply_call_outcome(
                                engine, thread, plan.func, ir, frame, block_idx, instr_idx, dst,
                                outcome,
                            );
                        }
                    }
                }
            }
        }
    }
    unsafe {
        exec_vcall_slow(
            engine,
            thread,
            module,
            plan.func,
            ir,
            frame,
            block_idx,
            instr_idx,
            dst,
            obj,
            vs.method,
            vs.args,
            vs.mta,
            vs.has_forwarded_mta,
            vs.ic_ptr,
            vs.linear_offset,
        )
    }
}

#[allow(clippy::too_many_arguments)]
#[cfg_attr(all(not(debug_assertions), not(target_arch = "wasm32")), inline(always))]
#[cfg_attr(target_arch = "wasm32", inline(never))]
pub(crate) unsafe fn exec_instr<const DEBUG: bool>(
    engine: &BaselineEngine,
    thread: ThreadHandle,
    module: ModuleHandle,
    plan: &PreparedPlan,
    ir: &IrFunction,
    reg_types: &[IrType],
    frame: &mut InterpFrame,
    block_idx: usize,
    instr_idx: usize,
    insn: &IrInsn,
) -> StepResult {
    match *insn {
        IrInsn::Call { dst, site } => unsafe {
            exec_call_site::<DEBUG>(
                engine, thread, module, plan, ir, frame, block_idx, instr_idx, dst, site,
            )
        },
        IrInsn::Builtin { dst, site } => {
            let IrAuxSite::Builtin {
                name,
                args,
                builtin_id,
            } = (unsafe { ir.aux_sites()[site as usize] })
            else {
                return StepResult::InternalError;
            };
            unsafe {
                exec_builtin(
                    engine,
                    thread,
                    plan.func,
                    ir,
                    frame,
                    block_idx,
                    instr_idx,
                    dst,
                    name,
                    args,
                    builtin_id,
                )
            }
        }
        IrInsn::CallIndirect { dst, callee, site } => {
            let IrAuxSite::CallIndirect {
                args,
                linear_offset,
            } = (unsafe { ir.aux_sites()[site as usize] })
            else {
                return StepResult::InternalError;
            };
            let res = unsafe {
                exec_call_indirect(
                    engine,
                    thread,
                    module,
                    plan.func,
                    ir,
                    frame,
                    block_idx,
                    instr_idx,
                    dst,
                    callee,
                    args,
                    linear_offset,
                )
            };
            if matches!(res, StepResult::Continue) {
                unsafe { engine.services.check_safepoint(thread) };
            }
            res
        }
        IrInsn::ObjNew { dst, site } => {
            let IrAuxSite::ObjNew {
                class_name,
                ctor_name,
                args,
                object_args_raw,
                site_ptr,
                ctor_known,
                stack_alloc,
            } = (unsafe { ir.aux_sites()[site as usize] })
            else {
                return StepResult::InternalError;
            };
            unsafe {
                exec_obj_new::<DEBUG>(
                    engine,
                    thread,
                    module,
                    plan.func,
                    frame,
                    block_idx,
                    instr_idx,
                    dst,
                    class_name,
                    ctor_name,
                    args,
                    object_args_raw,
                    site_ptr,
                    ctor_known,
                    stack_alloc,
                )
            }
        }
        IrInsn::VCall { dst, obj, site } => unsafe {
            exec_vcall_site(
                engine, thread, module, plan, ir, frame, block_idx, instr_idx, dst, obj, site,
                DEBUG,
            )
        },
        _ => unsafe {
            exec_leaf_instr(
                engine, thread, module, plan, ir, reg_types, frame, block_idx, instr_idx, insn,
            )
        },
    }
}

macro_rules! get_reg {
    ($engine:expr, $thread:expr, $func:expr, $bi:expr, $ii:expr, $frame:expr, $r:expr) => {
        match $frame.get($r) {
            Ok(v) => v,
            Err(msg) => {
                unsafe { locate_error($engine, $thread, $func, $bi, $ii, &msg) };
                return StepResult::InternalError;
            }
        }
    };
}


pub(self) use get_reg;

#[allow(clippy::too_many_arguments)]
#[cfg_attr(not(debug_assertions), inline(always))]
#[cfg_attr(debug_assertions, inline(never))]
unsafe fn exec_leaf_instr(
    engine: &BaselineEngine,
    thread: ThreadHandle,
    module: ModuleHandle,
    plan: &PreparedPlan,
    ir: &IrFunction,
    reg_types: &[IrType],
    frame: &mut InterpFrame,
    block_idx: usize,
    instr_idx: usize,
    insn: &IrInsn,
) -> StepResult {
    if let Some(res) = unsafe {
        leaf_scalar::exec_leaf_scalar(
            engine, thread, module, plan.func, reg_types, frame, block_idx, instr_idx, insn,
        )
    } {
        return res;
    }
    unsafe {
        leaf_memory::exec_leaf_memory(
            engine, thread, module, plan, ir, reg_types, frame, block_idx, instr_idx, insn,
        )
    }
}
