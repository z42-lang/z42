//! Scalar arithmetic, comparison, logical, unary, and bitwise helpers parameterized over [`NativeEngineRuntime`].

use z42_abi::component::ComponentStatus;
use z42_abi::types::{value_tag, AbiOpaqueSpan, AbiStr, AbiValue, ThreadHandle};
use z42_rs::engine::layout::NativeFrame;
use z42_rs::engine::scalar::{self, CmpOp, ScalarError};
use z42_rs::engine::services::TypeOpKind;

use crate::engine::NativeEngineRuntime;
use crate::frame::{frame_regs, frame_regs_mut};

use super::{reg_ref, report_internal, scalar_op, status_to_jit_rc};

#[inline]
unsafe fn reg_is_u64<R: NativeEngineRuntime>(rt: &R, ctx: ThreadHandle, reg: u32) -> bool {
    unsafe { (rt.services().frame.top_frame_reg_is_u64)(ctx, reg) != 0 }
}

#[inline]
unsafe fn pair_u64<R: NativeEngineRuntime>(rt: &R, ctx: ThreadHandle, a: u32, b: u32) -> bool {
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
unsafe fn handle_scalar_err<R: NativeEngineRuntime>(
    rt: &R,
    ctx: ThreadHandle,
    err: ScalarError,
    is_rem: bool,
) -> u8 {
    match err {
        ScalarError::DivByZero => {
            unsafe {
                (rt.services().frame.raise_divide_by_zero)(ctx, rt.module(), u8::from(is_rem));
            }
            1
        }
        other => unsafe { report_internal(rt.services(), ctx, scalar_err_msg(other)) },
    }
}

// ── Arithmetic ───────────────────────────────────────────────────────────────

pub unsafe extern "C" fn jit_add<R: NativeEngineRuntime>(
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
            let rt = unsafe { R::from_thread(ctx) };
            return unsafe { report_internal(rt.services(), ctx, &msg) };
        }
    };
    let vb = match reg_ref(regs, b) {
        Ok(v) => v,
        Err(msg) => {
            let rt = unsafe { R::from_thread(ctx) };
            return unsafe { report_internal(rt.services(), ctx, &msg) };
        }
    };
    if dst as usize >= regs.len() {
        let rt = unsafe { R::from_thread(ctx) };
        return unsafe {
            report_internal(rt.services(), ctx, &format!("undefined register %{dst}"))
        };
    }
    if va.tag == value_tag::I64 && vb.tag == value_tag::I64 {
        let out = AbiValue::from_i64((va.payload as i64).wrapping_add(vb.payload as i64));
        unsafe { frame_regs_mut(frame)[dst as usize] = out };
        return 0;
    }
    if va.tag == value_tag::STR || vb.tag == value_tag::STR {
        let rt = unsafe { R::from_thread(ctx) };
        let mut flags = 0u8;
        if va.tag == value_tag::I64 && unsafe { reg_is_u64(rt, ctx, a) } {
            flags |= 1;
        }
        if vb.tag == value_tag::I64 && unsafe { reg_is_u64(rt, ctx, b) } {
            flags |= 2;
        }
        let mut out = AbiValue::NULL;
        let st =
            unsafe { (rt.services().object.str_add)(ctx, rt.module(), va, vb, flags, &mut out) };
        if st == ComponentStatus::OK {
            unsafe { frame_regs_mut(frame)[dst as usize] = out };
            return 0;
        }
        return 1;
    }
    let unsigned = (va.tag == value_tag::F64 || vb.tag == value_tag::F64)
        && (va.tag == value_tag::I64 || vb.tag == value_tag::I64)
        && {
            let rt = unsafe { R::from_thread(ctx) };
            unsafe { pair_u64(rt, ctx, a, b) }
        };
    match scalar::add_numeric(va, vb, unsigned) {
        Ok(v) => {
            unsafe { frame_regs_mut(frame)[dst as usize] = v };
            0
        }
        Err(e) => {
            let rt = unsafe { R::from_thread(ctx) };
            unsafe { handle_scalar_err(rt, ctx, e, false) }
        }
    }
}

pub unsafe extern "C" fn jit_sub<R: NativeEngineRuntime>(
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
            let rt = unsafe { R::from_thread(ctx) };
            return unsafe { report_internal(rt.services(), ctx, &m) };
        }
    };
    let unsigned = (va.tag == value_tag::F64 || vb.tag == value_tag::F64)
        && (va.tag == value_tag::I64 || vb.tag == value_tag::I64)
        && {
            let rt = unsafe { R::from_thread(ctx) };
            unsafe { pair_u64(rt, ctx, a, b) }
        };
    match scalar::sub_numeric(va, vb, unsigned) {
        Ok(v) => {
            let regs_mut = unsafe { frame_regs_mut(frame) };
            if let Some(slot) = regs_mut.get_mut(dst as usize) {
                *slot = v;
                0
            } else {
                let rt = unsafe { R::from_thread(ctx) };
                unsafe {
                    report_internal(rt.services(), ctx, &format!("undefined register %{dst}"))
                }
            }
        }
        Err(e) => {
            let rt = unsafe { R::from_thread(ctx) };
            unsafe { handle_scalar_err(rt, ctx, e, false) }
        }
    }
}

pub unsafe extern "C" fn jit_mul<R: NativeEngineRuntime>(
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
            let rt = unsafe { R::from_thread(ctx) };
            return unsafe { report_internal(rt.services(), ctx, &m) };
        }
    };
    let unsigned = (va.tag == value_tag::F64 || vb.tag == value_tag::F64)
        && (va.tag == value_tag::I64 || vb.tag == value_tag::I64)
        && {
            let rt = unsafe { R::from_thread(ctx) };
            unsafe { pair_u64(rt, ctx, a, b) }
        };
    match scalar::mul_numeric(va, vb, unsigned) {
        Ok(v) => {
            let regs_mut = unsafe { frame_regs_mut(frame) };
            if let Some(slot) = regs_mut.get_mut(dst as usize) {
                *slot = v;
                0
            } else {
                let rt = unsafe { R::from_thread(ctx) };
                unsafe {
                    report_internal(rt.services(), ctx, &format!("undefined register %{dst}"))
                }
            }
        }
        Err(e) => {
            let rt = unsafe { R::from_thread(ctx) };
            unsafe { handle_scalar_err(rt, ctx, e, false) }
        }
    }
}

#[inline]
unsafe fn div_rem<R: NativeEngineRuntime>(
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
            let rt = unsafe { R::from_thread(ctx) };
            return unsafe { report_internal(rt.services(), ctx, &m) };
        }
    };
    let rt = unsafe { R::from_thread(ctx) };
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
                unsafe {
                    report_internal(rt.services(), ctx, &format!("undefined register %{dst}"))
                }
            }
        }
        Err(e) => unsafe { handle_scalar_err(rt, ctx, e, is_rem) },
    }
}

pub unsafe extern "C" fn jit_div<R: NativeEngineRuntime>(
    frame: *mut NativeFrame,
    ctx: ThreadHandle,
    dst: u32,
    a: u32,
    b: u32,
) -> u8 {
    unsafe { div_rem::<R>(frame, ctx, dst, a, b, false) }
}

pub unsafe extern "C" fn jit_rem<R: NativeEngineRuntime>(
    frame: *mut NativeFrame,
    ctx: ThreadHandle,
    dst: u32,
    a: u32,
    b: u32,
) -> u8 {
    unsafe { div_rem::<R>(frame, ctx, dst, a, b, true) }
}

// ── Comparison ───────────────────────────────────────────────────────────────

#[inline]
unsafe fn eval_eq<R: NativeEngineRuntime>(ctx: ThreadHandle, a: AbiValue, b: AbiValue) -> bool {
    if let Ok(eq) = scalar::eval_eq_primitive(a, b, false) {
        return eq;
    }
    let rt = unsafe { R::from_thread(ctx) };
    let mut out = AbiValue::from_bool(false);
    let _ = unsafe {
        (rt.services().object.type_op)(
            ctx,
            rt.module(),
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

pub unsafe extern "C" fn jit_eq<R: NativeEngineRuntime>(
    frame: *mut NativeFrame,
    ctx: ThreadHandle,
    dst: u32,
    a: u32,
    b: u32,
) {
    let regs = unsafe { frame_regs(frame) };
    let va = regs.get(a as usize).copied().unwrap_or(AbiValue::NULL);
    let vb = regs.get(b as usize).copied().unwrap_or(AbiValue::NULL);
    let result = unsafe { eval_eq::<R>(ctx, va, vb) };
    if let Some(slot) = unsafe { frame_regs_mut(frame) }.get_mut(dst as usize) {
        *slot = AbiValue::from_bool(result);
    }
}

pub unsafe extern "C" fn jit_ne<R: NativeEngineRuntime>(
    frame: *mut NativeFrame,
    ctx: ThreadHandle,
    dst: u32,
    a: u32,
    b: u32,
) {
    let regs = unsafe { frame_regs(frame) };
    let va = regs.get(a as usize).copied().unwrap_or(AbiValue::NULL);
    let vb = regs.get(b as usize).copied().unwrap_or(AbiValue::NULL);
    let result = !unsafe { eval_eq::<R>(ctx, va, vb) };
    if let Some(slot) = unsafe { frame_regs_mut(frame) }.get_mut(dst as usize) {
        *slot = AbiValue::from_bool(result);
    }
}

#[inline]
unsafe fn cmp_op<R: NativeEngineRuntime>(
    frame: *mut NativeFrame,
    ctx: ThreadHandle,
    dst: u32,
    a: u32,
    b: u32,
    kind: CmpOp,
) -> u8 {
    unsafe {
        scalar_op::<R>(frame, ctx, dst, |regs| {
            let va = reg_ref(regs, a)?;
            let vb = reg_ref(regs, b)?;
            scalar::eval_cmp_primitive(kind, va, vb, false)
                .map(AbiValue::from_bool)
                .map_err(|e| scalar_err_msg(e).to_owned())
        })
    }
}

pub unsafe extern "C" fn jit_lt<R: NativeEngineRuntime>(
    frame: *mut NativeFrame,
    ctx: ThreadHandle,
    dst: u32,
    a: u32,
    b: u32,
) -> u8 {
    unsafe { cmp_op::<R>(frame, ctx, dst, a, b, CmpOp::Lt) }
}

pub unsafe extern "C" fn jit_le<R: NativeEngineRuntime>(
    frame: *mut NativeFrame,
    ctx: ThreadHandle,
    dst: u32,
    a: u32,
    b: u32,
) -> u8 {
    unsafe { cmp_op::<R>(frame, ctx, dst, a, b, CmpOp::Le) }
}

pub unsafe extern "C" fn jit_gt<R: NativeEngineRuntime>(
    frame: *mut NativeFrame,
    ctx: ThreadHandle,
    dst: u32,
    a: u32,
    b: u32,
) -> u8 {
    unsafe { cmp_op::<R>(frame, ctx, dst, a, b, CmpOp::Gt) }
}

pub unsafe extern "C" fn jit_ge<R: NativeEngineRuntime>(
    frame: *mut NativeFrame,
    ctx: ThreadHandle,
    dst: u32,
    a: u32,
    b: u32,
) -> u8 {
    unsafe { cmp_op::<R>(frame, ctx, dst, a, b, CmpOp::Ge) }
}

// ── Guard-specialized narrow helpers ────────────────────────────────────────

pub unsafe extern "C" fn jit_eq_str<R: NativeEngineRuntime>(
    ctx: ThreadHandle,
    pa: *const AbiValue,
    pb: *const AbiValue,
) -> u8 {
    let a = unsafe { *pa };
    let b = unsafe { *pb };
    let rt = unsafe { R::from_thread(ctx) };
    let svc = rt.services();
    #[cfg(target_pointer_width = "64")]
    {
        let layout = &svc.layout;
        if a.tag == value_tag::STR && b.tag == value_tag::STR && layout.str_handle_addr_mask != 0 {
            if a.payload == b.payload {
                return 1;
            }
            let ha = (a.payload & layout.str_handle_addr_mask) as *const u8;
            let hb = (b.payload & layout.str_handle_addr_mask) as *const u8;
            let la =
                unsafe { *(ha.offset(layout.str_len_offset as isize).cast::<u32>()) } as usize;
            let lb =
                unsafe { *(hb.offset(layout.str_len_offset as isize).cast::<u32>()) } as usize;
            if la != lb {
                return 0;
            }
            let sa = unsafe {
                core::slice::from_raw_parts(ha.offset(layout.str_data_offset as isize), la)
            };
            let sb = unsafe {
                core::slice::from_raw_parts(hb.offset(layout.str_data_offset as isize), lb)
            };
            return u8::from(sa == sb);
        }
    }
    unsafe { (svc.object.str_eq)(a, b) }
}

pub unsafe extern "C" fn jit_str_index_of(
    h_ptr: *const u8,
    h_len: u32,
    n_ptr: *const u8,
    n_len: u32,
) -> i64 {
    let nlen = n_len as usize;
    if nlen == 0 {
        return 0;
    }
    let hlen = h_len as usize;
    if nlen > hlen {
        return -1;
    }
    let haystack = unsafe { core::slice::from_raw_parts(h_ptr, hlen) };
    let needle = unsafe { core::slice::from_raw_parts(n_ptr, nlen) };
    if nlen == 1 {
        return memchr::memchr(needle[0], haystack).map_or(-1, |i| i as i64);
    }
    if hlen <= 256 && nlen <= 16 {
        let first = needle[0];
        let tail = &needle[1..];
        let limit = hlen - nlen + 1;
        let mut off = 0;
        while off < limit {
            let Some(rel) = memchr::memchr(first, &haystack[off..limit]) else {
                return -1;
            };
            let pos = off + rel;
            if &haystack[pos + 1..pos + nlen] == tail {
                return pos as i64;
            }
            off = pos + 1;
        }
        return -1;
    }
    memchr::memmem::find(haystack, needle).map_or(-1, |i| i as i64)
}

pub unsafe extern "C" fn jit_add_str<R: NativeEngineRuntime>(
    ctx: ThreadHandle,
    pa: *const AbiValue,
    pb: *const AbiValue,
    pdst: *mut AbiValue,
) -> u8 {
    let rt = unsafe { R::from_thread(ctx) };
    let a = unsafe { *pa };
    let b = unsafe { *pb };
    if a.tag != value_tag::STR || b.tag != value_tag::STR {
        return unsafe {
            report_internal(
                rt.services(),
                ctx,
                "jit_add_str: non-Str operand (translate-side tag guard broken)",
            )
        };
    }
    let st = unsafe { (rt.services().object.str_add)(ctx, rt.module(), a, b, 0, pdst) };
    status_to_jit_rc(st)
}

pub unsafe extern "C" fn jit_add_str_u64<R: NativeEngineRuntime>(
    ctx: ThreadHandle,
    pu64: *const AbiValue,
    pstr: *const AbiValue,
    pdst: *mut AbiValue,
    u64_first: u8,
) -> u8 {
    let rt = unsafe { R::from_thread(ctx) };
    let vu64 = unsafe { *pu64 };
    let vstr = unsafe { *pstr };
    if vu64.tag != value_tag::I64 || vstr.tag != value_tag::STR {
        return unsafe {
            report_internal(
                rt.services(),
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
    let st = unsafe { (rt.services().object.str_add)(ctx, rt.module(), lhs, rhs, flags, pdst) };
    status_to_jit_rc(st)
}

// ── Logical / Unary / Bitwise ────────────────────────────────────────────────

#[inline]
fn bool_reg(regs: &[AbiValue], idx: u32) -> Result<bool, String> {
    let val = reg_ref(regs, idx)?;
    val.as_bool()
        .ok_or_else(|| format!("expected bool in %{idx}"))
}

pub unsafe extern "C" fn jit_and<R: NativeEngineRuntime>(
    frame: *mut NativeFrame,
    ctx: ThreadHandle,
    dst: u32,
    a: u32,
    b: u32,
) -> u8 {
    unsafe {
        scalar_op::<R>(frame, ctx, dst, |regs| {
            Ok(AbiValue::from_bool(bool_reg(regs, a)? && bool_reg(regs, b)?))
        })
    }
}

pub unsafe extern "C" fn jit_or<R: NativeEngineRuntime>(
    frame: *mut NativeFrame,
    ctx: ThreadHandle,
    dst: u32,
    a: u32,
    b: u32,
) -> u8 {
    unsafe {
        scalar_op::<R>(frame, ctx, dst, |regs| {
            Ok(AbiValue::from_bool(bool_reg(regs, a)? || bool_reg(regs, b)?))
        })
    }
}

pub unsafe extern "C" fn jit_not<R: NativeEngineRuntime>(
    frame: *mut NativeFrame,
    ctx: ThreadHandle,
    dst: u32,
    src: u32,
) -> u8 {
    unsafe {
        scalar_op::<R>(frame, ctx, dst, |regs| {
            Ok(AbiValue::from_bool(!bool_reg(regs, src)?))
        })
    }
}

pub unsafe extern "C" fn jit_neg<R: NativeEngineRuntime>(
    frame: *mut NativeFrame,
    ctx: ThreadHandle,
    dst: u32,
    src: u32,
) -> u8 {
    unsafe {
        scalar_op::<R>(frame, ctx, dst, |regs| {
            scalar::neg_numeric(reg_ref(regs, src)?).map_err(|_| "Neg: expected numeric".to_owned())
        })
    }
}

pub unsafe extern "C" fn jit_bit_and<R: NativeEngineRuntime>(
    frame: *mut NativeFrame,
    ctx: ThreadHandle,
    dst: u32,
    a: u32,
    b: u32,
) -> u8 {
    unsafe {
        scalar_op::<R>(frame, ctx, dst, |regs| {
            scalar::bit_and(reg_ref(regs, a)?, reg_ref(regs, b)?)
                .map_err(|e| scalar_err_msg(e).to_owned())
        })
    }
}

pub unsafe extern "C" fn jit_bit_or<R: NativeEngineRuntime>(
    frame: *mut NativeFrame,
    ctx: ThreadHandle,
    dst: u32,
    a: u32,
    b: u32,
) -> u8 {
    unsafe {
        scalar_op::<R>(frame, ctx, dst, |regs| {
            scalar::bit_or(reg_ref(regs, a)?, reg_ref(regs, b)?)
                .map_err(|e| scalar_err_msg(e).to_owned())
        })
    }
}

pub unsafe extern "C" fn jit_bit_xor<R: NativeEngineRuntime>(
    frame: *mut NativeFrame,
    ctx: ThreadHandle,
    dst: u32,
    a: u32,
    b: u32,
) -> u8 {
    unsafe {
        scalar_op::<R>(frame, ctx, dst, |regs| {
            scalar::bit_xor(reg_ref(regs, a)?, reg_ref(regs, b)?)
                .map_err(|e| scalar_err_msg(e).to_owned())
        })
    }
}

pub unsafe extern "C" fn jit_bit_not<R: NativeEngineRuntime>(
    frame: *mut NativeFrame,
    ctx: ThreadHandle,
    dst: u32,
    src: u32,
) -> u8 {
    unsafe {
        scalar_op::<R>(frame, ctx, dst, |regs| {
            scalar::bit_not(reg_ref(regs, src)?).map_err(|_| "BitNot: expected integer".to_owned())
        })
    }
}

pub unsafe extern "C" fn jit_shl<R: NativeEngineRuntime>(
    frame: *mut NativeFrame,
    ctx: ThreadHandle,
    dst: u32,
    a: u32,
    b: u32,
) -> u8 {
    unsafe {
        scalar_op::<R>(frame, ctx, dst, |regs| {
            scalar::shl(reg_ref(regs, a)?, reg_ref(regs, b)?)
                .map_err(|e| scalar_err_msg(e).to_owned())
        })
    }
}

pub unsafe extern "C" fn jit_shr<R: NativeEngineRuntime>(
    frame: *mut NativeFrame,
    ctx: ThreadHandle,
    dst: u32,
    a: u32,
    b: u32,
) -> u8 {
    let rt = unsafe { R::from_thread(ctx) };
    let unsigned = unsafe { reg_is_u64(rt, ctx, a) };
    unsafe {
        scalar_op::<R>(frame, ctx, dst, |regs| {
            scalar::shr(reg_ref(regs, a)?, reg_ref(regs, b)?, unsigned)
                .map_err(|e| scalar_err_msg(e).to_owned())
        })
    }
}
