//! Exhaustive 68-opcode `IrInsn` dispatcher for `z42-interp`.
//!
//! Pure scalar/arithmetic/compare/bitwise/logical operations execute inline via
//! [`z42_abi::scalar`]; hot direct calls (`Call`) bypass Core FFI completely when
//! barriers are settled; heap/object/array/struct/builtin/vcall operations invoke
//! Core's stateless domain services directly on `InterpFrame::native`.
//!
//! Call-class opcodes live in `exec_instr`, while leaf opcodes live in
//! `exec_leaf_instr` (`#[inline(always)]` in release for a single flat jump table,
//! `#[inline(never)]` in debug so deep recursion stays well within 1 MiB Windows
//! debug thread stacks).

use core::ffi::c_void;
use std::sync::atomic::{AtomicU32, AtomicU8, Ordering};

use z42_abi::component::ComponentStatus;
use z42_abi::ir::{IrFunction, IrInsn, IrType, IR_METHOD_FLAG_SRET};
use z42_abi::scalar::{
    add_numeric, bit_and, bit_not, bit_or, bit_xor, convert_primitive, div_numeric,
    logical_not, mul_numeric, neg_numeric, pair_u64, reg_is_u64,
    rem_numeric, shl, shr, sub_numeric, CmpOp, ScalarError,
};
use z42_abi::services::{PinOpKind, RefOpKind, TypeOpKind};
use z42_abi::types::{
    value_tag, AbiCallArgs, AbiExecOutcome, AbiOpaqueSpan, AbiOutcomeKind, AbiStr,
    AbiTierTargetKind, AbiTryStatus, AbiU32Span, AbiValue, FuncHandle, ModuleHandle, ThreadHandle,
};

use crate::runtime::frame::{BoundMtaGuard, InterpFrame};
use crate::runtime::{BaselineEngine, PreparedPlan};

use super::fast_mem;
use super::{
    eval_cmp_val, exec_function_from_receiver_regs, exec_function_from_regs, frame_call_failed,
    locate_error, raise_scalar_error, take_exception_or_fatal,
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
    let func = plan.func;
    match *insn {
        IrInsn::Call { .. }
        | IrInsn::Builtin { .. }
        | IrInsn::CallIndirect { .. }
        | IrInsn::ObjNew { .. }
        | IrInsn::VCall { .. } => StepResult::InternalError,

        // ── Constants & Copy ────────────────────────────────────────────────
        IrInsn::ConstStr { dst, idx } => {
            let mut out = AbiValue::NULL;
            let st = unsafe { (engine.services.object.const_str)(thread, module, idx, &mut out) };
            if st == ComponentStatus::OK {
                frame.set(dst, out);
                StepResult::Continue
            } else {
                unsafe { take_exception_or_fatal(engine, thread, func, block_idx, instr_idx, st) }
            }
        }
        IrInsn::ConstI32 { dst, val } => {
            frame.set(dst, AbiValue::from_i64(i64::from(val)));
            StepResult::Continue
        }
        IrInsn::ConstI64 { dst, val } => {
            frame.set(dst, AbiValue::from_i64(val));
            StepResult::Continue
        }
        IrInsn::ConstF64 { dst, val } => {
            frame.set(dst, AbiValue::from_f64(val));
            StepResult::Continue
        }
        IrInsn::ConstBool { dst, val } => {
            frame.set(dst, AbiValue::from_bool(val != 0));
            StepResult::Continue
        }
        IrInsn::ConstChar { dst, val } => {
            let ch = char::from_u32(val).unwrap_or('\0');
            frame.set(dst, AbiValue::from_char(ch));
            StepResult::Continue
        }
        IrInsn::ConstNull { dst } => {
            frame.set(dst, AbiValue::NULL);
            StepResult::Continue
        }
        IrInsn::Copy { dst, src } => {
            let v = get_reg!(engine, thread, func, block_idx, instr_idx, frame, src);
            frame.set(dst, v);
            StepResult::Continue
        }

        // ── Arithmetic ──────────────────────────────────────────────────────
        IrInsn::Add { dst, a, b } => {
            let va = get_reg!(engine, thread, func, block_idx, instr_idx, frame, a);
            let vb = get_reg!(engine, thread, func, block_idx, instr_idx, frame, b);
            if va.tag == value_tag::I64 && vb.tag == value_tag::I64 {
                frame.set(
                    dst,
                    AbiValue::from_i64((va.payload as i64).wrapping_add(vb.payload as i64)),
                );
                return StepResult::Continue;
            }
            let a_u64 = reg_is_u64(reg_types, a);
            let b_u64 = reg_is_u64(reg_types, b);
            match add_numeric(va, vb, a_u64 || b_u64) {
                Ok(res) => {
                    frame.set(dst, res);
                    StepResult::Continue
                }
                Err(ScalarError::FallbackToRuntime) => {
                    let flags = u8::from(a_u64) | (u8::from(b_u64) << 1);
                    let mut out = AbiValue::NULL;
                    let st = unsafe {
                        (engine.services.object.str_add)(thread, module, va, vb, flags, &mut out)
                    };
                    if st == ComponentStatus::OK {
                        frame.set(dst, out);
                        StepResult::Continue
                    } else {
                        unsafe { take_exception_or_fatal(engine, thread, func, block_idx, instr_idx, st) }
                    }
                }
                Err(e) => unsafe {
                    raise_scalar_error(engine, thread, module, func, block_idx, instr_idx, e, false)
                },
            }
        }
        IrInsn::Sub { dst, a, b } => {
            let va = get_reg!(engine, thread, func, block_idx, instr_idx, frame, a);
            let vb = get_reg!(engine, thread, func, block_idx, instr_idx, frame, b);
            match sub_numeric(va, vb, pair_u64(reg_types, a, b)) {
                Ok(res) => {
                    frame.set(dst, res);
                    StepResult::Continue
                }
                Err(e) => unsafe {
                    raise_scalar_error(engine, thread, module, func, block_idx, instr_idx, e, false)
                },
            }
        }
        IrInsn::Mul { dst, a, b } => {
            let va = get_reg!(engine, thread, func, block_idx, instr_idx, frame, a);
            let vb = get_reg!(engine, thread, func, block_idx, instr_idx, frame, b);
            match mul_numeric(va, vb, pair_u64(reg_types, a, b)) {
                Ok(res) => {
                    frame.set(dst, res);
                    StepResult::Continue
                }
                Err(e) => unsafe {
                    raise_scalar_error(engine, thread, module, func, block_idx, instr_idx, e, false)
                },
            }
        }
        IrInsn::Div { dst, a, b } => {
            let va = get_reg!(engine, thread, func, block_idx, instr_idx, frame, a);
            let vb = get_reg!(engine, thread, func, block_idx, instr_idx, frame, b);
            match div_numeric(va, vb, pair_u64(reg_types, a, b)) {
                Ok(res) => {
                    frame.set(dst, res);
                    StepResult::Continue
                }
                Err(e) => unsafe {
                    raise_scalar_error(engine, thread, module, func, block_idx, instr_idx, e, false)
                },
            }
        }
        IrInsn::Rem { dst, a, b } => {
            let va = get_reg!(engine, thread, func, block_idx, instr_idx, frame, a);
            let vb = get_reg!(engine, thread, func, block_idx, instr_idx, frame, b);
            match rem_numeric(va, vb, pair_u64(reg_types, a, b)) {
                Ok(res) => {
                    frame.set(dst, res);
                    StepResult::Continue
                }
                Err(e) => unsafe {
                    raise_scalar_error(engine, thread, module, func, block_idx, instr_idx, e, true)
                },
            }
        }

        // ── Comparison ──────────────────────────────────────────────────────
        IrInsn::Eq { dst, a, b } => unsafe {
            exec_cmp_insn(engine, thread, module, func, reg_types, frame, block_idx, instr_idx, dst, a, b, CmpOp::Eq)
        },
        IrInsn::Ne { dst, a, b } => unsafe {
            exec_cmp_insn(engine, thread, module, func, reg_types, frame, block_idx, instr_idx, dst, a, b, CmpOp::Ne)
        },
        IrInsn::Lt { dst, a, b } => unsafe {
            exec_cmp_insn(engine, thread, module, func, reg_types, frame, block_idx, instr_idx, dst, a, b, CmpOp::Lt)
        },
        IrInsn::Le { dst, a, b } => unsafe {
            exec_cmp_insn(engine, thread, module, func, reg_types, frame, block_idx, instr_idx, dst, a, b, CmpOp::Le)
        },
        IrInsn::Gt { dst, a, b } => unsafe {
            exec_cmp_insn(engine, thread, module, func, reg_types, frame, block_idx, instr_idx, dst, a, b, CmpOp::Gt)
        },
        IrInsn::Ge { dst, a, b } => unsafe {
            exec_cmp_insn(engine, thread, module, func, reg_types, frame, block_idx, instr_idx, dst, a, b, CmpOp::Ge)
        },

        // ── Logical / Unary / Bitwise ───────────────────────────────────────
        IrInsn::And { dst, a, b } => {
            let va = get_reg!(engine, thread, func, block_idx, instr_idx, frame, a);
            if let Some(ba) = va.as_bool() {
                if !ba {
                    frame.set(dst, AbiValue::from_bool(false));
                    return StepResult::Continue;
                }
                let vb = get_reg!(engine, thread, func, block_idx, instr_idx, frame, b);
                if let Some(bb) = vb.as_bool() {
                    frame.set(dst, AbiValue::from_bool(bb));
                    return StepResult::Continue;
                }
            }
            unsafe {
                raise_scalar_error(
                    engine,
                    thread,
                    module,
                    func,
                    block_idx,
                    instr_idx,
                    ScalarError::TypeMismatch,
                    false,
                )
            }
        }
        IrInsn::Or { dst, a, b } => {
            let va = get_reg!(engine, thread, func, block_idx, instr_idx, frame, a);
            if let Some(ba) = va.as_bool() {
                if ba {
                    frame.set(dst, AbiValue::from_bool(true));
                    return StepResult::Continue;
                }
                let vb = get_reg!(engine, thread, func, block_idx, instr_idx, frame, b);
                if let Some(bb) = vb.as_bool() {
                    frame.set(dst, AbiValue::from_bool(bb));
                    return StepResult::Continue;
                }
            }
            unsafe {
                raise_scalar_error(
                    engine,
                    thread,
                    module,
                    func,
                    block_idx,
                    instr_idx,
                    ScalarError::TypeMismatch,
                    false,
                )
            }
        }
        IrInsn::Not { dst, src } => {
            let v = get_reg!(engine, thread, func, block_idx, instr_idx, frame, src);
            match logical_not(v) {
                Ok(res) => {
                    frame.set(dst, res);
                    StepResult::Continue
                }
                Err(e) => unsafe {
                    raise_scalar_error(engine, thread, module, func, block_idx, instr_idx, e, false)
                },
            }
        }
        IrInsn::Neg { dst, src } => {
            let v = get_reg!(engine, thread, func, block_idx, instr_idx, frame, src);
            match neg_numeric(v) {
                Ok(res) => {
                    frame.set(dst, res);
                    StepResult::Continue
                }
                Err(e) => unsafe {
                    raise_scalar_error(engine, thread, module, func, block_idx, instr_idx, e, false)
                },
            }
        }
        IrInsn::BitAnd { dst, a, b } => {
            let va = get_reg!(engine, thread, func, block_idx, instr_idx, frame, a);
            let vb = get_reg!(engine, thread, func, block_idx, instr_idx, frame, b);
            match bit_and(va, vb) {
                Ok(res) => {
                    frame.set(dst, res);
                    StepResult::Continue
                }
                Err(e) => unsafe {
                    raise_scalar_error(engine, thread, module, func, block_idx, instr_idx, e, false)
                },
            }
        }
        IrInsn::BitOr { dst, a, b } => {
            let va = get_reg!(engine, thread, func, block_idx, instr_idx, frame, a);
            let vb = get_reg!(engine, thread, func, block_idx, instr_idx, frame, b);
            match bit_or(va, vb) {
                Ok(res) => {
                    frame.set(dst, res);
                    StepResult::Continue
                }
                Err(e) => unsafe {
                    raise_scalar_error(engine, thread, module, func, block_idx, instr_idx, e, false)
                },
            }
        }
        IrInsn::BitXor { dst, a, b } => {
            let va = get_reg!(engine, thread, func, block_idx, instr_idx, frame, a);
            let vb = get_reg!(engine, thread, func, block_idx, instr_idx, frame, b);
            match bit_xor(va, vb) {
                Ok(res) => {
                    frame.set(dst, res);
                    StepResult::Continue
                }
                Err(e) => unsafe {
                    raise_scalar_error(engine, thread, module, func, block_idx, instr_idx, e, false)
                },
            }
        }
        IrInsn::BitNot { dst, src } => {
            let v = get_reg!(engine, thread, func, block_idx, instr_idx, frame, src);
            match bit_not(v) {
                Ok(res) => {
                    frame.set(dst, res);
                    StepResult::Continue
                }
                Err(e) => unsafe {
                    raise_scalar_error(engine, thread, module, func, block_idx, instr_idx, e, false)
                },
            }
        }
        IrInsn::Shl { dst, a, b } => {
            let va = get_reg!(engine, thread, func, block_idx, instr_idx, frame, a);
            let vb = get_reg!(engine, thread, func, block_idx, instr_idx, frame, b);
            match shl(va, vb) {
                Ok(res) => {
                    frame.set(dst, res);
                    StepResult::Continue
                }
                Err(e) => unsafe {
                    raise_scalar_error(engine, thread, module, func, block_idx, instr_idx, e, false)
                },
            }
        }
        IrInsn::Shr { dst, a, b } => {
            let va = get_reg!(engine, thread, func, block_idx, instr_idx, frame, a);
            let vb = get_reg!(engine, thread, func, block_idx, instr_idx, frame, b);
            match shr(va, vb, reg_is_u64(reg_types, a)) {
                Ok(res) => {
                    frame.set(dst, res);
                    StepResult::Continue
                }
                Err(e) => unsafe {
                    raise_scalar_error(engine, thread, module, func, block_idx, instr_idx, e, false)
                },
            }
        }

        // ── String formation ────────────────────────────────────────────────
        IrInsn::StrConcat { dst, a, b } => {
            let va = get_reg!(engine, thread, func, block_idx, instr_idx, frame, a);
            let vb = get_reg!(engine, thread, func, block_idx, instr_idx, frame, b);
            let mut out = AbiValue::NULL;
            let st = unsafe { (engine.services.object.str_concat)(thread, va, vb, &mut out) };
            if st == ComponentStatus::OK {
                frame.set(dst, out);
                StepResult::Continue
            } else {
                unsafe { take_exception_or_fatal(engine, thread, func, block_idx, instr_idx, st) }
            }
        }
        IrInsn::ToStr { dst, src } => {
            let v = get_reg!(engine, thread, func, block_idx, instr_idx, frame, src);
            let u64_src = u8::from(reg_is_u64(reg_types, src));
            let mut out = AbiValue::NULL;
            let st =
                unsafe { (engine.services.object.to_str)(thread, module, v, u64_src, &mut out) };
            if st == ComponentStatus::OK {
                frame.set(dst, out);
                StepResult::Continue
            } else {
                unsafe { take_exception_or_fatal(engine, thread, func, block_idx, instr_idx, st) }
            }
        }

        // ── Numeric / Boxed Convert ─────────────────────────────────────────
        IrInsn::Convert { dst, src, to_tag } => {
            let v = get_reg!(engine, thread, func, block_idx, instr_idx, frame, src);
            let u64_src = reg_is_u64(reg_types, src);
            match convert_primitive(v, to_tag, u64_src) {
                Ok(res) => {
                    frame.set(dst, res);
                    StepResult::Continue
                }
                Err(ScalarError::FallbackToRuntime)
                | Err(ScalarError::NullUnbox)
                | Err(ScalarError::InvalidCast)
                | Err(ScalarError::InvalidUnicodeScalar)
                | Err(ScalarError::UnknownTargetTag) => {
                    // Delegate to Core `ObjectService::type_op(ConvertFallback)` so exact
                    // managed exception types (`InvalidCastException`, `NullReferenceException`,
                    // `OverflowException`) and boxed-primitive unboxing match Core 1-to-1.
                    let arg_u32 = u32::from(to_tag) | (u32::from(u64_src) << 8);
                    let mut out = AbiValue::NULL;
                    let st = unsafe {
                        (engine.services.object.type_op)(
                            thread,
                            module,
                            TypeOpKind::ConvertFallback,
                            core::ptr::null(),
                            v,
                            AbiValue::NULL,
                            AbiStr::EMPTY,
                            AbiOpaqueSpan::EMPTY,
                            frame.native.method_type_args,
                            frame.recv0_ptr(),
                            &mut frame.native.frame_id,
                            arg_u32,
                            &mut out,
                        )
                    };
                    if st == ComponentStatus::OK {
                        frame.set(dst, out);
                        StepResult::Continue
                    } else {
                        unsafe {
                            take_exception_or_fatal(engine, thread, func, block_idx, instr_idx, st)
                        }
                    }
                }
                Err(e) => unsafe {
                    raise_scalar_error(engine, thread, module, func, block_idx, instr_idx, e, false)
                },
            }
        }

        // ── Function refs & Closures ────────────────────────────────────────
        IrInsn::LoadFn {
            dst,
            func: fname,
            baked_id,
            token_ptr,
        } => {
            let mut out = AbiValue::NULL;
            let st = unsafe {
                (engine.services.object.load_fn)(
                    thread, module, baked_id, token_ptr, fname, &mut out,
                )
            };
            if st == ComponentStatus::OK {
                frame.set(dst, out);
                StepResult::Continue
            } else {
                unsafe { take_exception_or_fatal(engine, thread, func, block_idx, instr_idx, st) }
            }
        }
        IrInsn::MkClos {
            dst,
            fn_name,
            captures,
            baked_id,
            token_ptr,
        } => {
            let mut out = AbiValue::NULL;
            let st = unsafe {
                (engine.services.object.mk_closure)(
                    thread,
                    module,
                    baked_id,
                    token_ptr,
                    fn_name,
                    frame.regs().as_ptr(),
                    frame.regs().len(),
                    captures.ptr,
                    captures.len,
                    &mut out,
                )
            };
            if st == ComponentStatus::OK {
                frame.set(dst, out);
                StepResult::Continue
            } else {
                unsafe { take_exception_or_fatal(engine, thread, func, block_idx, instr_idx, st) }
            }
        }

        // ── Arrays ──────────────────────────────────────────────────────────
        IrInsn::ArrayNew {
            dst,
            size,
            elem_tag,
            stack_alloc,
            array_type_raw,
            type_param_index,
            type_param_kind,
        } => {
            let sz = get_reg!(engine, thread, func, block_idx, instr_idx, frame, size);
            let owner = if type_param_kind == 2 {
                ir.owner_type
            } else {
                AbiStr::EMPTY
            };
            let mut out = AbiValue::NULL;
            let st = unsafe {
                (engine.services.array.array_new)(
                    thread,
                    sz,
                    elem_tag,
                    stack_alloc,
                    &mut frame.native.frame_id,
                    array_type_raw,
                    type_param_index,
                    type_param_kind,
                    owner,
                    frame.native.method_type_args,
                    frame.recv0_ptr(),
                    &mut out,
                )
            };
            if st == ComponentStatus::OK {
                frame.set(dst, out);
                StepResult::Continue
            } else {
                unsafe { take_exception_or_fatal(engine, thread, func, block_idx, instr_idx, st) }
            }
        }
        IrInsn::ArrayNewLit {
            dst,
            elems,
            stack_alloc,
            array_type_raw,
        } => {
            let mut out = AbiValue::NULL;
            let st = unsafe {
                (engine.services.array.array_new_lit)(
                    thread,
                    frame.regs().as_ptr(),
                    frame.regs().len(),
                    elems.ptr,
                    elems.len,
                    stack_alloc,
                    &mut frame.native.frame_id,
                    array_type_raw,
                    frame.native.method_type_args,
                    frame.recv0_ptr(),
                    &mut out,
                )
            };
            if st == ComponentStatus::OK {
                frame.set(dst, out);
                StepResult::Continue
            } else {
                unsafe { take_exception_or_fatal(engine, thread, func, block_idx, instr_idx, st) }
            }
        }
        IrInsn::ArrayGet {
            dst,
            arr,
            idx,
            erased,
        } => {
            if erased == 0 {
                if let (Ok(av), Ok(iv)) = (frame.get(arr), frame.get(idx)) {
                    if let Some(val) =
                        unsafe { fast_mem::try_inline_array_get(&engine.services.layout, av, iv) }
                    {
                        frame.set(dst, val);
                        return StepResult::Continue;
                    }
                }
            }
            frame.ensure_reg(dst);
            let rc = unsafe {
                (engine.services.array.array_get_frame)(
                    &mut frame.native,
                    thread,
                    dst,
                    arr,
                    idx,
                    erased,
                )
            };
            if rc == 0 {
                StepResult::Continue
            } else {
                unsafe { frame_call_failed(engine, thread, func, block_idx, instr_idx, rc) }
            }
        }
        IrInsn::ArraySet { arr, idx, val } => {
            if let (Ok(av), Ok(iv), Ok(vv)) = (frame.get(arr), frame.get(idx), frame.get(val)) {
                if unsafe {
                    fast_mem::try_inline_array_set_prim(&engine.services.layout, av, iv, vv)
                } {
                    return StepResult::Continue;
                }
            }
            let rc = unsafe {
                (engine.services.array.array_set_frame)(&mut frame.native, thread, arr, idx, val)
            };
            if rc == 0 {
                StepResult::Continue
            } else {
                unsafe { frame_call_failed(engine, thread, func, block_idx, instr_idx, rc) }
            }
        }
        IrInsn::ArrayLen { dst, arr } => {
            let av = get_reg!(engine, thread, func, block_idx, instr_idx, frame, arr);
            if let Some(len) = unsafe { fast_mem::try_inline_array_len(&engine.services.layout, av) } {
                frame.set(dst, AbiValue::from_i64(len));
                return StepResult::Continue;
            }
            let mut len: i64 = 0;
            let st = unsafe { (engine.services.array.array_len)(thread, av, &mut len) };
            if st == ComponentStatus::OK {
                frame.set(dst, AbiValue::from_i64(len));
                StepResult::Continue
            } else {
                unsafe { take_exception_or_fatal(engine, thread, func, block_idx, instr_idx, st) }
            }
        }

        // ── Objects / Fields / Statics / Type ops ───────────────────────────
        IrInsn::Typeof {
            dst,
            type_name,
            type_args,
        } => {
            let mut out = AbiValue::NULL;
            let st = unsafe {
                (engine.services.object.type_op)(
                    thread,
                    module,
                    TypeOpKind::Typeof,
                    core::ptr::null(),
                    AbiValue::NULL,
                    AbiValue::NULL,
                    type_name,
                    type_args,
                    frame.native.method_type_args,
                    frame.recv0_ptr(),
                    &mut frame.native.frame_id,
                    0,
                    &mut out,
                )
            };
            if st == ComponentStatus::OK {
                frame.set(dst, out);
                StepResult::Continue
            } else {
                unsafe { take_exception_or_fatal(engine, thread, func, block_idx, instr_idx, st) }
            }
        }
        IrInsn::FieldGet {
            dst,
            obj,
            field_name,
            ic_ptr,
        } => {
            let ov = get_reg!(engine, thread, func, block_idx, instr_idx, frame, obj);
            if let Some(val) =
                unsafe { fast_mem::try_inline_field_get(&engine.services.layout, ov, ic_ptr) }
            {
                frame.set(dst, val);
                return StepResult::Continue;
            }
            if ov.tag == value_tag::ARRAY
                && matches!(unsafe { field_name.as_str() }, "Length" | "Count")
            {
                if let Some(len) =
                    unsafe { fast_mem::try_inline_array_len(&engine.services.layout, ov) }
                {
                    frame.set(dst, AbiValue::from_i64(len));
                    return StepResult::Continue;
                }
            }
            let mut out = AbiValue::NULL;
            let st = unsafe {
                (engine.services.object.field_get)(thread, module, ic_ptr, ov, field_name, &mut out)
            };
            if st == ComponentStatus::OK {
                frame.set(dst, out);
                StepResult::Continue
            } else {
                unsafe { take_exception_or_fatal(engine, thread, func, block_idx, instr_idx, st) }
            }
        }
        IrInsn::FieldSet {
            obj,
            val,
            field_name,
            ic_ptr,
        } => {
            let ov = get_reg!(engine, thread, func, block_idx, instr_idx, frame, obj);
            let vv = get_reg!(engine, thread, func, block_idx, instr_idx, frame, val);
            if unsafe {
                fast_mem::try_inline_field_set(&engine.services.layout, ir, ov, vv, ic_ptr)
            } {
                return StepResult::Continue;
            }
            let st = unsafe {
                (engine.services.object.field_set)(thread, module, ic_ptr, ov, field_name, vv)
            };
            if st == ComponentStatus::OK {
                StepResult::Continue
            } else {
                unsafe { take_exception_or_fatal(engine, thread, func, block_idx, instr_idx, st) }
            }
        }
        IrInsn::IsInstance {
            dst,
            obj,
            class_name,
            type_key_ptr,
        } => {
            let ov = get_reg!(engine, thread, func, block_idx, instr_idx, frame, obj);
            let mut out = AbiValue::NULL;
            let st = unsafe {
                (engine.services.object.type_op)(
                    thread,
                    module,
                    TypeOpKind::IsInstance,
                    type_key_ptr,
                    ov,
                    AbiValue::NULL,
                    class_name,
                    AbiOpaqueSpan::EMPTY,
                    frame.native.method_type_args,
                    frame.recv0_ptr(),
                    &mut frame.native.frame_id,
                    0,
                    &mut out,
                )
            };
            if st == ComponentStatus::OK {
                frame.set(dst, out);
                StepResult::Continue
            } else {
                unsafe { take_exception_or_fatal(engine, thread, func, block_idx, instr_idx, st) }
            }
        }
        IrInsn::AsCast {
            dst,
            obj,
            class_name,
            type_key_ptr,
        } => {
            let ov = get_reg!(engine, thread, func, block_idx, instr_idx, frame, obj);
            let mut out = AbiValue::NULL;
            let st = unsafe {
                (engine.services.object.type_op)(
                    thread,
                    module,
                    TypeOpKind::AsCast,
                    type_key_ptr,
                    ov,
                    AbiValue::NULL,
                    class_name,
                    AbiOpaqueSpan::EMPTY,
                    frame.native.method_type_args,
                    frame.recv0_ptr(),
                    &mut frame.native.frame_id,
                    0,
                    &mut out,
                )
            };
            if st == ComponentStatus::OK {
                frame.set(dst, out);
                StepResult::Continue
            } else {
                unsafe { take_exception_or_fatal(engine, thread, func, block_idx, instr_idx, st) }
            }
        }
        IrInsn::StaticGet {
            dst,
            field,
            field_id,
            token_ptr,
            ..
        } => {
            let fid = if !token_ptr.is_null() {
                unsafe { &*token_ptr.cast::<AtomicU32>() }.load(Ordering::Relaxed)
            } else {
                field_id
            };
            let mut out = AbiValue::NULL;
            let st =
                unsafe { (engine.services.object.static_get)(thread, module, fid, field, &mut out) };
            if st == ComponentStatus::OK {
                frame.set(dst, out);
                StepResult::Continue
            } else {
                unsafe { take_exception_or_fatal(engine, thread, func, block_idx, instr_idx, st) }
            }
        }
        IrInsn::StaticSet {
            val,
            field,
            field_id,
            token_ptr,
            ..
        } => {
            let vv = get_reg!(engine, thread, func, block_idx, instr_idx, frame, val);
            let fid = if !token_ptr.is_null() {
                unsafe { &*token_ptr.cast::<AtomicU32>() }.load(Ordering::Relaxed)
            } else {
                field_id
            };
            let st = unsafe { (engine.services.object.static_set)(thread, module, fid, field, vv) };
            if st == ComponentStatus::OK {
                StepResult::Continue
            } else {
                unsafe { take_exception_or_fatal(engine, thread, func, block_idx, instr_idx, st) }
            }
        }

        // ── Structs & Generics ──────────────────────────────────────────────
        IrInsn::StructAlloc {
            dst,
            type_name,
            size,
            site_ptr,
        } => {
            frame.ensure_reg(dst);
            unsafe {
                (engine.services.structs.struct_alloc_frame)(
                    &mut frame.native,
                    thread,
                    dst,
                    type_name.ptr,
                    type_name.len,
                    size,
                    site_ptr,
                );
            }
            StepResult::Continue
        }
        IrInsn::StructCopy { dst, src, size } => {
            let rc = unsafe {
                (engine.services.structs.struct_copy_frame)(&mut frame.native, thread, dst, src, size)
            };
            if rc == 0 {
                StepResult::Continue
            } else {
                unsafe { frame_call_failed(engine, thread, func, block_idx, instr_idx, rc) }
            }
        }
        IrInsn::StructCopyDynamic { dst, src } => {
            let dv = get_reg!(engine, thread, func, block_idx, instr_idx, frame, dst);
            let sv = get_reg!(engine, thread, func, block_idx, instr_idx, frame, src);
            let st =
                unsafe { (engine.services.structs.struct_copy_dynamic)(thread, module, dv, sv) };
            if st == ComponentStatus::OK {
                StepResult::Continue
            } else {
                unsafe { take_exception_or_fatal(engine, thread, func, block_idx, instr_idx, st) }
            }
        }
        IrInsn::StructFieldGetPrim {
            dst,
            base,
            root_type,
            path,
            kind,
        } => {
            let bv = get_reg!(engine, thread, func, block_idx, instr_idx, frame, base);
            let mut out = AbiValue::NULL;
            let st = unsafe {
                (engine.services.structs.struct_field_get_prim)(
                    thread, bv, root_type, path, kind, &mut out,
                )
            };
            if st == ComponentStatus::OK {
                frame.set(dst, out);
                StepResult::Continue
            } else {
                unsafe { take_exception_or_fatal(engine, thread, func, block_idx, instr_idx, st) }
            }
        }
        IrInsn::StructFieldSetPrim {
            base,
            val,
            root_type,
            path,
            kind,
        } => {
            let bv = get_reg!(engine, thread, func, block_idx, instr_idx, frame, base);
            let vv = get_reg!(engine, thread, func, block_idx, instr_idx, frame, val);
            let st = unsafe {
                (engine.services.structs.struct_field_set_prim)(
                    thread, bv, root_type, path, kind, vv,
                )
            };
            if st == ComponentStatus::OK {
                StepResult::Continue
            } else {
                unsafe { take_exception_or_fatal(engine, thread, func, block_idx, instr_idx, st) }
            }
        }
        IrInsn::DefaultOf { dst, param_index } => unsafe {
            exec_simple_type_op(
                engine,
                thread,
                module,
                func,
                frame,
                block_idx,
                instr_idx,
                dst,
                TypeOpKind::DefaultOf,
                u32::from(param_index),
            )
        },
        IrInsn::MethodTypeArg { dst, param_index } => unsafe {
            exec_simple_type_op(
                engine,
                thread,
                module,
                func,
                frame,
                block_idx,
                instr_idx,
                dst,
                TypeOpKind::MethodTypeArg,
                u32::from(param_index),
            )
        },
        IrInsn::LoadMethodWitness { dst, slot } => unsafe {
            exec_simple_type_op(
                engine,
                thread,
                module,
                func,
                frame,
                block_idx,
                instr_idx,
                dst,
                TypeOpKind::LoadMethodWitness,
                u32::from(slot),
            )
        },
        IrInsn::MethodStructAlloc { dst, param_index } => {
            let mut out = AbiValue::NULL;
            let st = unsafe {
                (engine.services.structs.method_struct_alloc)(
                    thread,
                    module,
                    &mut frame.native.frame_id,
                    frame.native.method_type_args,
                    u32::from(param_index),
                    &mut out,
                )
            };
            if st == ComponentStatus::OK {
                frame.set(dst, out);
                StepResult::Continue
            } else {
                unsafe { take_exception_or_fatal(engine, thread, func, block_idx, instr_idx, st) }
            }
        }
        IrInsn::MethodDefault { dst, param_index } => unsafe {
            exec_simple_type_op(
                engine,
                thread,
                module,
                func,
                frame,
                block_idx,
                instr_idx,
                dst,
                TypeOpKind::MethodDefault,
                u32::from(param_index),
            )
        },

        // ── Address-of & Native Interop / Pinning ───────────────────────────
        IrInsn::LoadLocalAddr { dst, slot } => {
            frame.ensure_reg(slot);
            let mut out = AbiValue::NULL;
            let st = unsafe {
                (engine.services.structs.ref_op)(
                    thread,
                    module,
                    RefOpKind::LoadLocalAddr,
                    &mut frame.native.frame_id,
                    AbiValue::NULL,
                    AbiValue::NULL,
                    slot,
                    AbiStr::EMPTY,
                    &mut out,
                )
            };
            if st == ComponentStatus::OK {
                frame.set(dst, out);
                StepResult::Continue
            } else {
                unsafe { take_exception_or_fatal(engine, thread, func, block_idx, instr_idx, st) }
            }
        }
        IrInsn::LoadElemAddr { dst, arr, idx } => {
            let av = get_reg!(engine, thread, func, block_idx, instr_idx, frame, arr);
            let iv = get_reg!(engine, thread, func, block_idx, instr_idx, frame, idx);
            let mut out = AbiValue::NULL;
            let st = unsafe {
                (engine.services.structs.ref_op)(
                    thread,
                    module,
                    RefOpKind::LoadElemAddr,
                    &mut frame.native.frame_id,
                    av,
                    iv,
                    0,
                    AbiStr::EMPTY,
                    &mut out,
                )
            };
            if st == ComponentStatus::OK {
                frame.set(dst, out);
                StepResult::Continue
            } else {
                unsafe { take_exception_or_fatal(engine, thread, func, block_idx, instr_idx, st) }
            }
        }
        IrInsn::LoadFieldAddr { dst, obj, field } => {
            let ov = get_reg!(engine, thread, func, block_idx, instr_idx, frame, obj);
            let mut out = AbiValue::NULL;
            let st = unsafe {
                (engine.services.structs.ref_op)(
                    thread,
                    module,
                    RefOpKind::LoadFieldAddr,
                    &mut frame.native.frame_id,
                    ov,
                    AbiValue::NULL,
                    0,
                    field,
                    &mut out,
                )
            };
            if st == ComponentStatus::OK {
                frame.set(dst, out);
                StepResult::Continue
            } else {
                unsafe { take_exception_or_fatal(engine, thread, func, block_idx, instr_idx, st) }
            }
        }
        IrInsn::CallNative {
            dst,
            module: mod_name,
            type_name,
            symbol,
            args,
        } => {
            let mut out = AbiValue::NULL;
            let st = unsafe {
                (engine.services.dispatch.call_native)(
                    thread,
                    module,
                    mod_name,
                    type_name,
                    symbol,
                    frame.regs().as_ptr(),
                    frame.regs().len(),
                    args.ptr,
                    args.len,
                    &mut out,
                )
            };
            if st == ComponentStatus::OK {
                frame.set(dst, out);
                StepResult::Continue
            } else if st == ComponentStatus::UNAVAILABLE {
                StepResult::Continue
            } else {
                unsafe { take_exception_or_fatal(engine, thread, func, block_idx, instr_idx, st) }
            }
        }
        IrInsn::CallNativeVtable { slot, .. } => {
            let st = unsafe { (engine.services.dispatch.call_native_vtable)(thread, slot) };
            unsafe { take_exception_or_fatal(engine, thread, func, block_idx, instr_idx, st) }
        }
        IrInsn::PinPtr { dst, src } => {
            let sv = get_reg!(engine, thread, func, block_idx, instr_idx, frame, src);
            let mut out = AbiValue::NULL;
            let st = unsafe {
                (engine.services.dispatch.pin_op)(
                    thread,
                    module,
                    PinOpKind::PinPtr,
                    &mut frame.native.frame_id,
                    sv,
                    &mut out,
                )
            };
            if st == ComponentStatus::OK {
                frame.set(dst, out);
                StepResult::Continue
            } else {
                unsafe { take_exception_or_fatal(engine, thread, func, block_idx, instr_idx, st) }
            }
        }
        IrInsn::UnpinPtr { view } => {
            let vv = get_reg!(engine, thread, func, block_idx, instr_idx, frame, view);
            let st = unsafe {
                (engine.services.dispatch.pin_op)(
                    thread,
                    module,
                    PinOpKind::UnpinPtr,
                    &mut frame.native.frame_id,
                    vv,
                    core::ptr::null_mut(),
                )
            };
            if st == ComponentStatus::OK {
                StepResult::Continue
            } else {
                unsafe { take_exception_or_fatal(engine, thread, func, block_idx, instr_idx, st) }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
#[inline(always)]
unsafe fn exec_cmp_insn(
    engine: &BaselineEngine,
    thread: ThreadHandle,
    module: ModuleHandle,
    func: FuncHandle,
    reg_types: &[IrType],
    frame: &mut InterpFrame,
    block_idx: usize,
    instr_idx: usize,
    dst: u32,
    a: u32,
    b: u32,
    op: CmpOp,
) -> StepResult {
    let va = get_reg!(engine, thread, func, block_idx, instr_idx, frame, a);
    let vb = get_reg!(engine, thread, func, block_idx, instr_idx, frame, b);
    let unsigned = pair_u64(reg_types, a, b);
    match unsafe { eval_cmp_val(engine, thread, module, frame, op, va, vb, unsigned) } {
        Ok(res) => {
            frame.set(dst, AbiValue::from_bool(res));
            StepResult::Continue
        }
        Err(msg) => {
            unsafe { locate_error(engine, thread, func, block_idx, instr_idx, &msg) };
            StepResult::InternalError
        }
    }
}

#[allow(clippy::too_many_arguments)]
#[inline(never)]
unsafe fn exec_simple_type_op(
    engine: &BaselineEngine,
    thread: ThreadHandle,
    module: ModuleHandle,
    func: FuncHandle,
    frame: &mut InterpFrame,
    block_idx: usize,
    instr_idx: usize,
    dst: u32,
    op: TypeOpKind,
    arg_u32: u32,
) -> StepResult {
    let mut out = AbiValue::NULL;
    let st = unsafe {
        (engine.services.object.type_op)(
            thread,
            module,
            op,
            core::ptr::null(),
            AbiValue::NULL,
            AbiValue::NULL,
            AbiStr::EMPTY,
            AbiOpaqueSpan::EMPTY,
            frame.native.method_type_args,
            frame.recv0_ptr(),
            &mut frame.native.frame_id,
            arg_u32,
            &mut out,
        )
    };
    if st == ComponentStatus::OK {
        frame.set(dst, out);
        StepResult::Continue
    } else {
        unsafe { take_exception_or_fatal(engine, thread, func, block_idx, instr_idx, st) }
    }
}

// ── Call-class instruction handlers ─────────────────────────────────────────

#[inline(always)]
fn apply_call_outcome(frame: &mut InterpFrame, dst: u32, outcome: AbiExecOutcome) -> StepResult {
    match outcome.kind {
        AbiOutcomeKind::ReturnedVoid => {
            frame.set(dst, AbiValue::NULL);
            StepResult::Continue
        }
        AbiOutcomeKind::ReturnedValue => {
            frame.set(dst, outcome.value);
            StepResult::Continue
        }
        AbiOutcomeKind::Suspended => {
            if frame
                .regs()
                .get(dst as usize)
                .is_none_or(|v| v.tag != value_tag::STRUCT_REF)
            {
                frame.set(dst, AbiValue::NULL);
            }
            StepResult::Continue
        }
        AbiOutcomeKind::Thrown => StepResult::Thrown(outcome.value),
        AbiOutcomeKind::InternalError => StepResult::InternalError,
    }
}

#[allow(clippy::too_many_arguments)]
#[inline]
unsafe fn exec_call(
    engine: &BaselineEngine,
    thread: ThreadHandle,
    module: ModuleHandle,
    caller_func: FuncHandle,
    frame: &mut InterpFrame,
    block_idx: usize,
    instr_idx: usize,
    dst: u32,
    fname: AbiStr,
    args: AbiU32Span,
    site_mta: AbiOpaqueSpan,
    has_forwarded_mta: u8,
    baked_method_id: u32,
    token_ptr: *const c_void,
    linear_offset: u32,
) -> StepResult {
    let mut mta_guard_handle: *mut c_void = core::ptr::null_mut();
    let effective_mta = if has_forwarded_mta != 0 {
        let mut bound = site_mta;
        let st = unsafe {
            (engine.services.object.bind_forwarded_mta)(
                thread,
                site_mta,
                frame.native.method_type_args,
                frame.recv0_ptr(),
                &mut mta_guard_handle,
                &mut bound,
            )
        };
        if st != ComponentStatus::OK {
            return unsafe {
                take_exception_or_fatal(engine, thread, caller_func, block_idx, instr_idx, st)
            };
        }
        bound
    } else {
        site_mta
    };
    let _mta_guard = BoundMtaGuard::new(engine.services.object.drop_bound_mta, mta_guard_handle);

    let unresolved = engine.services.layout.unresolved_token;
    let token = if !token_ptr.is_null() {
        unsafe { &*token_ptr.cast::<AtomicU32>() }.load(Ordering::Relaxed)
    } else {
        baked_method_id
    };
    let args_slice = unsafe { args.as_slice() };

    let (target_plan, callee_id) = if token != unresolved {
        if let Some(p) = unsafe { engine.plan_by_fn_id(thread, module, token) } {
            (p, Some(token as usize))
        } else {
            unsafe { (engine.services.frame.set_top_frame_pc)(thread, linear_offset) };
            match unsafe { bind_call_slow(engine, thread, module, fname, args_slice.len(), token_ptr) } {
                Ok(pair) => pair,
                Err(res) => return res,
            }
        }
    } else {
        unsafe { (engine.services.frame.set_top_frame_pc)(thread, linear_offset) };
        match unsafe { bind_call_slow(engine, thread, module, fname, args_slice.len(), token_ptr) } {
            Ok(pair) => pair,
            Err(res) => return res,
        }
    };

    // Fast path: barriers settled & no symbol ambiguity -> zero Core FFI!
    if !unsafe { target_plan.call_barriers_clear() } {
        unsafe { (engine.services.frame.set_top_frame_pc)(thread, linear_offset) };
        let st = unsafe {
            (engine.services.dispatch.run_call_barriers)(thread, module, target_plan.func, 1)
        };
        if st != ComponentStatus::OK {
            return unsafe {
                take_exception_or_fatal(engine, thread, caller_func, block_idx, instr_idx, st)
            };
        }
    }

    if effective_mta.len == 0 {
        if target_plan.has_direct_field_reader != 0 {
            unsafe { (engine.services.frame.set_top_frame_pc)(thread, linear_offset) };
            let mut hit: u8 = 0;
            let mut out = AbiValue::NULL;
            let st = unsafe {
                (engine.services.dispatch.try_direct_field_read)(
                    thread,
                    target_plan.func,
                    frame.regs().as_ptr(),
                    frame.regs().len(),
                    args.ptr,
                    args.len,
                    &mut hit,
                    &mut out,
                )
            };
            if st != ComponentStatus::OK {
                return unsafe {
                    take_exception_or_fatal(engine, thread, caller_func, block_idx, instr_idx, st)
                };
            }
            if hit != 0 {
                frame.set(dst, out);
                return StepResult::Continue;
            }
        }
        if target_plan.forward_token != unresolved
            && args_slice.len() == target_plan.param_count as usize
        {
            unsafe { (engine.services.frame.set_top_frame_pc)(thread, linear_offset) };
            let mut out = AbiValue::NULL;
            let st = if args_slice.len() == 1 {
                let arg0 = match frame.get(args_slice[0]) {
                    Ok(v) => v,
                    Err(msg) => {
                        unsafe { locate_error(engine, thread, caller_func, block_idx, instr_idx, &msg) };
                        return StepResult::InternalError;
                    }
                };
                unsafe {
                    (engine.services.dispatch.call_forward_unary)(
                        thread,
                        module,
                        target_plan.func,
                        target_plan.forward_token,
                        &arg0,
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
                        0,
                        AbiValue::NULL,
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
                take_exception_or_fatal(engine, thread, caller_func, block_idx, instr_idx, st)
            };
        }
    }

    // Speculative tier-up into optimizing engine (1 inline null check when JIT is not active).
    if unsafe { engine.services.has_optimizing_engine(thread) } {
        if let Some(id) = callee_id {
            let has_ref = args_slice
                .iter()
                .any(|&r| frame.regs().get(r as usize).is_some_and(|v| v.tag == value_tag::REF));
            if !has_ref {
                unsafe { (engine.services.frame.set_top_frame_pc)(thread, linear_offset) };
                let call_args = AbiCallArgs::registers(
                    frame.regs().as_ptr(),
                    frame.regs().len(),
                    args.ptr,
                    args.len,
                );
                let mut out = AbiExecOutcome::VOID;
                let st = unsafe {
                    (engine.services.dispatch.try_tier_invoke)(
                        thread,
                        AbiTierTargetKind::SiteId,
                        id,
                        core::ptr::null(),
                        &call_args,
                        effective_mta,
                        &mut out,
                    )
                };
                if st == AbiTryStatus::Handled {
                    return apply_call_outcome(frame, dst, out);
                }
            }
        }
    }

    let outcome = unsafe {
        exec_function_from_regs(
            engine,
            thread,
            module,
            target_plan,
            frame.regs(),
            args_slice,
            effective_mta,
            linear_offset,
        )
    };
    apply_call_outcome(frame, dst, outcome)
}

#[cold]
#[inline(never)]
unsafe fn bind_call_slow<'a>(
    engine: &'a BaselineEngine,
    thread: ThreadHandle,
    module: ModuleHandle,
    fname: AbiStr,
    argc: usize,
    token_ptr: *const c_void,
) -> Result<(&'a PreparedPlan, Option<usize>), StepResult> {
    let mut func: FuncHandle = core::ptr::null();
    let mut fn_id: u32 = engine.services.layout.unresolved_token;
    let st = unsafe {
        (engine.services.dispatch.bind_callee)(
            thread, module, fname, argc, token_ptr, &mut func, &mut fn_id,
        )
    };
    if st != ComponentStatus::OK || func.is_null() {
        return Err(unsafe { take_exception_or_fatal(engine, thread, core::ptr::null(), 0, 0, st) });
    }
    let Some(plan) = (unsafe { engine.plan_of(thread, module, func) }) else {
        unsafe { super::report_error(engine, thread, "failed to prepare bound callee IR") };
        return Err(StepResult::InternalError);
    };
    let id = (fn_id != engine.services.layout.unresolved_token).then_some(fn_id as usize);
    Ok((plan, id))
}

#[allow(clippy::too_many_arguments)]
#[inline(never)]
unsafe fn exec_builtin(
    engine: &BaselineEngine,
    thread: ThreadHandle,
    func: FuncHandle,
    frame: &mut InterpFrame,
    block_idx: usize,
    instr_idx: usize,
    dst: u32,
    name: AbiStr,
    args: AbiU32Span,
    builtin_id: u32,
) -> StepResult {
    let name_str = unsafe { name.as_str() };
    if unsafe { engine.services.has_async_cont(thread) } && name_str == "__async_suspend" {
        let st = unsafe {
            (engine.services.frame.capture_suspend)(
                thread,
                func,
                block_idx as u32,
                instr_idx as u32,
                dst,
                0,
                args.ptr,
                args.len,
                frame.regs().as_ptr(),
                frame.regs().len(),
                frame.native.method_type_args,
            )
        };
        return if st == ComponentStatus::SUSPENDED {
            StepResult::Suspended
        } else {
            StepResult::InternalError
        };
    }

    frame.ensure_reg(dst);
    let rc = unsafe {
        (engine.services.dispatch.exec_builtin_frame)(
            &mut frame.native,
            thread,
            dst,
            builtin_id,
            name.ptr,
            name.len,
            args.ptr,
            args.len,
        )
    };
    if rc == 0 {
        if name_str == "__await_task" && unsafe { engine.services.has_async_cont(thread) } {
            let st = unsafe {
                (engine.services.frame.capture_suspend)(
                    thread,
                    func,
                    block_idx as u32,
                    instr_idx as u32,
                    dst,
                    1,
                    args.ptr,
                    args.len,
                    frame.regs().as_ptr(),
                    frame.regs().len(),
                    frame.native.method_type_args,
                )
            };
            return if st == ComponentStatus::SUSPENDED {
                StepResult::Suspended
            } else {
                StepResult::InternalError
            };
        }
        StepResult::Continue
    } else {
        unsafe { frame_call_failed(engine, thread, func, block_idx, instr_idx, rc) }
    }
}

#[allow(clippy::too_many_arguments)]
#[inline]
unsafe fn exec_call_indirect(
    engine: &BaselineEngine,
    thread: ThreadHandle,
    module: ModuleHandle,
    caller_func: FuncHandle,
    frame: &mut InterpFrame,
    block_idx: usize,
    instr_idx: usize,
    dst: u32,
    callee: u32,
    args: AbiU32Span,
    linear_offset: u32,
) -> StepResult {
    let target = get_reg!(engine, thread, caller_func, block_idx, instr_idx, frame, callee);
    let args_slice = unsafe { args.as_slice() };

    // Fast path for non-capturing `FuncRef` delegates: skips `set_top_frame_pc`,
    // `decode_indirect`, and `try_indirect_boxed` (3 Core FFI calls) when the callee is
    // non-sret, arity matches exactly (no caller return slot), and no arg is a `BoxedStruct`.
    if target.tag == value_tag::FUNC_REF {
        let fn_id = target.payload as u32;
        if fn_id != engine.services.layout.unresolved_token {
            if let Some(target_plan) = unsafe { engine.plan_by_fn_id(thread, module, fn_id) } {
                let no_sret = (target_plan.method_flags & IR_METHOD_FLAG_SRET) == 0;
                let exact_arity = args_slice.len() == target_plan.param_count as usize;
                let no_boxed_arg = !args_slice.iter().any(|&r| {
                    frame
                        .regs()
                        .get(r as usize)
                        .is_some_and(|v| v.tag == value_tag::BOXED_STRUCT)
                });
                if no_sret
                    && exact_arity
                    && no_boxed_arg
                    && !unsafe { engine.services.has_optimizing_engine(thread) }
                {
                    let outcome = unsafe {
                        exec_function_from_regs(
                            engine,
                            thread,
                            module,
                            target_plan,
                            frame.regs(),
                            args_slice,
                            AbiOpaqueSpan::EMPTY,
                            linear_offset,
                        )
                    };
                    return apply_call_outcome(frame, dst, outcome);
                }
            }
        }
    }

    unsafe { (engine.services.frame.set_top_frame_pc)(thread, linear_offset) };
    let mut fn_id: u32 = engine.services.layout.unresolved_token;
    let mut has_env: u8 = 0;
    let mut env_val = AbiValue::NULL;
    if target.tag == value_tag::FUNC_REF && target.payload as u32 != engine.services.layout.unresolved_token {
        fn_id = target.payload as u32;
    } else {
        let st = unsafe {
            (engine.services.dispatch.decode_indirect)(
                thread,
                module,
                target,
                &mut fn_id,
                &mut has_env,
                &mut env_val,
            )
        };
        if st != ComponentStatus::OK {
            return unsafe {
                take_exception_or_fatal(engine, thread, caller_func, block_idx, instr_idx, st)
            };
        }
    }

    // Check special indirect-return / boxed-argument protocol first.
    let mut handled: u8 = 0;
    let mut boxed_outcome = AbiExecOutcome::VOID;
    let st = unsafe {
        (engine.services.dispatch.try_indirect_boxed)(
            thread,
            module,
            fn_id,
            &mut frame.native.frame_id,
            has_env,
            env_val,
            frame.regs().as_ptr(),
            frame.regs().len(),
            args.ptr,
            args.len,
            linear_offset,
            &mut handled,
            &mut boxed_outcome,
        )
    };
    if st != ComponentStatus::OK {
        return unsafe {
            take_exception_or_fatal(engine, thread, caller_func, block_idx, instr_idx, st)
        };
    }
    if handled != 0 {
        return apply_call_outcome(frame, dst, boxed_outcome);
    }

    if unsafe { engine.services.has_optimizing_engine(thread) } {
        let has_ref = args_slice
            .iter()
            .any(|&r| frame.regs().get(r as usize).is_some_and(|v| v.tag == value_tag::REF));
        if !has_ref {
            let call_args = if has_env != 0 {
                AbiCallArgs::receiver(
                    env_val,
                    frame.regs().as_ptr(),
                    frame.regs().len(),
                    args.ptr,
                    args.len,
                )
            } else {
                AbiCallArgs::registers(
                    frame.regs().as_ptr(),
                    frame.regs().len(),
                    args.ptr,
                    args.len,
                )
            };
            let mut out = AbiExecOutcome::VOID;
            let st = unsafe {
                (engine.services.dispatch.try_tier_invoke)(
                    thread,
                    AbiTierTargetKind::SiteId,
                    fn_id as usize,
                    core::ptr::null(),
                    &call_args,
                    AbiOpaqueSpan::EMPTY,
                    &mut out,
                )
            };
            if st == AbiTryStatus::Handled {
                return apply_call_outcome(frame, dst, out);
            }
        }
    }

    let Some(target_plan) = (unsafe { engine.plan_by_fn_id(thread, module, fn_id) }) else {
        unsafe {
            locate_error(
                engine,
                thread,
                caller_func,
                block_idx,
                instr_idx,
                &format!("function id {fn_id} is not registered"),
            );
        }
        return StepResult::InternalError;
    };
    let outcome = if has_env != 0 {
        unsafe {
            exec_function_from_receiver_regs(
                engine,
                thread,
                module,
                target_plan,
                env_val,
                frame.regs(),
                args_slice,
                AbiOpaqueSpan::EMPTY,
                u32::MAX,
            )
        }
    } else {
        unsafe {
            exec_function_from_regs(
                engine,
                thread,
                module,
                target_plan,
                frame.regs(),
                args_slice,
                AbiOpaqueSpan::EMPTY,
                u32::MAX,
            )
        }
    };
    apply_call_outcome(frame, dst, outcome)
}

#[allow(clippy::too_many_arguments)]
#[inline(never)]
unsafe fn exec_obj_new(
    engine: &BaselineEngine,
    thread: ThreadHandle,
    caller_func: FuncHandle,
    frame: &mut InterpFrame,
    block_idx: usize,
    instr_idx: usize,
    dst: u32,
    class_name: AbiStr,
    ctor_name: AbiStr,
    args: AbiU32Span,
    object_args_raw: *const c_void,
    site_ptr: *const c_void,
    ctor_known: u8,
    stack_alloc: u8,
) -> StepResult {
    frame.ensure_reg(dst);
    let flags = (ctor_known & 1) | ((stack_alloc & 1) << 1);
    let rc = unsafe {
        (engine.services.object.obj_new_frame)(
            &mut frame.native,
            thread,
            dst,
            class_name.ptr,
            class_name.len,
            ctor_name.ptr,
            ctor_name.len,
            args.ptr,
            args.len,
            object_args_raw,
            site_ptr,
            flags,
        )
    };
    if rc == 0 {
        StepResult::Continue
    } else {
        unsafe { frame_call_failed(engine, thread, caller_func, block_idx, instr_idx, rc) }
    }
}

#[allow(clippy::too_many_arguments)]
#[cold]
#[inline(never)]
unsafe fn exec_vcall_slow(
    engine: &BaselineEngine,
    thread: ThreadHandle,
    module: ModuleHandle,
    caller_func: FuncHandle,
    frame: &mut InterpFrame,
    block_idx: usize,
    instr_idx: usize,
    dst: u32,
    obj: u32,
    method: AbiStr,
    args: AbiU32Span,
    site_mta: AbiOpaqueSpan,
    has_forwarded_mta: u8,
    ic_ptr: *const c_void,
    linear_offset: u32,
) -> StepResult {
    let mut mta_guard_handle: *mut c_void = core::ptr::null_mut();
    let effective_mta = if has_forwarded_mta != 0 {
        let mut bound = site_mta;
        let st = unsafe {
            (engine.services.object.bind_forwarded_mta)(
                thread,
                site_mta,
                frame.native.method_type_args,
                frame.recv0_ptr(),
                &mut mta_guard_handle,
                &mut bound,
            )
        };
        if st != ComponentStatus::OK {
            return unsafe {
                take_exception_or_fatal(engine, thread, caller_func, block_idx, instr_idx, st)
            };
        }
        bound
    } else {
        site_mta
    };
    let _mta_guard = BoundMtaGuard::new(engine.services.object.drop_bound_mta, mta_guard_handle);

    frame.ensure_reg(dst);
    let mut callee: FuncHandle = core::ptr::null();
    let mut this_val = AbiValue::NULL;
    let rc = unsafe {
        (engine.services.dispatch.vcall_interp)(
            &mut frame.native,
            thread,
            module,
            dst,
            obj,
            method,
            args.ptr,
            args.len,
            ic_ptr,
            linear_offset,
            effective_mta,
            &mut callee,
            &mut this_val,
        )
    };
    match rc {
        0 => StepResult::Continue,
        3 => {
            let Some(target_plan) = (unsafe { engine.plan_of(thread, module, callee) }) else {
                unsafe {
                    locate_error(
                        engine,
                        thread,
                        caller_func,
                        block_idx,
                        instr_idx,
                        "failed to prepare VCall target IR",
                    );
                }
                return StepResult::InternalError;
            };
            let args_slice = unsafe { args.as_slice() };
            let outcome = unsafe {
                exec_function_from_receiver_regs(
                    engine,
                    thread,
                    module,
                    target_plan,
                    this_val,
                    frame.regs(),
                    args_slice,
                    effective_mta,
                    u32::MAX,
                )
            };
            apply_call_outcome(frame, dst, outcome)
        }
        other => unsafe { frame_call_failed(engine, thread, caller_func, block_idx, instr_idx, other) },
    }
}
