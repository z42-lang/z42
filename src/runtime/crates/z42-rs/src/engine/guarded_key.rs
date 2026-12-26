//! Shared tag-guarded linear key-lookup recognition and IC resolution over flat
//! [`crate::engine::ir::IrFunction`] and [`crate::engine::layout::VmLayout`].
//!
//! Recognizes 2-arg (`this`, `key: Str`) methods of the form:
//! - optional leading tag guard: `if (this.tag != K) throw ...;`
//! - `int n = this.count;`
//! - optional large-object branch: `if (n > M) { ... }` (sets `max_linear = M`)
//! - `string[] keys = this.keys; for (int i = 0; i < n; i++) { if (keys[i] == key) return this.items[i]; }`
//!
//! Used by `z42-jit` so methods such as `JsonValue.Get(string key)` execute an
//! inline bounded key scan with zero callee frame and exact fallback semantics.

use core::ffi::c_void;
#[cfg(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little")))]
use core::sync::atomic::{AtomicU64, Ordering};

use crate::engine::append::MONO_EMPTY;
#[cfg(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little")))]
use crate::engine::append::{match_field_ic_tid, object_header_and_tid_payload};
use crate::engine::index_get::{match_leading_tag_guard, TAG_GUARD_PRESENT_BIT};
use crate::engine::ir::{IrBlock, IrFunction, IrInsn, IrTerm};
use crate::engine::layout::VmLayout;
use crate::engine::scalar::reg_is_u64;
use z42_abi::types::AbiValue;

/// A 2-arg (`this`, `key`) linear key-lookup method with optional tag guard and
/// optional `count <= max_linear` bound.
#[derive(Debug)]
pub struct GuardedKeyGet {
    pub tag_guard: Option<(*const c_void, i32)>,
    pub count: *const c_void,
    pub keys: *const c_void,
    pub items: *const c_void,
    /// `0` when the linear loop handles all `count`, otherwise the `<= max_linear`
    /// threshold above which the callee takes an alternate path (e.g. dictionary index).
    pub max_linear: u32,
    #[cfg(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little")))]
    fast_mono: AtomicU64,
    #[cfg(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little")))]
    fast_tag: AtomicU64,
    #[cfg(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little")))]
    fast_items: AtomicU64,
}

// SAFETY: All IC pointers reference Core's immutable `ResolvedTokens` entries
// owned by the module for the lifetime of the VM; cached words are atomics.
unsafe impl Send for GuardedKeyGet {}
unsafe impl Sync for GuardedKeyGet {}

impl GuardedKeyGet {
    #[inline]
    pub const fn new(
        tag_guard: Option<(*const c_void, i32)>,
        count: *const c_void,
        keys: *const c_void,
        items: *const c_void,
        max_linear: u32,
    ) -> Self {
        Self {
            tag_guard,
            count,
            keys,
            items,
            max_linear,
            #[cfg(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little")))]
            fast_mono: AtomicU64::new(MONO_EMPTY),
            #[cfg(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little")))]
            fast_tag: AtomicU64::new(0),
            #[cfg(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little")))]
            fast_items: AtomicU64::new(0),
        }
    }

    /// Read cached `(mono, tag_guard, items_meta)` for inline JIT IC publishing.
    /// - `mono`: `(tid << 32) | (count_off << 16) | keys_off`, or `MONO_EMPTY`
    /// - `tag_guard`: `0` when unguarded, else `TAG_GUARD_PRESENT_BIT | (tag_off << 32) | expected as u32`
    /// - `items_meta`: `(items_off << 32) | max_linear`
    #[inline]
    pub fn fast_mono_words(&self) -> (u64, u64, u64) {
        #[cfg(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little")))]
        {
            let mono = self.fast_mono.load(Ordering::Acquire);
            if mono == MONO_EMPTY || mono == 0 {
                return (MONO_EMPTY, 0, 0);
            }
            (
                mono,
                self.fast_tag.load(Ordering::Relaxed),
                self.fast_items.load(Ordering::Relaxed),
            )
        }
        #[cfg(not(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little"))))]
        {
            (MONO_EMPTY, 0, 0)
        }
    }

    /// Populate the monomorphic field-offset cache from the live receiver's `tid`
    /// and Core's resolved `FieldIc` entries, returning `(mono, tag_guard, items_meta)`
    /// on success.
    #[cfg(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little")))]
    pub unsafe fn resolve_mono(
        &self,
        layout: &VmLayout,
        recv_val: AbiValue,
    ) -> Option<(u64, u64, u64)> {
        if recv_val.tag != z42_abi::types::value_tag::OBJECT {
            return None;
        }
        let (_hdr, tid) = unsafe { object_header_and_tid_payload(layout, recv_val.payload)? };
        let mono = self.fast_mono.load(Ordering::Acquire);
        if mono != MONO_EMPTY && mono != 0 && (mono >> 32) as u32 == tid {
            return Some((
                mono,
                self.fast_tag.load(Ordering::Relaxed),
                self.fast_items.load(Ordering::Relaxed),
            ));
        }
        let tag_word = if let Some((tag_ic, expected)) = self.tag_guard {
            let (tag_kind, tag_off) = unsafe { match_field_ic_tid(layout, tid, tag_ic)? };
            if tag_kind != layout.field_tag_i32 || tag_off > usize::from(u16::MAX) {
                return None;
            }
            TAG_GUARD_PRESENT_BIT | ((tag_off as u64) << 32) | u64::from(expected as u32)
        } else {
            0
        };
        let (count_kind, count_off) = unsafe { match_field_ic_tid(layout, tid, self.count)? };
        let (keys_kind, keys_off) = unsafe { match_field_ic_tid(layout, tid, self.keys)? };
        let (items_kind, items_off) = unsafe { match_field_ic_tid(layout, tid, self.items)? };
        if count_kind != layout.field_tag_i32
            || keys_kind != layout.field_loc_kind_ref
            || items_kind != layout.field_loc_kind_ref
            || count_off > usize::from(u16::MAX)
            || keys_off > usize::from(u16::MAX)
            || items_off > usize::from(u16::MAX)
        {
            return None;
        }
        let packed_mono =
            ((tid as u64) << 32) | ((count_off as u64) << 16) | (keys_off as u64);
        let packed_items = ((items_off as u64) << 32) | u64::from(self.max_linear);
        self.fast_tag.store(tag_word, Ordering::Relaxed);
        self.fast_items.store(packed_items, Ordering::Relaxed);
        self.fast_mono.store(packed_mono, Ordering::Release);
        Some((packed_mono, tag_word, packed_items))
    }

    #[cfg(not(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little"))))]
    pub unsafe fn resolve_mono(
        &self,
        _layout: &VmLayout,
        _recv_val: AbiValue,
    ) -> Option<(u64, u64, u64)> {
        None
    }

    /// Recognize the guarded linear key-lookup IR shape from a flat [`IrFunction`].
    pub fn from_ir(ir: &IrFunction, reg_count: u32) -> Option<Self> {
        if ir.param_count != 2
            || ir.exceptions_len != 0
            || ir.method_flags != 0
            || ir.blocks_len < 4
        {
            return None;
        }
        let reg_types = unsafe { ir.reg_types() };
        let blocks = unsafe { ir.blocks() };
        let insns = unsafe { ir.insns() };
        let body = |b: &IrBlock| -> Option<&[IrInsn]> {
            let start = b.insns_start as usize;
            let end = start.checked_add(b.insns_len as usize)?;
            insns.get(start..end)
        };
        let valid_tmp = |r: u32| r >= 2 && r < reg_count;

        let (tag_guard, mut cur_idx) =
            if let Some((tag_ic, expected, next_idx)) =
                match_leading_tag_guard(blocks, body, reg_types, valid_tmp)
            {
                (Some((tag_ic, expected)), next_idx)
            } else {
                (None, 0u32)
            };

        let mut count_reg: Option<u32> = None;
        let mut count_ic: Option<*const c_void> = None;
        let mut keys_reg: Option<u32> = None;
        let mut keys_ic: Option<*const c_void> = None;
        let mut items_reg_pre: Option<(u32, *const c_void)> = None;
        let mut idx_reg: Option<u32> = None;
        let mut one_reg_pre: Option<u32> = None;
        let mut max_linear: u32 = 0;

        // Loop entry either jumps to a header block (`Some((hdr, None))`) or is already
        // loop-rotated (`Some((body, Some(exit)))` where preheader tests `0 < count`).
        let loop_entry: (u32, Option<u32>) = 'pre: {
            for _step in 0..3 {
                let blk = blocks.get(cur_idx as usize)?;
                let b_insns = body(blk)?;
                let mut const_ints: [(u32, i64); 8] = [(u32::MAX, 0); 8];
                let mut n_consts = 0usize;
                let mut last_cmp_gt: Option<(u32, i32, bool)> = None;
                let mut last_loop_guard: Option<(u32, bool)> = None;

                for insn in b_insns {
                    match *insn {
                        IrInsn::FieldGet {
                            dst,
                            obj: 0,
                            ic_ptr,
                            ..
                        } if valid_tmp(dst) && !ic_ptr.is_null() => {
                            if count_reg.is_none() && !reg_is_u64(reg_types, dst) {
                                count_reg = Some(dst);
                                count_ic = Some(ic_ptr);
                            } else if keys_reg.is_none() {
                                keys_reg = Some(dst);
                                keys_ic = Some(ic_ptr);
                            } else if items_reg_pre.is_none() {
                                items_reg_pre = Some((dst, ic_ptr));
                            } else {
                                return None;
                            }
                        }
                        IrInsn::ConstI32 { dst, val } if valid_tmp(dst) => {
                            if n_consts < const_ints.len() {
                                const_ints[n_consts] = (dst, i64::from(val));
                                n_consts += 1;
                            }
                            if val == 0 {
                                idx_reg = Some(dst);
                            } else if val == 1 {
                                one_reg_pre = Some(dst);
                            }
                        }
                        IrInsn::ConstI64 { dst, val } if valid_tmp(dst) => {
                            if n_consts < const_ints.len() {
                                const_ints[n_consts] = (dst, val);
                                n_consts += 1;
                            }
                            if val == 0 {
                                idx_reg = Some(dst);
                            } else if val == 1 {
                                one_reg_pre = Some(dst);
                            }
                        }
                        IrInsn::Copy { dst, src } if valid_tmp(dst) => {
                            if count_reg == Some(src) {
                                count_reg = Some(dst);
                            } else if keys_reg == Some(src) {
                                keys_reg = Some(dst);
                            } else if idx_reg == Some(src) {
                                idx_reg = Some(dst);
                            } else if one_reg_pre == Some(src) {
                                one_reg_pre = Some(dst);
                            } else if let Some((ir, iic)) = items_reg_pre {
                                if ir == src {
                                    items_reg_pre = Some((dst, iic));
                                }
                            } else if let Some(&(_, v)) =
                                const_ints[..n_consts].iter().find(|&&(r, _)| r == src)
                            {
                                if v == 0 {
                                    idx_reg = Some(dst);
                                } else if v == 1 {
                                    one_reg_pre = Some(dst);
                                }
                                if n_consts < const_ints.len() {
                                    const_ints[n_consts] = (dst, v);
                                    n_consts += 1;
                                }
                            }
                        }
                        IrInsn::Gt { dst, a, b } if valid_tmp(dst) => {
                            if count_reg == Some(a) && idx_reg == Some(b) {
                                last_loop_guard = Some((dst, true));
                            } else if count_reg == Some(a) {
                                if let Some(&(_, v)) =
                                    const_ints[..n_consts].iter().find(|&&(r, _)| r == b)
                                {
                                    if let Ok(m) = i32::try_from(v) {
                                        if m > 0 {
                                            last_cmp_gt = Some((dst, m, true));
                                        }
                                    }
                                }
                            }
                        }
                        IrInsn::Le { dst, a, b } if valid_tmp(dst) => {
                            if count_reg == Some(a) && idx_reg == Some(b) {
                                last_loop_guard = Some((dst, false));
                            } else if count_reg == Some(a) {
                                if let Some(&(_, v)) =
                                    const_ints[..n_consts].iter().find(|&&(r, _)| r == b)
                                {
                                    if let Ok(m) = i32::try_from(v) {
                                        if m > 0 {
                                            last_cmp_gt = Some((dst, m, false));
                                        }
                                    }
                                }
                            }
                        }
                        IrInsn::Lt { dst, a, b } if valid_tmp(dst) => {
                            if idx_reg == Some(a) && count_reg == Some(b) {
                                last_loop_guard = Some((dst, true));
                            }
                        }
                        IrInsn::Ge { dst, a, b } if valid_tmp(dst) => {
                            if idx_reg == Some(a) && count_reg == Some(b) {
                                last_loop_guard = Some((dst, false));
                            }
                        }
                        _ => return None,
                    }
                }

                match blk.terminator {
                    IrTerm::BrCond {
                        cond,
                        true_target,
                        false_target,
                    } => {
                        if let Some((g_dst, body_on_true)) = last_loop_guard {
                            if g_dst == cond && keys_reg.is_some() && idx_reg.is_some() {
                                let (body_idx, exit_idx) = if body_on_true {
                                    (true_target, false_target)
                                } else {
                                    (false_target, true_target)
                                };
                                break 'pre (body_idx, Some(exit_idx));
                            }
                        }
                        let (cmp_dst, m, is_gt) = last_cmp_gt?;
                        if cmp_dst != cond || max_linear != 0 {
                            return None;
                        }
                        max_linear = m as u32;
                        cur_idx = if is_gt { false_target } else { true_target };
                    }
                    IrTerm::Br { target } => {
                        if keys_reg.is_some() && idx_reg.is_some() {
                            break 'pre (target, None);
                        }
                        cur_idx = target;
                    }
                    _ => return None,
                }
            }
            return None;
        };

        let count_reg = count_reg?;
        let count_ic = count_ic?;
        let keys_reg = keys_reg?;
        let keys_ic = keys_ic?;
        let idx_reg = idx_reg?;

        let (hdr_or_body, body_idx, rotated_exit) = match loop_entry {
            (body_idx, Some(exit_idx)) => (body_idx, body_idx, Some(exit_idx)),
            (hdr_idx, None) => {
                let hdr_blk = blocks.get(hdr_idx as usize)?;
                let IrTerm::BrCond {
                    cond: hdr_cond,
                    true_target: hdr_true,
                    false_target: hdr_false,
                } = hdr_blk.terminator
                else {
                    return None;
                };
                let [hdr_cmp] = body(hdr_blk)? else {
                    return None;
                };
                let b_idx = match *hdr_cmp {
                    IrInsn::Lt { dst, a, b }
                        if dst == hdr_cond && a == idx_reg && b == count_reg =>
                    {
                        hdr_true
                    }
                    IrInsn::Gt { dst, a, b }
                        if dst == hdr_cond && a == count_reg && b == idx_reg =>
                    {
                        hdr_true
                    }
                    IrInsn::Ge { dst, a, b }
                        if dst == hdr_cond && a == idx_reg && b == count_reg =>
                    {
                        hdr_false
                    }
                    IrInsn::Le { dst, a, b }
                        if dst == hdr_cond && a == count_reg && b == idx_reg =>
                    {
                        hdr_false
                    }
                    _ => return None,
                };
                (hdr_idx, b_idx, None)
            }
        };

        // Body block: `k = keys[i]; eq = (k == key); br.cond eq, hit_blk, step_blk`
        let body_blk = blocks.get(body_idx as usize)?;
        let IrTerm::BrCond {
            cond: eq_cond,
            true_target: eq_true,
            false_target: eq_false,
        } = body_blk.terminator
        else {
            return None;
        };
        let [IrInsn::ArrayGet {
            dst: k_reg,
            arr: k_arr,
            idx: k_idx,
            ..
        }, cmp_insn] = body(body_blk)?
        else {
            return None;
        };
        if *k_arr != keys_reg || *k_idx != idx_reg || !valid_tmp(*k_reg) {
            return None;
        }
        let (hit_idx, step_idx) = match *cmp_insn {
            IrInsn::Eq { dst, a, b }
                if dst == eq_cond && ((a == *k_reg && b == 1) || (a == 1 && b == *k_reg)) =>
            {
                (eq_true, eq_false)
            }
            IrInsn::Ne { dst, a, b }
                if dst == eq_cond && ((a == *k_reg && b == 1) || (a == 1 && b == *k_reg)) =>
            {
                (eq_false, eq_true)
            }
            _ => return None,
        };

        // Hit block: `[items = this.items;] val = items[i]; ret val`
        let hit_blk = blocks.get(hit_idx as usize)?;
        let IrTerm::RetVal { reg: ret_reg } = hit_blk.terminator else {
            return None;
        };
        let items_ic = match body(hit_blk)? {
            [IrInsn::FieldGet {
                dst: it_reg,
                obj: 0,
                ic_ptr: it_ic,
                ..
            }, IrInsn::ArrayGet {
                dst: v_reg,
                arr: v_arr,
                idx: v_idx,
                ..
            }] if !it_ic.is_null()
                && *v_arr == *it_reg
                && *v_idx == idx_reg
                && *v_reg == ret_reg =>
            {
                *it_ic
            }
            [IrInsn::ArrayGet {
                dst: v_reg,
                arr: v_arr,
                idx: v_idx,
                ..
            }] if *v_idx == idx_reg && *v_reg == ret_reg => {
                let (it_reg, it_ic) = items_reg_pre?;
                if *v_arr != it_reg {
                    return None;
                }
                it_ic
            }
            _ => return None,
        };

        // Step block: either `i = i + 1; br hdr` (non-rotated) or
        // `i = i + 1; br.cond (i < count), body, exit` (loop-rotated).
        let step_blk = blocks.get(step_idx as usize)?;
        let step_insns = body(step_blk)?;
        let is_step_add = |a: u32, b: u32, one: u32| {
            (a == idx_reg && b == one) || (a == one && b == idx_reg)
        };
        let step_ok = match (rotated_exit, step_blk.terminator) {
            (None, IrTerm::Br { target }) if target == hdr_or_body => match step_insns {
                [IrInsn::ConstI32 { dst: one, val: 1 }, IrInsn::Add { dst, a, b }]
                | [IrInsn::ConstI64 { dst: one, val: 1 }, IrInsn::Add { dst, a, b }] => {
                    *dst == idx_reg && is_step_add(*a, *b, *one)
                }
                [IrInsn::ConstI32 { dst: one, val: 1 }, IrInsn::Add { dst: tmp, a, b }, IrInsn::Copy { dst, src }]
                | [IrInsn::ConstI64 { dst: one, val: 1 }, IrInsn::Add { dst: tmp, a, b }, IrInsn::Copy { dst, src }] => {
                    *dst == idx_reg && *src == *tmp && is_step_add(*a, *b, *one)
                }
                [IrInsn::Add { dst, a, b }] => {
                    one_reg_pre.is_some_and(|one| *dst == idx_reg && is_step_add(*a, *b, one))
                }
                _ => false,
            },
            (
                Some(exit_idx),
                IrTerm::BrCond {
                    cond: latch_cond,
                    true_target,
                    false_target,
                },
            ) => {
                let check_latch_cmp = |cmp: &IrInsn| match *cmp {
                    IrInsn::Lt { dst, a, b }
                        if dst == latch_cond && a == idx_reg && b == count_reg =>
                    {
                        true_target == body_idx && false_target == exit_idx
                    }
                    IrInsn::Gt { dst, a, b }
                        if dst == latch_cond && a == count_reg && b == idx_reg =>
                    {
                        true_target == body_idx && false_target == exit_idx
                    }
                    IrInsn::Ge { dst, a, b }
                        if dst == latch_cond && a == idx_reg && b == count_reg =>
                    {
                        false_target == body_idx && true_target == exit_idx
                    }
                    IrInsn::Le { dst, a, b }
                        if dst == latch_cond && a == count_reg && b == idx_reg =>
                    {
                        false_target == body_idx && true_target == exit_idx
                    }
                    _ => false,
                };
                match step_insns {
                    [IrInsn::Add { dst, a, b }, cmp] => {
                        one_reg_pre.is_some_and(|one| *dst == idx_reg && is_step_add(*a, *b, one))
                            && check_latch_cmp(cmp)
                    }
                    [IrInsn::ConstI32 { dst: one, val: 1 }, IrInsn::Add { dst, a, b }, cmp]
                    | [IrInsn::ConstI64 { dst: one, val: 1 }, IrInsn::Add { dst, a, b }, cmp] => {
                        *dst == idx_reg && is_step_add(*a, *b, *one) && check_latch_cmp(cmp)
                    }
                    _ => false,
                }
            }
            _ => false,
        };
        if !step_ok {
            return None;
        }

        Some(Self::new(tag_guard, count_ic, keys_ic, items_ic, max_linear))
    }
}

#[cfg(test)]
#[path = "guarded_key_tests.rs"]
mod tests;
