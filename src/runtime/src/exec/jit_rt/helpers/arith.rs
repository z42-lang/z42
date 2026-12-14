#![allow(dangerous_implicit_autorefs)]
//! Arithmetic, comparison, logical, unary, and bitwise helpers.

use crate::exec::ops::stringify;
use crate::object::Value;
// converge-vm-arith-semantics (H3): scalar rules come from the single source of
// truth `crate::exec::ops::scalar` (shared with interp), not a JIT-local copy.
use crate::exec::ops::scalar;
use crate::exec::jit_rt::runtime::frame::JitFrame;
use crate::vm::VmContext;
use super::{scalar_op, set_exception, vm_ctx_ref};

// ── Arithmetic ───────────────────────────────────────────────────────────────

/// Only a managed throw may be caught by the caller.
#[cold]
pub(crate) unsafe fn stringify_failed(ctx: *const VmContext, e: anyhow::Error) -> u8 {
    match stringify::thrown(e) {
        Ok(value) => { set_exception(vm_ctx_ref(ctx), value); 1 }
        Err(internal) => super::raise(ctx, internal.into()),
    }
}

#[inline]
fn mixed_add(vm: &VmContext, text: crate::object::Str, value: &Value, reg: u32, left: bool) -> anyhow::Result<Value> {
    // Only objects and callables need dispatch or function-name resolution.
    let module = match value {
        Value::Object(_) | Value::BoxedStruct(_) | Value::FuncRef(_) | Value::Closure(_) =>
            crate::exec::jit_rt::state::runtime(vm).map(|rt| rt.module()).or_else(|| vm.module().map(|m| &**m)),
        _ => None,
    };
    let unsigned = matches!(value, Value::I64(_)) && unsigned_reg(vm, reg);
    stringify::concat_scalar(vm, module, text, value, unsigned, left).map(Value::Str)
}

// enter_compiled keeps the current Function alive on the owner thread,
// including OSR. Read only its domain bit, never retain it across a call.
#[inline]
fn unsigned_domain(vm: &VmContext, select: impl FnOnce(&[crate::zpkg::IrType]) -> bool) -> bool {
    vm.exec().top_vm_frame_site().is_some_and(|(func, _)| {
        // SAFETY: the active native frame outlives the helper (see above).
        unsafe { func.as_ref() }.is_some_and(|f| select(&f.reg_types))
    })
}

#[inline]
fn unsigned_pair(vm: &VmContext, a: u32, b: u32) -> bool {
    unsigned_domain(vm, |types| scalar::pair_u64(types, a, b))
}

#[inline]
fn unsigned_reg(vm: &VmContext, reg: u32) -> bool {
    unsigned_domain(vm, |types| scalar::reg_is_u64(types, reg))
}

pub(crate) unsafe extern "C" fn jit_add(
    frame: *mut JitFrame, ctx: *const VmContext,
    dst: u32, a: u32, b: u32,
) -> u8 {
    // Do not hold a mutable borrow across a reentrant ToString call.
    let regs = &(*frame).regs;
    let result = (|| {
        let va = scalar::reg_ref(regs, a)?;
        let vb = scalar::reg_ref(regs, b)?;
        if dst as usize >= regs.len() { anyhow::bail!("undefined register %{dst}"); }
        match (va, vb) {
            (Value::I64(x), Value::I64(y)) => Ok(Value::I64(x.wrapping_add(*y))),
            (Value::Str(sa), Value::Str(sb)) => Ok(Value::Str(vm_ctx_ref(ctx).heap().alloc_str_concat2(sa, sb))),
            (Value::Str(sa), vb) => mixed_add(vm_ctx_ref(ctx), *sa, vb, b, false),
            (va, Value::Str(sb)) => mixed_add(vm_ctx_ref(ctx), *sb, va, a, true),
            _ => scalar::wrapping_binop(va, vb, || unsigned_pair(vm_ctx_ref(ctx), a, b),
                i64::wrapping_add, |x, y| x + y),
        }
    })();
    match result {
        Ok(value) => { (*frame).regs[dst as usize] = value; 0 }
        Err(error) => stringify_failed(ctx, error),
    }
}

// Pure binary helpers borrow both sources before writing a possibly aliased destination.
// String addition and division have separate managed-exception paths.
macro_rules! binary_op {
    ($name:ident, $op:expr $(, $domain:ident)?) => {
        pub(crate) unsafe extern "C" fn $name(
            frame: *mut JitFrame, ctx: *const VmContext,
            dst: u32, a: u32, b: u32,
        ) -> u8 {
            scalar_op(frame, ctx, dst, |regs| {
                $(let $domain = || unsigned_pair(vm_ctx_ref(ctx), a, b);)?
                ($op)(scalar::reg_ref(regs, a)?, scalar::reg_ref(regs, b)?)
            })
        }
    };
}

binary_op!(jit_sub, |a, b| scalar::wrapping_binop(a, b, unsigned, i64::wrapping_sub, |x, y| x - y), unsigned);
binary_op!(jit_mul, |a, b| scalar::wrapping_binop(a, b, unsigned, i64::wrapping_mul, |x, y| x * y), unsigned);

// Mixed and partially typed sites can reach the helper with a U64 payload.
#[inline]
unsafe fn div_rem(
    frame: *mut JitFrame, ctx: *const VmContext,
    dst: u32, a: u32, b: u32, op: scalar::DivRem,
) -> u8 {
    let regs = &mut (*frame).regs;
    let Some(lhs) = regs.get(a as usize) else {
        return super::raise(ctx, anyhow::anyhow!("undefined register %{a}").into());
    };
    let Some(rhs) = regs.get(b as usize) else {
        return super::raise(ctx, anyhow::anyhow!("undefined register %{b}").into());
    };
    let value = match op.eval(lhs, rhs, unsigned_pair(vm_ctx_ref(ctx), a, b)) {
        Ok(value) => value,
        Err(error) => return super::raise(ctx, error),
    };
    let Some(slot) = regs.get_mut(dst as usize) else {
        return super::raise(ctx, anyhow::anyhow!("undefined register %{dst}").into());
    };
    *slot = value;
    0
}

pub(crate) unsafe extern "C" fn jit_div(
    frame: *mut JitFrame, ctx: *const VmContext,
    dst: u32, a: u32, b: u32,
) -> u8 {
    div_rem(frame, ctx, dst, a, b, scalar::DivRem::Div)
}

pub(crate) unsafe extern "C" fn jit_rem(
    frame: *mut JitFrame, ctx: *const VmContext,
    dst: u32, a: u32, b: u32,
) -> u8 {
    div_rem(frame, ctx, dst, a, b, scalar::DivRem::Rem)
}

// ── Comparison ───────────────────────────────────────────────────────────────

pub(crate) unsafe extern "C" fn jit_eq(
    frame: *mut JitFrame, _ctx: *const VmContext,
    dst: u32, a: u32, b: u32,
) {
    // Compute the result under a scoped immutable borrow, then write — no
    // operand clones (`numeric_eq` takes refs). The previous
    // version cloned both operands on the non-I64 path (string / object
    // equality, very common in compiler token/name comparison).
    //
    // fix-mixed-numeric-equality: 必须走 `scalar::numeric_eq`，不能直接用
    // `Value: PartialEq` —— 后者没有混合数值臂，`int == double` / `char == int` 会恒假。
    // U64 与浮点数的加宽由翻译端在保有静态类型时处理。此处只看到动态标签。
    let regs = &(*frame).regs;
    let result = scalar::numeric_eq(&regs[a as usize], &regs[b as usize]);
    (*frame).regs[dst as usize] = Value::Bool(result);
}

pub(crate) unsafe extern "C" fn jit_ne(
    frame: *mut JitFrame, _ctx: *const VmContext,
    dst: u32, a: u32, b: u32,
) {
    // Clone-free: compare by reference under a scoped borrow (see jit_eq).
    // `!numeric_eq(..)` 而非 `!=`：与 `scalar::eval_cmp` 的 `Ne` 同一套（含加宽 +
    // NaN unordered），保证 interp / JIT 内联 / JIT helper 三路口径一致。
    let regs = &(*frame).regs;
    let result = !scalar::numeric_eq(&regs[a as usize], &regs[b as usize]);
    (*frame).regs[dst as usize] = Value::Bool(result);
}

binary_op!(jit_lt, |a, b| scalar::eval_cmp(crate::metadata::CmpOp::Lt, a, b).map(Value::Bool));
binary_op!(jit_le, |a, b| scalar::eval_cmp(crate::metadata::CmpOp::Le, a, b).map(Value::Bool));
binary_op!(jit_gt, |a, b| scalar::eval_cmp(crate::metadata::CmpOp::Gt, a, b).map(Value::Bool));
binary_op!(jit_ge, |a, b| scalar::eval_cmp(crate::metadata::CmpOp::Ge, a, b).map(Value::Bool));

// ── Guard-specialized narrow helpers (dynamic-site guard inlining) ───────────
//
// The translate side guards a dynamic (Unknown-typed) Add/Eq/Ne site on the
// operand TAG_STRs and calls these instead of the fat helpers above. They
// take the operand *register-slot addresses* (already computed by the guard's
// tag loads) and skip the frame/ctx/dst/a/b marshalling and the tag-match
// dispatch. Byte-equivalent to the fat helper's corresponding arm:
// `Str == Str` is `Str: PartialEq` (content compare), concat is the same
// `alloc_str_concat2`. The non-Str `_` arm is unreachable per the translate
// side's tag guards — it answers defensively rather than invoking UB.

pub(crate) unsafe extern "C" fn jit_eq_str(
    pa: *const Value, pb: *const Value,
) -> u8 {
    match (&*pa, &*pb) {
        (Value::Str(sa), Value::Str(sb)) => (sa == sb) as u8,
        _ => scalar::numeric_eq(&*pa, &*pb) as u8,
    }
}

/// fix-u64-semantics（Add-string 补丁）：静态 `Str × U64`（或反序）加法的窄 helper——
/// translate 侧按 `reg_types` 证明两侧类型后直呼（无运行期 tag guard，同其他静态内联
/// 路径），非串臂按 u64 格式化（与 `$"{hi}"` 的 ToStr 补丁、interp `add_str` 同口径）。
/// `u64_first` 决定拼接次序。非 (I64, Str) 组合（静态证明不该出现）防御性失败。
pub(crate) unsafe extern "C" fn jit_add_str_u64(
    ctx: *const VmContext,
    pu64: *const Value, pstr: *const Value, pdst: *mut Value, u64_first: u8,
) -> u8 {
    match (&*pu64, &*pstr) {
        (v @ Value::I64(_), Value::Str(s)) => {
            match stringify::concat_scalar(vm_ctx_ref(ctx), None, *s, v, true, u64_first != 0) {
                Ok(text) => { *pdst = Value::Str(text); 0 }
                Err(error) => stringify_failed(ctx, error),
            }
        }
        _ => super::raise(ctx, anyhow::anyhow!(
            "jit_add_str_u64: non-(u64, str) operands (translate-side static typing broken)").into()),
    }
}

pub(crate) unsafe extern "C" fn jit_add_str(
    ctx: *const VmContext,
    pa: *const Value, pb: *const Value, pdst: *mut Value,
) -> u8 {
    match (&*pa, &*pb) {
        (Value::Str(sa), Value::Str(sb)) => {
            let heap = vm_ctx_ref(ctx).heap();
            *pdst = Value::Str(heap.alloc_str_concat2(sa.as_str(), sb.as_str()));
            0
        }
        _ => super::raise(ctx, anyhow::anyhow!(
            "jit_add_str: non-Str operand (translate-side tag guard broken)").into()),
    }
}

// ── Logical ──────────────────────────────────────────────────────────────────

pub(crate) unsafe extern "C" fn jit_and(
    frame: *mut JitFrame, ctx: *const VmContext,
    dst: u32, a: u32, b: u32,
) -> u8 {
    scalar_op(frame, ctx, dst, |regs| scalar::logical_and(regs, a, b))
}

pub(crate) unsafe extern "C" fn jit_or(
    frame: *mut JitFrame, ctx: *const VmContext,
    dst: u32, a: u32, b: u32,
) -> u8 {
    scalar_op(frame, ctx, dst, |regs| scalar::logical_or(regs, a, b))
}

pub(crate) unsafe extern "C" fn jit_not(
    frame: *mut JitFrame, ctx: *const VmContext,
    dst: u32, src: u32,
) -> u8 {
    scalar_op(frame, ctx, dst, |regs| scalar::logical_not(regs, src))
}

#[inline]
unsafe fn unary(
    frame: *mut JitFrame, ctx: *const VmContext, dst: u32, src: u32,
    op: impl FnOnce(&Value) -> anyhow::Result<Value>,
) -> u8 {
    scalar_op(frame, ctx, dst, |regs| {
        op(scalar::reg_ref(regs, src)?)
    })
}

pub(crate) unsafe extern "C" fn jit_neg(
    frame: *mut JitFrame, ctx: *const VmContext,
    dst: u32, src: u32,
) -> u8 {
    unary(frame, ctx, dst, src, scalar::neg)
}

// ── Bitwise ──────────────────────────────────────────────────────────────────

binary_op!(jit_bit_and, |a, b| scalar::int_bitop(a, b, |x, y| x & y));
binary_op!(jit_bit_or, |a, b| scalar::int_bitop(a, b, |x, y| x | y));
binary_op!(jit_bit_xor, |a, b| scalar::int_bitop(a, b, |x, y| x ^ y));
binary_op!(jit_shl, |a, b| scalar::int_bitop(a, b, scalar::shift_left));

pub(crate) unsafe extern "C" fn jit_shr(
    frame: *mut JitFrame, ctx: *const VmContext,
    dst: u32, a: u32, b: u32,
) -> u8 {
    scalar_op(frame, ctx, dst, |regs| {
        scalar::int_bitop(scalar::reg_ref(regs, a)?, scalar::reg_ref(regs, b)?, |x, y| {
            scalar::shift_right(x, y, unsigned_reg(vm_ctx_ref(ctx), a))
        })
    })
}

pub(crate) unsafe extern "C" fn jit_bit_not(
    frame: *mut JitFrame, ctx: *const VmContext,
    dst: u32, src: u32,
) -> u8 {
    unary(frame, ctx, dst, src, scalar::bit_not)
}
