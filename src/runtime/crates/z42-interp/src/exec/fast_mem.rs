//! Inline `VmLayout`-driven memory fast paths for `z42-interp` (zero Core FFI).
//!
//! Mirrors the exact object, `FieldIc`, write-barrier, and heap-array layouts published
//! by Core in [`z42_rs::engine::layout::VmLayout`] (the same contract `z42-jit` emits native
//! code against). Every fast path validates its guards before touching memory and returns
//! `None` / `false` on any miss, polymorphic IC, write-barrier trigger, or 32-bit target
//! so the caller seamlessly falls back to Core's `*Service` entry point.

use core::ffi::c_void;
use core::sync::atomic::{AtomicU16, AtomicU32, AtomicU64, AtomicU8, AtomicUsize, Ordering};

use z42_rs::engine::ir::{IrFunction, IrStrIntrinsic};
use z42_rs::engine::layout::VmLayout;
use z42_abi::types::{value_tag, AbiValue, ThreadHandle};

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

/// Extract the resolved `TypeId` from a heap `Object` payload on 64-bit hosts,
/// returning `None` on 32-bit targets or when the type carries `unresolved_token`.
#[inline(always)]
pub(crate) unsafe fn object_type_id(layout: &VmLayout, payload: u64) -> Option<u32> {
    #[cfg(not(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little"))))]
    {
        let _ = (layout, payload);
        None
    }
    #[cfg(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little")))]
    {
        let hdr = (payload & layout.obj_handle_addr_mask) as *const u8;
        let td = unsafe { *(hdr.offset(layout.obj_type_desc_offset as isize).cast::<*const u8>()) };
        let tid = unsafe { *(td.offset(layout.obj_type_id_offset as isize).cast::<u32>()) };
        (tid != layout.unresolved_token).then_some(tid)
    }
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
        let hdr = (obj.payload & layout.obj_handle_addr_mask) as *const u8;
        let td = unsafe { *(hdr.offset(layout.obj_type_desc_offset as isize).cast::<*const u8>()) };
        let tid = unsafe { *(td.offset(layout.obj_type_id_offset as isize).cast::<u32>()) };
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
        if ir.barrier_mode_ptr.is_null() || ir.barrier_promo_ptr.is_null() || val.tag >= 32 {
            return false;
        }
        let vkind = unsafe { *layout.value_tag_to_kind_ptr.add(val.tag as usize) };
        if vkind == layout.ref_word_slow_path_kind {
            return false;
        }
        // SATB marking active -> fall back to Core write barrier.
        let marking = unsafe {
            (&*layout.satb_marking_heaps_addr.cast::<AtomicUsize>()).load(Ordering::Relaxed)
        };
        if marking != 0 {
            return false;
        }
        let word = if vkind == 0 {
            0u64
        } else {
            let mode = unsafe { (&*ir.barrier_mode_ptr.cast::<AtomicU8>()).load(Ordering::Relaxed) };
            if mode == layout.gc_mode_generational {
                let promo = unsafe { (&*ir.barrier_promo_ptr.cast::<AtomicU8>()).load(Ordering::Relaxed) };
                let tt = unsafe {
                    (&*hdr.offset(layout.obj_type_tag_offset as isize).cast::<AtomicU8>()).load(Ordering::Relaxed)
                };
                let owner_age = ((tt as u64) >> layout.obj_age_shift) & (layout.obj_age_mask as u64);
                let remembered = ((tt as u64) & (layout.obj_remembered_bit as u64)) != 0;
                if owner_age >= promo as u64 && !remembered {
                    // Old, unremembered owner storing a non-null ref:
                    // arrays always take slow path; objects take slow path if value is young.
                    if vkind as u64 == layout.ref_word_rk_array {
                        return false;
                    }
                    let vhdr = (val.payload & layout.obj_handle_addr_mask) as *const u8;
                    let vtt = unsafe {
                        (&*vhdr.offset(layout.obj_type_tag_offset as isize).cast::<AtomicU8>()).load(Ordering::Relaxed)
                    };
                    let vage = ((vtt as u64) >> layout.obj_age_shift) & (layout.obj_age_mask as u64);
                    if vage < promo as u64 {
                        return false;
                    }
                }
            }
            val.payload | (vkind as u64)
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
unsafe fn guard_array_payload(layout: &VmLayout, handle: u64) -> Option<(*const u8, u64, u32)> {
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

/// Direct-to-register specialized `i32[]` element store (`reg_types[val] == IrType::I32`).
#[inline(always)]
pub(crate) unsafe fn try_array_set_i32_reg(
    layout: &VmLayout,
    regs: *const AbiValue,
    arr: u16,
    idx: u16,
    val: u16,
) -> bool {
    #[cfg(not(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little"))))]
    {
        let _ = (layout, regs, arr, idx, val);
        false
    }
    #[cfg(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little")))]
    {
        if !unsafe { both_i64(regs, idx, val) } || unsafe { reg_tag(regs, arr) } != value_tag::ARRAY
        {
            return false;
        }
        let Some((hdr, mode, size)) =
            (unsafe { guard_array_payload(layout, reg_payload(regs, arr)) })
        else {
            return false;
        };
        if mode as u8 != layout.arr_mode_i32 {
            return false;
        }
        let idx_u64 = unsafe { reg_payload(regs, idx) };
        if idx_u64 >= (size >> 2) as u64 {
            return false;
        }
        let data = unsafe { hdr.offset(layout.arr_data_offset as isize) };
        unsafe {
            (&*data.add((idx_u64 as usize) << 2).cast::<AtomicU32>())
                .store(reg_payload(regs, val) as u32, Ordering::Relaxed);
        }
        true
    }
}

#[cfg(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little")))]
#[inline(never)]
unsafe fn try_array_set_ref_hdr(
    layout: &VmLayout,
    ir: &IrFunction,
    hdr: *const u8,
    size: u32,
    data: *const u8,
    idx_u64: u64,
    val_tag: u8,
    val_payload: u64,
) -> bool {
    if idx_u64 >= (size >> 3) as u64
        || ir.barrier_mode_ptr.is_null()
        || ir.barrier_promo_ptr.is_null()
        || val_tag >= 32
    {
        return false;
    }
    let vkind = unsafe { *layout.value_tag_to_kind_ptr.add(val_tag as usize) };
    if vkind == layout.ref_word_slow_path_kind {
        return false;
    }
    let marking = unsafe {
        (&*layout.satb_marking_heaps_addr.cast::<AtomicUsize>()).load(Ordering::Relaxed)
    };
    if marking != 0 {
        return false;
    }
    let word = if vkind == 0 {
        0u64
    } else {
        let mode = unsafe { (&*ir.barrier_mode_ptr.cast::<AtomicU8>()).load(Ordering::Relaxed) };
        if mode == layout.gc_mode_generational {
            let promo =
                unsafe { (&*ir.barrier_promo_ptr.cast::<AtomicU8>()).load(Ordering::Relaxed) };
            let tt = unsafe {
                (&*hdr.offset(layout.obj_type_tag_offset as isize).cast::<AtomicU8>())
                    .load(Ordering::Relaxed)
            };
            let owner_age = ((tt as u64) >> layout.obj_age_shift) & (layout.obj_age_mask as u64);
            if owner_age >= promo as u64 {
                // Old array: never skip on REMEMBERED_BIT because large carded arrays
                // require per-card dirtying; only skip when value is also old and non-array.
                if vkind as u64 == layout.ref_word_rk_array {
                    return false;
                }
                let vhdr = (val_payload & layout.obj_handle_addr_mask) as *const u8;
                let vtt = unsafe {
                    (&*vhdr.offset(layout.obj_type_tag_offset as isize).cast::<AtomicU8>())
                        .load(Ordering::Relaxed)
                };
                let vage =
                    ((vtt as u64) >> layout.obj_age_shift) & (layout.obj_age_mask as u64);
                if vage < promo as u64 {
                    return false;
                }
            }
        }
        val_payload | (vkind as u64)
    };
    unsafe {
        (&*data.add((idx_u64 as usize) << 3).cast::<AtomicU64>()).store(word, Ordering::Release);
    }
    true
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
    let Some((hdr, mode, size)) = (unsafe { guard_array_payload(layout, arr_handle) }) else {
        return false;
    };
    let data = unsafe { hdr.offset(layout.arr_data_offset as isize) };
    let mode_u8 = mode as u8;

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
    } else if mode_u8 == layout.arr_mode_bytes && val_tag == value_tag::I64 {
        if idx_u64 < size as u64 {
            unsafe {
                (&*data.add(idx_u64 as usize).cast::<AtomicU8>())
                    .store(val_payload as u8, Ordering::Relaxed);
            }
            return true;
        }
    }
    false
}

#[inline(always)]
pub(crate) unsafe fn try_array_set_prim_reg(
    layout: &VmLayout,
    regs: *const AbiValue,
    arr: u16,
    idx: u16,
    val: u16,
) -> bool {
    #[cfg(not(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little"))))]
    {
        let _ = (layout, regs, arr, idx, val);
        false
    }
    #[cfg(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little")))]
    {
        if unsafe { reg_tag(regs, idx) } != value_tag::I64
            || unsafe { reg_tag(regs, arr) } != value_tag::ARRAY
        {
            return false;
        }
        unsafe {
            try_array_set_prim_raw(
                layout,
                reg_payload(regs, arr),
                reg_payload(regs, idx),
                reg_tag(regs, val),
                reg_payload(regs, val),
            )
        }
    }
}

/// Inline heap array element store for packed primitive modes (`I32`, `I64`, `Chars`, `F64`,
/// `Bytes`) and barrier-free `Ref` stores; any mismatch or barrier hit falls back to Core.
#[inline(always)]
pub(crate) unsafe fn try_inline_array_set_prim(
    layout: &VmLayout,
    ir: &IrFunction,
    arr: AbiValue,
    idx_val: AbiValue,
    val: AbiValue,
) -> bool {
    #[cfg(not(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little"))))]
    {
        let _ = (layout, ir, arr, idx_val, val);
        false
    }
    #[cfg(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little")))]
    {
        if idx_val.tag != value_tag::I64 || arr.tag != value_tag::ARRAY {
            return false;
        }
        if unsafe {
            try_array_set_prim_raw(layout, arr.payload, idx_val.payload, val.tag, val.payload)
        } {
            return true;
        }
        let Some((hdr, mode, size)) = (unsafe { guard_array_payload(layout, arr.payload) }) else {
            return false;
        };
        if mode as u8 != layout.arr_mode_ref {
            return false;
        }
        let data = unsafe { hdr.offset(layout.arr_data_offset as isize) };
        unsafe {
            try_array_set_ref_hdr(
                layout,
                ir,
                hdr,
                size,
                data,
                idx_val.payload,
                val.tag,
                val.payload,
            )
        }
    }
}

#[inline(always)]
pub(crate) unsafe fn try_static_get_reg(
    layout: &VmLayout,
    regs: *mut AbiValue,
    dst: u16,
    cell_ptr: *const c_void,
    epoch_ptr: *const c_void,
) -> bool {
    #[cfg(not(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little"))))]
    {
        let _ = (layout, regs, dst, cell_ptr, epoch_ptr);
        false
    }
    #[cfg(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little")))]
    {
        if cell_ptr.is_null() || epoch_ptr.is_null() {
            return false;
        }
        let cell = cell_ptr.cast::<u8>();
        let current = unsafe { (&*epoch_ptr.cast::<AtomicU32>()).load(Ordering::Relaxed) };
        let ready = unsafe {
            (&*cell.offset(layout.static_ready_offset as isize).cast::<AtomicU32>())
                .load(Ordering::Acquire)
        };
        if ready != current {
            return false;
        }
        let raw = unsafe {
            (&*cell.offset(layout.static_tag_offset as isize).cast::<AtomicU64>())
                .load(Ordering::Acquire)
        };
        let kind = (raw & layout.ref_word_kind_mask) as usize;
        if kind != 0 {
            let tag = unsafe { *layout.kind_to_value_tag_ptr.add(kind) };
            if tag == layout.ref_word_slow_path_tag {
                return false;
            }
            unsafe { write_reg_raw(regs, dst, tag, raw & !layout.ref_word_kind_mask) };
            return true;
        }
        if raw == 0 || (raw & layout.tparam_null_flag) != 0 {
            return false;
        }
        let k = ((raw >> 4) & 0xF) as usize;
        let ptag = unsafe { *layout.prim_kind_to_value_tag_ptr.add(k) };
        let bits = unsafe {
            (&*cell.offset(layout.static_payload_offset as isize).cast::<AtomicU64>())
                .load(Ordering::Relaxed)
        };
        unsafe { write_reg_raw(regs, dst, ptag, bits) };
        true
    }
}

/// Inline `StaticGet` fast path mirroring `z42-jit/src/translate/static_field.rs`.
#[inline(always)]
pub(crate) unsafe fn try_inline_static_get(
    layout: &VmLayout,
    cell_ptr: *const c_void,
    epoch_ptr: *const c_void,
) -> Option<AbiValue> {
    let mut out = AbiValue::NULL;
    if unsafe { try_static_get_reg(layout, &mut out, 0, cell_ptr, epoch_ptr) } {
        Some(out)
    } else {
        None
    }
}

/// Inline `StaticSet` fast path mirroring `z42-jit/src/translate/static_field.rs`.
#[inline(always)]
pub(crate) unsafe fn try_inline_static_set(
    layout: &VmLayout,
    cell_ptr: *const c_void,
    epoch_ptr: *const c_void,
    val: AbiValue,
) -> bool {
    #[cfg(not(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little"))))]
    {
        let _ = (layout, cell_ptr, epoch_ptr, val);
        return false;
    }
    #[cfg(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little")))]
    {
        if cell_ptr.is_null() || epoch_ptr.is_null() {
            return false;
        }
        let cell = cell_ptr.cast::<u8>();
        let current = unsafe { (&*epoch_ptr.cast::<AtomicU32>()).load(Ordering::Relaxed) };
        let ready = unsafe {
            (&*cell.offset(layout.static_ready_offset as isize).cast::<AtomicU32>())
                .load(Ordering::Acquire)
        };
        if ready != current {
            return false;
        }
        let tag_cell = unsafe { &*cell.offset(layout.static_tag_offset as isize).cast::<AtomicU64>() };
        let w0 = tag_cell.load(Ordering::Relaxed);
        let prim_kind: Option<(u64, u64)> = match val.tag {
            value_tag::I64 => Some((1, val.payload)),
            value_tag::F64 => Some((2, val.payload)),
            value_tag::BOOL => Some((3, u64::from((val.payload as u8) != 0))),
            value_tag::CHAR => Some((4, (val.payload as u32) as u64)),
            _ => None,
        };
        if let Some((kind, bits)) = prim_kind {
            if w0 == z42_rs::engine::layout::tparam_prim_word(kind) {
                unsafe {
                    (&*cell.offset(layout.static_payload_offset as isize).cast::<AtomicU64>())
                        .store(bits, Ordering::Relaxed);
                }
                return true;
            }
            return false;
        }
        if val.tag >= 32 {
            return false;
        }
        let vkind = unsafe { *layout.value_tag_to_kind_ptr.add(val.tag as usize) };
        if vkind == layout.ref_word_slow_path_kind {
            return false;
        }
        let marking = unsafe {
            (&*layout.satb_marking_heaps_addr.cast::<AtomicUsize>()).load(Ordering::Relaxed)
        };
        if marking != 0 {
            return false;
        }
        let old_kind = w0 & layout.ref_word_kind_mask;
        let ok = w0 == 0 || (old_kind != 0 && old_kind != layout.ref_word_rk_boxed_value);
        if !ok {
            return false;
        }
        let word = if vkind == 0 {
            0u64
        } else {
            val.payload | (vkind as u64)
        };
        tag_cell
            .compare_exchange(w0, word, Ordering::Release, Ordering::Relaxed)
            .is_ok()
    }
}

/// Inline string `Length` / `ByteLength` / `CharAt` intrinsic mirroring `z42-jit/src/translate/str_intrinsics.rs`.
#[inline(always)]
pub(crate) unsafe fn try_inline_str_intrinsic(
    layout: &VmLayout,
    thread: ThreadHandle,
    kind: IrStrIntrinsic,
    recv: AbiValue,
    idx_val: AbiValue,
    gated: bool,
) -> Option<AbiValue> {
    #[cfg(not(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little"))))]
    {
        let _ = (layout, thread, kind, recv, idx_val, gated);
        return None;
    }
    #[cfg(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little")))]
    {
        if recv.tag != value_tag::STR {
            return None;
        }
        if gated {
            let reg = unsafe {
                *(thread
                    .cast::<u8>()
                    .offset(layout.vm_cctors_offset as isize)
                    .cast::<*const u8>())
            };
            let pending = unsafe {
                (&*reg.offset(layout.cctor_module_pending_offset as isize).cast::<AtomicU64>())
                    .load(Ordering::Relaxed)
            };
            let failed = unsafe {
                (&*reg.offset(layout.cctor_module_failed_offset as isize).cast::<AtomicU64>())
                    .load(Ordering::Relaxed)
            };
            if (pending | failed) != 0 {
                return None;
            }
        }
        let hdr = (recv.payload & layout.str_handle_addr_mask) as *const u8;
        let len = unsafe { *(hdr.offset(layout.str_len_offset as isize).cast::<u32>()) } as u64;
        if kind == IrStrIntrinsic::ByteLength {
            return Some(AbiValue::from_i64(len as i64));
        }
        let tflags = unsafe { *hdr.offset(layout.str_flags_offset as isize) };
        if (tflags & layout.str_ascii_bit) == 0 {
            return None;
        }
        match kind {
            IrStrIntrinsic::Length => Some(AbiValue::from_i64(len as i64)),
            IrStrIntrinsic::CharAt => {
                if idx_val.tag != value_tag::I64 {
                    return None;
                }
                let idx = idx_val.payload;
                if idx >= len {
                    return None;
                }
                let byte = unsafe { *hdr.add(idx as usize).offset(layout.str_data_offset as isize) };
                Some(AbiValue {
                    tag: value_tag::CHAR,
                    _pad: [0; 7],
                    payload: byte as u64,
                })
            }
            IrStrIntrinsic::ByteLength | IrStrIntrinsic::None => None,
        }
    }
}

/// Inline UTF-8 byte equality for two `STR` values without bouncing through Core FFI.
#[inline(always)]
pub(crate) unsafe fn try_str_eq(layout: &VmLayout, a: AbiValue, b: AbiValue) -> Option<bool> {
    #[cfg(not(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little"))))]
    {
        let _ = (layout, a, b);
        return None;
    }
    #[cfg(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little")))]
    {
        if a.tag != value_tag::STR || b.tag != value_tag::STR {
            return None;
        }
        if a.payload == b.payload {
            return Some(true);
        }
        let ha = (a.payload & layout.str_handle_addr_mask) as *const u8;
        let hb = (b.payload & layout.str_handle_addr_mask) as *const u8;
        let la = unsafe { *(ha.offset(layout.str_len_offset as isize).cast::<u32>()) } as usize;
        let lb = unsafe { *(hb.offset(layout.str_len_offset as isize).cast::<u32>()) } as usize;
        if la != lb {
            return Some(false);
        }
        let sa = unsafe { core::slice::from_raw_parts(ha.offset(layout.str_data_offset as isize), la) };
        let sb = unsafe { core::slice::from_raw_parts(hb.offset(layout.str_data_offset as isize), lb) };
        Some(sa == sb)
    }
}


