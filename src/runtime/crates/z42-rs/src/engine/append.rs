//! Shared guarded primitive-array append recognition and execution over flat
//! [`crate::engine::ir::IrFunction`] and [`crate::engine::layout::VmLayout`].
//!
//! Used by both `z42-interp` and `z42-jit` so direct calls to single-branch
//! append methods (such as `List<T>.Add`) execute in-place with zero callee
//! frame and zero Core FFI round-trips while preserving exact fallback
//! semantics on capacity growth, polymorphic receivers, or non-primitive arrays.

use core::ffi::c_void;
#[cfg(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little")))]
use core::sync::atomic::{AtomicU16, AtomicU32, AtomicU64, AtomicU8, Ordering};

use crate::engine::ir::{IrBlock, IrFunction, IrInsn, IrTerm};
use crate::engine::layout::VmLayout;
use z42_abi::types::{value_tag, AbiValue};

/// Sentinel value for [`GuardedAppend::fast_mono`] (unused `tid == u32::MAX`).
pub const MONO_EMPTY: u64 = u64::MAX;

/// A guarded primitive array store followed by a counter increment.
///
/// All four IC pointers belong to the callee's immutable flat [`IrFunction`].
/// On 64-bit hosts, [`fast_mono`](Self::fast_mono) caches the most recent
/// monomorphic `(tid, count_off, limit_off, arr_off)` tuple in a single atomic
/// word so steady-state appends replace four IC scans with one atomic load.
#[derive(Debug)]
pub struct GuardedAppend {
    pub count: *const c_void,
    pub limit: *const c_void,
    pub array: *const c_void,
    pub write: *const c_void,
    #[cfg(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little")))]
    fast_mono: AtomicU64,
}

// SAFETY: The four IC pointers reference Core's immutable `ResolvedTokens`
// entries owned by the module for the lifetime of the VM; `fast_mono` is an
// atomic cache.
unsafe impl Send for GuardedAppend {}
unsafe impl Sync for GuardedAppend {}

impl GuardedAppend {
    /// Construct a [`GuardedAppend`] from raw `FieldIc` pointers.
    #[inline]
    pub const fn new(
        count: *const c_void,
        limit: *const c_void,
        array: *const c_void,
        write: *const c_void,
    ) -> Self {
        Self {
            count,
            limit,
            array,
            write,
            #[cfg(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little")))]
            fast_mono: AtomicU64::new(MONO_EMPTY),
        }
    }

    /// Read the cached packed `(tid << 32 | count_off << 20 | limit_off << 10 | arr_off)` word,
    /// or [`MONO_EMPTY`] when unpopulated or on 32-bit hosts.
    #[inline]
    pub fn fast_mono_word(&self) -> u64 {
        #[cfg(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little")))]
        {
            self.fast_mono.load(Ordering::Relaxed)
        }
        #[cfg(not(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little"))))]
        {
            MONO_EMPTY
        }
    }

    /// Recognize the guarded-append IR shape from a flat [`IrFunction`]:
    ///
    /// - 2 params (`this`, `item`), no exceptions, `method_flags == 0`, `>= 2` blocks
    /// - entry block: `count = this.f1; limit = this.f2; flag = (count == limit); br.cond flag, grow, tail`
    /// - `tail` block (`!= 0`, `RetVoid`): `arr = this.f3; arr[count] = item; one = 1; next = count + one; this.f1 = next; ret`
    ///
    /// `reg_count` is the exclusive register-file length (`ir.max_reg` in
    /// `lower_function_for_interp`, `ir.max_reg + 1` in `lower_for_jit`).
    pub fn from_ir(ir: &IrFunction, reg_count: u32) -> Option<Self> {
        if ir.param_count != 2
            || ir.exceptions_len != 0
            || ir.method_flags != 0
            || ir.blocks_len < 2
        {
            return None;
        }
        // SAFETY: callers supply a validated flat `IrFunction` published by Core.
        let blocks = unsafe { ir.blocks() };
        let insns = unsafe { ir.insns() };
        let body = |b: &IrBlock| {
            insns
                .get(b.insns_start as usize..)?
                .get(..b.insns_len as usize)
        };
        let entry = blocks.first()?;
        let IrTerm::BrCond {
            cond, false_target, ..
        } = entry.terminator
        else {
            return None;
        };
        let tail = blocks.get(false_target as usize)?;
        if false_target == 0 || !matches!(tail.terminator, IrTerm::RetVoid) {
            return None;
        }
        use IrInsn::*;
        let [FieldGet {
            dst: count,
            obj: 0,
            ic_ptr: count_ic,
            ..
        }, FieldGet {
            dst: limit,
            obj: 0,
            ic_ptr: limit_ic,
            ..
        }, Eq { dst: flag, a, b }] = body(entry)?
        else {
            return None;
        };
        let [FieldGet {
            dst: array,
            obj: 0,
            ic_ptr: array_ic,
            ..
        }, ArraySet { arr, idx, val: 1 }, ConstI64 { dst: one, val: 1 }, Add {
            dst: next,
            a: index,
            b: increment,
        }, FieldSet {
            obj: 0,
            val,
            ic_ptr: write_ic,
            ..
        }] = body(tail)?
        else {
            return None;
        };
        // No temporary may clobber a live operand. The taken branch can do arbitrary
        // work (e.g. grow the array), so only the fall-through is eligible.
        if *a != *count
            || *b != *limit
            || *flag != cond
            || *array != *arr
            || *idx != *count
            || *index != *count
            || *increment != *one
            || *next != *val
            || [count, limit, flag, array, one, next]
                .iter()
                .any(|&&r| r < 2 || r >= reg_count)
            || [limit, flag, array, one].contains(&count)
        {
            return None;
        }
        Some(Self::new(*count_ic, *limit_ic, *array_ic, *write_ic))
    }

    /// Attempt to execute the guarded primitive-array append directly on `regs`.
    ///
    /// Returns `true` only when every guard (receiver object, warmed `FieldIc`s,
    /// `count < limit`, primitive array backing, in-bounds store) succeeds and
    /// both the element write and counter increment have completed. Returns
    /// `false` without mutating state on any miss so the caller can run the
    /// normal callee path.
    ///
    /// # Safety
    /// - `layout` must be the validated [`VmLayout`] of the active VM.
    /// - `regs` must be rooted in the active frame (no safepoints or allocations
    ///   occur inside this helper).
    #[inline]
    pub unsafe fn try_append(
        &self,
        layout: &VmLayout,
        regs: &[AbiValue],
        args: &[u32],
    ) -> bool {
        let &[receiver, source] = args else {
            return false;
        };
        let (Some(&obj), Some(&item)) = (regs.get(receiver as usize), regs.get(source as usize))
        else {
            return false;
        };
        unsafe { self.try_append_values(layout, obj, item) }
    }

    /// Execute the monomorphic primitive-array append fast path directly from a
    /// pre-cached 64-bit `mono` word (returned by [`Self::fast_mono_word`]).
    ///
    /// Returns `false` without mutating state on any type/receiver/bounds/capacity
    /// miss so the caller can fall back to the full path.
    ///
    /// # Safety
    /// - `layout` must be the validated [`VmLayout`] of the active VM.
    /// - `mono` must be `0` or a word produced by [`Self::fast_mono_word`] for the same VM.
    /// - `obj` and `item` must be rooted in the active frame.
    #[inline(always)]
    pub unsafe fn try_append_mono(
        layout: &VmLayout,
        mono: u64,
        obj: AbiValue,
        item: AbiValue,
    ) -> bool {
        #[cfg(not(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little"))))]
        {
            let _ = (layout, mono, obj, item);
            false
        }
        #[cfg(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little")))]
        {
            let item_tag = item.tag;
            if item_tag == value_tag::REF
                || obj.tag != value_tag::OBJECT
                || mono == 0
                || mono == MONO_EMPTY
            {
                return false;
            }
            let hdr = (obj.payload & layout.obj_handle_addr_mask) as *const u8;
            let td = unsafe {
                *(hdr
                    .offset(layout.obj_type_desc_offset as isize)
                    .cast::<*const u8>())
            };
            let tid = unsafe {
                *(td.offset(layout.obj_type_id_offset as isize).cast::<u32>())
            };
            if (mono >> 32) as u32 != tid {
                return false;
            }
            let fields = unsafe { hdr.offset(layout.obj_fields_offset as isize) };
            let count_off = ((mono >> 20) & 0xFFF) as usize;
            let limit_off = ((mono >> 10) & 0x3FF) as usize;
            let arr_off = (mono & 0x3FF) as usize;
            unsafe {
                append_at_offsets(
                    layout,
                    fields,
                    count_off,
                    limit_off,
                    arr_off,
                    item_tag,
                    item.payload,
                )
            }
        }
    }

    /// Resolve a monomorphic append receiver into `(count_cell, count, limit, arr_handle)`
    /// for batched counted append loops. Returns `None` on any guard miss or when `count >= limit`.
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
    ) -> Option<(*const AtomicU32, u32, u32, u64)> {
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
            let count_off = ((mono >> 20) & 0xFFF) as usize;
            let limit_off = ((mono >> 10) & 0x3FF) as usize;
            let arr_off = (mono & 0x3FF) as usize;
            let count_cell = unsafe { fields.add(count_off).cast::<AtomicU32>() };
            let count_u32 = unsafe { (&*count_cell).load(Ordering::Relaxed) };
            let limit_u32 =
                unsafe { (&*fields.add(limit_off).cast::<AtomicU32>()).load(Ordering::Relaxed) };
            if (count_u32 as i32) < 0 || (limit_u32 as i32) <= (count_u32 as i32) {
                return None;
            }
            let arr_raw =
                unsafe { (&*fields.add(arr_off).cast::<AtomicU64>()).load(Ordering::Acquire) };
            if (arr_raw & layout.ref_word_kind_mask) != layout.ref_word_rk_array {
                return None;
            }
            Some((
                count_cell,
                count_u32,
                limit_u32,
                arr_raw & !layout.ref_word_kind_mask,
            ))
        }
    }

    /// Execute the guarded primitive-array append directly on pre-fetched `(obj, item)` values.
    ///
    /// # Safety
    /// - `layout` must be the validated [`VmLayout`] of the active VM.
    /// - `obj` and `item` must be rooted in the active frame (no safepoints or allocations
    ///   occur inside this helper).
    #[inline]
    pub unsafe fn try_append_values(
        &self,
        layout: &VmLayout,
        obj: AbiValue,
        item: AbiValue,
    ) -> bool {
        #[cfg(not(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little"))))]
        {
            let _ = (layout, obj, item);
            false
        }
        #[cfg(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little")))]
        {
            let item_tag = item.tag;
            // REF needs copy-in and possibly writeback in a real frame.
            if item_tag == value_tag::REF || obj.tag != value_tag::OBJECT {
                return false;
            }
            let item_payload = item.payload;
            let Some((hdr, tid)) = (unsafe { object_header_and_tid_payload(layout, obj.payload) })
            else {
                return false;
            };
            let fields = unsafe { hdr.offset(layout.obj_fields_offset as isize) };

            let mono = self.fast_mono.load(Ordering::Relaxed);
            if mono != 0 && mono != MONO_EMPTY && (mono >> 32) as u32 == tid {
                let count_off = ((mono >> 20) & 0xFFF) as usize;
                let limit_off = ((mono >> 10) & 0x3FF) as usize;
                let arr_off = (mono & 0x3FF) as usize;
                return unsafe {
                    append_at_offsets(
                        layout,
                        fields,
                        count_off,
                        limit_off,
                        arr_off,
                        item_tag,
                        item_payload,
                    )
                };
            }

            unsafe {
                self.try_append_slow(layout, hdr, fields, tid, item_tag, item_payload)
            }
        }
    }

    #[cfg(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little")))]
    #[cold]
    unsafe fn try_append_slow(
        &self,
        layout: &VmLayout,
        hdr: *const u8,
        fields: *const u8,
        tid: u32,
        item_tag: u8,
        item_payload: u64,
    ) -> bool {
        let Some((kind, count_off)) = (unsafe { match_field_ic_tid(layout, tid, self.count) })
        else {
            return false;
        };
        if kind != layout.field_tag_i32 {
            return false;
        }
        let Some((limit_kind, limit_off)) =
            (unsafe { match_field_ic_tid(layout, tid, self.limit) })
        else {
            return false;
        };
        let Some((arr_kind, arr_off)) = (unsafe { match_field_ic_tid(layout, tid, self.array) })
        else {
            return false;
        };
        if arr_kind != layout.field_loc_kind_ref {
            return false;
        }
        // Validate the destination before any mutation.
        if unsafe { match_field_ic_tid(layout, tid, self.write) } != Some((kind, count_off)) {
            return false;
        }

        if limit_kind == layout.field_tag_i32 {
            if count_off < 4096 && limit_off < 1024 && arr_off < 1024 {
                let packed = ((tid as u64) << 32)
                    | ((count_off as u64) << 20)
                    | ((limit_off as u64) << 10)
                    | (arr_off as u64);
                self.fast_mono.store(packed, Ordering::Relaxed);
            }
            return unsafe {
                append_at_offsets(
                    layout,
                    fields,
                    count_off,
                    limit_off,
                    arr_off,
                    item_tag,
                    item_payload,
                )
            };
        }

        let Some(limit_u64) = (unsafe { read_int_field_u64(layout, hdr, limit_kind, limit_off) })
        else {
            return false;
        };
        let count_cell = unsafe { fields.add(count_off).cast::<AtomicU32>() };
        let count_u32 = unsafe { (&*count_cell).load(Ordering::Relaxed) };
        let count_u64 = (count_u32 as i32 as i64) as u64;
        if count_u64 >= limit_u64 {
            return false;
        }
        let arr_raw =
            unsafe { (&*fields.add(arr_off).cast::<AtomicU64>()).load(Ordering::Acquire) };
        let arr_rk = (arr_raw & layout.ref_word_kind_mask) as usize;
        let arr_tag = unsafe { *layout.kind_to_value_tag_ptr.add(arr_rk) };
        if arr_tag != value_tag::ARRAY {
            return false;
        }
        let arr_handle = arr_raw & !layout.ref_word_kind_mask;
        if !unsafe { try_array_set_prim_raw(layout, arr_handle, count_u64, item_tag, item_payload) }
        {
            return false;
        }
        unsafe { (&*count_cell).store(count_u32.wrapping_add(1), Ordering::Relaxed) };
        true
    }
}

#[cfg(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little")))]
#[inline(always)]
unsafe fn append_at_offsets(
    layout: &VmLayout,
    fields: *const u8,
    count_off: usize,
    limit_off: usize,
    arr_off: usize,
    item_tag: u8,
    item_payload: u64,
) -> bool {
    let count_cell = unsafe { fields.add(count_off).cast::<AtomicU32>() };
    let count_u32 = unsafe { (&*count_cell).load(Ordering::Relaxed) };
    let limit_u32 = unsafe { (&*fields.add(limit_off).cast::<AtomicU32>()).load(Ordering::Relaxed) };
    let count_u64 = (count_u32 as i32 as i64) as u64;
    let limit_u64 = (limit_u32 as i32 as i64) as u64;
    if count_u64 >= limit_u64 {
        return false;
    }
    let arr_raw = unsafe { (&*fields.add(arr_off).cast::<AtomicU64>()).load(Ordering::Acquire) };
    if (arr_raw & layout.ref_word_kind_mask) != layout.ref_word_rk_array {
        return false;
    }
    let arr_handle = arr_raw & !layout.ref_word_kind_mask;
    if !unsafe { try_array_set_prim_raw(layout, arr_handle, count_u64, item_tag, item_payload) } {
        return false;
    }
    unsafe { (&*count_cell).store(count_u32.wrapping_add(1), Ordering::Relaxed) };
    true
}

#[cfg(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little")))]
#[inline(always)]
pub(crate) unsafe fn object_header_and_tid_payload(
    layout: &VmLayout,
    payload: u64,
) -> Option<(*const u8, u32)> {
    let hdr = (payload & layout.obj_handle_addr_mask) as *const u8;
    let td = unsafe { *(hdr.offset(layout.obj_type_desc_offset as isize).cast::<*const u8>()) };
    let tid = unsafe { *(td.offset(layout.obj_type_id_offset as isize).cast::<u32>()) };
    if tid == layout.unresolved_token {
        return None;
    }
    Some((hdr, tid))
}

#[cfg(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little")))]
#[inline(always)]
pub(crate) unsafe fn match_field_ic_tid(
    layout: &VmLayout,
    tid: u32,
    ic_ptr: *const c_void,
) -> Option<(u8, usize)> {
    if ic_ptr.is_null() {
        return None;
    }
    let unresolved = layout.unresolved_token;
    let entries = ic_ptr.cast::<AtomicU64>();
    let w0 = unsafe { (&*entries).load(Ordering::Relaxed) };
    let tid0 = (w0 >> 32) as u32;
    if tid0 == tid {
        let kind = (w0 & 0xFF) as u8;
        let off = ((w0 >> layout.field_loc_offset_shift) & 0xFFFF) as usize;
        return Some((kind, off));
    }
    if tid0 == unresolved {
        return None;
    }
    let slots = layout.vcall_ic_slots as usize;
    for i in 1..slots {
        let entry_word = unsafe { (&*entries.add(i)).load(Ordering::Relaxed) };
        let slot_tid = (entry_word >> 32) as u32;
        if slot_tid == tid {
            let kind = (entry_word & 0xFF) as u8;
            let off = ((entry_word >> layout.field_loc_offset_shift) & 0xFFFF) as usize;
            return Some((kind, off));
        }
        if slot_tid == unresolved {
            return None;
        }
    }
    None
}

#[cfg(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little")))]
#[inline]
unsafe fn read_int_field_u64(
    layout: &VmLayout,
    hdr: *const u8,
    kind: u8,
    off: usize,
) -> Option<u64> {
    let cell = unsafe { hdr.offset(layout.obj_fields_offset as isize).add(off) };
    if kind == layout.field_tag_i32 {
        Some((unsafe { (&*cell.cast::<AtomicU32>()).load(Ordering::Relaxed) } as i32 as i64) as u64)
    } else if kind == layout.field_tag_i64 || kind == layout.field_tag_u64 {
        Some(unsafe { (&*cell.cast::<AtomicU64>()).load(Ordering::Relaxed) })
    } else if kind == layout.field_tag_u32 {
        Some(unsafe { (&*cell.cast::<AtomicU32>()).load(Ordering::Relaxed) } as u64)
    } else if kind == layout.field_tag_i8 {
        Some((unsafe { (&*cell.cast::<AtomicU8>()).load(Ordering::Relaxed) } as i8 as i64) as u64)
    } else if kind == layout.field_tag_u8 {
        Some(unsafe { (&*cell.cast::<AtomicU8>()).load(Ordering::Relaxed) } as u64)
    } else if kind == layout.field_tag_i16 {
        Some((unsafe { (&*cell.cast::<AtomicU16>()).load(Ordering::Relaxed) } as i16 as i64) as u64)
    } else if kind == layout.field_tag_u16 {
        Some(unsafe { (&*cell.cast::<AtomicU16>()).load(Ordering::Relaxed) } as u64)
    } else {
        None
    }
}

#[cfg(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little")))]
#[inline(always)]
unsafe fn try_array_set_prim_raw(
    layout: &VmLayout,
    arr_handle: u64,
    idx_u64: u64,
    val_tag: u8,
    val_payload: u64,
) -> bool {
    let hdr = (arr_handle & layout.arr_handle_addr_mask) as *const u8;
    let expected_gen = (arr_handle >> layout.arr_handle_gen_shift) as u16;
    let actual_gen = unsafe { *(hdr.offset(layout.arr_gen_offset as isize).cast::<u16>()) };
    if actual_gen != expected_gen {
        return false;
    }
    let kind_word = unsafe { *(hdr.offset(layout.arr_kind_offset as isize).cast::<usize>()) } as u64;
    let mode_u8 = (kind_word & (layout.arr_mode_mask_bits as u64)) as u8;
    let size = unsafe { *(hdr.offset(layout.arr_size_offset as isize).cast::<u32>()) };
    let data = unsafe { hdr.offset(layout.arr_data_offset as isize) };

    if mode_u8 == layout.arr_mode_i32 && val_tag == value_tag::I64 {
        if idx_u64 < (size >> 2) as u64 {
            unsafe {
                (&*data.add((idx_u64 as usize) << 2).cast::<AtomicU32>())
                    .store(val_payload as u32, Ordering::Relaxed);
            }
            return true;
        }
    } else if mode_u8 == layout.arr_mode_i64 && val_tag == value_tag::I64 {
        if idx_u64 < (size >> 3) as u64 {
            unsafe {
                (&*data.add((idx_u64 as usize) << 3).cast::<AtomicU64>())
                    .store(val_payload, Ordering::Relaxed);
            }
            return true;
        }
    } else if mode_u8 == layout.arr_mode_f64 && val_tag == value_tag::F64 {
        if idx_u64 < (size >> 3) as u64 {
            unsafe {
                (&*data.add((idx_u64 as usize) << 3).cast::<AtomicU64>())
                    .store(val_payload, Ordering::Relaxed);
            }
            return true;
        }
    } else if mode_u8 == layout.arr_mode_chars && val_tag == value_tag::CHAR {
        if idx_u64 < (size >> 2) as u64 {
            unsafe {
                (&*data.add((idx_u64 as usize) << 2).cast::<AtomicU32>())
                    .store(val_payload as u32, Ordering::Relaxed);
            }
            return true;
        }
    }
    false
}

#[cfg(test)]
#[path = "append_tests.rs"]
mod tests;
