//! Shared open-addressed hash-table lookup recognition and execution over flat
//! [`crate::engine::ir::IrFunction`] and [`crate::engine::layout::VmLayout`].
//!
//! Recognizes the canonical CPython-style compact open-addressed probe loop shared
//! by `Std.Collections.HashSet<T>.Contains(T)`, `Dictionary<K, V>.ContainsKey(K)`,
//! and `Dictionary<K, V>.get_Item(K)`:
//! - `int hc = key.GetHashCode(); int h = (hc + (hc >> 31)) & 0x7FFFFFFF;`
//! - `int[] index = this._index; int mask = index.Length - 1;`
//! - `int s = h & mask; int perturb = h;`
//! - `loop { int e = index[s]; if (e > 0) { int idx = e - 1; if (this._hashes[idx] == h && this._keys[idx].Equals(key)) return true / this._values[idx]; } else if (e == 0) { return false / default(V); } perturb >>= 5; s = (s * 5 + perturb + 1) & mask; }`
//!
//! All four field byte offsets (`index_off`, `hashes_off`, `keys_off`, and
//! `values_off` or `0xFF` for boolean `Contains`/`ContainsKey`) pack with `tid`
//! into a single 64-bit `mono` word so `CallFastSlot` stays at 40 bytes.

use core::ffi::c_void;
#[cfg(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little")))]
use core::sync::atomic::{AtomicU64, Ordering};

use crate::engine::append::MONO_EMPTY;
#[cfg(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little")))]
use crate::engine::append::{match_field_ic_tid, object_header_and_tid_payload};
#[cfg(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little")))]
use crate::engine::guarded_hash_probe::lookup_with_packed;
use crate::engine::ir::{IrAuxSite, IrBlock, IrFunction, IrInsn, IrTerm};
use crate::engine::layout::VmLayout;
use crate::engine::scalar::reg_is_u64;
use z42_abi::types::{value_tag, AbiValue};

/// Sentinel in the low byte (`values_off`) of `mono` for boolean membership
/// queries (`HashSet.Contains` / `Dictionary.ContainsKey`).
pub const VALUES_NONE_OFFSET: u8 = 0xFF;

/// Recognized open-addressed hash-table membership or value-lookup method.
#[derive(Debug)]
pub struct GuardedHashLookup {
    pub index: *const c_void,
    pub hashes: *const c_void,
    pub keys: *const c_void,
    pub values: Option<*const c_void>,
    #[cfg(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little")))]
    fast_mono: AtomicU64,
}

// SAFETY: All IC pointers reference Core's immutable `ResolvedTokens` entries
// owned by the module for the lifetime of the VM; `fast_mono` is an atomic cache.
unsafe impl Send for GuardedHashLookup {}
unsafe impl Sync for GuardedHashLookup {}

impl GuardedHashLookup {
    #[inline]
    pub const fn new(
        index: *const c_void,
        hashes: *const c_void,
        keys: *const c_void,
        values: Option<*const c_void>,
    ) -> Self {
        Self {
            index,
            hashes,
            keys,
            values,
            #[cfg(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little")))]
            fast_mono: AtomicU64::new(MONO_EMPTY),
        }
    }

    /// Read the cached packed `(tid << 32 | index_off << 24 | hashes_off << 16 | keys_off << 8 | values_off)`
    /// word, or [`MONO_EMPTY`] when unpopulated.
    #[inline]
    pub fn fast_mono_word(&self) -> u64 {
        #[cfg(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little")))]
        {
            self.fast_mono.load(Ordering::Acquire)
        }
        #[cfg(not(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little"))))]
        {
            MONO_EMPTY
        }
    }

    /// Execute the guarded hash lookup from caller registers `(regs, args)`.
    ///
    /// # Safety
    /// - `layout` must be the validated [`VmLayout`] of the active VM.
    /// - All values in `regs` must be rooted in the active frame.
    #[inline]
    pub unsafe fn try_lookup(
        &self,
        layout: &VmLayout,
        regs: &[AbiValue],
        args: &[u32],
    ) -> Option<AbiValue> {
        if args.len() != 2 {
            return None;
        }
        let obj = *regs.get(args[0] as usize)?;
        let key = *regs.get(args[1] as usize)?;
        unsafe { self.try_lookup_values(layout, obj, key) }
    }

    /// Execute the guarded hash lookup directly on pre-fetched `(obj, key)` values,
    /// populating [`Self::fast_mono`] on the first monomorphic receiver hit.
    ///
    /// # Safety
    /// - `layout` must be the validated [`VmLayout`] of the active VM.
    /// - `obj` and `key` must be rooted in the active frame.
    #[inline]
    pub unsafe fn try_lookup_values(
        &self,
        layout: &VmLayout,
        obj: AbiValue,
        key: AbiValue,
    ) -> Option<AbiValue> {
        #[cfg(not(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little"))))]
        {
            let _ = (layout, obj, key);
            None
        }
        #[cfg(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little")))]
        {
            if obj.tag != value_tag::OBJECT {
                return None;
            }
            let (hdr, tid) = unsafe { object_header_and_tid_payload(layout, obj.payload)? };
            let fields = unsafe { hdr.offset(layout.obj_fields_offset as isize) };
            let mono = self.fast_mono.load(Ordering::Acquire);
            if mono != 0 && mono != MONO_EMPTY && (mono >> 32) as u32 == tid {
                return unsafe { lookup_with_packed(layout, fields, mono, key) };
            }
            unsafe { self.try_lookup_slow(layout, fields, tid, key) }
        }
    }

    /// Execute a monomorphic guarded hash lookup using a pre-loaded `mono` word
    /// (from `CallFastSlot::mono` or [`Self::fast_mono_word`]).
    ///
    /// # Safety
    /// - `layout` must be the validated [`VmLayout`] of the active VM.
    /// - `mono` must have been produced by [`Self::fast_mono_word`] for the same VM.
    /// - `obj` and `key` must be rooted in the active frame.
    #[inline]
    pub unsafe fn try_lookup_mono(
        layout: &VmLayout,
        mono: u64,
        obj: AbiValue,
        key: AbiValue,
    ) -> Option<AbiValue> {
        #[cfg(not(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little"))))]
        {
            let _ = (layout, mono, obj, key);
            None
        }
        #[cfg(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little")))]
        {
            if obj.tag != value_tag::OBJECT || mono == 0 || mono == MONO_EMPTY {
                return None;
            }
            let hdr = (obj.payload & layout.obj_handle_addr_mask) as *const u8;
            let td = unsafe {
                *(hdr
                    .offset(layout.obj_type_desc_offset as isize)
                    .cast::<*const u8>())
            };
            let tid = unsafe { *(td.offset(layout.obj_type_id_offset as isize).cast::<u32>()) };
            if (mono >> 32) as u32 != tid {
                return None;
            }
            let fields = unsafe { hdr.offset(layout.obj_fields_offset as isize) };
            unsafe { lookup_with_packed(layout, fields, mono, key) }
        }
    }

    #[cfg(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little")))]
    #[cold]
    unsafe fn try_lookup_slow(
        &self,
        layout: &VmLayout,
        fields: *const u8,
        tid: u32,
        key: AbiValue,
    ) -> Option<AbiValue> {
        let (idx_kind, idx_off) = unsafe { match_field_ic_tid(layout, tid, self.index)? };
        let (hs_kind, hs_off) = unsafe { match_field_ic_tid(layout, tid, self.hashes)? };
        let (keys_kind, keys_off) = unsafe { match_field_ic_tid(layout, tid, self.keys)? };
        if idx_kind != layout.field_loc_kind_ref
            || hs_kind != layout.field_loc_kind_ref
            || keys_kind != layout.field_loc_kind_ref
            || idx_off >= usize::from(VALUES_NONE_OFFSET)
            || hs_off >= usize::from(VALUES_NONE_OFFSET)
            || keys_off >= usize::from(VALUES_NONE_OFFSET)
        {
            return None;
        }
        let val_off_u8 = if let Some(val_ic) = self.values {
            let (val_kind, val_off) = unsafe { match_field_ic_tid(layout, tid, val_ic)? };
            if val_kind != layout.field_loc_kind_ref
                || val_off >= usize::from(VALUES_NONE_OFFSET)
            {
                return None;
            }
            val_off as u8
        } else {
            VALUES_NONE_OFFSET
        };
        let packed = ((tid as u64) << 32)
            | ((idx_off as u64) << 24)
            | ((hs_off as u64) << 16)
            | ((keys_off as u64) << 8)
            | u64::from(val_off_u8);
        if packed != 0 && packed != MONO_EMPTY {
            self.fast_mono.store(packed, Ordering::Release);
        }
        unsafe { lookup_with_packed(layout, fields, packed, key) }
    }

    /// Recognize the open-addressed hash-table lookup IR shape from a flat [`IrFunction`].
    pub fn from_ir(ir: &IrFunction, reg_count: u32) -> Option<Self> {
        if ir.param_count != 2
            || ir.exceptions_len != 0
            || ir.method_flags != 0
            || ir.blocks_len < 6
            || ir.blocks_len > 16
        {
            return None;
        }
        let reg_types = unsafe { ir.reg_types() };
        let blocks = unsafe { ir.blocks() };
        let insns = unsafe { ir.insns() };
        let strs = unsafe { ir.strs() };
        let vcall_sites = unsafe { ir.vcall_sites() };
        let aux_sites = unsafe { ir.aux_sites() };

        let body = |b: &IrBlock| -> Option<&[IrInsn]> {
            let start = b.insns_start as usize;
            let end = start.checked_add(b.insns_len as usize)?;
            insns.get(start..end)
        };
        let valid_tmp = |r: u32| r >= 2 && r < reg_count;
        let follow_trampoline = |mut idx: u32| -> Option<u32> {
            for _ in 0..2 {
                let blk = blocks.get(idx as usize)?;
                if blk.insns_len == 0 {
                    if let IrTerm::Br { target } = blk.terminator {
                        idx = target;
                        continue;
                    }
                }
                return Some(idx);
            }
            Some(idx)
        };
        let unordered = |a: u32, b: u32, x: u32, y: u32| (a == x && b == y) || (a == y && b == x);

        // 1. Entry block: `hc = key.GetHashCode()`, `h = (hc + (hc >> 31)) & 0x7FFFFFFF`,
        // `index = this._index`, `mask = index.Length - 1`, `s = h & mask`, `perturb = h`.
        let entry = blocks.first()?;
        let entry_insns = body(entry)?;
        let mut consts: [(u32, i64); 8] = [(u32::MAX, 0); 8];
        let mut n_consts = 0usize;
        let find_const = |consts: &[(u32, i64)], n: usize, r: u32| -> Option<i64> {
            consts[..n].iter().find(|&&(cr, _)| cr == r).map(|&(_, v)| v)
        };
        let mut bool_true_reg: Option<u32> = None;
        let mut hc_reg: Option<u32> = None;
        let mut shr31_reg: Option<u32> = None;
        let mut mix_add_reg: Option<u32> = None;
        let mut h_reg: Option<u32> = None;
        let mut index_field: Option<(u32, *const c_void)> = None;
        let mut extra_fields: [(u32, *const c_void); 3] = [(u32::MAX, core::ptr::null()); 3];
        let mut n_extra = 0usize;
        let mut len_reg: Option<u32> = None;
        let mut one_reg: Option<u32> = None;
        let mut zero_reg: Option<u32> = None;
        let mut five_reg: Option<u32> = None;
        let mut mask_reg: Option<u32> = None;
        let mut s_reg: Option<u32> = None;
        let mut perturb_reg: Option<u32> = None;

        for insn in entry_insns {
            match *insn {
                IrInsn::VCall { dst, obj: 1, site } if hc_reg.is_none() && valid_tmp(dst) => {
                    let vs = vcall_sites.get(site as usize)?;
                    if vs.args.len != 0
                        || vs.mta.len != 0
                        || unsafe { vs.method.as_str() } != "GetHashCode"
                        || reg_is_u64(reg_types, dst)
                    {
                        return None;
                    }
                    hc_reg = Some(dst);
                }
                IrInsn::ConstI32 { dst, val } if valid_tmp(dst) => {
                    let v = i64::from(val);
                    if n_consts < consts.len() {
                        consts[n_consts] = (dst, v);
                        n_consts += 1;
                    }
                    match v {
                        0 => zero_reg = Some(dst),
                        1 => one_reg = Some(dst),
                        5 => five_reg = Some(dst),
                        _ => {}
                    }
                }
                IrInsn::ConstI64 { dst, val } if valid_tmp(dst) => {
                    if n_consts < consts.len() {
                        consts[n_consts] = (dst, val);
                        n_consts += 1;
                    }
                    match val {
                        0 => zero_reg = Some(dst),
                        1 => one_reg = Some(dst),
                        5 => five_reg = Some(dst),
                        _ => {}
                    }
                }
                IrInsn::ConstBool { dst, val: 1 } if valid_tmp(dst) => {
                    bool_true_reg = Some(dst);
                }
                IrInsn::Shr { dst, a, b }
                    if valid_tmp(dst)
                        && Some(a) == hc_reg
                        && find_const(&consts, n_consts, b) == Some(31)
                        && !reg_is_u64(reg_types, a) =>
                {
                    shr31_reg = Some(dst);
                }
                IrInsn::Add { dst, a, b }
                    if valid_tmp(dst)
                        && hc_reg.is_some()
                        && shr31_reg.is_some()
                        && unordered(a, b, hc_reg.unwrap_or(u32::MAX), shr31_reg.unwrap_or(u32::MAX)) =>
                {
                    mix_add_reg = Some(dst);
                }
                IrInsn::BitAnd { dst, a, b } if valid_tmp(dst) => {
                    if let Some(ma) = mix_add_reg {
                        if (a == ma && find_const(&consts, n_consts, b) == Some(0x7FFF_FFFF))
                            || (b == ma && find_const(&consts, n_consts, a) == Some(0x7FFF_FFFF))
                        {
                            h_reg = Some(dst);
                            continue;
                        }
                    }
                    if let (Some(h), Some(m)) = (h_reg, mask_reg) {
                        if unordered(a, b, h, m) && s_reg.is_none() {
                            s_reg = Some(dst);
                            continue;
                        }
                    }
                    return None;
                }
                IrInsn::FieldGet {
                    dst,
                    obj: 0,
                    ic_ptr,
                    ..
                } if valid_tmp(dst) && !ic_ptr.is_null() => {
                    if index_field.is_none() {
                        index_field = Some((dst, ic_ptr));
                    } else if n_extra < extra_fields.len() {
                        extra_fields[n_extra] = (dst, ic_ptr);
                        n_extra += 1;
                    } else {
                        return None;
                    }
                }
                IrInsn::FieldGet {
                    dst,
                    obj,
                    name_idx,
                    ..
                } if valid_tmp(dst) && index_field.is_some_and(|(ir_idx, _)| ir_idx == obj) => {
                    let fname = strs.get(name_idx as usize)?;
                    if unsafe { fname.as_str() } != "Length" {
                        return None;
                    }
                    len_reg = Some(dst);
                }
                IrInsn::ArrayLen { dst, arr }
                    if valid_tmp(dst) && index_field.is_some_and(|(ir_idx, _)| ir_idx == arr) =>
                {
                    len_reg = Some(dst);
                }
                IrInsn::Sub { dst, a, b }
                    if valid_tmp(dst)
                        && Some(a) == len_reg
                        && find_const(&consts, n_consts, b) == Some(1) =>
                {
                    one_reg = Some(b);
                    mask_reg = Some(dst);
                }
                IrInsn::Copy { dst, src }
                    if valid_tmp(dst) && Some(src) == h_reg && perturb_reg.is_none() =>
                {
                    perturb_reg = Some(dst);
                }
                _ => return None,
            }
        }

        let h_reg = h_reg?;
        let (index_reg, index_ic) = index_field?;
        let one_reg = one_reg?;
        let zero_reg = zero_reg?;
        let five_reg = five_reg?;
        let mask_reg = mask_reg?;
        let s_reg = s_reg?;
        let perturb_reg = perturb_reg?;

        let hdr_idx = match entry.terminator {
            IrTerm::Br { target } => target,
            IrTerm::BrCond {
                cond, true_target, ..
            } if Some(cond) == bool_true_reg => true_target,
            _ => return None,
        };
        if hdr_idx == 0 {
            return None;
        }

        // 2. Loop header: `e = index[s]; gt = (e > 0); br.cond gt, pos_blk, nonpos_blk`
        let hdr_blk = blocks.get(hdr_idx as usize)?;
        let IrTerm::BrCond {
            cond: hdr_cond,
            true_target: hdr_t,
            false_target: hdr_f,
        } = hdr_blk.terminator
        else {
            return None;
        };
        let [IrInsn::ArrayGet {
            dst: e_reg,
            arr: e_arr,
            idx: e_idx,
            erased: 0,
        }, hdr_cmp] = body(hdr_blk)?
        else {
            return None;
        };
        if *e_arr != index_reg || *e_idx != s_reg || !valid_tmp(*e_reg) || reg_is_u64(reg_types, *e_reg) {
            return None;
        }
        let (pos_idx, nonpos_idx) = match *hdr_cmp {
            IrInsn::Gt { dst, a, b } if dst == hdr_cond && a == *e_reg && b == zero_reg => (hdr_t, hdr_f),
            IrInsn::Lt { dst, a, b } if dst == hdr_cond && a == zero_reg && b == *e_reg => (hdr_t, hdr_f),
            IrInsn::Le { dst, a, b } if dst == hdr_cond && a == *e_reg && b == zero_reg => (hdr_f, hdr_t),
            IrInsn::Ge { dst, a, b } if dst == hdr_cond && a == zero_reg && b == *e_reg => (hdr_f, hdr_t),
            _ => return None,
        };

        let resolve_hoisted = |arr_reg: u32| -> Option<*const c_void> {
            extra_fields[..n_extra]
                .iter()
                .find(|&&(r, _)| r == arr_reg)
                .map(|&(_, ic)| ic)
        };

        // 3. Positive slot block: `idx = e - 1; [hs = this._hashes;] eh = hs[idx]; heq = (eh == h); br.cond heq, key_blk, miss_or_short`
        let pos_blk = blocks.get(pos_idx as usize)?;
        let IrTerm::BrCond {
            cond: pos_cond,
            true_target: pos_t,
            false_target: pos_f,
        } = pos_blk.terminator
        else {
            return None;
        };
        let (entry_idx_reg, hashes_ic, heq_reg) = match body(pos_blk)? {
            [IrInsn::Sub { dst: idx_d, a, b }, IrInsn::FieldGet {
                dst: hs_d,
                obj: 0,
                ic_ptr: hs_ic,
                ..
            }, IrInsn::ArrayGet {
                dst: eh_d,
                arr: eh_arr,
                idx: eh_idx,
                erased: 0,
            }, IrInsn::Eq {
                dst: eq_d,
                a: ea,
                b: eb,
            }] if *a == *e_reg
                && *b == one_reg
                && !hs_ic.is_null()
                && *eh_arr == *hs_d
                && *eh_idx == *idx_d
                && unordered(*ea, *eb, *eh_d, h_reg) =>
            {
                (*idx_d, *hs_ic, *eq_d)
            }
            [IrInsn::Sub { dst: idx_d, a, b }, IrInsn::ArrayGet {
                dst: eh_d,
                arr: eh_arr,
                idx: eh_idx,
                erased: 0,
            }, IrInsn::Eq {
                dst: eq_d,
                a: ea,
                b: eb,
            }] if *a == *e_reg
                && *b == one_reg
                && *eh_idx == *idx_d
                && unordered(*ea, *eb, *eh_d, h_reg) =>
            {
                (*idx_d, resolve_hoisted(*eh_arr)?, *eq_d)
            }
            _ => return None,
        };
        if heq_reg != pos_cond || !valid_tmp(entry_idx_reg) {
            return None;
        }
        let key_blk_idx = pos_t;

        // 4. Key equality block: `[keys = this._keys;] ek = keys[idx]; keq = ek.Equals(key)`
        let key_blk = blocks.get(key_blk_idx as usize)?;
        let (keys_ic, keq_reg, eq_site) = match body(key_blk)? {
            [IrInsn::FieldGet {
                dst: ks_d,
                obj: 0,
                ic_ptr: ks_ic,
                ..
            }, IrInsn::ArrayGet {
                dst: ek_d,
                arr: ek_arr,
                idx: ek_idx,
                ..
            }, IrInsn::VCall {
                dst: eq_d,
                obj: eq_obj,
                site,
            }] if !ks_ic.is_null()
                && *ek_arr == *ks_d
                && *ek_idx == entry_idx_reg
                && *eq_obj == *ek_d =>
            {
                (*ks_ic, *eq_d, *site)
            }
            [IrInsn::ArrayGet {
                dst: ek_d,
                arr: ek_arr,
                idx: ek_idx,
                ..
            }, IrInsn::VCall {
                dst: eq_d,
                obj: eq_obj,
                site,
            }] if *ek_idx == entry_idx_reg && *eq_obj == *ek_d => {
                (resolve_hoisted(*ek_arr)?, *eq_d, *site)
            }
            _ => return None,
        };
        let eq_vs = vcall_sites.get(eq_site as usize)?;
        let eq_args = unsafe { eq_vs.args.as_slice() };
        if eq_args != [1] || eq_vs.mta.len != 0 || unsafe { eq_vs.method.as_str() } != "Equals" {
            return None;
        }

        // Follow either direct `BrCond(keq, found, step)` or unoptimized short-circuit `&&` join.
        let (found_idx, step_idx) = match key_blk.terminator {
            IrTerm::BrCond {
                cond,
                true_target,
                false_target,
            } if cond == keq_reg => {
                let step = follow_trampoline(false_target)?;
                if follow_trampoline(pos_f)? != step {
                    return None;
                }
                (true_target, step)
            }
            IrTerm::Br { target: join_idx } => {
                let short_blk = blocks.get(pos_f as usize)?;
                match (body(short_blk)?, short_blk.terminator) {
                    ([IrInsn::ConstBool { dst, val: 0 }], IrTerm::Br { target })
                        if *dst == keq_reg && target == join_idx => {}
                    _ => return None,
                }
                let join_blk = blocks.get(join_idx as usize)?;
                if join_blk.insns_len != 0 {
                    return None;
                }
                let IrTerm::BrCond {
                    cond,
                    true_target,
                    false_target,
                } = join_blk.terminator
                else {
                    return None;
                };
                if cond != keq_reg {
                    return None;
                }
                (true_target, follow_trampoline(false_target)?)
            }
            _ => return None,
        };

        // 5. Found block: either `const.bool true; ret` (`values = None`) or
        // `[vals = this._values;] v = vals[idx]; ret v` (`values = Some(values_ic)`).
        let found_blk = blocks.get(found_idx as usize)?;
        let IrTerm::RetVal { reg: found_ret } = found_blk.terminator else {
            return None;
        };
        let values_ic: Option<*const c_void> = match body(found_blk)? {
            [IrInsn::ConstBool { dst, val: 1 }] if *dst == found_ret => None,
            [IrInsn::FieldGet {
                dst: vs_d,
                obj: 0,
                ic_ptr: vs_ic,
                ..
            }, IrInsn::ArrayGet {
                dst: v_d,
                arr: v_arr,
                idx: v_idx,
                ..
            }] if !vs_ic.is_null()
                && *v_arr == *vs_d
                && *v_idx == entry_idx_reg
                && *v_d == found_ret =>
            {
                Some(*vs_ic)
            }
            [IrInsn::ArrayGet {
                dst: v_d,
                arr: v_arr,
                idx: v_idx,
                ..
            }] if *v_idx == entry_idx_reg && *v_d == found_ret => Some(resolve_hoisted(*v_arr)?),
            _ => return None,
        };

        // 6. Empty-slot check block (`e == 0`): `ez = (e == 0); br.cond ez, miss_blk, step_blk`
        let nonpos_blk = blocks.get(nonpos_idx as usize)?;
        let IrTerm::BrCond {
            cond: np_cond,
            true_target: np_t,
            false_target: np_f,
        } = nonpos_blk.terminator
        else {
            return None;
        };
        let [np_cmp] = body(nonpos_blk)? else {
            return None;
        };
        let (miss_idx, np_step_raw) = match *np_cmp {
            IrInsn::Eq { dst, a, b } if dst == np_cond && unordered(a, b, *e_reg, zero_reg) => {
                (np_t, np_f)
            }
            IrInsn::Ne { dst, a, b } if dst == np_cond && unordered(a, b, *e_reg, zero_reg) => {
                (np_f, np_t)
            }
            _ => return None,
        };
        if follow_trampoline(np_step_raw)? != step_idx {
            return None;
        }

        // 7. Miss block: `const.bool false; ret` (when `values_ic.is_none()`) or
        // `builtin __class_default(%0, ...); ret` (when `values_ic.is_some()`).
        let miss_blk = blocks.get(miss_idx as usize)?;
        let IrTerm::RetVal { reg: miss_ret } = miss_blk.terminator else {
            return None;
        };
        if values_ic.is_none() {
            match body(miss_blk)? {
                [IrInsn::ConstBool { dst, val: 0 }] if *dst == miss_ret => {}
                _ => return None,
            }
        } else {
            let miss_insns = body(miss_blk)?;
            let Some(&IrInsn::Builtin { dst, site }) = miss_insns.last() else {
                return None;
            };
            if dst != miss_ret {
                return None;
            }
            let Some(IrAuxSite::Builtin { name, args, .. }) = aux_sites.get(site as usize) else {
                return None;
            };
            let b_args = unsafe { args.as_slice() };
            if unsafe { name.as_str() } != "__class_default" || b_args.first().copied() != Some(0) {
                return None;
            }
            for pre in &miss_insns[..miss_insns.len() - 1] {
                if !matches!(
                    *pre,
                    IrInsn::ConstI32 { .. } | IrInsn::ConstI64 { .. } | IrInsn::ConstStr { .. }
                ) {
                    return None;
                }
            }
        }

        // 8. Step block: `perturb >>= 5; s = (s * 5 + perturb + 1) & mask; br hdr`
        let step_blk = blocks.get(step_idx as usize)?;
        let step_back_ok = match step_blk.terminator {
            IrTerm::Br { target } => target == hdr_idx,
            IrTerm::BrCond {
                cond, true_target, ..
            } => Some(cond) == bool_true_reg && true_target == hdr_idx,
            _ => false,
        };
        if !step_back_ok {
            return None;
        }
        let [IrInsn::Shr {
            dst: p_dst,
            a: p_a,
            b: p_b,
        }, IrInsn::Mul {
            dst: mul_d,
            a: mul_a,
            b: mul_b,
        }, IrInsn::Add {
            dst: add1_d,
            a: a1,
            b: b1,
        }, IrInsn::Add {
            dst: add2_d,
            a: a2,
            b: b2,
        }, IrInsn::BitAnd {
            dst: s_dst,
            a: ba_a,
            b: ba_b,
        }] = body(step_blk)?
        else {
            return None;
        };
        if *p_dst != perturb_reg
            || *p_a != perturb_reg
            || *p_b != five_reg
            || !unordered(*mul_a, *mul_b, s_reg, five_reg)
            || !unordered(*a1, *b1, *mul_d, perturb_reg)
            || !unordered(*a2, *b2, *add1_d, one_reg)
            || *s_dst != s_reg
            || !unordered(*ba_a, *ba_b, *add2_d, mask_reg)
        {
            return None;
        }

        Some(Self::new(index_ic, hashes_ic, keys_ic, values_ic))
    }
}

#[cfg(test)]
#[path = "guarded_hash_tests.rs"]
mod tests;
