//! Batched inner-loop fast paths for monomorphic `CallFastSlot` loops (`list.Add` / `list[i]`)
//! in `z42-interp`.
//!
//! Hoists receiver type-id, backing-array pointer, and length/capacity checks out of tight
//! counted `Call` + `AddImmCmpJumpI64` self-loops while delegating resize/OOB iterations
//! to the normal `exec_call_bc` path.

use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use z42_abi::types::{type_tag, value_tag, AbiValue};
use z42_rs::engine::append::{GuardedAppend, MONO_EMPTY};
use z42_rs::engine::index_get::GuardedIndexGet;
use z42_rs::engine::layout::VmLayout;

use super::counted_loop::{check_counted_tail, BatchOutcome};
use super::dispatch_helpers::write_int_wrapped;
use super::fast_mem::{guard_array_data, reg_payload, reg_tag, write_reg_raw};
use super::op::{
    BcOp, CallFastSlot, CALL_FAST_APPEND, CALL_FAST_CONVERT_MASK, CALL_FAST_HAS_ADD,
    CALL_FAST_HAS_ARRAY_ARG, CALL_FAST_INDEX_GET, CALL_FAST_WRAP_I32,
};

/// Batch `pc+0: BcOp::Call { dst, site, .. }`, `pc+1: BcOp::AddImmCmpJumpI64 { yes_pc == pc+0 }`
/// when `site` has a warmed monomorphic `CALL_FAST_APPEND` or `CALL_FAST_INDEX_GET` cache.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn try_batch_call_fast_loop(
    layout: &VmLayout,
    call_fasts: &[CallFastSlot],
    regs: *mut AbiValue,
    code_base: *const BcOp,
    code_len: usize,
    pc: *const BcOp,
    dst: u16,
    site: u16,
    max_iters: u32,
) -> Option<BatchOutcome> {
    let header_pc = unsafe { pc.offset_from_unsigned(code_base) };
    if header_pc + 2 > code_len || max_iters <= 1 {
        return None;
    }
    let cf = call_fasts.get(usize::from(site))?;
    let mono = cf.mono.load(Ordering::Acquire);
    if mono == MONO_EMPTY || mono == 0 {
        return None;
    }
    let ready = unsafe { (*cf.ready_ptr.load(Ordering::Relaxed)).load(Ordering::Relaxed) };
    let epoch = unsafe { (*cf.epoch_ptr.load(Ordering::Relaxed)).load(Ordering::Relaxed) };
    if ready == 0
        || ready != epoch
        || unsafe { (*cf.amb_ptr.load(Ordering::Relaxed)).load(Ordering::Relaxed) }
    {
        return None;
    }

    let tail = unsafe { *pc.add(1) };
    let BcOp::AddImmCmpJumpI64 { idx, .. } = tail else {
        return None;
    };
    let flags = cf.tail_flags;
    let kind = cf.kind.load(Ordering::Relaxed);
    let obj = unsafe { *regs.add(usize::from(cf.recv)) };

    match kind {
        CALL_FAST_APPEND if flags == 0 => unsafe {
            try_batch_append(
                layout, regs, header_pc, tail, idx, dst, cf.recv, cf.arg1, mono, obj, max_iters,
            )
        },
        CALL_FAST_APPEND if flags == CALL_FAST_HAS_ARRAY_ARG => unsafe {
            try_batch_append_from_array(
                layout,
                regs,
                header_pc,
                tail,
                idx,
                dst,
                cf.recv,
                cf.arg1,
                cf.tail_dst,
                mono,
                obj,
                max_iters,
            )
        },
        CALL_FAST_INDEX_GET if (flags & CALL_FAST_HAS_ADD) != 0 => unsafe {
            try_batch_index_get_add(
                layout,
                regs,
                header_pc,
                tail,
                idx,
                dst,
                cf.tail_dst,
                cf.recv,
                cf.arg1,
                flags,
                mono,
                obj,
                max_iters,
            )
        },
        _ => None,
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn try_batch_append(
    layout: &VmLayout,
    regs: *mut AbiValue,
    header_pc: usize,
    tail: BcOp,
    idx: u16,
    dst: u16,
    recv: u16,
    arg1: u16,
    mono: u64,
    obj: AbiValue,
    max_iters: u32,
) -> Option<BatchOutcome> {
    if recv == idx || dst == idx || dst == recv || dst == arg1 {
        return None;
    }
    let (count_cell, count_u32, limit_u32, arr_handle) =
        unsafe { GuardedAppend::try_resolve_backing(layout, mono, obj) }?;
    let (data, mode, size) = unsafe { guard_array_data(layout, arr_handle) }?;
    let is_i32 = mode == layout.arr_mode_i32;
    let is_i64 = mode == layout.arr_mode_i64;
    if !is_i32 && !is_i64 {
        return None;
    }
    let arr_cap = if is_i32 { (size >> 2) as usize } else { (size >> 3) as usize };
    let count = count_u32 as usize;
    let limit = (limit_u32 as usize).min(arr_cap);
    if count >= limit {
        return None;
    }
    let avail = limit - count;
    let budget = max_iters.min(avail.min(u32::MAX as usize) as u32);
    if budget == 0 {
        return None;
    }
    let (bound, bnd, start, end, wrap_idx, no_pc) =
        unsafe { check_counted_tail(regs, tail, idx, header_pc, budget, i64::MAX as usize) }?;
    if dst == bound || recv == bound {
        return None;
    }
    let arg_is_idx = arg1 == idx;
    if !arg_is_idx && unsafe { reg_tag(regs, arg1) } != value_tag::I64 {
        return None;
    }
    let const_val = if arg_is_idx {
        0i64
    } else {
        (unsafe { reg_payload(regs, arg1) }) as i64
    };
    let n = end - start;
    if is_i32 {
        let base = data.cast::<AtomicU32>();
        if arg_is_idx {
            let mut k = 0usize;
            while k < n {
                let v = (start + k) as i64 as i32 as u32;
                unsafe { (&*base.add(count + k)).store(v, Ordering::Relaxed) };
                k += 1;
            }
        } else {
            let v = const_val as i32 as u32;
            let mut k = 0usize;
            while k < n {
                unsafe { (&*base.add(count + k)).store(v, Ordering::Relaxed) };
                k += 1;
            }
        }
    } else {
        let base = data.cast::<AtomicU64>();
        if arg_is_idx {
            let mut k = 0usize;
            while k < n {
                let v = (start + k) as u64;
                unsafe { (&*base.add(count + k)).store(v, Ordering::Relaxed) };
                k += 1;
            }
        } else {
            let v = const_val as u64;
            let mut k = 0usize;
            while k < n {
                unsafe { (&*base.add(count + k)).store(v, Ordering::Relaxed) };
                k += 1;
            }
        }
    }
    unsafe {
        (&*count_cell).store(count_u32.wrapping_add(n as u32), Ordering::Relaxed);
        write_reg_raw(regs, dst, value_tag::NULL, 0);
        write_int_wrapped(regs, idx, wrap_idx, end as i64);
    }
    let exited = (end as i64) >= bnd;
    Some(BatchOutcome {
        iters: n as u32,
        next_pc: if exited { usize::from(no_pc) } else { header_pc },
        exited,
    })
}

#[allow(clippy::too_many_arguments)]
unsafe fn try_batch_append_from_array(
    layout: &VmLayout,
    regs: *mut AbiValue,
    header_pc: usize,
    tail: BcOp,
    idx: u16,
    dst: u16,
    recv: u16,
    src_arr: u16,
    arr_idx: u16,
    mono: u64,
    obj: AbiValue,
    max_iters: u32,
) -> Option<BatchOutcome> {
    if arr_idx != idx || recv == idx || src_arr == idx || dst == idx || dst == recv || dst == src_arr
    {
        return None;
    }
    if unsafe { reg_tag(regs, src_arr) } != value_tag::ARRAY {
        return None;
    }
    let (src_data, src_mode, src_size) =
        unsafe { guard_array_data(layout, reg_payload(regs, src_arr)) }?;
    if src_mode != layout.arr_mode_i32 {
        return None;
    }
    let (count_cell, count_u32, limit_u32, dst_handle) =
        unsafe { GuardedAppend::try_resolve_backing(layout, mono, obj) }?;
    let (dst_data, dst_mode, dst_size) = unsafe { guard_array_data(layout, dst_handle) }?;
    if dst_mode != layout.arr_mode_i32 {
        return None;
    }
    let count = count_u32 as usize;
    let limit = (limit_u32 as usize).min((dst_size >> 2) as usize);
    if count >= limit {
        return None;
    }
    let avail = limit - count;
    let budget = max_iters.min(avail.min(u32::MAX as usize) as u32);
    if budget == 0 {
        return None;
    }
    let (bound, bnd, start, end, wrap_idx, no_pc) =
        unsafe { check_counted_tail(regs, tail, idx, header_pc, budget, (src_size >> 2) as usize) }?;
    if dst == bound || recv == bound || src_arr == bound {
        return None;
    }
    let src_base = src_data.cast::<AtomicU32>();
    let dst_base = dst_data.cast::<AtomicU32>();
    let n = end - start;
    let mut k = 0usize;
    while k < n {
        let v = unsafe { (&*src_base.add(start + k)).load(Ordering::Relaxed) };
        unsafe { (&*dst_base.add(count + k)).store(v, Ordering::Relaxed) };
        k += 1;
    }
    unsafe {
        (&*count_cell).store(count_u32.wrapping_add(n as u32), Ordering::Relaxed);
        write_reg_raw(regs, dst, value_tag::NULL, 0);
        write_int_wrapped(regs, idx, wrap_idx, end as i64);
    }
    let exited = (end as i64) >= bnd;
    Some(BatchOutcome {
        iters: n as u32,
        next_pc: if exited { usize::from(no_pc) } else { header_pc },
        exited,
    })
}

#[allow(clippy::too_many_arguments)]
unsafe fn try_batch_index_get_add(
    layout: &VmLayout,
    regs: *mut AbiValue,
    header_pc: usize,
    tail: BcOp,
    idx: u16,
    acc: u16,
    tail_dst: u16,
    recv: u16,
    arg1: u16,
    flags: u8,
    mono: u64,
    obj: AbiValue,
    max_iters: u32,
) -> Option<BatchOutcome> {
    if acc != tail_dst || arg1 != idx || acc == idx || acc == recv || recv == idx {
        return None;
    }
    if unsafe { reg_tag(regs, acc) } != value_tag::I64 {
        return None;
    }
    let (arr_handle, count_u32) =
        unsafe { GuardedIndexGet::try_resolve_backing(layout, mono, obj) }?;
    let (data, mode, size) = unsafe { guard_array_data(layout, arr_handle) }?;
    let is_i32 = mode == layout.arr_mode_i32;
    let is_i64 = mode == layout.arr_mode_i64;
    if !is_i32 && !is_i64 {
        return None;
    }
    let arr_len = if is_i32 { (size >> 2) as usize } else { (size >> 3) as usize };
    let effective_len = (count_u32 as usize).min(arr_len);
    let (bound, bnd, start, end, wrap_idx, no_pc) =
        unsafe { check_counted_tail(regs, tail, idx, header_pc, max_iters, effective_len) }?;
    if acc == bound || recv == bound {
        return None;
    }
    let wrap_add = (flags & CALL_FAST_WRAP_I32) != 0;
    let conv_i32 = (flags & CALL_FAST_CONVERT_MASK) == type_tag::I32;
    let mut sum = unsafe { reg_payload(regs, acc) } as i64;
    let mut i = start;
    if is_i32 {
        let base = data.cast::<AtomicU32>();
        if wrap_add {
            let mut s32 = sum as i32;
            while i < end {
                let v = unsafe { (&*base.add(i)).load(Ordering::Relaxed) } as i32;
                s32 = s32.wrapping_add(v);
                i += 1;
            }
            sum = i64::from(s32);
        } else {
            while i < end {
                let v = i64::from(unsafe { (&*base.add(i)).load(Ordering::Relaxed) } as i32);
                sum = sum.wrapping_add(v);
                i += 1;
            }
        }
    } else {
        let base = data.cast::<AtomicU64>();
        if wrap_add {
            let mut s32 = sum as i32;
            while i < end {
                let v = unsafe { (&*base.add(i)).load(Ordering::Relaxed) } as i32;
                s32 = s32.wrapping_add(v);
                i += 1;
            }
            sum = i64::from(s32);
        } else if conv_i32 {
            while i < end {
                let v = i64::from(unsafe { (&*base.add(i)).load(Ordering::Relaxed) } as i32);
                sum = sum.wrapping_add(v);
                i += 1;
            }
        } else {
            while i < end {
                let v = unsafe { (&*base.add(i)).load(Ordering::Relaxed) } as i64;
                sum = sum.wrapping_add(v);
                i += 1;
            }
        }
    }
    unsafe {
        write_int_wrapped(regs, acc, wrap_add, sum);
        write_int_wrapped(regs, idx, wrap_idx, i as i64);
    }
    let exited = (i as i64) >= bnd;
    Some(BatchOutcome {
        iters: (i - start) as u32,
        next_pc: if exited { usize::from(no_pc) } else { header_pc },
        exited,
    })
}
