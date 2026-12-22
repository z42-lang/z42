//! Scalar leaf instruction handlers (constants, copy, arithmetic, comparisons, bitwise, string, convert).

use z42_abi::component::ComponentStatus;
use z42_rs::engine::ir::{IrInsn, IrType};
use z42_rs::engine::scalar::{
    add_numeric, bit_and, bit_not, bit_or, bit_xor, convert_primitive, div_numeric,
    logical_not, mul_numeric, neg_numeric, numeric_result, pair_u64, reg_is_u64, rem_numeric, shl, shr,
    sub_numeric, CmpOp, ScalarError,
};
use z42_rs::engine::services::TypeOpKind;
use z42_abi::types::{
    value_tag, AbiOpaqueSpan, AbiStr, AbiValue, FuncHandle, ModuleHandle, ThreadHandle,
};

use crate::exec::{eval_cmp_val, locate_error, raise_scalar_error, take_exception_or_fatal};
use crate::runtime::frame::InterpFrame;
use crate::runtime::BaselineEngine;

use super::StepResult;

macro_rules! get_reg {
    ($engine:expr, $thread:expr, $func:expr, $bi:expr, $ii:expr, $frame:expr, $r:expr) => {
        match $frame.get($r) {
            Ok(v) => v,
            Err(msg) => {
                unsafe { locate_error($engine, $thread, $func, $bi, $ii, &msg) };
                return Some(StepResult::InternalError);
            }
        }
    };
}

#[allow(clippy::too_many_arguments)]
#[cfg_attr(not(debug_assertions), inline(always))]
#[cfg_attr(debug_assertions, inline(never))]
pub(super) unsafe fn exec_leaf_scalar(
    engine: &BaselineEngine,
    thread: ThreadHandle,
    module: ModuleHandle,
    func: FuncHandle,
    reg_types: &[IrType],
    frame: &mut InterpFrame,
    block_idx: usize,
    instr_idx: usize,
    insn: &IrInsn,
) -> Option<StepResult> {
    let res = match *insn {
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
        IrInsn::Add { dst, a, b } => unsafe {
            exec_add(engine, thread, module, func, reg_types, frame, block_idx, instr_idx, dst, a, b)
        },
        IrInsn::Sub { dst, a, b } => {
            let va = get_reg!(engine, thread, func, block_idx, instr_idx, frame, a);
            let vb = get_reg!(engine, thread, func, block_idx, instr_idx, frame, b);
            match sub_numeric(va, vb, pair_u64(reg_types, a, b)) {
                Ok(res) => {
                    frame.set(dst, numeric_result(reg_types, dst, res));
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
                    frame.set(dst, numeric_result(reg_types, dst, res));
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
                    frame.set(dst, numeric_result(reg_types, dst, res));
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
                    frame.set(dst, numeric_result(reg_types, dst, res));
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
                    return Some(StepResult::Continue);
                }
                let vb = get_reg!(engine, thread, func, block_idx, instr_idx, frame, b);
                if let Some(bb) = vb.as_bool() {
                    frame.set(dst, AbiValue::from_bool(bb));
                    return Some(StepResult::Continue);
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
                    return Some(StepResult::Continue);
                }
                let vb = get_reg!(engine, thread, func, block_idx, instr_idx, frame, b);
                if let Some(bb) = vb.as_bool() {
                    frame.set(dst, AbiValue::from_bool(bb));
                    return Some(StepResult::Continue);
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
                    frame.set(dst, numeric_result(reg_types, dst, res));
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
                    frame.set(dst, numeric_result(reg_types, dst, res));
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
                    frame.set(dst, numeric_result(reg_types, dst, res));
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
                    frame.set(dst, numeric_result(reg_types, dst, res));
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
                    frame.set(dst, numeric_result(reg_types, dst, res));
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
                    frame.set(dst, numeric_result(reg_types, dst, res));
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
                    frame.set(dst, numeric_result(reg_types, dst, res));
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
        _ => return None,
    };
    Some(res)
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
    let va = match frame.get(a) {
        Ok(v) => v,
        Err(msg) => {
            unsafe { locate_error(engine, thread, func, block_idx, instr_idx, &msg) };
            return StepResult::InternalError;
        }
    };
    let vb = match frame.get(b) {
        Ok(v) => v,
        Err(msg) => {
            unsafe { locate_error(engine, thread, func, block_idx, instr_idx, &msg) };
            return StepResult::InternalError;
        }
    };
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


/// Use the same operand checks and scalar semantics for plain and fused Add.
#[allow(clippy::too_many_arguments)]
#[cfg_attr(not(debug_assertions), inline(always))]
pub(in crate::exec) unsafe fn exec_add(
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
) -> StepResult {
    let va = super::get_reg!(engine, thread, func, block_idx, instr_idx, frame, a);
    let vb = super::get_reg!(engine, thread, func, block_idx, instr_idx, frame, b);
    if va.tag == value_tag::I64 && vb.tag == value_tag::I64 {
        frame.set(
            dst,
            AbiValue::from_i64(z42_rs::engine::scalar::int_result(
                reg_types, dst, (va.payload as i64).wrapping_add(vb.payload as i64),
            )),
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
