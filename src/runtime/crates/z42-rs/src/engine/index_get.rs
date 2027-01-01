//! Shared guarded bounds-checked array element read recognition and execution
//! over flat [`crate::engine::ir::IrFunction`] and [`crate::engine::layout::VmLayout`].
//!
//! Used by both `z42-interp` and `z42-jit` so direct calls to bounds-checked
//! indexer getters (such as `List<T>.get_Item`) execute in-place with zero
//! callee frame and zero Core FFI round-trips while preserving exact fallback
//! semantics on out-of-range indices, polymorphic receivers, or struct arrays.

use core::ffi::c_void;
#[cfg(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little")))]
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use crate::engine::append::MONO_EMPTY;
#[cfg(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little")))]
use crate::engine::append::{match_field_ic_tid, object_header_and_tid_payload};
use crate::engine::ir::{IrBlock, IrFunction, IrInsn, IrTerm, IrType};
use crate::engine::layout::VmLayout;
use crate::engine::scalar::reg_is_u64;
use z42_abi::types::{value_tag, AbiValue};

/// Bit 62 set in `fast_tag` indicates a cached `(tag_off, expected_i32)` guard.
pub const TAG_GUARD_PRESENT_BIT: u64 = 1u64 << 62;

/// A guarded bounds-checked backing-array read:
/// `[if (this.tag != expected) throw ...;] if (index < 0 || index >= this.count) throw ...; return this.items[index];`.
///
/// All IC pointers belong to the callee's immutable flat [`IrFunction`].
/// On 64-bit hosts, [`fast_mono`](Self::fast_mono) caches the most recent
/// monomorphic `(tid << 32) | (count_off << 16) | arr_off` tuple in a single
/// atomic word so steady-state reads replace IC scans with one atomic load.
/// When a tag guard is present, [`fast_tag`](Self::fast_tag) caches
/// `TAG_GUARD_PRESENT_BIT | (tag_off << 32) | (expected as u32)` before
/// `fast_mono` is released.
#[derive(Debug)]
pub struct GuardedIndexGet {
    pub count: *const c_void,
    pub array: *const c_void,
    pub tag_guard: Option<(*const c_void, i32)>,
    #[cfg(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little")))]
    fast_mono: AtomicU64,
    #[cfg(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little")))]
    fast_tag: AtomicU64,
}

// SAFETY: All IC pointers reference Core's immutable `ResolvedTokens` entries
// owned by the module for the lifetime of the VM; `fast_mono`/`fast_tag` are atomics.
unsafe impl Send for GuardedIndexGet {}
unsafe impl Sync for GuardedIndexGet {}

impl GuardedIndexGet {
    /// Construct a [`GuardedIndexGet`] from raw `FieldIc` pointers without a tag guard.
    #[inline]
    pub const fn new(count: *const c_void, array: *const c_void) -> Self {
        Self::with_tag_guard(count, array, None)
    }

    /// Construct a [`GuardedIndexGet`] with an optional leading `this.tag == expected` guard.
    #[inline]
    pub const fn with_tag_guard(
        count: *const c_void,
        array: *const c_void,
        tag_guard: Option<(*const c_void, i32)>,
    ) -> Self {
        Self {
            count,
            array,
            tag_guard,
            #[cfg(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little")))]
            fast_mono: AtomicU64::new(MONO_EMPTY),
            #[cfg(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little")))]
            fast_tag: AtomicU64::new(0),
        }
    }

    /// Read the cached packed `(tid << 32 | count_off << 16 | arr_off)` word,
    /// or [`MONO_EMPTY`] when unpopulated, on unsupported hosts, or when a tag guard
    /// is present (use [`Self::fast_mono_and_tag`] for tag-aware callers).
    #[inline]
    pub fn fast_mono_word(&self) -> u64 {
        if self.tag_guard.is_some() {
            return MONO_EMPTY;
        }
        #[cfg(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little")))]
        {
            self.fast_mono.load(Ordering::Acquire)
        }
        #[cfg(not(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little"))))]
        {
            MONO_EMPTY
        }
    }

    /// Read the cached `(mono, tag_guard)` pair. When `mono != MONO_EMPTY`,
    /// `tag_guard == 0` means no tag guard; otherwise bit 62 is set and
    /// `tag_off = ((tag_guard >> 32) & 0xFFFF)`, `expected = tag_guard as i32`.
    #[inline]
    pub fn fast_mono_and_tag(&self) -> (u64, u64) {
        #[cfg(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little")))]
        {
            let mono = self.fast_mono.load(Ordering::Acquire);
            if mono == MONO_EMPTY || mono == 0 {
                return (MONO_EMPTY, 0);
            }
            (mono, self.fast_tag.load(Ordering::Relaxed))
        }
        #[cfg(not(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little"))))]
        {
            (MONO_EMPTY, 0)
        }
    }

    /// Recognize the guarded bounds-checked indexer IR shape from a flat [`IrFunction`]:
    ///
    /// - 2 params (`this`, signed integer `index`), no exceptions, `method_flags == 0`, `>= 3` blocks
    /// - optional leading tag guard in block 0:
    ///   `tag = this.f0; k = const; c = (tag != k) [or ==]; br.cond c, throw, bounds_blk`
    /// - `bounds_blk`: `z = 0; c = (index < z); br.cond c, short_or_throw, rhs`
    /// - `rhs` block: `cnt = this.f1; ge = (index >= cnt);`
    ///   - short-circuit `||` form: `br merge`, `short` sets `ge = true; br merge`,
    ///     empty `merge` does `br.cond ge, throw, tail`
    ///   - or direct two-branch form: `br.cond ge, throw, tail`
    /// - `tail` block (`!= 0`, `RetVal { reg: elem }`):
    ///   `arr = this.f2; elem = arr[index]; ret elem`
    pub fn from_ir(ir: &IrFunction, reg_count: u32) -> Option<Self> {
        if ir.param_count != 2
            || ir.exceptions_len != 0
            || ir.method_flags != 0
            || ir.blocks_len < 3
        {
            return None;
        }
        // SAFETY: callers supply a validated flat `IrFunction` published by Core.
        let reg_types = unsafe { ir.reg_types() };
        if !matches!(
            reg_types.get(1),
            Some(IrType::I8 | IrType::I16 | IrType::I32 | IrType::I64)
        ) {
            return None;
        }
        let blocks = unsafe { ir.blocks() };
        let insns = unsafe { ir.insns() };
        let body = |b: &IrBlock| {
            insns
                .get(b.insns_start as usize..)?
                .get(..b.insns_len as usize)
        };
        let valid_tmp = |r: u32| r >= 2 && r < reg_count;

        let (tag_guard, bounds_idx) = match match_leading_tag_guard(blocks, body, reg_types, valid_tmp)
        {
            Some((tag_ic, expected, next_idx)) => (Some((tag_ic, expected)), next_idx),
            None => (None, 0u32),
        };

        let entry = blocks.get(bounds_idx as usize)?;
        let IrTerm::BrCond {
            cond,
            true_target,
            false_target,
        } = entry.terminator
        else {
            return None;
        };
        if true_target == 0
            || false_target == 0
            || true_target == bounds_idx
            || false_target == bounds_idx
        {
            return None;
        }
        let [zero_insn, lt_insn] = body(entry)? else {
            return None;
        };
        let zero_reg = match *zero_insn {
            IrInsn::ConstI32 { dst, val: 0 } | IrInsn::ConstI64 { dst, val: 0 } => dst,
            _ => return None,
        };
        let lt_dst = match *lt_insn {
            IrInsn::Lt { dst, a: 1, b } if b == zero_reg => dst,
            IrInsn::Gt { dst, a, b: 1 } if a == zero_reg => dst,
            _ => return None,
        };
        if lt_dst != cond || !valid_tmp(zero_reg) || !valid_tmp(lt_dst) {
            return None;
        }

        let rhs = blocks.get(false_target as usize)?;
        let [IrInsn::FieldGet {
            dst: cnt,
            obj: 0,
            ic_ptr: count_ic,
            ..
        }, ge_insn] = body(rhs)?
        else {
            return None;
        };
        let ge_dst = match *ge_insn {
            IrInsn::Ge { dst, a: 1, b } if b == *cnt => dst,
            IrInsn::Le { dst, a, b: 1 } if a == *cnt => dst,
            _ => return None,
        };
        if !valid_tmp(*cnt) || !valid_tmp(ge_dst) || reg_is_u64(reg_types, *cnt) {
            return None;
        }

        let tail_idx = match rhs.terminator {
            IrTerm::Br { target: merge_idx } => {
                if merge_idx == 0 || merge_idx == bounds_idx {
                    return None;
                }
                let short = blocks.get(true_target as usize)?;
                let [IrInsn::ConstBool { dst: s_dst, val }] = body(short)? else {
                    return None;
                };
                if *s_dst != ge_dst || *val == 0 {
                    return None;
                }
                if !matches!(short.terminator, IrTerm::Br { target } if target == merge_idx) {
                    return None;
                }
                let merge = blocks.get(merge_idx as usize)?;
                if !body(merge)?.is_empty() {
                    return None;
                }
                let IrTerm::BrCond {
                    cond: m_cond,
                    false_target: tail,
                    ..
                } = merge.terminator
                else {
                    return None;
                };
                if m_cond != ge_dst {
                    return None;
                }
                tail
            }
            IrTerm::BrCond {
                cond: r_cond,
                false_target: tail,
                ..
            } => {
                if r_cond != ge_dst {
                    return None;
                }
                tail
            }
            _ => return None,
        };

        if tail_idx == 0 || tail_idx == bounds_idx {
            return None;
        }
        let tail = blocks.get(tail_idx as usize)?;
        let IrTerm::RetVal { reg: ret_reg } = tail.terminator else {
            return None;
        };
        let [IrInsn::FieldGet {
            dst: arr,
            obj: 0,
            ic_ptr: array_ic,
            ..
        }, IrInsn::ArrayGet {
            dst: elem,
            arr: a_reg,
            idx: 1,
            ..
        }] = body(tail)?
        else {
            return None;
        };
        if *arr != *a_reg || *elem != ret_reg || !valid_tmp(*arr) || !valid_tmp(*elem) {
            return None;
        }
        Some(Self::with_tag_guard(*count_ic, *array_ic, tag_guard))
    }

    /// Attempt to execute the guarded backing-array read directly on `regs`.
    ///
    /// Returns `Some(val)` only when every guard (receiver object, integer index,
    /// warmed `FieldIc`s, `0 <= idx < count`, supported backing array mode,
    /// in-bounds load) succeeds. Returns `None` without side effects on any miss
    /// so the caller runs the normal callee path (including throwing on OOB).
    ///
    /// # Safety
    /// - `layout` must be the validated [`VmLayout`] of the active VM.
    /// - `regs` must be rooted in the active frame (no safepoints or allocations
    ///   occur inside this helper).
    #[inline]
    pub unsafe fn try_get(
        &self,
        layout: &VmLayout,
        regs: &[AbiValue],
        args: &[u32],
    ) -> Option<AbiValue> {
        let &[receiver, index] = args else {
            return None;
        };
        let (Some(&obj), Some(&idx)) = (regs.get(receiver as usize), regs.get(index as usize))
        else {
            return None;
        };
        unsafe { self.try_get_values(layout, obj, idx) }
    }

    /// Execute the monomorphic backing-array read fast path directly from a
    /// pre-cached 64-bit `mono` word (returned by [`Self::fast_mono_word`]).
    ///
    /// # Safety
    /// - `layout` must be the validated [`VmLayout`] of the active VM.
    /// - `mono` must be [`MONO_EMPTY`], `0`, or a word produced by [`Self::fast_mono_word`]
    ///   for the same VM.
    /// - `obj` and `idx` must be rooted in the active frame.
    #[inline(always)]
    pub unsafe fn try_get_mono(
        layout: &VmLayout,
        mono: u64,
        obj: AbiValue,
        idx: AbiValue,
    ) -> Option<AbiValue> {
        #[cfg(not(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little"))))]
        {
            let _ = (layout, mono, obj, idx);
            None
        }
        #[cfg(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little")))]
        {
            if obj.tag != value_tag::OBJECT
                || idx.tag != value_tag::I64
                || mono == 0
                || mono == MONO_EMPTY
            {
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
            let count_off = ((mono >> 16) & 0xFFFF) as usize;
            let arr_off = (mono & 0xFFFF) as usize;
            unsafe { get_at_offsets(layout, fields, count_off, arr_off, idx.payload as i64) }
        }
    }

    /// Resolve a monomorphic index-get receiver into `(arr_handle, count)`
    /// for batched counted index-get loops. Returns `None` on any guard miss.
    ///
    /// # Safety
    /// - `layout` must be the validated [`VmLayout`] of the active VM.
    /// - `mono` must be produced by [`Self::fast_mono_word`] for the same VM.
    /// - `obj` must be rooted in the active frame.
    #[inline]
    pub unsafe fn try_resolve_backing(
        layout: &VmLayout,
        mono: u64,
        obj: AbiValue,
    ) -> Option<(u64, u32)> {
        #[cfg(not(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little"))))]
        {
            let _ = (layout, mono, obj);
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
            let count_off = ((mono >> 16) & 0xFFFF) as usize;
            let arr_off = (mono & 0xFFFF) as usize;
            let count_u32 =
                unsafe { (&*fields.add(count_off).cast::<AtomicU32>()).load(Ordering::Relaxed) };
            if (count_u32 as i32) <= 0 {
                return None;
            }
            let arr_raw =
                unsafe { (&*fields.add(arr_off).cast::<AtomicU64>()).load(Ordering::Acquire) };
            if (arr_raw & layout.ref_word_kind_mask) != layout.ref_word_rk_array {
                return None;
            }
            Some((arr_raw & !layout.ref_word_kind_mask, count_u32))
        }
    }

    /// Execute the guarded backing-array read directly on pre-fetched `(obj, idx)` values.
    ///
    /// # Safety
    /// - `layout` must be the validated [`VmLayout`] of the active VM.
    /// - `obj` and `idx` must be rooted in the active frame.
    #[inline]
    pub unsafe fn try_get_values(
        &self,
        layout: &VmLayout,
        obj: AbiValue,
        idx: AbiValue,
    ) -> Option<AbiValue> {
        #[cfg(not(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little"))))]
        {
            let _ = (layout, obj, idx);
            None
        }
        #[cfg(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little")))]
        {
            if obj.tag != value_tag::OBJECT || idx.tag != value_tag::I64 {
                return None;
            }
            let Some((hdr, tid)) = (unsafe { object_header_and_tid_payload(layout, obj.payload) })
            else {
                return None;
            };
            let fields = unsafe { hdr.offset(layout.obj_fields_offset as isize) };
            let idx_i64 = idx.payload as i64;

            let mono = self.fast_mono.load(Ordering::Acquire);
            if mono != 0 && mono != MONO_EMPTY && (mono >> 32) as u32 == tid {
                let tag_word = self.fast_tag.load(Ordering::Relaxed);
                if tag_word != 0 {
                    let tag_off = ((tag_word >> 32) & 0xFFFF) as usize;
                    let expected = tag_word as i32;
                    let actual = unsafe {
                        (&*fields.add(tag_off).cast::<AtomicU32>()).load(Ordering::Relaxed)
                    } as i32;
                    if actual != expected {
                        return None;
                    }
                }
                let count_off = ((mono >> 16) & 0xFFFF) as usize;
                let arr_off = (mono & 0xFFFF) as usize;
                return unsafe { get_at_offsets(layout, fields, count_off, arr_off, idx_i64) };
            }

            unsafe { self.try_get_slow(layout, fields, tid, idx_i64) }
        }
    }

    #[cfg(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little")))]
    #[cold]
    unsafe fn try_get_slow(
        &self,
        layout: &VmLayout,
        fields: *const u8,
        tid: u32,
        idx_i64: i64,
    ) -> Option<AbiValue> {
        let mut tag_word = 0u64;
        if let Some((tag_ic, expected)) = self.tag_guard {
            let (tag_kind, tag_off) = unsafe { match_field_ic_tid(layout, tid, tag_ic)? };
            if tag_kind != layout.field_tag_i32 || tag_off > usize::from(u16::MAX) {
                return None;
            }
            let actual =
                unsafe { (&*fields.add(tag_off).cast::<AtomicU32>()).load(Ordering::Relaxed) }
                    as i32;
            if actual != expected {
                return None;
            }
            tag_word = TAG_GUARD_PRESENT_BIT | ((tag_off as u64) << 32) | u64::from(expected as u32);
        }
        let (count_kind, count_off) = unsafe { match_field_ic_tid(layout, tid, self.count)? };
        if count_kind != layout.field_tag_i32 {
            return None;
        }
        let (arr_kind, arr_off) = unsafe { match_field_ic_tid(layout, tid, self.array)? };
        if arr_kind != layout.field_loc_kind_ref {
            return None;
        }
        if count_off <= usize::from(u16::MAX) && arr_off <= usize::from(u16::MAX) {
            let packed = ((tid as u64) << 32) | ((count_off as u64) << 16) | (arr_off as u64);
            self.fast_tag.store(tag_word, Ordering::Relaxed);
            self.fast_mono.store(packed, Ordering::Release);
        }
        unsafe { get_at_offsets(layout, fields, count_off, arr_off, idx_i64) }
    }
}

/// Match an optional leading `if (this.tag != K) { throw ...; }` block at block 0,
/// returning `(tag_ic, expected_i32, next_block_idx)`.
pub(crate) fn match_leading_tag_guard<'a>(
    blocks: &'a [IrBlock],
    body: impl Fn(&'a IrBlock) -> Option<&'a [IrInsn]>,
    reg_types: &[IrType],
    valid_tmp: impl Fn(u32) -> bool,
) -> Option<(*const c_void, i32, u32)> {
    let b0 = blocks.first()?;
    let IrTerm::BrCond {
        cond,
        true_target,
        false_target,
    } = b0.terminator
    else {
        return None;
    };
    let [IrInsn::FieldGet {
        dst: tag_reg,
        obj: 0,
        ic_ptr: tag_ic,
        ..
    }, const_insn, cmp_insn] = body(b0)?
    else {
        return None;
    };
    if !valid_tmp(*tag_reg) || reg_is_u64(reg_types, *tag_reg) {
        return None;
    }
    let (k_reg, expected) = match *const_insn {
        IrInsn::ConstI32 { dst, val } => (dst, val),
        IrInsn::ConstI64 { dst, val } => (dst, i32::try_from(val).ok()?),
        _ => return None,
    };
    if !valid_tmp(k_reg) {
        return None;
    }
    let (cmp_dst, next_idx) = match *cmp_insn {
        IrInsn::Ne { dst, a, b } if (a == *tag_reg && b == k_reg) || (a == k_reg && b == *tag_reg) => {
            (dst, false_target)
        }
        IrInsn::Eq { dst, a, b } if (a == *tag_reg && b == k_reg) || (a == k_reg && b == *tag_reg) => {
            (dst, true_target)
        }
        _ => return None,
    };
    if cmp_dst != cond || !valid_tmp(cmp_dst) || next_idx == 0 {
        return None;
    }
    Some((*tag_ic, expected, next_idx))
}

#[cfg(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little")))]
#[inline(always)]
unsafe fn get_at_offsets(
    layout: &VmLayout,
    fields: *const u8,
    count_off: usize,
    arr_off: usize,
    idx_i64: i64,
) -> Option<AbiValue> {
    let count_i32 =
        unsafe { (&*fields.add(count_off).cast::<AtomicU32>()).load(Ordering::Relaxed) } as i32;
    if idx_i64 < 0 || idx_i64 >= i64::from(count_i32) {
        return None;
    }
    let arr_raw = unsafe { (&*fields.add(arr_off).cast::<AtomicU64>()).load(Ordering::Acquire) };
    if (arr_raw & layout.ref_word_kind_mask) != layout.ref_word_rk_array {
        return None;
    }
    let arr_handle = arr_raw & !layout.ref_word_kind_mask;
    unsafe { try_array_get_raw(layout, arr_handle, idx_i64 as u64) }
}

#[cfg(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little")))]
#[inline(always)]
pub(crate) unsafe fn try_array_get_raw(
    layout: &VmLayout,
    arr_handle: u64,
    idx_u64: u64,
) -> Option<AbiValue> {
    let hdr = (arr_handle & layout.arr_handle_addr_mask) as *const u8;
    let expected_gen = (arr_handle >> layout.arr_handle_gen_shift) as u16;
    let actual_gen = unsafe { *(hdr.offset(layout.arr_gen_offset as isize).cast::<u16>()) };
    if actual_gen != expected_gen {
        return None;
    }
    let kind_word = unsafe { *(hdr.offset(layout.arr_kind_offset as isize).cast::<usize>()) } as u64;
    let mode_u8 = (kind_word & (layout.arr_mode_mask_bits as u64)) as u8;
    let size = unsafe { *(hdr.offset(layout.arr_size_offset as isize).cast::<u32>()) };
    let data = unsafe { hdr.offset(layout.arr_data_offset as isize) };

    if mode_u8 == layout.arr_mode_i32 {
        if idx_u64 < (size >> 2) as u64 {
            let v = unsafe {
                (&*data.add((idx_u64 as usize) << 2).cast::<AtomicU32>()).load(Ordering::Relaxed)
            };
            return Some(AbiValue::from_i64(i64::from(v as i32)));
        }
    } else if mode_u8 == layout.arr_mode_i64 {
        if idx_u64 < (size >> 3) as u64 {
            let v = unsafe {
                (&*data.add((idx_u64 as usize) << 3).cast::<AtomicU64>()).load(Ordering::Relaxed)
            };
            return Some(AbiValue::from_i64(v as i64));
        }
    } else if mode_u8 == layout.arr_mode_f64 {
        if idx_u64 < (size >> 3) as u64 {
            let v = unsafe {
                (&*data.add((idx_u64 as usize) << 3).cast::<AtomicU64>()).load(Ordering::Relaxed)
            };
            return Some(AbiValue {
                tag: value_tag::F64,
                _pad: [0; 7],
                payload: v,
            });
        }
    } else if mode_u8 == layout.arr_mode_chars {
        if idx_u64 < (size >> 2) as u64 {
            let v = unsafe {
                (&*data.add((idx_u64 as usize) << 2).cast::<AtomicU32>()).load(Ordering::Relaxed)
            };
            return Some(AbiValue {
                tag: value_tag::CHAR,
                _pad: [0; 7],
                payload: u64::from(v),
            });
        }
    } else if mode_u8 == layout.arr_mode_ref {
        if idx_u64 < (size >> 3) as u64 {
            let raw = unsafe {
                (&*data.add((idx_u64 as usize) << 3).cast::<AtomicU64>()).load(Ordering::Acquire)
            };
            let rk = (raw & layout.ref_word_kind_mask) as usize;
            let tag = unsafe { *layout.kind_to_value_tag_ptr.add(rk) };
            if tag != layout.ref_word_slow_path_tag {
                return Some(AbiValue {
                    tag,
                    _pad: [0; 7],
                    payload: raw & !layout.ref_word_kind_mask,
                });
            }
        }
    }
    None
}

#[cfg(test)]
#[path = "index_get_tests.rs"]
mod tests;
