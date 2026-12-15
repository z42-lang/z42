//! Scalar arithmetic, comparison, logical, unary, and bitwise helpers inside `z42-jit`.
//!
//! Pure scalar paths run inline via `z42_abi::scalar` with zero FFI calls.
//! String addition, string/object equality fallback, U64 domain inspection, and
//! managed `DivideByZeroException` delegate to Core's `ObjectService` / `FrameService`.

use core::ffi::c_void;

use z42_abi::component::ComponentStatus;
use z42_abi::layout::NativeFrame;
use z42_abi::scalar::{self, CmpOp, ScalarError};
use z42_abi::services::TypeOpKind;
use z42_abi::types::{value_tag, AbiOpaqueSpan, AbiStr, AbiValue, ThreadHandle};

use crate::runtime::frame::{frame_regs, frame_regs_mut};
use crate::runtime::services::jit_rt;
use crate::runtime::state::JitRuntime;

use super::{reg_ref, report_internal, scalar_op};

#[inline]
unsafe fn reg_is_u64(rt: &JitRuntime, ctx: ThreadHandle, reg: u32) -> bool {
    unsafe { (rt.services.frame.top_frame_reg_is_u64)(ctx, reg) != 0 }
}

#[inline]
unsafe fn pair_u64(rt: &JitRuntime, ctx: ThreadHandle, a: u32, b: u32) -> bool {
    unsafe { reg_is_u64(rt, ctx, a) || reg_is_u64(rt, ctx, b) }
}

#[inline]
fn scalar_err_msg(err: ScalarError) -> &'static str {
    match err {
        ScalarError::DivByZero => "integer division by zero",
        ScalarError::TypeMismatch => "scalar type mismatch",
        ScalarError::InvalidCast => "invalid cast",
        ScalarError::NullUnbox => "cannot unbox null",
        ScalarError::InvalidUnicodeScalar => "invalid Unicode scalar value",
        ScalarError::UnknownTargetTag => "unknown conversion target tag",
        ScalarError::FallbackToRuntime => "unexpected runtime fallback",
    }
}

#[inline]
unsafe fn handle_scalar_err(rt: &JitRuntime, ctx: ThreadHandle, err: ScalarError, is_rem: bool) -> u8 {
    match err {
        ScalarError::DivByZero => {
            unsafe { (rt.services.frame.raise_divide_by_zero)(ctx, rt.module, u8::from(is_rem)) };
            1
        }
        other => unsafe { report_internal(rt, ctx, scalar_err_msg(other)) },
    }
}

// ── Arithmetic ───────────────────────────────────────────────────────────────

pub(crate) unsafe extern "C" fn jit_add(
    frame: *mut NativeFrame,
    ctx: ThreadHandle,
    dst: u32,
    a: u32,
    b: u32,
) -> u8 {
    let regs = unsafe { frame_regs(frame) };
    let va = match reg_ref(regs, a) {
        Ok(v) => v,
        Err(msg) => {
            let rt = unsafe { jit_rt(ctx) };
            return unsafe { report_internal(rt, ctx, &msg) };
        }
    };
    let vb = match reg_ref(regs, b) {
        Ok(v) => v,
        Err(msg) => {
            let rt = unsafe { jit_rt(ctx) };
            return unsafe { report_internal(rt, ctx, &msg) };
        }
    };
    if dst as usize >= regs.len() {
        let rt = unsafe { jit_rt(ctx) };
        return unsafe { report_internal(rt, ctx, &format!("undefined register %{dst}")) };
    }
    // Fast inline scalar path (no FFI call).
    if va.tag == value_tag::I64 && vb.tag == value_tag::I64 {
        let out = AbiValue::from_i64((va.payload as i64).wrapping_add(vb.payload as i64));
        unsafe { frame_regs_mut(frame)[dst as usize] = out };
        return 0;
    }
    if va.tag == value_tag::STR || vb.tag == value_tag::STR {
        let rt = unsafe { jit_rt(ctx) };
        let mut flags = 0u8;
        if va.tag == value_tag::I64 && unsafe { reg_is_u64(rt, ctx, a) } {
            flags |= 1;
        }
        if vb.tag == value_tag::I64 && unsafe { reg_is_u64(rt, ctx, b) } {
            flags |= 2;
        }
        let mut out = AbiValue::NULL;
        let st = unsafe { (rt.services.object.str_add)(ctx, rt.module, va, vb, flags, &mut out) };
        if st == ComponentStatus::OK {
            unsafe { frame_regs_mut(frame)[dst as usize] = out };
            return 0;
        }
        return 1;
    }
    let unsigned = (va.tag == value_tag::F64 || vb.tag == value_tag::F64)
        && (va.tag == value_tag::I64 || vb.tag == value_tag::I64)
        && {
            let rt = unsafe { jit_rt(ctx) };
            unsafe { pair_u64(rt, ctx, a, b) }
        };
    match scalar::add_numeric(va, vb, unsigned) {
        Ok(v) => {
            unsafe { frame_regs_mut(frame)[dst as usize] = v };
            0
        }
        Err(e) => {
            let rt = unsafe { jit_rt(ctx) };
            unsafe { handle_scalar_err(rt, ctx, e, false) }
        }
    }
}

pub(crate) unsafe extern "C" fn jit_sub(
    frame: *mut NativeFrame,
    ctx: ThreadHandle,
    dst: u32,
    a: u32,
    b: u32,
) -> u8 {
    let regs = unsafe { frame_regs(frame) };
    let (va, vb) = match (reg_ref(regs, a), reg_ref(regs, b)) {
        (Ok(x), Ok(y)) => (x, y),
        (Err(m), _) | (_, Err(m)) => {
            let rt = unsafe { jit_rt(ctx) };
            return unsafe { report_internal(rt, ctx, &m) };
        }
    };
    let unsigned = (va.tag == value_tag::F64 || vb.tag == value_tag::F64)
        && (va.tag == value_tag::I64 || vb.tag == value_tag::I64)
        && {
            let rt = unsafe { jit_rt(ctx) };
            unsafe { pair_u64(rt, ctx, a, b) }
        };
    match scalar::sub_numeric(va, vb, unsigned) {
        Ok(v) => {
            let regs_mut = unsafe { frame_regs_mut(frame) };
            if let Some(slot) = regs_mut.get_mut(dst as usize) {
                *slot = v;
                0
            } else {
                let rt = unsafe { jit_rt(ctx) };
                unsafe { report_internal(rt, ctx, &format!("undefined register %{dst}")) }
            }
        }
        Err(e) => {
            let rt = unsafe { jit_rt(ctx) };
            unsafe { handle_scalar_err(rt, ctx, e, false) }
        }
    }
}

pub(crate) unsafe extern "C" fn jit_mul(
    frame: *mut NativeFrame,
    ctx: ThreadHandle,
    dst: u32,
    a: u32,
    b: u32,
) -> u8 {
    let regs = unsafe { frame_regs(frame) };
    let (va, vb) = match (reg_ref(regs, a), reg_ref(regs, b)) {
        (Ok(x), Ok(y)) => (x, y),
        (Err(m), _) | (_, Err(m)) => {
            let rt = unsafe { jit_rt(ctx) };
            return unsafe { report_internal(rt, ctx, &m) };
        }
    };
    let unsigned = (va.tag == value_tag::F64 || vb.tag == value_tag::F64)
        && (va.tag == value_tag::I64 || vb.tag == value_tag::I64)
        && {
            let rt = unsafe { jit_rt(ctx) };
            unsafe { pair_u64(rt, ctx, a, b) }
        };
    match scalar::mul_numeric(va, vb, unsigned) {
        Ok(v) => {
            let regs_mut = unsafe { frame_regs_mut(frame) };
            if let Some(slot) = regs_mut.get_mut(dst as usize) {
                *slot = v;
                0
            } else {
                let rt = unsafe { jit_rt(ctx) };
                unsafe { report_internal(rt, ctx, &format!("undefined register %{dst}")) }
            }
        }
        Err(e) => {
            let rt = unsafe { jit_rt(ctx) };
            unsafe { handle_scalar_err(rt, ctx, e, false) }
        }
    }
}

#[inline]
unsafe fn div_rem(
    frame: *mut NativeFrame,
    ctx: ThreadHandle,
    dst: u32,
    a: u32,
    b: u32,
    is_rem: bool,
) -> u8 {
    let regs = unsafe { frame_regs(frame) };
    let (va, vb) = match (reg_ref(regs, a), reg_ref(regs, b)) {
        (Ok(x), Ok(y)) => (x, y),
        (Err(m), _) | (_, Err(m)) => {
            let rt = unsafe { jit_rt(ctx) };
            return unsafe { report_internal(rt, ctx, &m) };
        }
    };
    let rt = unsafe { jit_rt(ctx) };
    let unsigned = unsafe { pair_u64(rt, ctx, a, b) };
    let res = if is_rem {
        scalar::rem_numeric(va, vb, unsigned)
    } else {
        scalar::div_numeric(va, vb, unsigned)
    };
    match res {
        Ok(v) => {
            let regs_mut = unsafe { frame_regs_mut(frame) };
            if let Some(slot) = regs_mut.get_mut(dst as usize) {
                *slot = v;
                0
            } else {
                unsafe { report_internal(rt, ctx, &format!("undefined register %{dst}")) }
            }
        }
        Err(e) => unsafe { handle_scalar_err(rt, ctx, e, is_rem) },
    }
}

pub(crate) unsafe extern "C" fn jit_div(
    frame: *mut NativeFrame,
    ctx: ThreadHandle,
    dst: u32,
    a: u32,
    b: u32,
) -> u8 {
    unsafe { div_rem(frame, ctx, dst, a, b, false) }
}

pub(crate) unsafe extern "C" fn jit_rem(
    frame: *mut NativeFrame,
    ctx: ThreadHandle,
    dst: u32,
    a: u32,
    b: u32,
) -> u8 {
    unsafe { div_rem(frame, ctx, dst, a, b, true) }
}

// ── Comparison ───────────────────────────────────────────────────────────────

#[inline]
unsafe fn eval_eq(ctx: ThreadHandle, a: AbiValue, b: AbiValue) -> bool {
    if let Ok(eq) = scalar::eval_eq_primitive(a, b, false) {
        return eq;
    }
    let rt = unsafe { jit_rt(ctx) };
    let mut out = AbiValue::from_bool(false);
    let _ = unsafe {
        (rt.services.object.type_op)(
            ctx,
            rt.module,
            TypeOpKind::ValueEqFallback,
            core::ptr::null(),
            a,
            b,
            AbiStr::EMPTY,
            AbiOpaqueSpan::EMPTY,
            AbiOpaqueSpan::EMPTY,
            core::ptr::null(),
            core::ptr::null_mut(),
            0,
            &mut out,
        )
    };
    out.as_bool().unwrap_or(false)
}

pub(crate) unsafe extern "C" fn jit_eq(
    frame: *mut NativeFrame,
    ctx: ThreadHandle,
    dst: u32,
    a: u32,
    b: u32,
) {
    let regs = unsafe { frame_regs(frame) };
    let result = unsafe { eval_eq(ctx, regs[a as usize], regs[b as usize]) };
    unsafe { frame_regs_mut(frame)[dst as usize] = AbiValue::from_bool(result) };
}

pub(crate) unsafe extern "C" fn jit_ne(
    frame: *mut NativeFrame,
    ctx: ThreadHandle,
    dst: u32,
    a: u32,
    b: u32,
) {
    let regs = unsafe { frame_regs(frame) };
    let result = !unsafe { eval_eq(ctx, regs[a as usize], regs[b as usize]) };
    unsafe { frame_regs_mut(frame)[dst as usize] = AbiValue::from_bool(result) };
}

#[inline]
unsafe fn cmp_op(
    frame: *mut NativeFrame,
    ctx: ThreadHandle,
    dst: u32,
    a: u32,
    b: u32,
    kind: CmpOp,
) -> u8 {
    unsafe {
        scalar_op(frame, ctx, dst, |regs| {
            let va = reg_ref(regs, a)?;
            let vb = reg_ref(regs, b)?;
            scalar::eval_cmp_primitive(kind, va, vb, false)
                .map(AbiValue::from_bool)
                .map_err(|e| scalar_err_msg(e).to_owned())
        })
    }
}

pub(crate) unsafe extern "C" fn jit_lt(
    frame: *mut NativeFrame,
    ctx: ThreadHandle,
    dst: u32,
    a: u32,
    b: u32,
) -> u8 {
    unsafe { cmp_op(frame, ctx, dst, a, b, CmpOp::Lt) }
}

pub(crate) unsafe extern "C" fn jit_le(
    frame: *mut NativeFrame,
    ctx: ThreadHandle,
    dst: u32,
    a: u32,
    b: u32,
) -> u8 {
    unsafe { cmp_op(frame, ctx, dst, a, b, CmpOp::Le) }
}

pub(crate) unsafe extern "C" fn jit_gt(
    frame: *mut NativeFrame,
    ctx: ThreadHandle,
    dst: u32,
    a: u32,
    b: u32,
) -> u8 {
    unsafe { cmp_op(frame, ctx, dst, a, b, CmpOp::Gt) }
}

pub(crate) unsafe extern "C" fn jit_ge(
    frame: *mut NativeFrame,
    ctx: ThreadHandle,
    dst: u32,
    a: u32,
    b: u32,
) -> u8 {
    unsafe { cmp_op(frame, ctx, dst, a, b, CmpOp::Ge) }
}

// ── Guard-specialized narrow helpers ────────────────────────────────────────

pub(crate) unsafe extern "C" fn jit_eq_str(pa: *const AbiValue, pb: *const AbiValue) -> u8 {
    let a = unsafe { *pa };
    let b = unsafe { *pb };
    if a == b {
        return 1;
    }
    if let Some(f) = STR_EQ_FN.load(std::sync::atomic::Ordering::Acquire).cast::<c_void>().as_ref() {
        let eq_fn: unsafe extern "C" fn(AbiValue, AbiValue) -> u8 =
            unsafe { core::mem::transmute(f as *const c_void) };
        return unsafe { eq_fn(a, b) };
    }
    0
}

static STR_EQ_FN: std::sync::atomic::AtomicPtr<c_void> =
    std::sync::atomic::AtomicPtr::new(core::ptr::null_mut());

/// Cache Core's stateless `ObjectService::str_eq` pointer once for `jit_eq_str`.
pub(crate) fn init_str_eq_fn(f: unsafe extern "C" fn(AbiValue, AbiValue) -> u8) {
    STR_EQ_FN.store(f as *mut c_void, std::sync::atomic::Ordering::Release);
}

pub(crate) unsafe extern "C" fn jit_add_str(
    ctx: ThreadHandle,
    pa: *const AbiValue,
    pb: *const AbiValue,
    pdst: *mut AbiValue,
) -> u8 {
    let rt = unsafe { jit_rt(ctx) };
    let a = unsafe { *pa };
    let b = unsafe { *pb };
    if a.tag != value_tag::STR || b.tag != value_tag::STR {
        return unsafe {
            report_internal(
                rt,
                ctx,
                "jit_add_str: non-Str operand (translate-side tag guard broken)",
            )
        };
    }
    let st = unsafe { (rt.services.object.str_add)(ctx, rt.module, a, b, 0, pdst) };
    u8::from(st != ComponentStatus::OK)
}

pub(crate) unsafe extern "C" fn jit_add_str_u64(
    ctx: ThreadHandle,
    pu64: *const AbiValue,
    pstr: *const AbiValue,
    pdst: *mut AbiValue,
    u64_first: u8,
) -> u8 {
    let rt = unsafe { jit_rt(ctx) };
    let vu64 = unsafe { *pu64 };
    let vstr = unsafe { *pstr };
    if vu64.tag != value_tag::I64 || vstr.tag != value_tag::STR {
        return unsafe {
            report_internal(
                rt,
                ctx,
                "jit_add_str_u64: non-(u64, str) operands (translate-side static typing broken)",
            )
        };
    }
    let (lhs, rhs, flags) = if u64_first != 0 {
        (vu64, vstr, 1u8)
    } else {
        (vstr, vu64, 2u8)
    };
    let st = unsafe { (rt.services.object.str_add)(ctx, rt.module, lhs, rhs, flags, pdst) };
    u8::from(st != ComponentStatus::OK)
}

// ── Logical / Unary / Bitwise ────────────────────────────────────────────────

#[inline]
fn bool_reg(regs: &[AbiValue], idx: u32) -> Result<bool, String> {
    let val = reg_ref(regs, idx)?;
    val.as_bool()
        .ok_or_else(|| format!("expected bool in %{idx}"))
}

pub(crate) unsafe extern "C" fn jit_and(
    frame: *mut NativeFrame,
    ctx: ThreadHandle,
    dst: u32,
    a: u32,
    b: u32,
) -> u8 {
    unsafe {
        scalar_op(frame, ctx, dst, |regs| {
            Ok(AbiValue::from_bool(bool_reg(regs, a)? && bool_reg(regs, b)?))
        })
    }
}

pub(crate) unsafe extern "C" fn jit_or(
    frame: *mut NativeFrame,
    ctx: ThreadHandle,
    dst: u32,
    a: u32,
    b: u32,
) -> u8 {
    unsafe {
        scalar_op(frame, ctx, dst, |regs| {
            Ok(AbiValue::from_bool(bool_reg(regs, a)? || bool_reg(regs, b)?))
        })
    }
}

pub(crate) unsafe extern "C" fn jit_not(
    frame: *mut NativeFrame,
    ctx: ThreadHandle,
    dst: u32,
    src: u32,
) -> u8 {
    unsafe {
        scalar_op(frame, ctx, dst, |regs| {
            Ok(AbiValue::from_bool(!bool_reg(regs, src)?))
        })
    }
}

pub(crate) unsafe extern "C" fn jit_neg(
    frame: *mut NativeFrame,
    ctx: ThreadHandle,
    dst: u32,
    src: u32,
) -> u8 {
    unsafe {
        scalar_op(frame, ctx, dst, |regs| {
            scalar::neg_numeric(reg_ref(regs, src)?)
                .map_err(|_| "Neg: expected numeric".to_owned())
        })
    }
}

pub(crate) unsafe extern "C" fn jit_bit_and(
    frame: *mut NativeFrame,
    ctx: ThreadHandle,
    dst: u32,
    a: u32,
    b: u32,
) -> u8 {
    unsafe {
        scalar_op(frame, ctx, dst, |regs| {
            scalar::bit_and(reg_ref(regs, a)?, reg_ref(regs, b)?)
                .map_err(|e| scalar_err_msg(e).to_owned())
        })
    }
}

pub(crate) unsafe extern "C" fn jit_bit_or(
    frame: *mut NativeFrame,
    ctx: ThreadHandle,
    dst: u32,
    a: u32,
    b: u32,
) -> u8 {
    unsafe {
        scalar_op(frame, ctx, dst, |regs| {
            scalar::bit_or(reg_ref(regs, a)?, reg_ref(regs, b)?)
                .map_err(|e| scalar_err_msg(e).to_owned())
        })
    }
}

pub(crate) unsafe extern "C" fn jit_bit_xor(
    frame: *mut NativeFrame,
    ctx: ThreadHandle,
    dst: u32,
    a: u32,
    b: u32,
) -> u8 {
    unsafe {
        scalar_op(frame, ctx, dst, |regs| {
            scalar::bit_xor(reg_ref(regs, a)?, reg_ref(regs, b)?)
                .map_err(|e| scalar_err_msg(e).to_owned())
        })
    }
}

pub(crate) unsafe extern "C" fn jit_bit_not(
    frame: *mut NativeFrame,
    ctx: ThreadHandle,
    dst: u32,
    src: u32,
) -> u8 {
    unsafe {
        scalar_op(frame, ctx, dst, |regs| {
            scalar::bit_not(reg_ref(regs, src)?)
                .map_err(|_| "BitNot: expected integer".to_owned())
        })
    }
}

pub(crate) unsafe extern "C" fn jit_shl(
    frame: *mut NativeFrame,
    ctx: ThreadHandle,
    dst: u32,
    a: u32,
    b: u32,
) -> u8 {
    unsafe {
        scalar_op(frame, ctx, dst, |regs| {
            scalar::shl(reg_ref(regs, a)?, reg_ref(regs, b)?)
                .map_err(|e| scalar_err_msg(e).to_owned())
        })
    }
}

pub(crate) unsafe extern "C" fn jit_shr(
    frame: *mut NativeFrame,
    ctx: ThreadHandle,
    dst: u32,
    a: u32,
    b: u32,
) -> u8 {
    let rt = unsafe { jit_rt(ctx) };
    let unsigned = unsafe { reg_is_u64(rt, ctx, a) };
    unsafe {
        scalar_op(frame, ctx, dst, |regs| {
            scalar::shr(reg_ref(regs, a)?, reg_ref(regs, b)?, unsigned)
                .map_err(|e| scalar_err_msg(e).to_owned())
        })
    }
}
