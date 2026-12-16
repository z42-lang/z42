//! Exhaustive 68-opcode `IrInsn` dispatcher for `z42-interp`.
//!
//! Call-class opcodes live in [`call`]; pure scalar/arith/cmp/string/convert leaf opcodes
//! live in [`leaf_scalar`]; heap/object/array/struct/ref/native/pin leaf opcodes live in
//! [`leaf_memory`].

mod call;
mod leaf_memory;
mod leaf_scalar;

use std::sync::atomic::{AtomicU32, AtomicU8, Ordering};

use z42_abi::component::ComponentStatus;
use z42_abi::ir::{IrFunction, IrInsn, IrType};
use z42_abi::types::{value_tag, AbiValue, ModuleHandle, ThreadHandle};

use crate::runtime::frame::InterpFrame;
use crate::runtime::{BaselineEngine, PreparedPlan};

use super::{exec_function_from_receiver_regs, fast_mem, take_exception_or_fatal};
use call::{
    apply_call_outcome, exec_builtin, exec_call, exec_call_indirect, exec_obj_new, exec_vcall_slow,
};

pub(crate) enum StepResult {
    Continue,
    Thrown(AbiValue),
    Suspended,
    InternalError,
}

#[allow(clippy::too_many_arguments)]
#[cfg_attr(not(debug_assertions), inline(always))]
pub(crate) unsafe fn exec_instr(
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
        IrInsn::Call {
            dst,
            func,
            args,
            mta,
            has_forwarded_mta,
            method_id,
            token_ptr,
            linear_offset,
            direct_reader,
            ..
        } => {
            if mta.len == 0 && args.len == 1 && !direct_reader.entry.is_null() {
                let amb =
                    unsafe { (&*direct_reader.ambiguous.cast::<AtomicU8>()).load(Ordering::Relaxed) };
                if amb == 0 {
                    let ready =
                        unsafe { (&*direct_reader.ready.cast::<AtomicU32>()).load(Ordering::Relaxed) };
                    let epoch =
                        unsafe { (&*direct_reader.epoch.cast::<AtomicU32>()).load(Ordering::Relaxed) };
                    if ready == epoch {
                        let obj_reg = unsafe { *args.ptr };
                        if let Ok(ov) = frame.get(obj_reg) {
                            if let Some(val) = unsafe {
                                fast_mem::try_inline_field_get(
                                    &engine.services.layout,
                                    ov,
                                    direct_reader.entry,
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
                exec_call(
                    engine,
                    thread,
                    module,
                    plan.func,
                    frame,
                    block_idx,
                    instr_idx,
                    dst,
                    func,
                    args,
                    mta,
                    has_forwarded_mta,
                    method_id,
                    token_ptr,
                    linear_offset,
                )
            };
            if matches!(res, StepResult::Continue) {
                unsafe { engine.services.check_safepoint(thread) };
            }
            res
        }
        IrInsn::Builtin {
            dst,
            name,
            args,
            builtin_id,
        } => unsafe {
            exec_builtin(
                engine,
                thread,
                plan.func,
                frame,
                block_idx,
                instr_idx,
                dst,
                name,
                args,
                builtin_id,
            )
        },
        IrInsn::CallIndirect {
            dst,
            callee,
            args,
            linear_offset,
        } => {
            let res = unsafe {
                exec_call_indirect(
                    engine,
                    thread,
                    module,
                    plan.func,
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
        IrInsn::ObjNew {
            dst,
            class_name,
            ctor_name,
            args,
            object_args_raw,
            site_ptr,
            ctor_known,
            stack_alloc,
        } => unsafe {
            exec_obj_new(
                engine,
                thread,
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
        },
        IrInsn::VCall {
            dst,
            obj,
            method,
            args,
            mta,
            has_forwarded_mta,
            ic_ptr,
            field_reader_entry_ptr,
            linear_offset,
            ..
        } => {
            if has_forwarded_mta == 0 && mta.len == 0 {
                if let Ok(ov) = frame.get(obj) {
                    if args.len == 0
                        && ov.tag == value_tag::OBJECT
                        && !field_reader_entry_ptr.is_null()
                    {
                        if let Some(val) = unsafe {
                            fast_mem::try_inline_field_get(
                                &engine.services.layout,
                                ov,
                                field_reader_entry_ptr,
                            )
                        } {
                            frame.set(dst, val);
                            return StepResult::Continue;
                        }
                    }
                    if !ic_ptr.is_null() {
                        if let Some(fn_id) = unsafe {
                            fast_mem::try_inline_vcall_ic(&engine.services.layout, ov, ic_ptr)
                        } {
                            if let Some(target_plan) =
                                unsafe { engine.plan_by_fn_id(thread, module, fn_id) }
                            {
                                let unresolved = engine.services.layout.unresolved_token;
                                if target_plan.has_direct_field_reader == 0 {
                                    if target_plan.forward_token != unresolved
                                        && args.len + 1 == target_plan.param_count as usize
                                    {
                                        let mut out = AbiValue::NULL;
                                        let st = if args.len == 0 {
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
                                            unsafe {
                                                (engine.services.dispatch.call_forward)(
                                                    thread,
                                                    module,
                                                    target_plan.func,
                                                    target_plan.forward_token,
                                                    1,
                                                    ov,
                                                    frame.regs().as_ptr(),
                                                    frame.regs().len(),
                                                    args.ptr,
                                                    args.len,
                                                    &mut out,
                                                )
                                            }
                                        };
                                        if st == ComponentStatus::OK {
                                            frame.set(dst, out);
                                            return StepResult::Continue;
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
                                    if !unsafe { engine.services.has_optimizing_engine(thread) } {
                                        let args_slice = unsafe { args.as_slice() };
                                        let outcome = unsafe {
                                            exec_function_from_receiver_regs(
                                                engine,
                                                thread,
                                                module,
                                                target_plan,
                                                ov,
                                                frame.regs(),
                                                args_slice,
                                                mta,
                                                linear_offset,
                                            )
                                        };
                                        return apply_call_outcome(frame, dst, outcome);
                                    }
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
                    frame,
                    block_idx,
                    instr_idx,
                    dst,
                    obj,
                    method,
                    args,
                    mta,
                    has_forwarded_mta,
                    ic_ptr,
                    linear_offset,
                )
            }
        }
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
