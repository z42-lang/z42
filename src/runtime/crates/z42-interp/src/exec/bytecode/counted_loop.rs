//! Batched inner-loop fast paths for counted primitive-array self-loops in `z42-interp`.
//!
//! Each helper is `#[inline(never)]` so `Program::execute_at` stays compact (critical for
//! V8 TurboFan compile time, RAM, and L1 I-cache on `wasm32`) while hoisting per-element
//! tag checks, array-generation/mode/bounds checks, and `br_table` dispatches out of the
//! inner loop across up to `max_iters` (<= `sp_rem`) consecutive iterations.

use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use z42_abi::types::{value_tag, AbiValue};
use z42_rs::engine::layout::VmLayout;
use z42_rs::engine::scalar::CmpOp;

use super::dispatch_helpers::write_int_wrapped;
use super::fast_mem::{reg_payload, reg_tag, write_reg_f64_bits, write_reg_i64};
use super::op::{
    decode_cmp_op, eval_cmp_i64_branchless, BcOp, FloatBinKind, CMP_UNSIGNED, CMP_WRAP_I32,
    CMP_YES_BACKEDGE, SELECT_MODE_ADD, SELECT_MODE_MASK,
};

/// Result of a batched counted-loop slice: `(iterations_completed, next_pc, exited)`.
pub(super) struct BatchOutcome {
    pub(super) iters: u32,
    pub(super) next_pc: usize,
    pub(super) exited: bool,
}

#[inline(always)]
pub(super) unsafe fn check_counted_tail(
    regs: *const AbiValue,
    tail: BcOp,
    expected_idx: u16,
    header_pc: usize,
    max_iters: u32,
    arr_len: usize,
) -> Option<(u16, i64, usize, usize, bool, u16)> {
    let BcOp::AddImmCmpJumpI64 {
        op_flags,
        idx,
        step,
        bound,
        yes_pc,
        no_pc,
    } = tail
    else {
        return None;
    };
    if idx != expected_idx
        || step != 1
        || usize::from(yes_pc) != header_pc
        || (op_flags & CMP_YES_BACKEDGE) == 0
        || (op_flags & CMP_UNSIGNED) != 0
        || decode_cmp_op(op_flags) != CmpOp::Lt
        || max_iters <= 1
    {
        return None;
    }
    if unsafe { reg_tag(regs, idx) } != value_tag::I64
        || unsafe { reg_tag(regs, bound) } != value_tag::I64
    {
        return None;
    }
    let cur = unsafe { reg_payload(regs, idx) } as i64;
    let bnd = unsafe { reg_payload(regs, bound) } as i64;
    if cur < 0 || bnd <= cur {
        return None;
    }
    let wrap_idx = (op_flags & CMP_WRAP_I32) != 0;
    let safe_max = if wrap_idx { i32::MAX as i64 } else { i64::MAX };
    let max_end = bnd
        .min(arr_len as i64)
        .min(safe_max)
        .min(cur.saturating_add(i64::from(max_iters)));
    if max_end <= cur {
        return None;
    }
    Some((bound, bnd, cur as usize, max_end as usize, wrap_idx, no_pc))
}

/// Batch `pc+0: ArrayGetI32AddI64`, `pc+1: AddImmCmpJumpI64` (e.g. `int_sum`, `foreach_sum`).
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn try_batch_array_i32_add_loop(
    layout: &VmLayout,
    regs: *mut AbiValue,
    code_base: *const BcOp,
    code_len: usize,
    pc: *const BcOp,
    wrap_i32: bool,
    acc: u16,
    arr: u16,
    idx: u16,
    max_iters: u32,
) -> Option<BatchOutcome> {
    let header_pc = unsafe { pc.offset_from_unsigned(code_base) };
    if header_pc + 2 > code_len || acc == idx || acc == arr || idx == arr {
        return None;
    }
    if unsafe { reg_tag(regs, acc) } != value_tag::I64
        || unsafe { reg_tag(regs, arr) } != value_tag::ARRAY
    {
        return None;
    }
    let (data, mode, size) = unsafe { super::fast_mem::guard_array_data(layout, reg_payload(regs, arr)) }?;
    if mode != layout.arr_mode_i32 {
        return None;
    }
    let tail = unsafe { *pc.add(1) };
    if !matches!(tail, BcOp::AddImmCmpJumpI64 { .. }) {
        return unsafe {
            super::counted_loop_ext::try_batch_array_i32_add_ext_loop(
                layout, regs, code_base, code_len, pc, wrap_i32, acc, arr, idx, max_iters,
            )
        };
    }
    let (bound, bnd, start, end, wrap_idx, no_pc) =
        unsafe { check_counted_tail(regs, tail, idx, header_pc, max_iters, (size >> 2) as usize) }?;
    if acc == bound || idx == bound {
        return None;
    }

    let base = data.cast::<AtomicU32>();
    let mut sum = unsafe { reg_payload(regs, acc) } as i64;
    let mut i = start;
    if wrap_i32 {
        let mut s32 = sum as i32;
        while i < end {
            let v = unsafe { (&*base.add(i)).load(Ordering::Relaxed) } as i32;
            s32 = s32.wrapping_add(v);
            i += 1;
        }
        sum = i64::from(s32);
    } else {
        while i < end {
            let v = unsafe { (&*base.add(i)).load(Ordering::Relaxed) } as i32;
            sum = sum.wrapping_add(i64::from(v));
            i += 1;
        }
    }
    unsafe {
        write_int_wrapped(regs, acc, wrap_i32, sum);
        write_int_wrapped(regs, idx, wrap_idx, i as i64);
    }
    let exited = (i as i64) >= bnd;
    Some(BatchOutcome {
        iters: (i - start) as u32,
        next_pc: if exited { usize::from(no_pc) } else { header_pc },
        exited,
    })
}

/// Batch `pc+0: ArrayGetI64Add`, `pc+1: AddImmCmpJumpI64` (e.g. `int_sum_wide`).
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn try_batch_array_i64_add_loop(
    layout: &VmLayout,
    regs: *mut AbiValue,
    code_base: *const BcOp,
    code_len: usize,
    pc: *const BcOp,
    wrap_i32: bool,
    acc: u16,
    arr: u16,
    idx: u16,
    max_iters: u32,
) -> Option<BatchOutcome> {
    let header_pc = unsafe { pc.offset_from_unsigned(code_base) };
    if header_pc + 2 > code_len || acc == idx || acc == arr || idx == arr {
        return None;
    }
    if unsafe { reg_tag(regs, acc) } != value_tag::I64
        || unsafe { reg_tag(regs, arr) } != value_tag::ARRAY
    {
        return None;
    }
    let (data, mode, size) = unsafe { super::fast_mem::guard_array_data(layout, reg_payload(regs, arr)) }?;
    if mode != layout.arr_mode_i64 {
        return None;
    }
    let tail = unsafe { *pc.add(1) };
    let (bound, bnd, start, end, wrap_idx, no_pc) =
        unsafe { check_counted_tail(regs, tail, idx, header_pc, max_iters, (size >> 3) as usize) }?;
    if acc == bound || idx == bound {
        return None;
    }

    let base = data.cast::<AtomicU64>();
    let mut sum = unsafe { reg_payload(regs, acc) } as i64;
    let mut i = start;
    while i < end {
        let v = unsafe { (&*base.add(i)).load(Ordering::Relaxed) } as i64;
        sum = sum.wrapping_add(v);
        i += 1;
    }
    unsafe {
        write_int_wrapped(regs, acc, wrap_i32, sum);
        write_int_wrapped(regs, idx, wrap_idx, i as i64);
    }
    let exited = (i as i64) >= bnd;
    Some(BatchOutcome {
        iters: (i - start) as u32,
        next_pc: if exited { usize::from(no_pc) } else { header_pc },
        exited,
    })
}

/// Batch 3–4 op counted `i32[]` loops starting at `ArrayGetI32 { dst: elem, arr, idx }`:
/// - `SelectOpI64 (ADD)` + `AddImmCmpJumpI64` (`positive_sum`, `positive_sum_sparse`)
/// - `MulI64(elem, elem)` + `AddI64(acc, sq)` + `AddImmCmpJumpI64` (`square_sum`)
/// - `BitAndImm(elem, imm)` + `AddI64` + `AddImmCmpJumpI64` (`odd_count`)
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn try_batch_array_i32_body_loop(
    layout: &VmLayout,
    regs: *mut AbiValue,
    code_base: *const BcOp,
    code_len: usize,
    pc: *const BcOp,
    elem: u16,
    arr: u16,
    idx: u16,
    max_iters: u32,
) -> Option<BatchOutcome> {
    let header_pc = unsafe { pc.offset_from_unsigned(code_base) };
    if header_pc + 3 > code_len || elem == idx || elem == arr || idx == arr {
        return None;
    }
    if unsafe { reg_tag(regs, arr) } != value_tag::ARRAY {
        return None;
    }
    let op1 = unsafe { *pc.add(1) };

    // Pattern A: ArrayGetI32(elem) + SelectOpI64(ADD, dst=acc, a=elem, b=elem) + AddImmCmpJumpI64
    if let BcOp::SelectOpI64 {
        op_flags,
        dst: acc,
        a,
        b,
        cmp_imm,
        val_imm: _,
    } = op1
    {
        if (op_flags & SELECT_MODE_MASK) == SELECT_MODE_ADD && a == elem && b == elem && acc != elem && acc != idx && acc != arr {
            if unsafe { reg_tag(regs, acc) } != value_tag::I64 {
                return None;
            }
            let (data, mode, size) =
                unsafe { super::fast_mem::guard_array_data(layout, reg_payload(regs, arr)) }?;
            if mode != layout.arr_mode_i32 {
                return None;
            }
            let tail = unsafe { *pc.add(2) };
            let (bound, bnd, start, end, wrap_idx, no_pc) = unsafe {
                check_counted_tail(regs, tail, idx, header_pc, max_iters, (size >> 2) as usize)
            }?;
            if acc == bound || elem == bound || idx == bound {
                return None;
            }
            let base = data.cast::<AtomicU32>();
            let mut sum = unsafe { reg_payload(regs, acc) } as i64;
            let cmp_rhs = i64::from(cmp_imm);
            let unsigned = (op_flags & CMP_UNSIGNED) != 0;
            let wrap_acc = (op_flags & CMP_WRAP_I32) != 0;
            let mut last_elem = 0i64;
            let mut i = start;
            while i < end {
                let v = i64::from(unsafe { (&*base.add(i)).load(Ordering::Relaxed) } as i32);
                last_elem = v;
                if eval_cmp_i64_branchless(op_flags, v, cmp_rhs, unsigned) {
                    sum = sum.wrapping_add(v);
                    if wrap_acc {
                        sum = i64::from(sum as i32);
                    }
                }
                i += 1;
            }
            unsafe {
                write_reg_i64(regs, elem, last_elem);
                write_int_wrapped(regs, acc, wrap_acc, sum);
                write_int_wrapped(regs, idx, wrap_idx, i as i64);
            }
            let exited = (i as i64) >= bnd;
            return Some(BatchOutcome {
                iters: (i - start) as u32,
                next_pc: if exited { usize::from(no_pc) } else { header_pc },
                exited,
            });
        }
    }

    // Pattern B: ArrayGetI32(elem) + MulI64(sq, elem, elem) + AddI64(acc, acc, sq) + AddImmCmpJumpI64
    if header_pc + 4 <= code_len {
        if let BcOp::MulI64 {
            wrap_i32: mul_wrap,
            dst: sq,
            a: ma,
            b: mb,
        } = op1
        {
            if ma == elem && mb == elem && sq != idx && sq != arr {
                if let BcOp::AddI64 {
                    wrap_i32: add_wrap,
                    dst: acc,
                    a: aa,
                    b: ab,
                } = unsafe { *pc.add(2) }
                {
                    let acc_ok = (aa == acc && ab == sq) || (ab == acc && aa == sq);
                    if acc_ok && acc != idx && acc != arr && acc != elem && acc != sq {
                        if unsafe { reg_tag(regs, acc) } != value_tag::I64 {
                            return None;
                        }
                        let (data, mode, size) =
                            unsafe { super::fast_mem::guard_array_data(layout, reg_payload(regs, arr)) }?;
                        if mode != layout.arr_mode_i32 {
                            return None;
                        }
                        let tail = unsafe { *pc.add(3) };
                        let (bound, bnd, start, end, wrap_idx, no_pc) = unsafe {
                            check_counted_tail(regs, tail, idx, header_pc, max_iters, (size >> 2) as usize)
                        }?;
                        if acc == bound || elem == bound || sq == bound || idx == bound {
                            return None;
                        }
                        let base = data.cast::<AtomicU32>();
                        let mut sum = unsafe { reg_payload(regs, acc) } as i64;
                        let mut last_v = 0i64;
                        let mut last_sq = 0i64;
                        let mut i = start;
                        while i < end {
                            let v = i64::from(unsafe { (&*base.add(i)).load(Ordering::Relaxed) } as i32);
                            let mut p = v.wrapping_mul(v);
                            if mul_wrap {
                                p = i64::from(p as i32);
                            }
                            sum = sum.wrapping_add(p);
                            if add_wrap {
                                sum = i64::from(sum as i32);
                            }
                            last_v = v;
                            last_sq = p;
                            i += 1;
                        }
                        unsafe {
                            write_reg_i64(regs, elem, last_v);
                            if sq != elem {
                                write_reg_i64(regs, sq, last_sq);
                            }
                            write_int_wrapped(regs, acc, add_wrap, sum);
                            write_int_wrapped(regs, idx, wrap_idx, i as i64);
                        }
                        let exited = (i as i64) >= bnd;
                        return Some(BatchOutcome {
                            iters: (i - start) as u32,
                            next_pc: if exited { usize::from(no_pc) } else { header_pc },
                            exited,
                        });
                    }
                }
            }
        }

        // Pattern C: ArrayGetI32(elem) + BitAndImm(bit, elem, imm) + AddI64 + AddImmCmpJumpI64
        if let BcOp::BitAndImm {
            wrap_i32: and_wrap,
            dst: bit,
            src,
            imm,
        } = op1
        {
            if src == elem && bit != idx && bit != arr {
                if let BcOp::AddI64 {
                    wrap_i32: add_wrap,
                    dst: acc,
                    a: aa,
                    b: ab,
                } = unsafe { *pc.add(2) }
                {
                    let acc_ok = (aa == acc && ab == bit) || (ab == acc && aa == bit);
                    if acc_ok && acc != idx && acc != arr && acc != elem && acc != bit {
                        if unsafe { reg_tag(regs, acc) } != value_tag::I64 {
                            return None;
                        }
                        let (data, mode, size) =
                            unsafe { super::fast_mem::guard_array_data(layout, reg_payload(regs, arr)) }?;
                        if mode != layout.arr_mode_i32 {
                            return None;
                        }
                        let tail = unsafe { *pc.add(3) };
                        let (bound, bnd, start, end, wrap_idx, no_pc) = unsafe {
                            check_counted_tail(regs, tail, idx, header_pc, max_iters, (size >> 2) as usize)
                        }?;
                        if acc == bound || elem == bound || bit == bound || idx == bound {
                            return None;
                        }
                        let base = data.cast::<AtomicU32>();
                        let mask = i64::from(imm);
                        let mut sum = unsafe { reg_payload(regs, acc) } as i64;
                        let mut last_v = 0i64;
                        let mut last_b = 0i64;
                        let mut i = start;
                        while i < end {
                            let v = i64::from(unsafe { (&*base.add(i)).load(Ordering::Relaxed) } as i32);
                            let mut b = v & mask;
                            if and_wrap {
                                b = i64::from(b as i32);
                            }
                            sum = sum.wrapping_add(b);
                            if add_wrap {
                                sum = i64::from(sum as i32);
                            }
                            last_v = v;
                            last_b = b;
                            i += 1;
                        }
                        unsafe {
                            write_reg_i64(regs, elem, last_v);
                            if bit != elem {
                                write_reg_i64(regs, bit, last_b);
                            }
                            write_int_wrapped(regs, acc, add_wrap, sum);
                            write_int_wrapped(regs, idx, wrap_idx, i as i64);
                        }
                        let exited = (i as i64) >= bnd;
                        return Some(BatchOutcome {
                            iters: (i - start) as u32,
                            next_pc: if exited { usize::from(no_pc) } else { header_pc },
                            exited,
                        });
                    }
                }
            }
        }
    }

    unsafe {
        super::counted_loop_ext::try_batch_array_i32_ext_loop(
            layout, regs, code_base, code_len, pc, elem, arr, idx, max_iters,
        )
    }
}

/// Batch `ArrayGetF64(elem) + BinF64(Mul, sq, elem, elem) + BinF64(Add, acc, acc, sq) + AddImmCmpJumpI64`.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn try_batch_array_f64_body_loop(
    layout: &VmLayout,
    regs: *mut AbiValue,
    code_base: *const BcOp,
    code_len: usize,
    pc: *const BcOp,
    elem: u16,
    arr: u16,
    idx: u16,
    max_iters: u32,
) -> Option<BatchOutcome> {
    let header_pc = unsafe { pc.offset_from_unsigned(code_base) };
    if header_pc + 4 > code_len || elem == idx || elem == arr || idx == arr {
        return None;
    }
    if unsafe { reg_tag(regs, arr) } != value_tag::ARRAY {
        return None;
    }
    let BcOp::BinF64 {
        kind: FloatBinKind::Mul,
        dst: sq,
        a: ma,
        b: mb,
    } = (unsafe { *pc.add(1) })
    else {
        return None;
    };
    if ma != elem || mb != elem || sq == idx || sq == arr {
        return None;
    }
    let BcOp::BinF64 {
        kind: FloatBinKind::Add,
        dst: acc,
        a: aa,
        b: ab,
    } = (unsafe { *pc.add(2) })
    else {
        return None;
    };
    let acc_ok = (aa == acc && ab == sq) || (ab == acc && aa == sq);
    if !acc_ok || acc == idx || acc == arr || acc == elem || acc == sq {
        return None;
    }
    if unsafe { reg_tag(regs, acc) } != value_tag::F64 {
        return None;
    }
    let (data, mode, size) = unsafe { super::fast_mem::guard_array_data(layout, reg_payload(regs, arr)) }?;
    if mode != layout.arr_mode_f64 {
        return None;
    }
    let tail = unsafe { *pc.add(3) };
    let (bound, bnd, start, end, wrap_idx, no_pc) =
        unsafe { check_counted_tail(regs, tail, idx, header_pc, max_iters, (size >> 3) as usize) }?;
    if acc == bound || elem == bound || sq == bound || idx == bound {
        return None;
    }
    let base = data.cast::<AtomicU64>();
    let mut sum = f64::from_bits(unsafe { reg_payload(regs, acc) });
    let mut last_v = 0.0f64;
    let mut last_sq = 0.0f64;
    let mut i = start;
    while i < end {
        let v = f64::from_bits(unsafe { (&*base.add(i)).load(Ordering::Relaxed) });
        let p = v * v;
        sum += p;
        last_v = v;
        last_sq = p;
        i += 1;
    }
    unsafe {
        write_reg_f64_bits(regs, elem, last_v.to_bits());
        if sq != elem {
            write_reg_f64_bits(regs, sq, last_sq.to_bits());
        }
        write_reg_f64_bits(regs, acc, sum.to_bits());
        write_int_wrapped(regs, idx, wrap_idx, i as i64);
    }
    let exited = (i as i64) >= bnd;
    Some(BatchOutcome {
        iters: (i - start) as u32,
        next_pc: if exited { usize::from(no_pc) } else { header_pc },
        exited,
    })
}
