//! Wave-3 batched inner-loop fast paths for `z42-interp` pure-interpreter mode.
//!
//! Covers binary search (`binary_search`), sliding-window sums (`sliding_sum`),
//! insertion-sort inner shifts (`insertion_sort`), and Euclidean GCD loops (`gcd_sum`),
//! keeping `Program::execute_at` compact via `#[inline(never)]` and adding zero new
//! hot-path hooks on general-purpose branch/arithmetic opcodes.

use core::sync::atomic::{AtomicU32, Ordering};

use z42_abi::types::{value_tag, AbiValue};
use z42_rs::engine::layout::VmLayout;
use z42_rs::engine::scalar::CmpOp;

use super::counted_loop::{check_counted_tail, BatchOutcome};
use super::dispatch_helpers::write_int_wrapped;
use super::fast_mem::{reg_payload, reg_tag, write_reg_i64};
use super::op::{
    decode_cmp_op, eval_cmp_i64_branchless, BcOp, BinKind, CMP_UNSIGNED, CMP_WRAP_I32,
    CMP_YES_BACKEDGE, SELECT_MODE_MASK, SELECT_MODE_REG,
};

/// Batch a counted sliding-window sum loop entered at `pc+0: ArrayGetI32AddI64`:
/// `pc-4: CmpImmJumpI64(idx, win, Ge, yes=pc-3, no=pc+0)`
/// `pc-3: SubImm(imw, idx, win)`
/// `pc-2: ArrayGetI32(old, src, imw)`
/// `pc-1: SubI64(acc, acc, old)`
/// `pc+0: ArrayGetI32AddI64(acc, acc, src, idx)`
/// `pc+1: ArraySetI32(out, idx, acc)`
/// `pc+2: AddImmCmpJumpI64(idx, 1, bound, yes=pc-4, no=exit)`
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn try_batch_sliding_sum_from_add(
    layout: &VmLayout,
    regs: *mut AbiValue,
    code_base: *const BcOp,
    code_len: usize,
    pc: *const BcOp,
    wrap_i32: bool,
    acc: u16,
    src_arr: u16,
    idx: u16,
    max_iters: u32,
) -> Option<BatchOutcome> {
    let add_pc = unsafe { pc.offset_from_unsigned(code_base) };
    if add_pc < 4 || add_pc + 3 > code_len || acc == idx || acc == src_arr || idx == src_arr {
        return None;
    }
    let header_pc = add_pc - 4;
    let (
        BcOp::CmpImmJumpI64 {
            op_flags: cmp_flags,
            src: cmp_idx,
            imm: win_imm,
            yes_pc: cmp_yes,
            no_pc: cmp_no,
        },
        BcOp::SubImm {
            dst: imw,
            src: sub_idx,
            imm: sub_imm,
            ..
        },
        BcOp::ArrayGetI32 {
            dst: old_reg,
            arr: old_arr,
            idx: old_idx,
        },
        BcOp::SubI64 {
            wrap_i32: sub_wrap,
            dst: sub_dst,
            a: sub_a,
            b: sub_b,
        },
        BcOp::ArraySetI32 {
            arr: out_arr,
            idx: set_idx,
            val: set_val,
        },
    ) = (
        unsafe { *code_base.add(header_pc) },
        unsafe { *code_base.add(header_pc + 1) },
        unsafe { *code_base.add(header_pc + 2) },
        unsafe { *code_base.add(header_pc + 3) },
        unsafe { *pc.add(1) },
    )
    else {
        return None;
    };
    let win = i32::from(win_imm);
    if win_imm <= 0
        || (cmp_flags & CMP_UNSIGNED) != 0
        || decode_cmp_op(cmp_flags) != CmpOp::Ge
        || cmp_yes as usize != header_pc + 1
        || cmp_no as usize != add_pc
        || cmp_idx != idx
        || sub_idx != idx
        || sub_imm != win
        || old_arr != src_arr
        || old_idx != imw
        || sub_wrap != wrap_i32
        || sub_dst != acc
        || sub_a != acc
        || sub_b != old_reg
        || set_idx != idx
        || set_val != acc
        || out_arr == acc
        || out_arr == idx
        || imw == idx
        || imw == src_arr
        || imw == out_arr
        || imw == acc
        || old_reg == idx
        || old_reg == src_arr
        || old_reg == out_arr
        || old_reg == acc
    {
        return None;
    }
    if unsafe { reg_tag(regs, acc) } != value_tag::I64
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
    let tail = unsafe { *pc.add(2) };
    let (bound, bnd, start, end, wrap_idx, tail_no_pc) =
        unsafe { check_counted_tail(regs, tail, idx, header_pc, max_iters, arr_len) }?;
    let w = win as usize;
    if start < w || acc == bound || imw == bound || old_reg == bound || idx == bound {
        return None;
    }

    // Current iteration `start` already ran `total -= values[start - w]` at pc-3..pc-1.
    // Finish `start` first (`+= values[start]; output[start] = total`), then run steady state.
    let src_base = src_data.cast::<AtomicU32>();
    let dst_base = dst_data.cast::<AtomicU32>();
    let mut sum = unsafe { reg_payload(regs, acc) } as i64;
    let mut i = start;
    if wrap_i32 {
        let mut s32 = sum as i32;
        let first = unsafe { (&*src_base.add(i)).load(Ordering::Relaxed) } as i32;
        s32 = s32.wrapping_add(first);
        unsafe { (&*dst_base.add(i)).store(s32 as u32, Ordering::Relaxed) };
        i += 1;
        let mut last_imw = (start - w) as i64;
        let mut last_old = unsafe { reg_payload(regs, old_reg) } as i64;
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
        unsafe {
            write_reg_i64(regs, imw, last_imw);
            if old_reg != imw {
                write_reg_i64(regs, old_reg, last_old);
            }
        }
    } else {
        let first = i64::from(unsafe { (&*src_base.add(i)).load(Ordering::Relaxed) } as i32);
        sum = sum.wrapping_add(first);
        unsafe { (&*dst_base.add(i)).store(sum as i32 as u32, Ordering::Relaxed) };
        i += 1;
        let mut last_imw = (start - w) as i64;
        let mut last_old = unsafe { reg_payload(regs, old_reg) } as i64;
        while i < end {
            let old = i64::from(unsafe { (&*src_base.add(i - w)).load(Ordering::Relaxed) } as i32);
            let cur = i64::from(unsafe { (&*src_base.add(i)).load(Ordering::Relaxed) } as i32);
            sum = sum.wrapping_sub(old).wrapping_add(cur);
            unsafe { (&*dst_base.add(i)).store(sum as i32 as u32, Ordering::Relaxed) };
            last_imw = (i - w) as i64;
            last_old = old;
            i += 1;
        }
        unsafe {
            write_reg_i64(regs, imw, last_imw);
            if old_reg != imw {
                write_reg_i64(regs, old_reg, last_old);
            }
        }
    }
    unsafe {
        write_int_wrapped(regs, acc, wrap_i32, sum);
        write_int_wrapped(regs, idx, wrap_idx, i as i64);
    }
    let exited = (i as i64) >= bnd;
    Some(BatchOutcome {
        iters: (i - start) as u32,
        next_pc: if exited { usize::from(tail_no_pc) } else { header_pc },
        exited,
    })
}

/// Batch a binary-search inner loop entered at `pc+0: ArrayGetI32(val, arr, mid)`:
/// `pc-3: SubI64(d, hi, lo)`
/// `pc-2: DivPow2I64(shift=1, half, d)`
/// `pc-1: AddI64(mid, lo, half)`
/// `pc+0: ArrayGetI32(val, arr, mid)`
/// `pc+1: AddImm(mid1, mid, 1)`
/// `pc+2: SelectOpI64(REG, lo, val, target, val_imm=mid1)`
/// `pc+3: SelectOpI64(REG, hi, val, target, val_imm=mid)`
/// `pc+4: CmpJumpI64(Lt, lo, hi, yes=pc-3, no=exit)`
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn try_batch_binary_search_loop(
    layout: &VmLayout,
    regs: *mut AbiValue,
    code_base: *const BcOp,
    code_len: usize,
    pc: *const BcOp,
    val_reg: u16,
    arr: u16,
    mid_reg: u16,
    max_iters: u32,
) -> Option<BatchOutcome> {
    let get_pc = unsafe { pc.offset_from_unsigned(code_base) };
    if get_pc < 3 || get_pc + 5 > code_len || max_iters <= 1 {
        return None;
    }
    let header_pc = get_pc - 3;
    let (
        BcOp::SubI64 {
            wrap_i32: sub_wrap,
            dst: diff_reg,
            a: hi_reg,
            b: lo_reg,
        },
        BcOp::DivPow2I64 {
            shift: 1,
            wrap_i32: div_wrap,
            dst: half_reg,
            src: diff_reg2,
        },
        BcOp::AddI64 {
            wrap_i32: add_wrap,
            dst: mid_reg2,
            a: add_a,
            b: add_b,
        },
        BcOp::AddImm {
            dst: mid1_reg,
            src: mid_reg3,
            imm: 1,
            ..
        },
        BcOp::SelectOpI64 {
            op_flags: f1,
            dst: s1_dst,
            a: s1_a,
            b: s1_b,
            val_imm: s1_val,
            ..
        },
        BcOp::SelectOpI64 {
            op_flags: f2,
            dst: s2_dst,
            a: s2_a,
            b: s2_b,
            val_imm: s2_val,
            ..
        },
        BcOp::CmpJumpI64 {
            op_flags: cmp_flags,
            a: cmp_a,
            b: cmp_b,
            yes_pc,
            no_pc,
        },
    ) = (
        unsafe { *code_base.add(header_pc) },
        unsafe { *code_base.add(header_pc + 1) },
        unsafe { *code_base.add(header_pc + 2) },
        unsafe { *pc.add(1) },
        unsafe { *pc.add(2) },
        unsafe { *pc.add(3) },
        unsafe { *pc.add(4) },
    )
    else {
        return None;
    };
    let add_ok = (add_a == lo_reg && add_b == half_reg) || (add_a == half_reg && add_b == lo_reg);
    if !add_ok
        || diff_reg2 != diff_reg
        || mid_reg2 != mid_reg
        || mid_reg3 != mid_reg
        || (f1 & SELECT_MODE_MASK) != SELECT_MODE_REG
        || (f2 & SELECT_MODE_MASK) != SELECT_MODE_REG
        || s1_dst != lo_reg
        || s2_dst != hi_reg
        || s1_a != val_reg
        || s2_a != val_reg
        || s1_b != s2_b
        || (s1_val as u16) != mid1_reg
        || (s2_val as u16) != mid_reg
        || decode_cmp_op(f1) != CmpOp::Lt
        || decode_cmp_op(f2) != CmpOp::Ge
        || (f1 & CMP_UNSIGNED) != 0
        || (f2 & CMP_UNSIGNED) != 0
        || (cmp_flags & CMP_UNSIGNED) != 0
        || decode_cmp_op(cmp_flags) != CmpOp::Lt
        || cmp_a != lo_reg
        || cmp_b != hi_reg
        || yes_pc as usize != header_pc
    {
        return None;
    }
    let target_reg = s1_b;
    if lo_reg == hi_reg
        || lo_reg == target_reg
        || hi_reg == target_reg
        || lo_reg == arr
        || hi_reg == arr
        || mid_reg == lo_reg
        || mid_reg == hi_reg
        || mid_reg == target_reg
        || mid_reg == arr
        || mid1_reg == lo_reg
        || mid1_reg == hi_reg
        || mid1_reg == target_reg
        || mid1_reg == arr
        || val_reg == lo_reg
        || val_reg == hi_reg
        || val_reg == target_reg
        || val_reg == arr
    {
        return None;
    }
    if unsafe { reg_tag(regs, lo_reg) } != value_tag::I64
        || unsafe { reg_tag(regs, hi_reg) } != value_tag::I64
        || unsafe { reg_tag(regs, target_reg) } != value_tag::I64
        || unsafe { reg_tag(regs, arr) } != value_tag::ARRAY
    {
        return None;
    }
    let (data, mode, size) =
        unsafe { super::fast_mem::guard_array_data(layout, reg_payload(regs, arr)) }?;
    if mode != layout.arr_mode_i32 {
        return None;
    }
    let arr_len = (size >> 2) as i64;
    let mut lo = unsafe { reg_payload(regs, lo_reg) } as i64;
    let mut hi = unsafe { reg_payload(regs, hi_reg) } as i64;
    if lo < 0 || hi > arr_len || lo >= hi {
        return None;
    }
    let target = unsafe { reg_payload(regs, target_reg) } as i64;
    let base = data.cast::<AtomicU32>();
    let mut iters = 0u32;
    let mut last_diff = 0i64;
    let mut last_half = 0i64;
    let mut last_mid = 0i64;
    let mut last_mid1 = 0i64;
    let mut last_val = 0i64;
    while lo < hi && iters < max_iters {
        let diff = hi - lo;
        let half = diff >> 1;
        let mid = lo + half;
        let v = i64::from(unsafe { (&*base.add(mid as usize)).load(Ordering::Relaxed) } as i32);
        let mid1 = mid + 1;
        last_diff = diff;
        last_half = half;
        last_mid = mid;
        last_mid1 = mid1;
        last_val = v;
        if v < target {
            lo = mid1;
        } else {
            hi = mid;
        }
        iters += 1;
    }
    if iters == 0 {
        return None;
    }
    unsafe {
        write_int_wrapped(regs, diff_reg, sub_wrap, last_diff);
        write_int_wrapped(regs, half_reg, div_wrap, last_half);
        write_int_wrapped(regs, mid_reg, add_wrap, last_mid);
        write_reg_i64(regs, val_reg, last_val);
        write_reg_i64(regs, mid1_reg, last_mid1);
        write_reg_i64(regs, lo_reg, lo);
        write_reg_i64(regs, hi_reg, hi);
    }
    let exited = lo >= hi;
    Some(BatchOutcome {
        iters,
        next_pc: if exited { no_pc as usize } else { header_pc },
        exited,
    })
}

/// Batch an insertion-sort inner shift loop entered at `pc+0: ArrayGetI32(prev, arr, jm1)`:
/// `pc-1: SubImm(jm1, j, 1)`
/// `pc+0: ArrayGetI32(prev, arr, jm1)`
/// `pc+1: CmpJumpI64(op, prev, key, yes=pc+2, no=exit)`
/// `pc+2: ArraySetI32(arr, j, prev)`
/// `pc+3: Copy(j, jm1)`
/// `pc+4: CmpImmJumpI64(Gt, j, 0, yes=pc-1, no=exit)`
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn try_batch_insertion_shift_loop(
    layout: &VmLayout,
    regs: *mut AbiValue,
    code_base: *const BcOp,
    code_len: usize,
    pc: *const BcOp,
    prev_reg: u16,
    arr: u16,
    jm1_reg: u16,
    max_iters: u32,
) -> Option<BatchOutcome> {
    let get_pc = unsafe { pc.offset_from_unsigned(code_base) };
    if get_pc < 1 || get_pc + 5 > code_len || max_iters <= 1 {
        return None;
    }
    let header_pc = get_pc - 1;
    let (
        BcOp::SubImm {
            dst: jm1_dst,
            src: j_reg,
            imm: 1,
            ..
        },
        BcOp::CmpJumpI64 {
            op_flags: cmp_flags,
            a: cmp_a,
            b: cmp_b,
            yes_pc: cmp_yes,
            no_pc: cmp_no,
        },
        BcOp::ArraySetI32 {
            arr: set_arr,
            idx: set_idx,
            val: set_val,
        },
        BcOp::Copy {
            dst: copy_dst,
            src: copy_src,
        },
        BcOp::CmpImmJumpI64 {
            op_flags: tail_flags,
            src: tail_src,
            imm: 0,
            yes_pc: tail_yes,
            no_pc: tail_no,
        },
    ) = (
        unsafe { *code_base.add(header_pc) },
        unsafe { *pc.add(1) },
        unsafe { *pc.add(2) },
        unsafe { *pc.add(3) },
        unsafe { *pc.add(4) },
    )
    else {
        return None;
    };
    let (key_reg, prev_is_lhs) = if cmp_a == prev_reg {
        (cmp_b, true)
    } else if cmp_b == prev_reg {
        (cmp_a, false)
    } else {
        return None;
    };
    if jm1_dst != jm1_reg
        || cmp_yes as usize != get_pc + 2
        || set_arr != arr
        || set_idx != j_reg
        || set_val != prev_reg
        || copy_dst != j_reg
        || copy_src != jm1_reg
        || tail_src != j_reg
        || (tail_flags & CMP_UNSIGNED) != 0
        || decode_cmp_op(tail_flags) != CmpOp::Gt
        || tail_yes as usize != header_pc
        || j_reg == arr
        || j_reg == key_reg
        || j_reg == prev_reg
        || j_reg == jm1_reg
        || jm1_reg == arr
        || jm1_reg == key_reg
        || prev_reg == arr
        || prev_reg == key_reg
    {
        return None;
    }
    if unsafe { reg_tag(regs, j_reg) } != value_tag::I64
        || unsafe { reg_tag(regs, key_reg) } != value_tag::I64
        || unsafe { reg_tag(regs, arr) } != value_tag::ARRAY
    {
        return None;
    }
    let (data, mode, size) =
        unsafe { super::fast_mem::guard_array_data(layout, reg_payload(regs, arr)) }?;
    if mode != layout.arr_mode_i32 {
        return None;
    }
    let arr_len = (size >> 2) as i64;
    let start_j = unsafe { reg_payload(regs, j_reg) } as i64;
    if start_j <= 0 || start_j >= arr_len {
        return None;
    }
    let key = unsafe { reg_payload(regs, key_reg) } as i64;
    let cmp_unsigned = (cmp_flags & CMP_UNSIGNED) != 0;
    let base = data.cast::<AtomicU32>();
    let mut j = start_j;
    let mut iters = 0u32;
    let mut last_prev = 0i64;
    let mut exited_via_cmp = false;
    while j > 0 && iters < max_iters {
        let jm1 = j - 1;
        let prev_u32 = unsafe { (&*base.add(jm1 as usize)).load(Ordering::Relaxed) };
        let prev = i64::from(prev_u32 as i32);
        last_prev = prev;
        let (lhs, rhs) = if prev_is_lhs { (prev, key) } else { (key, prev) };
        if !eval_cmp_i64_branchless(cmp_flags, lhs, rhs, cmp_unsigned) {
            exited_via_cmp = true;
            break;
        }
        unsafe { (&*base.add(j as usize)).store(prev_u32, Ordering::Relaxed) };
        j = jm1;
        iters += 1;
    }
    if iters == 0 {
        return None;
    }
    unsafe {
        write_reg_i64(regs, jm1_reg, if exited_via_cmp { j - 1 } else { j });
        write_reg_i64(regs, prev_reg, last_prev);
        write_reg_i64(regs, j_reg, j);
    }
    let (next_pc, exited) = if exited_via_cmp {
        (cmp_no as usize, true)
    } else if j <= 0 {
        (tail_no as usize, true)
    } else {
        (header_pc, false)
    };
    Some(BatchOutcome {
        iters,
        next_pc,
        exited,
    })
}

/// Batch a Euclidean GCD loop entered at `pc+0: BinI64 { kind: Rem, dst: r, a, b }`:
/// `pc+0: BinI64 { kind: Rem, wrap_i32, dst: r, a, b }`
/// `pc+1: Copy { dst: a, src: b }`
/// `pc+2: Copy { dst: b, src: r }`
/// `pc+3: CmpImmJumpI64 { Ne, src: b, imm: 0, yes=pc+0, no=exit }`
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn try_batch_gcd_rem_loop(
    regs: *mut AbiValue,
    code_base: *const BcOp,
    code_len: usize,
    pc: *const BcOp,
    wrap_i32: bool,
    rem_reg: u16,
    a_reg: u16,
    b_reg: u16,
    max_iters: u32,
) -> Option<BatchOutcome> {
    let header_pc = unsafe { pc.offset_from_unsigned(code_base) };
    if header_pc + 4 > code_len
        || max_iters <= 1
        || a_reg == b_reg
        || rem_reg == a_reg
        || rem_reg == b_reg
    {
        return None;
    }
    let (
        BcOp::Copy { dst: c1_dst, src: c1_src },
        BcOp::Copy { dst: c2_dst, src: c2_src },
        BcOp::CmpImmJumpI64 {
            op_flags,
            src: cmp_src,
            imm: 0,
            yes_pc,
            no_pc,
        },
    ) = (
        unsafe { *pc.add(1) },
        unsafe { *pc.add(2) },
        unsafe { *pc.add(3) },
    )
    else {
        return None;
    };
    if c1_dst != a_reg
        || c1_src != b_reg
        || c2_dst != b_reg
        || c2_src != rem_reg
        || cmp_src != b_reg
        || (op_flags & CMP_UNSIGNED) != 0
        || decode_cmp_op(op_flags) != CmpOp::Ne
        || yes_pc as usize != header_pc
    {
        return None;
    }
    if unsafe { reg_tag(regs, a_reg) } != value_tag::I64
        || unsafe { reg_tag(regs, b_reg) } != value_tag::I64
    {
        return None;
    }
    let mut a = unsafe { reg_payload(regs, a_reg) } as i64;
    let mut b = unsafe { reg_payload(regs, b_reg) } as i64;
    if b == 0 {
        return None;
    }
    let mut iters = 0u32;
    let mut last_r = 0i64;
    if wrap_i32 {
        let mut a32 = a as i32;
        let mut b32 = b as i32;
        while b32 != 0 && iters < max_iters {
            if a32 == i32::MIN && b32 == -1 {
                if iters == 0 {
                    return None;
                }
                break;
            }
            let r32 = a32 % b32;
            a32 = b32;
            b32 = r32;
            last_r = i64::from(r32);
            iters += 1;
        }
        a = i64::from(a32);
        b = i64::from(b32);
    } else {
        while b != 0 && iters < max_iters {
            if a == i64::MIN && b == -1 {
                if iters == 0 {
                    return None;
                }
                break;
            }
            let r = a % b;
            a = b;
            b = r;
            last_r = r;
            iters += 1;
        }
    }
    if iters == 0 {
        return None;
    }
    unsafe {
        write_int_wrapped(regs, rem_reg, wrap_i32, last_r);
        write_int_wrapped(regs, a_reg, wrap_i32, a);
        write_int_wrapped(regs, b_reg, wrap_i32, b);
    }
    let exited = b == 0;
    Some(BatchOutcome {
        iters,
        next_pc: if exited { no_pc as usize } else { header_pc },
        exited,
    })
}

/// Keep unused-import lints clean without altering signatures.
const _: u8 = CMP_WRAP_I32 | CMP_YES_BACKEDGE | (BinKind::Rem as u8);
