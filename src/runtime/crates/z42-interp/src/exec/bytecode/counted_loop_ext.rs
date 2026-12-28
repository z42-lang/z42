//! Wave-2 batched inner-loop fast paths for counted array self-loops in `z42-interp`.
//!
//! Covers multi-array transforms (`prefix_sum`, `gather`), conditional recurrences
//! (`max_subarray`), masked bucket updates (`histogram`), linear scans (`linear_search`),
//! and monomorphic ref-array field reductions (`field_sum`), keeping `Program::execute_at`
//! compact via `#[inline(never)]`.

use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use z42_abi::types::{value_tag, AbiValue};
use z42_rs::engine::layout::VmLayout;

use super::counted_loop::{check_counted_tail, BatchOutcome};
use super::dispatch_helpers::write_int_wrapped;
use super::fast_mem::{reg_payload, reg_tag, write_reg_i64, write_reg_raw};
use super::op::{
    eval_cmp_i64_branchless, BcOp, ADD_FLAG_A_U64, ADD_FLAG_B_U64, ADD_FLAG_WRAP_I32,
    CMP_UNSIGNED, SELECT_MODE_IMM, SELECT_MODE_MASK, SELECT_MODE_REG,
};

/// Batch extended `ArrayGetI32AddI64` loops:
/// - `prefix_sum`: `ArrayGetI32AddI64` + `ArraySetI32` + `AddImmCmpJumpI64`
/// - `max_subarray`: `ArrayGetI32AddI64` + `SelectOpI64(IMM)` + `SelectOpI64(REG)` + `AddImmCmpJumpI64`
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn try_batch_array_i32_add_ext_loop(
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
    if header_pc + 3 > code_len || acc == idx || acc == arr || idx == arr {
        return None;
    }
    if unsafe { reg_tag(regs, acc) } != value_tag::I64
        || unsafe { reg_tag(regs, arr) } != value_tag::ARRAY
    {
        return None;
    }
    let op1 = unsafe { *pc.add(1) };

    // Pattern 1: ArrayGetI32AddI64 + ArraySetI32(out, idx, acc) + AddImmCmpJumpI64
    if let BcOp::ArraySetI32 {
        arr: out_arr,
        idx: set_idx,
        val: set_val,
    } = op1
    {
        if set_idx != idx || set_val != acc || out_arr == acc || out_arr == idx {
            return None;
        }
        if unsafe { reg_tag(regs, out_arr) } != value_tag::ARRAY {
            return None;
        }
        let (src_data, src_mode, src_size) =
            unsafe { super::fast_mem::guard_array_data(layout, reg_payload(regs, arr)) }?;
        let (dst_data, dst_mode, dst_size) =
            unsafe { super::fast_mem::guard_array_data(layout, reg_payload(regs, out_arr)) }?;
        if src_mode != layout.arr_mode_i32 || dst_mode != layout.arr_mode_i32 {
            return None;
        }
        let arr_len = ((src_size >> 2) as usize).min((dst_size >> 2) as usize);
        let tail = unsafe { *pc.add(2) };
        let (bound, bnd, start, end, wrap_idx, no_pc) =
            unsafe { check_counted_tail(regs, tail, idx, header_pc, max_iters, arr_len) }?;
        if acc == bound || idx == bound {
            return None;
        }
        let src_base = src_data.cast::<AtomicU32>();
        let dst_base = dst_data.cast::<AtomicU32>();
        let mut sum = unsafe { reg_payload(regs, acc) } as i64;
        let mut i = start;
        if wrap_i32 {
            let mut s32 = sum as i32;
            while i < end {
                let v = unsafe { (&*src_base.add(i)).load(Ordering::Relaxed) } as i32;
                s32 = s32.wrapping_add(v);
                unsafe { (&*dst_base.add(i)).store(s32 as u32, Ordering::Relaxed) };
                i += 1;
            }
            sum = i64::from(s32);
        } else {
            while i < end {
                let v = i64::from(unsafe { (&*src_base.add(i)).load(Ordering::Relaxed) } as i32);
                sum = sum.wrapping_add(v);
                unsafe { (&*dst_base.add(i)).store(sum as i32 as u32, Ordering::Relaxed) };
                i += 1;
            }
        }
        unsafe {
            write_int_wrapped(regs, acc, wrap_i32, sum);
            write_int_wrapped(regs, idx, wrap_idx, i as i64);
        }
        let exited = (i as i64) >= bnd;
        return Some(BatchOutcome {
            iters: (i - start) as u32,
            next_pc: if exited { usize::from(no_pc) } else { header_pc },
            exited,
        });
    }

    // Pattern 2: ArrayGetI32AddI64(cur) + SelectOpI64(IMM, cur) + SelectOpI64(REG, best) + AddImmCmpJumpI64
    if header_pc + 4 <= code_len {
        if let (
            BcOp::SelectOpI64 {
                op_flags: f1,
                dst: cur1,
                a: a1,
                cmp_imm: c1,
                val_imm: v1,
                ..
            },
            BcOp::SelectOpI64 {
                op_flags: f2,
                dst: best,
                a: a2,
                b: b2,
                val_imm: v2,
                ..
            },
        ) = (op1, unsafe { *pc.add(2) })
        {
            if (f1 & SELECT_MODE_MASK) == SELECT_MODE_IMM
                && (f2 & SELECT_MODE_MASK) == SELECT_MODE_REG
                && cur1 == acc
                && a1 == acc
                && (v2 as u16) == acc
                && best != acc
                && best != idx
                && best != arr
                && ((a2 == acc && b2 == best) || (a2 == best && b2 == acc))
            {
                if unsafe { reg_tag(regs, best) } != value_tag::I64 {
                    return None;
                }
                let (data, mode, size) =
                    unsafe { super::fast_mem::guard_array_data(layout, reg_payload(regs, arr)) }?;
                if mode != layout.arr_mode_i32 {
                    return None;
                }
                let tail_pc = match unsafe { *pc.add(3) } {
                    BcOp::Jump { target_pc } if header_pc + 5 <= code_len && target_pc as usize == header_pc + 4 => header_pc + 4,
                    _ => header_pc + 3,
                };
                let tail = unsafe { *code_base.add(tail_pc) };
                let (bound, bnd, start, end, wrap_idx, no_pc) = unsafe {
                    check_counted_tail(regs, tail, idx, header_pc, max_iters, (size >> 2) as usize)
                }?;
                if acc == bound || best == bound || idx == bound {
                    return None;
                }
                let base = data.cast::<AtomicU32>();
                let mut cur_v = unsafe { reg_payload(regs, acc) } as i64;
                let mut best_v = unsafe { reg_payload(regs, best) } as i64;
                let u1 = (f1 & CMP_UNSIGNED) != 0;
                let u2 = (f2 & CMP_UNSIGNED) != 0;
                let c1_i64 = i64::from(c1);
                let v1_i64 = i64::from(v1);
                let cur_is_lhs = a2 == acc;
                let mut i = start;
                while i < end {
                    let v = i64::from(unsafe { (&*base.add(i)).load(Ordering::Relaxed) } as i32);
                    cur_v = cur_v.wrapping_add(v);
                    if wrap_i32 {
                        cur_v = i64::from(cur_v as i32);
                    }
                    if eval_cmp_i64_branchless(f1, cur_v, c1_i64, u1) {
                        cur_v = v1_i64;
                    }
                    let (lhs2, rhs2) = if cur_is_lhs { (cur_v, best_v) } else { (best_v, cur_v) };
                    if eval_cmp_i64_branchless(f2, lhs2, rhs2, u2) {
                        best_v = cur_v;
                    }
                    i += 1;
                }
                unsafe {
                    write_int_wrapped(regs, acc, wrap_i32, cur_v);
                    write_reg_i64(regs, best, best_v);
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

    None
}

/// Batch extended `ArrayGetI32` loops:
/// - `gather`: `ArrayGetI32(k, order, i)` + `ArrayGetI32(v, vals, k)` + `ArraySetI32(out, i, v)` + `AddImmCmpJumpI64`
/// - `histogram`: `ArrayGetI32(v, src, i)` + `BitAndImm(bkt, v, mask)` + `ArrayGetI32(c, hist, bkt)` + `AddImm(n, c, imm)` + `ArraySetI32(hist, bkt, n)` + `AddImmCmpJumpI64`
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn try_batch_array_i32_ext_loop(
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
    let op1 = unsafe { *pc.add(1) };

    // Pattern 0 (max_subarray, unfused add): ArrayGetI32(elem) + AddI64(cur, cur, elem)
    //   + SelectOpI64(IMM, cur) + SelectOpI64(REG, best) + AddImmCmpJumpI64
    if header_pc + 5 <= code_len {
        if let (
            BcOp::AddI64 {
                wrap_i32,
                dst: cur,
                a: aa,
                b: ab,
            },
            BcOp::SelectOpI64 {
                op_flags: f1,
                dst: cur1,
                a: a1,
                cmp_imm: c1,
                val_imm: v1,
                ..
            },
            BcOp::SelectOpI64 {
                op_flags: f2,
                dst: best,
                a: a2,
                b: b2,
                val_imm: v2,
                ..
            },
        ) = (op1, unsafe { *pc.add(2) }, unsafe { *pc.add(3) })
        {
            let acc_ok = (aa == cur && ab == elem) || (ab == cur && aa == elem);
            if acc_ok
                && (f1 & SELECT_MODE_MASK) == SELECT_MODE_IMM
                && (f2 & SELECT_MODE_MASK) == SELECT_MODE_REG
                && cur1 == cur
                && a1 == cur
                && (v2 as u16) == cur
                && cur != idx
                && cur != arr
                && cur != elem
                && best != cur
                && best != idx
                && best != arr
                && best != elem
                && ((a2 == cur && b2 == best) || (a2 == best && b2 == cur))
            {
                if unsafe { reg_tag(regs, cur) } != value_tag::I64
                    || unsafe { reg_tag(regs, best) } != value_tag::I64
                {
                    return None;
                }
                let (data, mode, size) =
                    unsafe { super::fast_mem::guard_array_data(layout, reg_payload(regs, arr)) }?;
                if mode != layout.arr_mode_i32 {
                    return None;
                }
                let tail = unsafe { *pc.add(4) };
                let (bound, bnd, start, end, wrap_idx, no_pc) = unsafe {
                    check_counted_tail(regs, tail, idx, header_pc, max_iters, (size >> 2) as usize)
                }?;
                if cur == bound || best == bound || elem == bound || idx == bound {
                    return None;
                }
                let base = data.cast::<AtomicU32>();
                let mut cur_v = unsafe { reg_payload(regs, cur) } as i64;
                let mut best_v = unsafe { reg_payload(regs, best) } as i64;
                let mut last_v = 0i64;
                let u1 = (f1 & CMP_UNSIGNED) != 0;
                let u2 = (f2 & CMP_UNSIGNED) != 0;
                let c1_i64 = i64::from(c1);
                let v1_i64 = i64::from(v1);
                let cur_is_lhs = a2 == cur;
                let mut i = start;
                while i < end {
                    let v = i64::from(unsafe { (&*base.add(i)).load(Ordering::Relaxed) } as i32);
                    last_v = v;
                    cur_v = cur_v.wrapping_add(v);
                    if wrap_i32 {
                        cur_v = i64::from(cur_v as i32);
                    }
                    if eval_cmp_i64_branchless(f1, cur_v, c1_i64, u1) {
                        cur_v = v1_i64;
                    }
                    let (lhs2, rhs2) = if cur_is_lhs { (cur_v, best_v) } else { (best_v, cur_v) };
                    if eval_cmp_i64_branchless(f2, lhs2, rhs2, u2) {
                        best_v = cur_v;
                    }
                    i += 1;
                }
                unsafe {
                    write_reg_i64(regs, elem, last_v);
                    write_int_wrapped(regs, cur, wrap_i32, cur_v);
                    write_reg_i64(regs, best, best_v);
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

    // Pattern 1 (gather): ArrayGetI32(k, order, i) + ArrayGetI32(v, vals, k) + ArraySetI32(out, i, v) + AddImmCmpJumpI64
    if let (
        BcOp::ArrayGetI32 {
            dst: val_reg,
            arr: val_arr,
            idx: k2,
        },
        BcOp::ArraySetI32 {
            arr: out_arr,
            idx: i2,
            val: v2,
        },
    ) = (op1, unsafe { *pc.add(2) })
    {
        if k2 == elem
            && i2 == idx
            && v2 == val_reg
            && val_reg != idx
            && val_reg != arr
            && val_reg != val_arr
            && val_reg != out_arr
            && elem != val_arr
            && elem != out_arr
            && idx != val_arr
            && idx != out_arr
        {
            if unsafe { reg_tag(regs, val_arr) } != value_tag::ARRAY
                || unsafe { reg_tag(regs, out_arr) } != value_tag::ARRAY
            {
                return None;
            }
            let (ord_data, ord_mode, ord_size) =
                unsafe { super::fast_mem::guard_array_data(layout, reg_payload(regs, arr)) }?;
            let (val_data, val_mode, val_size) =
                unsafe { super::fast_mem::guard_array_data(layout, reg_payload(regs, val_arr)) }?;
            let (out_data, out_mode, out_size) =
                unsafe { super::fast_mem::guard_array_data(layout, reg_payload(regs, out_arr)) }?;
            if ord_mode != layout.arr_mode_i32
                || val_mode != layout.arr_mode_i32
                || out_mode != layout.arr_mode_i32
            {
                return None;
            }
            let loop_len = ((ord_size >> 2) as usize).min((out_size >> 2) as usize);
            let val_len = (val_size >> 2) as usize;
            let tail = unsafe { *pc.add(3) };
            let (bound, bnd, start, end, wrap_idx, no_pc) =
                unsafe { check_counted_tail(regs, tail, idx, header_pc, max_iters, loop_len) }?;
            if elem == bound || val_reg == bound || idx == bound {
                return None;
            }
            let ord_base = ord_data.cast::<AtomicU32>();
            let val_base = val_data.cast::<AtomicU32>();
            let out_base = out_data.cast::<AtomicU32>();
            let mut last_k = 0i64;
            let mut last_v = 0i64;
            let mut i = start;
            while i < end {
                let k = unsafe { (&*ord_base.add(i)).load(Ordering::Relaxed) } as i32;
                if k < 0 || (k as usize) >= val_len {
                    break;
                }
                let v = unsafe { (&*val_base.add(k as usize)).load(Ordering::Relaxed) };
                unsafe { (&*out_base.add(i)).store(v, Ordering::Relaxed) };
                last_k = i64::from(k);
                last_v = i64::from(v as i32);
                i += 1;
            }
            if i == start {
                return None;
            }
            unsafe {
                write_reg_i64(regs, elem, last_k);
                if val_reg != elem {
                    write_reg_i64(regs, val_reg, last_v);
                }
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

    // Pattern 2a (histogram, fused add): ArrayGetI32(v) + BitAndImm(bkt, v, mask)
    //   + ArrayGetI32AddI64(next, delta_reg, hist, bkt) + ArraySetI32(hist, bkt, next) + AddImmCmpJumpI64
    if header_pc + 5 <= code_len {
        if let (
            BcOp::BitAndImm {
                dst: bkt,
                src: v2,
                imm: mask,
                ..
            },
            BcOp::ArrayGetI32AddI64 {
                wrap_i32: wrap_add,
                dst: next,
                acc: delta_reg,
                arr: hist_arr,
                idx: bkt2,
            },
            BcOp::ArraySetI32 {
                arr: hist_arr2,
                idx: bkt3,
                val: next2,
            },
        ) = (op1, unsafe { *pc.add(2) }, unsafe { *pc.add(3) })
        {
            if v2 == elem
                && mask >= 0
                && bkt2 == bkt
                && bkt3 == bkt
                && next2 == next
                && hist_arr2 == hist_arr
                && bkt != idx
                && bkt != arr
                && bkt != hist_arr
                && bkt != delta_reg
                && next != idx
                && next != arr
                && next != hist_arr
                && next != delta_reg
                && elem != hist_arr
                && elem != delta_reg
                && idx != hist_arr
                && idx != delta_reg
            {
                if unsafe { reg_tag(regs, hist_arr) } != value_tag::ARRAY
                    || unsafe { reg_tag(regs, delta_reg) } != value_tag::I64
                {
                    return None;
                }
                let (src_data, src_mode, src_size) =
                    unsafe { super::fast_mem::guard_array_data(layout, reg_payload(regs, arr)) }?;
                let (hist_data, hist_mode, hist_size) = unsafe {
                    super::fast_mem::guard_array_data(layout, reg_payload(regs, hist_arr))
                }?;
                if src_mode != layout.arr_mode_i32 || hist_mode != layout.arr_mode_i32 {
                    return None;
                }
                if (mask as usize) >= ((hist_size >> 2) as usize) {
                    return None;
                }
                let tail = unsafe { *pc.add(4) };
                let (bound, bnd, start, end, wrap_idx, no_pc) = unsafe {
                    check_counted_tail(
                        regs,
                        tail,
                        idx,
                        header_pc,
                        max_iters,
                        (src_size >> 2) as usize,
                    )
                }?;
                if elem == bound || bkt == bound || next == bound || idx == bound {
                    return None;
                }
                let src_base = src_data.cast::<AtomicU32>();
                let hist_base = hist_data.cast::<AtomicU32>();
                let delta = unsafe { reg_payload(regs, delta_reg) } as i64 as i32;
                let mut last_v = 0i64;
                let mut last_bkt = 0i64;
                let mut last_next = 0i64;
                let mut i = start;
                while i < end {
                    let v = unsafe { (&*src_base.add(i)).load(Ordering::Relaxed) } as i32;
                    let b = (v & mask) as usize;
                    let c = unsafe { (&*hist_base.add(b)).load(Ordering::Relaxed) } as i32;
                    let n = c.wrapping_add(delta);
                    unsafe { (&*hist_base.add(b)).store(n as u32, Ordering::Relaxed) };
                    last_v = i64::from(v);
                    last_bkt = b as i64;
                    last_next = i64::from(n);
                    i += 1;
                }
                unsafe {
                    write_reg_i64(regs, elem, last_v);
                    if bkt != elem {
                        write_reg_i64(regs, bkt, last_bkt);
                    }
                    write_int_wrapped(regs, next, wrap_add, last_next);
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

    // Pattern 2b (histogram): ArrayGetI32(v) + BitAndImm(bkt, v, mask) + ArrayGetI32(cur, hist, bkt)
    //                        + AddImm(next, cur, imm) + ArraySetI32(hist, bkt, next) + AddImmCmpJumpI64
    if header_pc + 6 <= code_len {
        if let (
            BcOp::BitAndImm {
                dst: bkt,
                src: v2,
                imm: mask,
                ..
            },
            BcOp::ArrayGetI32 {
                dst: cur,
                arr: hist_arr,
                idx: bkt2,
            },
            BcOp::AddImm {
                add_flags,
                dst: next,
                src: cur2,
                imm: delta,
            },
            BcOp::ArraySetI32 {
                arr: hist_arr2,
                idx: bkt3,
                val: next2,
            },
        ) = (
            op1,
            unsafe { *pc.add(2) },
            unsafe { *pc.add(3) },
            unsafe { *pc.add(4) },
        ) {
            let unsigned_add = (add_flags & (ADD_FLAG_A_U64 | ADD_FLAG_B_U64)) != 0;
            if v2 == elem
                && mask >= 0
                && !unsigned_add
                && bkt2 == bkt
                && bkt3 == bkt
                && cur2 == cur
                && next2 == next
                && hist_arr2 == hist_arr
                && bkt != idx
                && bkt != arr
                && bkt != hist_arr
                && cur != idx
                && cur != arr
                && cur != hist_arr
                && next != idx
                && next != arr
                && next != hist_arr
                && elem != hist_arr
                && idx != hist_arr
            {
                if unsafe { reg_tag(regs, hist_arr) } != value_tag::ARRAY {
                    return None;
                }
                let (src_data, src_mode, src_size) =
                    unsafe { super::fast_mem::guard_array_data(layout, reg_payload(regs, arr)) }?;
                let (hist_data, hist_mode, hist_size) = unsafe {
                    super::fast_mem::guard_array_data(layout, reg_payload(regs, hist_arr))
                }?;
                if src_mode != layout.arr_mode_i32 || hist_mode != layout.arr_mode_i32 {
                    return None;
                }
                let hist_len = (hist_size >> 2) as usize;
                if (mask as usize) >= hist_len {
                    return None;
                }
                let tail = unsafe { *pc.add(5) };
                let (bound, bnd, start, end, wrap_idx, no_pc) = unsafe {
                    check_counted_tail(
                        regs,
                        tail,
                        idx,
                        header_pc,
                        max_iters,
                        (src_size >> 2) as usize,
                    )
                }?;
                if elem == bound || bkt == bound || cur == bound || next == bound || idx == bound {
                    return None;
                }
                let src_base = src_data.cast::<AtomicU32>();
                let hist_base = hist_data.cast::<AtomicU32>();
                let wrap_add = (add_flags & ADD_FLAG_WRAP_I32) != 0;
                let mut last_v = 0i64;
                let mut last_bkt = 0i64;
                let mut last_cur = 0i64;
                let mut last_next = 0i64;
                let mut i = start;
                while i < end {
                    let v = unsafe { (&*src_base.add(i)).load(Ordering::Relaxed) } as i32;
                    let b = (v & mask) as usize;
                    let c = unsafe { (&*hist_base.add(b)).load(Ordering::Relaxed) } as i32;
                    let n = c.wrapping_add(delta);
                    unsafe { (&*hist_base.add(b)).store(n as u32, Ordering::Relaxed) };
                    last_v = i64::from(v);
                    last_bkt = b as i64;
                    last_cur = i64::from(c);
                    last_next = i64::from(n);
                    i += 1;
                }
                unsafe {
                    write_reg_i64(regs, elem, last_v);
                    if bkt != elem {
                        write_reg_i64(regs, bkt, last_bkt);
                    }
                    if cur != elem && cur != bkt {
                        write_reg_i64(regs, cur, last_cur);
                    }
                    write_int_wrapped(regs, next, wrap_add, last_next);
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

    None
}

/// Batch `pc+0: ArrayGetI32CmpJump`, `pc+1: AddImmCmpJumpI64` (e.g. `linear_search`).
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn try_batch_array_i32_cmp_loop(
    layout: &VmLayout,
    regs: *mut AbiValue,
    code_base: *const BcOp,
    code_len: usize,
    pc: *const BcOp,
    cmp_flags: u8,
    arr: u16,
    idx: u16,
    other: u16,
    yes_pc: u16,
    no_pc: u16,
    max_iters: u32,
) -> Option<BatchOutcome> {
    let header_pc = unsafe { pc.offset_from_unsigned(code_base) };
    if header_pc + 2 > code_len || idx == arr || other == idx {
        return None;
    }
    let (continue_on_true, cmp_exit_pc) = if usize::from(yes_pc) == header_pc + 1 {
        (true, usize::from(no_pc))
    } else if usize::from(no_pc) == header_pc + 1 {
        (false, usize::from(yes_pc))
    } else {
        return None;
    };
    if unsafe { reg_tag(regs, other) } != value_tag::I64
        || unsafe { reg_tag(regs, arr) } != value_tag::ARRAY
    {
        return None;
    }
    let (data, mode, size) =
        unsafe { super::fast_mem::guard_array_data(layout, reg_payload(regs, arr)) }?;
    if mode != layout.arr_mode_i32 {
        return None;
    }
    let tail = unsafe { *pc.add(1) };
    let (bound, bnd, start, end, wrap_idx, tail_no_pc) =
        unsafe { check_counted_tail(regs, tail, idx, header_pc, max_iters, (size >> 2) as usize) }?;
    if idx == bound {
        return None;
    }
    let base = data.cast::<AtomicU32>();
    let other_v = unsafe { reg_payload(regs, other) } as i64;
    let mut i = start;
    while i < end {
        let v = i64::from(unsafe { (&*base.add(i)).load(Ordering::Relaxed) } as i32);
        let c = eval_cmp_i64_branchless(cmp_flags, v, other_v, false);
        if c != continue_on_true {
            if i == start {
                return None;
            }
            unsafe { write_int_wrapped(regs, idx, wrap_idx, i as i64) };
            return Some(BatchOutcome {
                iters: (i - start) as u32,
                next_pc: cmp_exit_pc,
                exited: true,
            });
        }
        i += 1;
    }
    unsafe { write_int_wrapped(regs, idx, wrap_idx, i as i64) };
    let exited = (i as i64) >= bnd;
    Some(BatchOutcome {
        iters: (i - start) as u32,
        next_pc: if exited { usize::from(tail_no_pc) } else { header_pc },
        exited,
    })
}

/// Batch `pc+0: ArrayGetRef(obj, arr, idx)`, `pc+1: FieldGetAdd(acc, acc, obj, ic)`,
/// `pc+2: AddImmCmpJumpI64` (e.g. `field_sum`).
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn try_batch_ref_array_field_add_loop(
    layout: &VmLayout,
    regs: *mut AbiValue,
    code_base: *const BcOp,
    code_len: usize,
    pc: *const BcOp,
    obj_dst: u16,
    arr: u16,
    idx: u16,
    max_iters: u32,
) -> Option<BatchOutcome> {
    let header_pc = unsafe { pc.offset_from_unsigned(code_base) };
    if header_pc + 3 > code_len || obj_dst == idx || obj_dst == arr || idx == arr {
        return None;
    }
    let BcOp::FieldGetAdd {
        wrap_i32,
        dst: acc,
        acc: acc_in,
        obj,
        ic_ptr,
    } = (unsafe { *pc.add(1) })
    else {
        return None;
    };
    if acc != acc_in
        || obj != obj_dst
        || ic_ptr.is_null()
        || acc == idx
        || acc == arr
        || acc == obj_dst
    {
        return None;
    }
    if unsafe { reg_tag(regs, acc) } != value_tag::I64
        || unsafe { reg_tag(regs, arr) } != value_tag::ARRAY
    {
        return None;
    }
    let w0 = unsafe { (&*ic_ptr.cast::<AtomicU64>()).load(Ordering::Relaxed) };
    let tid0 = (w0 >> 32) as u32;
    if tid0 == layout.unresolved_token {
        return None;
    }
    let kind = (w0 & 0xFF) as u8;
    let is_i32 = kind == layout.field_tag_i32;
    let is_i64 = kind == layout.field_tag_i64 || kind == layout.field_tag_u64;
    if !is_i32 && !is_i64 {
        return None;
    }
    let field_off = layout.obj_fields_offset as isize
        + (((w0 >> layout.field_loc_offset_shift) & 0xFFFF) as isize);

    let (data, mode, size) =
        unsafe { super::fast_mem::guard_array_data(layout, reg_payload(regs, arr)) }?;
    if mode != layout.arr_mode_ref {
        return None;
    }
    let tail = unsafe { *pc.add(2) };
    let (bound, bnd, start, end, wrap_idx, no_pc) =
        unsafe { check_counted_tail(regs, tail, idx, header_pc, max_iters, (size >> 3) as usize) }?;
    if acc == bound || obj_dst == bound || idx == bound {
        return None;
    }

    let base = data.cast::<AtomicU64>();
    let kind_mask = layout.ref_word_kind_mask;
    let kind_to_tag = layout.kind_to_value_tag_ptr;
    let addr_mask = layout.obj_handle_addr_mask;
    let td_off = layout.obj_type_desc_offset as isize;
    let tid_off = layout.obj_type_id_offset as isize;
    let mut sum = unsafe { reg_payload(regs, acc) } as i64;
    let mut last_payload = 0u64;
    let mut i = start;
    while i < end {
        let raw = unsafe { (&*base.add(i)).load(Ordering::Acquire) };
        let rk = (raw & kind_mask) as usize;
        let tag = unsafe { *kind_to_tag.add(rk) };
        if tag != value_tag::OBJECT {
            break;
        }
        let payload = raw & !kind_mask;
        let hdr = (payload & addr_mask) as *const u8;
        let td = unsafe { *(hdr.offset(td_off).cast::<*const u8>()) };
        let tid = unsafe { *(td.offset(tid_off).cast::<u32>()) };
        if tid != tid0 {
            break;
        }
        let cell = unsafe { hdr.offset(field_off) };
        let v = if is_i32 {
            i64::from(unsafe { (&*cell.cast::<AtomicU32>()).load(Ordering::Relaxed) } as i32)
        } else {
            (unsafe { (&*cell.cast::<AtomicU64>()).load(Ordering::Relaxed) }) as i64
        };
        sum = sum.wrapping_add(v);
        if wrap_i32 {
            sum = i64::from(sum as i32);
        }
        last_payload = payload;
        i += 1;
    }
    if i == start {
        return None;
    }
    unsafe {
        write_reg_raw(regs, obj_dst, value_tag::OBJECT, last_payload);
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

/// Batch a counted sliding-window sum loop (`i >= window` steady state):
/// `pc+0: CmpImmJumpI64(idx, win, Ge, yes=pc+1, no=pc+4)`
/// `pc+1: SubImm(imw, idx, win)`
/// `pc+2: ArrayGetI32(old, src, imw)`
/// `pc+3: SubI64(acc, acc, old)`
/// `pc+4: ArrayGetI32AddI64(acc, acc, src, idx)`
/// `pc+5: ArraySetI32(out, idx, acc)`
/// `pc+6: AddImmCmpJumpI64(idx, 1, bound, yes=pc+0, no=exit)`
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn try_batch_sliding_sum_loop(
    layout: &VmLayout,
    regs: *mut AbiValue,
    code_base: *const BcOp,
    code_len: usize,
    pc: *const BcOp,
    cmp_flags: u8,
    idx: u16,
    win_imm: i16,
    yes_pc: u32,
    no_pc: u32,
    max_iters: u32,
) -> Option<BatchOutcome> {
    let header_pc = unsafe { pc.offset_from_unsigned(code_base) };
    if header_pc + 7 > code_len
        || win_imm <= 0
        || (cmp_flags & CMP_UNSIGNED) != 0
        || super::op::decode_cmp_op(cmp_flags) != z42_rs::engine::scalar::CmpOp::Ge
        || yes_pc as usize != header_pc + 1
        || no_pc as usize != header_pc + 4
    {
        return None;
    }
    let (
        BcOp::SubImm {
            dst: imw,
            src: idx1,
            imm: sub_imm,
            ..
        },
        BcOp::ArrayGetI32 {
            dst: old_reg,
            arr: src_arr,
            idx: imw2,
        },
        BcOp::SubI64 {
            wrap_i32: sub_wrap,
            dst: acc1,
            a: acc1_a,
            b: old_reg2,
        },
        BcOp::ArrayGetI32AddI64 {
            wrap_i32: add_wrap,
            dst: acc2,
            acc: acc2_in,
            arr: src_arr2,
            idx: idx2,
        },
        BcOp::ArraySetI32 {
            arr: out_arr,
            idx: idx3,
            val: acc3,
        },
    ) = (
        unsafe { *pc.add(1) },
        unsafe { *pc.add(2) },
        unsafe { *pc.add(3) },
        unsafe { *pc.add(4) },
        unsafe { *pc.add(5) },
    )
    else {
        return None;
    };
    let win = i32::from(win_imm);
    if idx1 != idx || idx2 != idx || idx3 != idx || sub_imm != win || imw2 != imw
        || old_reg2 != old_reg || acc1 != acc1_a || acc2 != acc1 || acc2_in != acc1
        || acc3 != acc1 || src_arr2 != src_arr || sub_wrap != add_wrap
        || acc1 == idx || acc1 == src_arr || acc1 == out_arr || acc1 == imw || acc1 == old_reg
        || imw == idx || imw == src_arr || imw == out_arr
        || old_reg == idx || old_reg == src_arr || old_reg == out_arr
        || idx == src_arr || idx == out_arr
    {
        return None;
    }
    if unsafe { reg_tag(regs, acc1) } != value_tag::I64
        || unsafe { reg_tag(regs, src_arr) } != value_tag::ARRAY
        || unsafe { reg_tag(regs, out_arr) } != value_tag::ARRAY
    {
        return None;
    }
    let (src_data, src_mode, src_size) =
        unsafe { super::fast_mem::guard_array_data(layout, reg_payload(regs, src_arr)) }?;
    let (dst_data, dst_mode, dst_size) =
        unsafe { super::fast_mem::guard_array_data(layout, reg_payload(regs, out_arr)) }?;
    if src_mode != layout.arr_mode_i32 || dst_mode != layout.arr_mode_i32 {
        return None;
    }
    let arr_len = ((src_size >> 2) as usize).min((dst_size >> 2) as usize);
    let tail = unsafe { *pc.add(6) };
    let (bound, bnd, start, end, wrap_idx, tail_no_pc) =
        unsafe { check_counted_tail(regs, tail, idx, header_pc, max_iters, arr_len) }?;
    let w = win as usize;
    if start < w || acc1 == bound || imw == bound || old_reg == bound || idx == bound {
        return None;
    }
    let src_base = src_data.cast::<AtomicU32>();
    let dst_base = dst_data.cast::<AtomicU32>();
    let mut sum = unsafe { reg_payload(regs, acc1) } as i64;
    let mut last_imw = 0i64;
    let mut last_old = 0i64;
    let mut i = start;
    if add_wrap {
        let mut s32 = sum as i32;
        while i < end {
            let old = unsafe { (&*src_base.add(i - w)).load(Ordering::Relaxed) } as i32;
            let cur = unsafe { (&*src_base.add(i)).load(Ordering::Relaxed) } as i32;
            s32 = s32.wrapping_sub(old).wrapping_add(cur);
            unsafe { (&*dst_base.add(i)).store(s32 as u32, Ordering::Relaxed) };
            last_imw = (i - w) as i64;
            last_old = i64::from(old);
            i += 1;
        }
        sum = i64::from(s32);
    } else {
        while i < end {
            let old = i64::from(unsafe { (&*src_base.add(i - w)).load(Ordering::Relaxed) } as i32);
            let cur = i64::from(unsafe { (&*src_base.add(i)).load(Ordering::Relaxed) } as i32);
            sum = sum.wrapping_sub(old).wrapping_add(cur);
            unsafe { (&*dst_base.add(i)).store(sum as i32 as u32, Ordering::Relaxed) };
            last_imw = (i - w) as i64;
            last_old = old;
            i += 1;
        }
    }
    unsafe {
        write_reg_i64(regs, imw, last_imw);
        if old_reg != imw {
            write_reg_i64(regs, old_reg, last_old);
        }
        write_int_wrapped(regs, acc1, add_wrap, sum);
        write_int_wrapped(regs, idx, wrap_idx, i as i64);
    }
    let exited = (i as i64) >= bnd;
    Some(BatchOutcome {
        iters: (i - start) as u32,
        next_pc: if exited { usize::from(tail_no_pc) } else { header_pc },
        exited,
    })
}
