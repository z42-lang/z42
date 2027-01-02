//! Inline `VmLayout`-driven memory fast paths for `z42-interp` (zero Core FFI).
//!
//! Mirrors the exact object, `FieldIc`, write-barrier, and heap-array layouts published
//! by Core in [`z42_rs::engine::layout::VmLayout`] (the same contract `z42-jit` emits native
//! code against). Every fast path validates its guards before touching memory and returns
//! `None` / `false` on any miss, polymorphic IC, write-barrier trigger, or 32-bit target
//! so the caller seamlessly falls back to Core's `*Service` entry point.

use core::ffi::c_void;
use core::sync::atomic::{AtomicU16, AtomicU32, AtomicU64, AtomicU8, Ordering};

use z42_rs::engine::ir::IrFunction;
use z42_rs::engine::layout::VmLayout;
use z42_abi::types::{value_tag, AbiValue};

const _: () = {
    assert!(core::mem::size_of::<AbiValue>() == 16);
    assert!(core::mem::align_of::<AbiValue>() == core::mem::align_of::<u64>());
    assert!(value_tag::I64 == 0);
};

#[inline(always)]
const fn tag_word(tag: u8) -> u64 {
    #[cfg(target_endian = "little")]
    {
        tag as u64
    }
    #[cfg(target_endian = "big")]
    {
        (tag as u64) << 56
    }
}

#[inline(always)]
pub(crate) unsafe fn reg_tag(regs: *const AbiValue, r: u16) -> u8 {
    unsafe { (*regs.add(usize::from(r))).tag }
}

#[inline(always)]
pub(crate) unsafe fn reg_payload(regs: *const AbiValue, r: u16) -> u64 {
    unsafe { (*regs.add(usize::from(r))).payload }
}

#[inline(always)]
pub(crate) unsafe fn both_i64(regs: *const AbiValue, a: u16, b: u16) -> bool {
    (unsafe { reg_tag(regs, a) } | unsafe { reg_tag(regs, b) }) == 0
}

#[inline(always)]
pub(crate) unsafe fn both_tag(regs: *const AbiValue, a: u16, b: u16, tag: u8) -> bool {
    ((unsafe { reg_tag(regs, a) } ^ tag) | (unsafe { reg_tag(regs, b) } ^ tag)) == 0
}

/// Write `(tag, [0; 7], payload)` to `regs[r]` as two aligned 64-bit stores,
/// avoiding stack-spilled 7-byte padding construction and partial-store forwarding stalls.
#[inline(always)]
pub(crate) unsafe fn write_reg_raw(regs: *mut AbiValue, r: u16, tag: u8, payload: u64) {
    let p = unsafe { regs.add(usize::from(r)).cast::<u64>() };
    unsafe {
        *p = tag_word(tag);
        *p.add(1) = payload;
    }
}

#[inline(always)]
pub(crate) unsafe fn write_reg_i64(regs: *mut AbiValue, r: u16, val: i64) {
    unsafe { write_reg_raw(regs, r, value_tag::I64, val as u64) };
}

#[inline(always)]
pub(crate) unsafe fn write_reg_f64_bits(regs: *mut AbiValue, r: u16, bits: u64) {
    unsafe { write_reg_raw(regs, r, value_tag::F64, bits) };
}

#[inline(always)]
pub(crate) unsafe fn write_reg_bool(regs: *mut AbiValue, r: u16, val: bool) {
    unsafe { write_reg_raw(regs, r, value_tag::BOOL, u64::from(val)) };
}

#[inline(always)]
pub(crate) unsafe fn copy_reg_raw(regs: *mut AbiValue, dst: u16, src: u16) {
    let s = unsafe { regs.add(usize::from(src)).cast::<u64>() };
    let w0 = unsafe { *s };
    let w1 = unsafe { *s.add(1) };
    let d = unsafe { regs.add(usize::from(dst)).cast::<u64>() };
    unsafe {
        *d = w0;
        *d.add(1) = w1;
    }
}

/// Extract the resolved `TypeId` from a heap `Object` payload, returning `None` when the
/// type carries `unresolved_token` (delegates to shared `z42_rs::engine::layout` primitive).
#[inline(always)]
pub(crate) unsafe fn object_type_id(layout: &VmLayout, payload: u64) -> Option<u32> {
    unsafe { z42_rs::engine::layout::object_type_id_payload(layout, payload) }
}

/// Decode a single `FieldIcEntry` monomorphic hit on a heap `Object` receiver
/// (used for `direct_reader.entry` and `VCallIc::field_reader`).
#[inline(always)]
unsafe fn guard_field_ic_mono(
    layout: &VmLayout,
    obj: AbiValue,
    entry_ptr: *const c_void,
) -> Option<(*const u8, u8, usize)> {
    #[cfg(not(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little"))))]
    {
        let _ = (layout, obj, entry_ptr);
        return None;
    }
    #[cfg(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little")))]
    {
        if obj.tag != value_tag::OBJECT || entry_ptr.is_null() {
            return None;
        }
        let (hdr, tid) = unsafe { object_header_and_tid_payload(layout, obj.payload) }?;
        let entry_word = unsafe { (&*entry_ptr.cast::<AtomicU64>()).load(Ordering::Relaxed) };
        if (entry_word >> 32) != tid as u64 {
            return None;
        }
        let kind = (entry_word & 0xFF) as u8;
        let off = ((entry_word >> layout.field_loc_offset_shift) & 0xFFFF) as usize;
        Some((hdr, kind, off))
    }
}

/// Extract `(header_ptr, type_id)` from a verified `OBJECT` handle payload.
#[cfg(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little")))]
#[inline(always)]
unsafe fn object_header_and_tid_payload(layout: &VmLayout, payload: u64) -> Option<(*const u8, u32)> {
    let hdr = (payload & layout.obj_handle_addr_mask) as *const u8;
    let td = unsafe { *(hdr.offset(layout.obj_type_desc_offset as isize).cast::<*const u8>()) };
    let tid = unsafe { *(td.offset(layout.obj_type_id_offset as isize).cast::<u32>()) };
    if tid == layout.unresolved_token {
        return None;
    }
    Some((hdr, tid))
}

/// Extract `(header_ptr, type_id)` from a heap `Object` receiver once.
#[cfg(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little")))]
#[inline(always)]
unsafe fn object_header_and_tid(layout: &VmLayout, obj: AbiValue) -> Option<(*const u8, u32)> {
    if obj.tag != value_tag::OBJECT {
        return None;
    }
    unsafe { object_header_and_tid_payload(layout, obj.payload) }
}

/// Match a pre-extracted receiver `tid` against all `IC_SLOTS` entries of `ic_ptr`
/// (peeling slot 0 for the common monomorphic case).
#[cfg(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little")))]
#[inline(always)]
unsafe fn match_field_ic_tid(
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

/// Decode a polymorphic `FieldIc` hit on a heap `Object` receiver by scanning all `IC_SLOTS`
/// entries with early exit on `unresolved_token` (slot 0 hits in a single compare).
#[inline(always)]
unsafe fn guard_field_ic_poly(
    layout: &VmLayout,
    obj: AbiValue,
    ic_ptr: *const c_void,
) -> Option<(*const u8, u8, usize)> {
    #[cfg(not(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little"))))]
    {
        let _ = (layout, obj, ic_ptr);
        return None;
    }
    #[cfg(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little")))]
    {
        let (hdr, tid) = unsafe { object_header_and_tid(layout, obj) }?;
        let (kind, off) = unsafe { match_field_ic_tid(layout, tid, ic_ptr) }?;
        Some((hdr, kind, off))
    }
}

#[inline(always)]
unsafe fn read_field_cell_into(
    layout: &VmLayout,
    regs: *mut AbiValue,
    dst: u16,
    hdr: *const u8,
    kind: u8,
    off: usize,
) -> bool {
    let cell = unsafe { hdr.offset(layout.obj_fields_offset as isize).add(off) };

    if kind == layout.field_loc_kind_ref {
        let raw = unsafe { (&*cell.cast::<AtomicU64>()).load(Ordering::Acquire) };
        let rk = (raw & layout.ref_word_kind_mask) as usize;
        let tag = unsafe { *layout.kind_to_value_tag_ptr.add(rk) };
        if tag == layout.ref_word_slow_path_tag {
            return false;
        }
        unsafe { write_reg_raw(regs, dst, tag, raw & !layout.ref_word_kind_mask) };
        return true;
    }
    if kind == layout.field_tag_i32 {
        let v = unsafe { (&*cell.cast::<AtomicU32>()).load(Ordering::Relaxed) } as i32 as i64;
        unsafe { write_reg_i64(regs, dst, v) };
        return true;
    }
    if kind == layout.field_tag_i64 || kind == layout.field_tag_u64 {
        let v = unsafe { (&*cell.cast::<AtomicU64>()).load(Ordering::Relaxed) };
        unsafe { write_reg_raw(regs, dst, value_tag::I64, v) };
        return true;
    }
    if kind == layout.field_tag_f64 {
        let bits = unsafe { (&*cell.cast::<AtomicU64>()).load(Ordering::Relaxed) };
        unsafe { write_reg_f64_bits(regs, dst, bits) };
        return true;
    }
    if kind == layout.field_tag_bool {
        let b = unsafe { (&*cell.cast::<AtomicU8>()).load(Ordering::Relaxed) } != 0;
        unsafe { write_reg_bool(regs, dst, b) };
        return true;
    }
    if kind == layout.field_tag_u32 {
        let v = unsafe { (&*cell.cast::<AtomicU32>()).load(Ordering::Relaxed) } as u64;
        unsafe { write_reg_raw(regs, dst, value_tag::I64, v) };
        return true;
    }
    if kind == layout.field_tag_char {
        let c = unsafe { (&*cell.cast::<AtomicU32>()).load(Ordering::Relaxed) } as u64;
        unsafe { write_reg_raw(regs, dst, value_tag::CHAR, c) };
        return true;
    }
    if kind == layout.field_tag_i8 {
        let v = unsafe { (&*cell.cast::<AtomicU8>()).load(Ordering::Relaxed) } as i8 as i64;
        unsafe { write_reg_i64(regs, dst, v) };
        return true;
    }
    if kind == layout.field_tag_u8 {
        let v = unsafe { (&*cell.cast::<AtomicU8>()).load(Ordering::Relaxed) } as u64;
        unsafe { write_reg_raw(regs, dst, value_tag::I64, v) };
        return true;
    }
    if kind == layout.field_tag_i16 {
        let v = unsafe { (&*cell.cast::<AtomicU16>()).load(Ordering::Relaxed) } as i16 as i64;
        unsafe { write_reg_i64(regs, dst, v) };
        return true;
    }
    if kind == layout.field_tag_u16 {
        let v = unsafe { (&*cell.cast::<AtomicU16>()).load(Ordering::Relaxed) } as u64;
        unsafe { write_reg_raw(regs, dst, value_tag::I64, v) };
        return true;
    }
    false
}

#[inline(always)]
unsafe fn read_field_cell(layout: &VmLayout, hdr: *const u8, kind: u8, off: usize) -> Option<AbiValue> {
    let mut out = AbiValue::NULL;
    if unsafe { read_field_cell_into(layout, &mut out, 0, hdr, kind, off) } {
        Some(out)
    } else {
        None
    }
}

/// Inline monomorphic single-entry `FieldGet` for `VCall` 0-arg `field_reader_entry_ptr`
/// and `Call` `direct_reader.entry` getters.
#[inline(always)]
pub(crate) unsafe fn try_inline_field_get_mono(
    layout: &VmLayout,
    obj: AbiValue,
    entry_ptr: *const c_void,
) -> Option<AbiValue> {
    let (hdr, kind, off) = unsafe { guard_field_ic_mono(layout, obj, entry_ptr) }?;
    unsafe { read_field_cell(layout, hdr, kind, off) }
}

/// Inline polymorphic `FieldGet` across all `FieldIc` slots.
#[inline(always)]
pub(crate) unsafe fn try_inline_field_get(
    layout: &VmLayout,
    obj: AbiValue,
    ic_ptr: *const c_void,
) -> Option<AbiValue> {
    let (hdr, kind, off) = unsafe { guard_field_ic_poly(layout, obj, ic_ptr) }?;
    unsafe { read_field_cell(layout, hdr, kind, off) }
}

/// Inline polymorphic `FieldSet` for primitive fields (zero barrier) and barrier-free
/// reference fields (null store, non-generational, young owner, already-remembered owner,
/// or old-to-old store with no SATB marking active).
#[inline(always)]
pub(crate) unsafe fn try_inline_field_set(
    layout: &VmLayout,
    ir: &IrFunction,
    obj: AbiValue,
    val: AbiValue,
    ic_ptr: *const c_void,
) -> bool {
    let Some((hdr, kind, off)) = (unsafe { guard_field_ic_poly(layout, obj, ic_ptr) }) else {
        return false;
    };
    let cell = unsafe { hdr.offset(layout.obj_fields_offset as isize).add(off) };

    if kind == layout.field_loc_kind_ref {
        let Some(word) = (unsafe {
            try_pack_ref_word_for_store::<true>(layout, ir, hdr, val.tag, val.payload)
        }) else {
            return false;
        };
        // Match Cells::store_ref_word even when the GC barrier can be elided.
        unsafe { (&*cell.cast::<AtomicU64>()).store(word, Ordering::Release) };
        return true;
    }

    if kind == layout.field_tag_i32 || kind == layout.field_tag_u32 {
        if val.tag != value_tag::I64 {
            return false;
        }
        unsafe { (&*cell.cast::<AtomicU32>()).store(val.payload as u32, Ordering::Relaxed) };
        return true;
    }
    if kind == layout.field_tag_i64 || kind == layout.field_tag_u64 {
        if val.tag != value_tag::I64 {
            return false;
        }
        unsafe { (&*cell.cast::<AtomicU64>()).store(val.payload, Ordering::Relaxed) };
        return true;
    }
    if kind == layout.field_tag_f64 {
        if val.tag != value_tag::F64 {
            return false;
        }
        unsafe { (&*cell.cast::<AtomicU64>()).store(val.payload, Ordering::Relaxed) };
        return true;
    }
    if kind == layout.field_tag_bool {
        if val.tag != value_tag::BOOL {
            return false;
        }
        unsafe {
            (&*cell.cast::<AtomicU8>())
                .store(u8::from((val.payload as u8) != 0), Ordering::Relaxed);
        }
        return true;
    }
    if kind == layout.field_tag_char {
        if val.tag != value_tag::CHAR {
            return false;
        }
        unsafe { (&*cell.cast::<AtomicU32>()).store(val.payload as u32, Ordering::Relaxed) };
        return true;
    }
    if kind == layout.field_tag_i8 || kind == layout.field_tag_u8 {
        if val.tag != value_tag::I64 {
            return false;
        }
        unsafe { (&*cell.cast::<AtomicU8>()).store(val.payload as u8, Ordering::Relaxed) };
        return true;
    }
    if kind == layout.field_tag_i16 || kind == layout.field_tag_u16 {
        if val.tag != value_tag::I64 {
            return false;
        }
        unsafe { (&*cell.cast::<AtomicU16>()).store(val.payload as u16, Ordering::Relaxed) };
        return true;
    }
    false
}

/// Fast 1-field primitive constructor store from a packed
/// `(tid << 32 | arg_reg << 16 | field_kind << 8 | field_off)` word.
#[inline(always)]
pub(crate) unsafe fn try_store_prim_mono(
    layout: &VmLayout,
    mono: u64,
    obj: AbiValue,
    regs: *const AbiValue,
) -> bool {
    #[cfg(not(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little"))))]
    {
        let _ = (layout, mono, obj, regs);
        false
    }
    #[cfg(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little")))]
    {
        if obj.tag != value_tag::OBJECT {
            return false;
        }
        let hdr = (obj.payload & layout.obj_handle_addr_mask) as *const u8;
        let td = unsafe {
            *(hdr
                .offset(layout.obj_type_desc_offset as isize)
                .cast::<*const u8>())
        };
        let tid = unsafe { *(td.offset(layout.obj_type_id_offset as isize).cast::<u32>()) };
        if (mono >> 32) as u32 != tid {
            return false;
        }
        let arg_reg = ((mono >> 16) & 0xFFFF) as u16;
        let kind = ((mono >> 8) & 0xFF) as u8;
        let off = (mono & 0xFF) as usize;
        let val = unsafe { *regs.add(usize::from(arg_reg)) };
        let cell = unsafe { hdr.offset(layout.obj_fields_offset as isize).add(off) };
        if kind == layout.field_tag_i32 || kind == layout.field_tag_u32 {
            if val.tag != value_tag::I64 {
                return false;
            }
            unsafe { (&*cell.cast::<AtomicU32>()).store(val.payload as u32, Ordering::Relaxed) };
            return true;
        }
        if kind == layout.field_tag_i64 || kind == layout.field_tag_u64 {
            if val.tag != value_tag::I64 {
                return false;
            }
            unsafe { (&*cell.cast::<AtomicU64>()).store(val.payload, Ordering::Relaxed) };
            return true;
        }
        if kind == layout.field_tag_f64 {
            if val.tag != value_tag::F64 {
                return false;
            }
            unsafe { (&*cell.cast::<AtomicU64>()).store(val.payload, Ordering::Relaxed) };
            return true;
        }
        if kind == layout.field_tag_bool {
            if val.tag != value_tag::BOOL {
                return false;
            }
            unsafe {
                (&*cell.cast::<AtomicU8>())
                    .store(u8::from((val.payload as u8) != 0), Ordering::Relaxed);
            }
            return true;
        }
        if kind == layout.field_tag_char {
            if val.tag != value_tag::CHAR {
                return false;
            }
            unsafe { (&*cell.cast::<AtomicU32>()).store(val.payload as u32, Ordering::Relaxed) };
            return true;
        }
        if kind == layout.field_tag_i8 || kind == layout.field_tag_u8 {
            if val.tag != value_tag::I64 {
                return false;
            }
            unsafe { (&*cell.cast::<AtomicU8>()).store(val.payload as u8, Ordering::Relaxed) };
            return true;
        }
        if kind == layout.field_tag_i16 || kind == layout.field_tag_u16 {
            if val.tag != value_tag::I64 {
                return false;
            }
            unsafe { (&*cell.cast::<AtomicU16>()).store(val.payload as u16, Ordering::Relaxed) };
            return true;
        }
        false
    }
}

/// Cold packer for [`try_store_prim_mono`] once a 1-field primitive constructor store hits.
#[cold]
pub(crate) unsafe fn try_pack_prim_mono_store(
    layout: &VmLayout,
    obj: AbiValue,
    arg_reg: u32,
    ic_ptr: *const c_void,
) -> Option<u64> {
    #[cfg(not(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little"))))]
    {
        let _ = (layout, obj, arg_reg, ic_ptr);
        None
    }
    #[cfg(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little")))]
    {
        if arg_reg > u32::from(u16::MAX) {
            return None;
        }
        let (hdr, kind, off) = unsafe { guard_field_ic_poly(layout, obj, ic_ptr)? };
        if kind == layout.field_loc_kind_ref || off >= 256 {
            return None;
        }
        let td = unsafe {
            *(hdr
                .offset(layout.obj_type_desc_offset as isize)
                .cast::<*const u8>())
        };
        let tid = unsafe { *(td.offset(layout.obj_type_id_offset as isize).cast::<u32>()) };
        let packed = ((tid as u64) << 32)
            | ((arg_reg as u64) << 16)
            | ((kind as u64) << 8)
            | (off as u64);
        (packed != 0 && packed != z42_rs::engine::append::MONO_EMPTY).then_some(packed)
    }
}

#[inline(always)]
pub(crate) unsafe fn try_field_set_reg(
    layout: &VmLayout,
    ir: &IrFunction,
    regs: *const AbiValue,
    obj: u16,
    val: u16,
    ic_ptr: *const c_void,
) -> bool {
    let ov = AbiValue {
        tag: unsafe { reg_tag(regs, obj) },
        _pad: [0; 7],
        payload: unsafe { reg_payload(regs, obj) },
    };
    let vv = AbiValue {
        tag: unsafe { reg_tag(regs, val) },
        _pad: [0; 7],
        payload: unsafe { reg_payload(regs, val) },
    };
    unsafe { try_inline_field_set(layout, ir, ov, vv, ic_ptr) }
}

/// Validate a verified `ARRAY` handle payload (live generation) and return `(header_ptr, mode, payload_size)`.
#[cfg(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little")))]
#[inline(always)]
pub(super) unsafe fn guard_array_payload(layout: &VmLayout, handle: u64) -> Option<(*const u8, u64, u32)> {
    let hdr = (handle & layout.arr_handle_addr_mask) as *const u8;
    let expected_gen = (handle >> layout.arr_handle_gen_shift) as u16;
    let actual_gen = unsafe { *(hdr.offset(layout.arr_gen_offset as isize).cast::<u16>()) };
    if actual_gen != expected_gen {
        return None;
    }
    let kind_word = unsafe { *(hdr.offset(layout.arr_kind_offset as isize).cast::<usize>()) } as u64;
    let mode = kind_word & (layout.arr_mode_mask_bits as u64);
    let size = unsafe { *(hdr.offset(layout.arr_size_offset as isize).cast::<u32>()) };
    Some((hdr, mode, size))
}

/// Validate a verified `ARRAY` handle and return `(data_ptr, mode, byte_size)`.
#[inline(always)]
pub(crate) unsafe fn guard_array_data(
    layout: &VmLayout,
    handle: u64,
) -> Option<(*const u8, u8, u32)> {
    #[cfg(not(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little"))))]
    {
        let _ = (layout, handle);
        None
    }
    #[cfg(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little")))]
    {
        let (hdr, mode, size) = unsafe { guard_array_payload(layout, handle) }?;
        let data = unsafe { hdr.offset(layout.arr_data_offset as isize) };
        Some((data, mode as u8, size))
    }
}

#[cfg(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little")))]
#[inline(always)]
unsafe fn try_array_len_payload(layout: &VmLayout, handle: u64) -> Option<i64> {
    let (_, mode, size) = unsafe { guard_array_payload(layout, handle) }?;
    if mode >= layout.arr_struct_mode as u64 {
        return None;
    }
    let shift = ((layout.arr_packed_shifts as u64) >> (mode << 2)) & 0xF;
    Some((size >> shift) as i64)
}

/// Inline heap array length read (for `ArrayLen` and `FieldGet` `"Length"` / `"Count"`).
#[inline(always)]
pub(crate) unsafe fn try_inline_array_len(layout: &VmLayout, arr: AbiValue) -> Option<i64> {
    #[cfg(not(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little"))))]
    {
        let _ = (layout, arr);
        None
    }
    #[cfg(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little")))]
    {
        if arr.tag != value_tag::ARRAY {
            return None;
        }
        unsafe { try_array_len_payload(layout, arr.payload) }
    }
}

#[inline(always)]
pub(crate) unsafe fn try_array_len_reg(
    layout: &VmLayout,
    regs: *mut AbiValue,
    dst: u16,
    arr: u16,
) -> bool {
    #[cfg(not(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little"))))]
    {
        let _ = (layout, regs, dst, arr);
        false
    }
    #[cfg(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little")))]
    {
        if unsafe { reg_tag(regs, arr) } != value_tag::ARRAY {
            return false;
        }
        let handle = unsafe { reg_payload(regs, arr) };
        let Some(len) = (unsafe { try_array_len_payload(layout, handle) }) else {
            return false;
        };
        unsafe { write_reg_i64(regs, dst, len) };
        true
    }
}

#[inline(always)]
pub(crate) unsafe fn try_field_get_reg(
    layout: &VmLayout,
    regs: *mut AbiValue,
    dst: u16,
    obj: u16,
    ic_ptr: *const c_void,
    is_len_name: bool,
) -> bool {
    #[cfg(not(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little"))))]
    {
        let _ = (layout, regs, dst, obj, ic_ptr, is_len_name);
        false
    }
    #[cfg(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little")))]
    {
        let otag = unsafe { reg_tag(regs, obj) };
        let opayload = unsafe { reg_payload(regs, obj) };
        if is_len_name && otag == value_tag::ARRAY {
            let Some(len) = (unsafe { try_array_len_payload(layout, opayload) }) else {
                return false;
            };
            unsafe { write_reg_i64(regs, dst, len) };
            return true;
        }
        if otag != value_tag::OBJECT {
            return false;
        }
        let Some((hdr, tid)) = (unsafe { object_header_and_tid_payload(layout, opayload) }) else {
            return false;
        };
        let Some((kind, off)) = (unsafe { match_field_ic_tid(layout, tid, ic_ptr) }) else {
            return false;
        };
        unsafe { read_field_cell_into(layout, regs, dst, hdr, kind, off) }
    }
}

/// Load a sign-extended `i32[]` element without writing a destination register.
#[inline(always)]
pub(crate) unsafe fn try_load_array_i32_reg(
    layout: &VmLayout,
    regs: *const AbiValue,
    arr: u16,
    idx: u16,
) -> Option<i64> {
    #[cfg(not(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little"))))]
    {
        let _ = (layout, regs, arr, idx);
        None
    }
    #[cfg(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little")))]
    {
        if unsafe { reg_tag(regs, idx) } != value_tag::I64
            || unsafe { reg_tag(regs, arr) } != value_tag::ARRAY
        {
            return None;
        }
        let handle = unsafe { reg_payload(regs, arr) };
        let idx_u64 = unsafe { reg_payload(regs, idx) };
        let (hdr, mode, size) = unsafe { guard_array_payload(layout, handle) }?;
        if mode as u8 != layout.arr_mode_i32 || idx_u64 >= (size >> 2) as u64 {
            return None;
        }
        let data = unsafe { hdr.offset(layout.arr_data_offset as isize) };
        let v = unsafe {
            (&*data.add((idx_u64 as usize) << 2).cast::<AtomicU32>()).load(Ordering::Relaxed)
        } as i32 as i64;
        Some(v)
    }
}

/// Direct-to-register specialized `i32[]` element load (`reg_types[dst] == IrType::I32`).
#[inline(always)]
pub(crate) unsafe fn try_array_get_i32_reg(
    layout: &VmLayout,
    regs: *mut AbiValue,
    dst: u16,
    arr: u16,
    idx: u16,
) -> bool {
    if let Some(v) = unsafe { try_load_array_i32_reg(layout, regs, arr, idx) } {
        unsafe { write_reg_i64(regs, dst, v) };
        true
    } else {
        false
    }
}

/// Direct-to-register specialized `i64[]` / `u64[]` element load.
#[inline(always)]
pub(crate) unsafe fn try_array_get_i64_reg(
    layout: &VmLayout,
    regs: *mut AbiValue,
    dst: u16,
    arr: u16,
    idx: u16,
) -> bool {
    #[cfg(not(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little"))))]
    {
        let _ = (layout, regs, dst, arr, idx);
        false
    }
    #[cfg(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little")))]
    {
        if unsafe { reg_tag(regs, idx) } != value_tag::I64
            || unsafe { reg_tag(regs, arr) } != value_tag::ARRAY
        {
            return false;
        }
        let handle = unsafe { reg_payload(regs, arr) };
        let idx_u64 = unsafe { reg_payload(regs, idx) };
        let Some((hdr, mode, size)) = (unsafe { guard_array_payload(layout, handle) }) else {
            return false;
        };
        if mode as u8 != layout.arr_mode_i64 || idx_u64 >= (size >> 3) as u64 {
            return false;
        }
        let data = unsafe { hdr.offset(layout.arr_data_offset as isize) };
        let v = unsafe {
            (&*data.add((idx_u64 as usize) << 3).cast::<AtomicU64>()).load(Ordering::Relaxed)
        };
        unsafe { write_reg_raw(regs, dst, value_tag::I64, v) };
        true
    }
}

/// Direct-to-register specialized `f64[]` element load.
#[inline(always)]
pub(crate) unsafe fn try_array_get_f64_reg(
    layout: &VmLayout,
    regs: *mut AbiValue,
    dst: u16,
    arr: u16,
    idx: u16,
) -> bool {
    #[cfg(not(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little"))))]
    {
        let _ = (layout, regs, dst, arr, idx);
        false
    }
    #[cfg(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little")))]
    {
        if unsafe { reg_tag(regs, idx) } != value_tag::I64
            || unsafe { reg_tag(regs, arr) } != value_tag::ARRAY
        {
            return false;
        }
        let handle = unsafe { reg_payload(regs, arr) };
        let idx_u64 = unsafe { reg_payload(regs, idx) };
        let Some((hdr, mode, size)) = (unsafe { guard_array_payload(layout, handle) }) else {
            return false;
        };
        if mode as u8 != layout.arr_mode_f64 || idx_u64 >= (size >> 3) as u64 {
            return false;
        }
        let data = unsafe { hdr.offset(layout.arr_data_offset as isize) };
        let bits = unsafe {
            (&*data.add((idx_u64 as usize) << 3).cast::<AtomicU64>()).load(Ordering::Relaxed)
        };
        unsafe { write_reg_f64_bits(regs, dst, bits) };
        true
    }
}

/// Direct-to-register specialized reference-array element load.
#[inline(always)]
pub(crate) unsafe fn try_array_get_ref_reg(
    layout: &VmLayout,
    regs: *mut AbiValue,
    dst: u16,
    arr: u16,
    idx: u16,
) -> bool {
    #[cfg(not(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little"))))]
    {
        let _ = (layout, regs, dst, arr, idx);
        false
    }
    #[cfg(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little")))]
    {
        if unsafe { reg_tag(regs, idx) } != value_tag::I64
            || unsafe { reg_tag(regs, arr) } != value_tag::ARRAY
        {
            return false;
        }
        let handle = unsafe { reg_payload(regs, arr) };
        let idx_u64 = unsafe { reg_payload(regs, idx) };
        let Some((hdr, mode, size)) = (unsafe { guard_array_payload(layout, handle) }) else {
            return false;
        };
        if mode as u8 != layout.arr_mode_ref || idx_u64 >= (size >> 3) as u64 {
            return false;
        }
        let data = unsafe { hdr.offset(layout.arr_data_offset as isize) };
        let raw = unsafe {
            (&*data.add((idx_u64 as usize) << 3).cast::<AtomicU64>()).load(Ordering::Acquire)
        };
        let rk = (raw & layout.ref_word_kind_mask) as usize;
        let tag = unsafe { *layout.kind_to_value_tag_ptr.add(rk) };
        if tag == layout.ref_word_slow_path_tag {
            return false;
        }
        unsafe { write_reg_raw(regs, dst, tag, raw & !layout.ref_word_kind_mask) };
        true
    }
}

#[cfg(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little")))]
#[inline(always)]
unsafe fn array_get_into(
    layout: &VmLayout,
    regs: *mut AbiValue,
    dst: u16,
    arr_handle: u64,
    idx_u64: u64,
) -> bool {
    let Some((hdr, mode, size)) = (unsafe { guard_array_payload(layout, arr_handle) }) else {
        return false;
    };
    let data = unsafe { hdr.offset(layout.arr_data_offset as isize) };
    let mode_u8 = mode as u8;

    if mode_u8 == layout.arr_mode_i32 {
        if idx_u64 >= (size >> 2) as u64 {
            return false;
        }
        let v = unsafe {
            (&*data.add((idx_u64 as usize) << 2).cast::<AtomicU32>()).load(Ordering::Relaxed)
        } as i32 as i64;
        unsafe { write_reg_i64(regs, dst, v) };
        return true;
    }
    if mode_u8 == layout.arr_mode_ref {
        if idx_u64 >= (size >> 3) as u64 {
            return false;
        }
        let raw = unsafe {
            (&*data.add((idx_u64 as usize) << 3).cast::<AtomicU64>()).load(Ordering::Acquire)
        };
        let rk = (raw & layout.ref_word_kind_mask) as usize;
        let tag = unsafe { *layout.kind_to_value_tag_ptr.add(rk) };
        if tag == layout.ref_word_slow_path_tag {
            return false;
        }
        unsafe { write_reg_raw(regs, dst, tag, raw & !layout.ref_word_kind_mask) };
        return true;
    }
    if mode_u8 == layout.arr_mode_i64 {
        if idx_u64 >= (size >> 3) as u64 {
            return false;
        }
        let v = unsafe {
            (&*data.add((idx_u64 as usize) << 3).cast::<AtomicU64>()).load(Ordering::Relaxed)
        };
        unsafe { write_reg_raw(regs, dst, value_tag::I64, v) };
        return true;
    }
    if mode_u8 == layout.arr_mode_f64 {
        if idx_u64 >= (size >> 3) as u64 {
            return false;
        }
        let bits = unsafe {
            (&*data.add((idx_u64 as usize) << 3).cast::<AtomicU64>()).load(Ordering::Relaxed)
        };
        unsafe { write_reg_f64_bits(regs, dst, bits) };
        return true;
    }
    if mode_u8 == layout.arr_mode_chars {
        if idx_u64 >= (size >> 2) as u64 {
            return false;
        }
        let c = unsafe {
            (&*data.add((idx_u64 as usize) << 2).cast::<AtomicU32>()).load(Ordering::Relaxed)
        } as u64;
        unsafe { write_reg_raw(regs, dst, value_tag::CHAR, c) };
        return true;
    }
    if mode_u8 == layout.arr_mode_bytes {
        if idx_u64 >= size as u64 {
            return false;
        }
        let b = unsafe {
            (&*data.add(idx_u64 as usize).cast::<AtomicU8>()).load(Ordering::Relaxed)
        } as i64;
        unsafe { write_reg_i64(regs, dst, b) };
        return true;
    }
    false
}

#[inline(always)]
pub(crate) unsafe fn try_array_get_reg(
    layout: &VmLayout,
    regs: *mut AbiValue,
    dst: u16,
    arr: u16,
    idx: u16,
) -> bool {
    #[cfg(not(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little"))))]
    {
        let _ = (layout, regs, dst, arr, idx);
        false
    }
    #[cfg(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little")))]
    {
        if unsafe { reg_tag(regs, idx) } != value_tag::I64
            || unsafe { reg_tag(regs, arr) } != value_tag::ARRAY
        {
            return false;
        }
        let handle = unsafe { reg_payload(regs, arr) };
        let idx_u64 = unsafe { reg_payload(regs, idx) };
        unsafe { array_get_into(layout, regs, dst, handle, idx_u64) }
    }
}

/// Inline heap array element load for `I32`, `I64`, `Chars`, `F64`, and `Ref` modes.
/// Any out-of-bounds index, stale handle, unsupported mode, or slow-path ref word returns `None`.
#[inline(always)]
pub(crate) unsafe fn try_inline_array_get(
    layout: &VmLayout,
    arr: AbiValue,
    idx_val: AbiValue,
) -> Option<AbiValue> {
    #[cfg(not(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little"))))]
    {
        let _ = (layout, arr, idx_val);
        None
    }
    #[cfg(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little")))]
    {
        if idx_val.tag != value_tag::I64 || arr.tag != value_tag::ARRAY {
            return None;
        }
        let mut out = AbiValue::NULL;
        if unsafe { array_get_into(layout, &mut out, 0, arr.payload, idx_val.payload) } {
            Some(out)
        } else {
            None
        }
    }
}

#[cfg(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little")))]
use super::fast_store::try_pack_ref_word_for_store;
pub(crate) use super::fast_binprim::{try_binprim_read_reg, try_binprim_write_reg};
pub(crate) use super::fast_store::{
    try_array_set_fast_reg, try_array_set_i32_reg, try_inline_array_set_prim,
    try_inline_static_get, try_inline_static_set, try_static_get_reg,
};
pub(crate) use super::fast_str::{try_inline_str_intrinsic, try_str_eq};
