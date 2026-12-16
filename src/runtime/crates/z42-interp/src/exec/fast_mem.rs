//! Inline `VmLayout`-driven memory fast paths for `z42-interp` (zero Core FFI).
//!
//! Mirrors the exact object, `FieldIC`, write-barrier, and heap-array layouts published
//! by Core in [`z42_abi::layout::VmLayout`] (the same contract `z42-jit` emits native
//! code against). Every fast path validates its guards before touching memory and returns
//! `None` / `false` on any miss, polymorphic IC, write-barrier trigger, or 32-bit target
//! so the caller seamlessly falls back to Core's `*Service` entry point.

use core::ffi::c_void;
use core::sync::atomic::{AtomicU16, AtomicU32, AtomicU64, AtomicU8, AtomicUsize, Ordering};

use z42_abi::ir::IrFunction;
use z42_abi::layout::VmLayout;
use z42_abi::types::{value_tag, AbiValue};

/// Decode a `FieldICEntry` monomorphic hit on a heap `Object` receiver.
///
/// Returns `(hdr_ptr, kind, byte_offset_from_fields)` when `ic_ptr`'s slot 0 matches
/// `obj`'s `TypeId`.
#[inline(always)]
unsafe fn guard_field_ic(
    layout: &VmLayout,
    obj: AbiValue,
    ic_ptr: *const c_void,
) -> Option<(*const u8, u8, usize)> {
    #[cfg(not(target_pointer_width = "64"))]
    {
        let _ = (layout, obj, ic_ptr);
        return None;
    }
    #[cfg(target_pointer_width = "64")]
    {
        if obj.tag != value_tag::OBJECT || ic_ptr.is_null() {
            return None;
        }
        let hdr = (obj.payload & layout.obj_handle_addr_mask) as *const u8;
        let td = unsafe { *(hdr.offset(layout.obj_type_desc_offset as isize).cast::<*const u8>()) };
        let tid = unsafe { *(td.offset(layout.obj_type_id_offset as isize).cast::<u32>()) };
        let entry_word = unsafe { (&*ic_ptr.cast::<AtomicU64>()).load(Ordering::Relaxed) };
        if (entry_word >> 32) != tid as u64 {
            return None;
        }
        let kind = (entry_word & 0xFF) as u8;
        let off = ((entry_word >> layout.field_loc_offset_shift) & 0xFFFF) as usize;
        Some((hdr, kind, off))
    }
}

/// Inline polymorphic `VCallIC` lookup for heap `Object` and `BoxedStruct` receivers.
///
/// Matches Core's `metadata::dispatch::vcall::vcall_ic_hit` + `receiver_type_id` exactly:
/// scans `VCallIC::entries` (at offset 0) with early exit on `unresolved_token` and returns
/// the cached callee `FnId` without crossing Core FFI.
#[inline(always)]
pub(crate) unsafe fn try_inline_vcall_ic(
    layout: &VmLayout,
    obj: AbiValue,
    ic_ptr: *const c_void,
) -> Option<u32> {
    #[cfg(not(target_pointer_width = "64"))]
    {
        let _ = (layout, obj, ic_ptr);
        return None;
    }
    #[cfg(target_pointer_width = "64")]
    {
        if ic_ptr.is_null() {
            return None;
        }
        let tid = if obj.tag == value_tag::OBJECT {
            let hdr = (obj.payload & layout.obj_handle_addr_mask) as *const u8;
            let td = unsafe { *(hdr.offset(layout.obj_type_desc_offset as isize).cast::<*const u8>()) };
            unsafe { *(td.offset(layout.obj_type_id_offset as isize).cast::<u32>()) }
        } else if obj.tag == value_tag::BOXED_STRUCT {
            let hdr = (obj.payload & layout.obj_handle_addr_mask) as *const u8;
            let td = unsafe { *(hdr.offset(layout.obj_type_desc_offset as isize).cast::<*const u8>()) };
            let raw = unsafe { *(td.offset(layout.obj_type_id_offset as isize).cast::<u32>()) };
            if raw >= layout.vcall_boxed_id_limit {
                return None;
            }
            raw | layout.vcall_boxed_id_or
        } else {
            return None;
        };
        let entries = ic_ptr.cast::<AtomicU64>();
        let unresolved = layout.unresolved_token;
        let slots = layout.vcall_ic_slots as usize;
        if slots >= 2 {
            let w0 = unsafe { (&*entries).load(Ordering::Relaxed) };
            let t0 = (w0 >> 32) as u32;
            if t0 == tid {
                let fn_id = w0 as u32;
                return (fn_id != unresolved).then_some(fn_id);
            }
            if t0 == unresolved {
                return None;
            }
            let w1 = unsafe { (&*entries.add(1)).load(Ordering::Relaxed) };
            let t1 = (w1 >> 32) as u32;
            if t1 == tid {
                let fn_id = w1 as u32;
                return (fn_id != unresolved).then_some(fn_id);
            }
            if t1 == unresolved {
                return None;
            }
            for i in 2..slots {
                let word = unsafe { (&*entries.add(i)).load(Ordering::Relaxed) };
                let slot_tid = (word >> 32) as u32;
                if slot_tid == tid {
                    let fn_id = word as u32;
                    return (fn_id != unresolved).then_some(fn_id);
                }
                if slot_tid == unresolved {
                    return None;
                }
            }
            return None;
        }
        for i in 0..slots {
            let word = unsafe { (&*entries.add(i)).load(Ordering::Relaxed) };
            let slot_tid = (word >> 32) as u32;
            if slot_tid == tid {
                let fn_id = word as u32;
                return (fn_id != unresolved).then_some(fn_id);
            }
            if slot_tid == unresolved {
                return None;
            }
        }
        None
    }
}

/// Inline monomorphic `FieldGet` (also used for `VCall` 0-arg `field_reader_entry_ptr`
/// and `Call` `direct_reader` getters).
#[inline(always)]
pub(crate) unsafe fn try_inline_field_get(
    layout: &VmLayout,
    obj: AbiValue,
    ic_ptr: *const c_void,
) -> Option<AbiValue> {
    let (hdr, kind, off) = unsafe { guard_field_ic(layout, obj, ic_ptr) }?;
    let cell = unsafe { hdr.offset(layout.obj_fields_offset as isize).add(off) };

    if kind == layout.field_loc_kind_ref {
        let raw = unsafe { (&*cell.cast::<AtomicU64>()).load(Ordering::Relaxed) };
        let rk = (raw & layout.ref_word_kind_mask) as usize;
        let tag = unsafe { *layout.kind_to_value_tag_ptr.add(rk) };
        if tag == layout.ref_word_slow_path_tag {
            return None;
        }
        let payload = raw & !layout.ref_word_kind_mask;
        return Some(AbiValue {
            tag,
            _pad: [0; 7],
            payload,
        });
    }

    if kind == layout.field_tag_i32 {
        let v = unsafe { (&*cell.cast::<AtomicU32>()).load(Ordering::Relaxed) } as i32 as i64;
        return Some(AbiValue::from_i64(v));
    }
    if kind == layout.field_tag_i64 || kind == layout.field_tag_u64 {
        let v = unsafe { (&*cell.cast::<AtomicU64>()).load(Ordering::Relaxed) };
        return Some(AbiValue {
            tag: value_tag::I64,
            _pad: [0; 7],
            payload: v,
        });
    }
    if kind == layout.field_tag_f64 {
        let bits = unsafe { (&*cell.cast::<AtomicU64>()).load(Ordering::Relaxed) };
        return Some(AbiValue {
            tag: value_tag::F64,
            _pad: [0; 7],
            payload: bits,
        });
    }
    if kind == layout.field_tag_bool {
        let b = unsafe { (&*cell.cast::<AtomicU8>()).load(Ordering::Relaxed) } != 0;
        return Some(AbiValue::from_bool(b));
    }
    if kind == layout.field_tag_u32 {
        let v = unsafe { (&*cell.cast::<AtomicU32>()).load(Ordering::Relaxed) } as u64;
        return Some(AbiValue {
            tag: value_tag::I64,
            _pad: [0; 7],
            payload: v,
        });
    }
    if kind == layout.field_tag_char {
        let c = unsafe { (&*cell.cast::<AtomicU32>()).load(Ordering::Relaxed) } as u64;
        return Some(AbiValue {
            tag: value_tag::CHAR,
            _pad: [0; 7],
            payload: c,
        });
    }
    if kind == layout.field_tag_i8 {
        let v = unsafe { (&*cell.cast::<AtomicU8>()).load(Ordering::Relaxed) } as i8 as i64;
        return Some(AbiValue::from_i64(v));
    }
    if kind == layout.field_tag_u8 {
        let v = unsafe { (&*cell.cast::<AtomicU8>()).load(Ordering::Relaxed) } as u64;
        return Some(AbiValue {
            tag: value_tag::I64,
            _pad: [0; 7],
            payload: v,
        });
    }
    if kind == layout.field_tag_i16 {
        let v = unsafe { (&*cell.cast::<AtomicU16>()).load(Ordering::Relaxed) } as i16 as i64;
        return Some(AbiValue::from_i64(v));
    }
    if kind == layout.field_tag_u16 {
        let v = unsafe { (&*cell.cast::<AtomicU16>()).load(Ordering::Relaxed) } as u64;
        return Some(AbiValue {
            tag: value_tag::I64,
            _pad: [0; 7],
            payload: v,
        });
    }
    None
}

/// Inline monomorphic `FieldSet` for primitive fields (zero barrier) and barrier-free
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
    let Some((hdr, kind, off)) = (unsafe { guard_field_ic(layout, obj, ic_ptr) }) else {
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
            let mode = unsafe { *ir.barrier_mode_ptr.cast::<u8>() };
            if mode == layout.gc_mode_generational {
                let promo = unsafe { *ir.barrier_promo_ptr.cast::<u8>() };
                let tt = unsafe { *hdr.offset(layout.obj_type_tag_offset as isize) };
                let owner_age = ((tt as u64) >> layout.obj_age_shift) & (layout.obj_age_mask as u64);
                let remembered = ((tt as u64) & (layout.obj_remembered_bit as u64)) != 0;
                if owner_age >= promo as u64 && !remembered {
                    // Old, unremembered owner storing a non-null ref:
                    // arrays always take slow path; objects take slow path if value is young.
                    if vkind as u64 == layout.ref_word_rk_array {
                        return false;
                    }
                    let vhdr = (val.payload & layout.obj_handle_addr_mask) as *const u8;
                    let vtt = unsafe { *vhdr.offset(layout.obj_type_tag_offset as isize) };
                    let vage = ((vtt as u64) >> layout.obj_age_shift) & (layout.obj_age_mask as u64);
                    if vage < promo as u64 {
                        return false;
                    }
                }
            }
            val.payload | (vkind as u64)
        };
        unsafe { (&*cell.cast::<AtomicU64>()).store(word, Ordering::Relaxed) };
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

/// Validate heap array handle (tag + live generation) and return `(header_ptr, mode, payload_size)`.
#[inline(always)]
unsafe fn guard_array(layout: &VmLayout, arr: AbiValue) -> Option<(*const u8, u64, u32)> {
    #[cfg(not(target_pointer_width = "64"))]
    {
        let _ = (layout, arr);
        return None;
    }
    #[cfg(target_pointer_width = "64")]
    {
        if arr.tag != value_tag::ARRAY {
            return None;
        }
        let handle = arr.payload;
        let hdr = (handle & layout.arr_handle_addr_mask) as *const u8;
        let expected_gen = (handle >> layout.arr_handle_gen_shift) as u16;
        let actual_gen = unsafe { *(hdr.offset(layout.arr_gen_offset as isize).cast::<u16>()) };
        if actual_gen != expected_gen {
            return None;
        }
        let kind_word = unsafe { *(hdr.offset(layout.arr_kind_offset as isize).cast::<u64>()) };
        let mode = kind_word & (layout.arr_mode_mask_bits as u64);
        let size = unsafe { *(hdr.offset(layout.arr_size_offset as isize).cast::<u32>()) };
        Some((hdr, mode, size))
    }
}

/// Inline heap array length read (for `ArrayLen` and `FieldGet` `"Length"` / `"Count"`).
#[inline(always)]
pub(crate) unsafe fn try_inline_array_len(layout: &VmLayout, arr: AbiValue) -> Option<i64> {
    let (_, mode, size) = unsafe { guard_array(layout, arr) }?;
    if mode >= layout.arr_struct_mode as u64 {
        return None;
    }
    let shift = ((layout.arr_packed_shifts as u64) >> (mode << 2)) & 0xF;
    Some((size >> shift) as i64)
}

/// Inline heap array element load for `I32`, `I64`, `Chars`, `F64`, and `Ref` modes.
/// Any out-of-bounds index, stale handle, unsupported mode, or slow-path ref word returns `None`.
#[inline(always)]
pub(crate) unsafe fn try_inline_array_get(
    layout: &VmLayout,
    arr: AbiValue,
    idx_val: AbiValue,
) -> Option<AbiValue> {
    if idx_val.tag != value_tag::I64 {
        return None;
    }
    let idx = idx_val.payload as i64;
    if idx < 0 {
        return None;
    }
    let idx = idx as usize;
    let (hdr, mode, size) = unsafe { guard_array(layout, arr) }?;
    let data = unsafe { hdr.offset(layout.arr_data_offset as isize) };
    let mode_u8 = mode as u8;

    if mode_u8 == layout.arr_mode_ref {
        let len = (size as usize) >> 3;
        if idx >= len {
            return None;
        }
        let raw = unsafe { (&*data.add(idx << 3).cast::<AtomicU64>()).load(Ordering::Relaxed) };
        let rk = (raw & layout.ref_word_kind_mask) as usize;
        let tag = unsafe { *layout.kind_to_value_tag_ptr.add(rk) };
        if tag == layout.ref_word_slow_path_tag {
            return None;
        }
        return Some(AbiValue {
            tag,
            _pad: [0; 7],
            payload: raw & !layout.ref_word_kind_mask,
        });
    }
    if mode_u8 == layout.arr_mode_i32 {
        let len = (size as usize) >> 2;
        if idx >= len {
            return None;
        }
        let v = unsafe { (&*data.add(idx << 2).cast::<AtomicU32>()).load(Ordering::Relaxed) } as i32 as i64;
        return Some(AbiValue::from_i64(v));
    }
    if mode_u8 == layout.arr_mode_i64 {
        let len = (size as usize) >> 3;
        if idx >= len {
            return None;
        }
        let v = unsafe { (&*data.add(idx << 3).cast::<AtomicU64>()).load(Ordering::Relaxed) };
        return Some(AbiValue {
            tag: value_tag::I64,
            _pad: [0; 7],
            payload: v,
        });
    }
    if mode_u8 == layout.arr_mode_f64 {
        let len = (size as usize) >> 3;
        if idx >= len {
            return None;
        }
        let bits = unsafe { (&*data.add(idx << 3).cast::<AtomicU64>()).load(Ordering::Relaxed) };
        return Some(AbiValue {
            tag: value_tag::F64,
            _pad: [0; 7],
            payload: bits,
        });
    }
    if mode_u8 == layout.arr_mode_chars {
        let len = (size as usize) >> 2;
        if idx >= len {
            return None;
        }
        let c = unsafe { (&*data.add(idx << 2).cast::<AtomicU32>()).load(Ordering::Relaxed) } as u64;
        return Some(AbiValue {
            tag: value_tag::CHAR,
            _pad: [0; 7],
            payload: c,
        });
    }
    None
}

/// Inline heap array element store for packed primitive modes (`I32`, `I64`, `Chars`, `F64`).
/// Zero write barrier needed; any mismatch or out-of-bounds index falls back to Core.
#[inline(always)]
pub(crate) unsafe fn try_inline_array_set_prim(
    layout: &VmLayout,
    arr: AbiValue,
    idx_val: AbiValue,
    val: AbiValue,
) -> bool {
    if idx_val.tag != value_tag::I64 {
        return false;
    }
    let idx = idx_val.payload as i64;
    if idx < 0 {
        return false;
    }
    let idx = idx as usize;
    let Some((hdr, mode, size)) = (unsafe { guard_array(layout, arr) }) else {
        return false;
    };
    let data = unsafe { hdr.offset(layout.arr_data_offset as isize) };
    let mode_u8 = mode as u8;

    if mode_u8 == layout.arr_mode_i32 && val.tag == value_tag::I64 {
        let len = (size as usize) >> 2;
        if idx < len {
            unsafe {
                (&*data.add(idx << 2).cast::<AtomicU32>())
                    .store(val.payload as u32, Ordering::Relaxed);
            }
            return true;
        }
    } else if mode_u8 == layout.arr_mode_i64 && val.tag == value_tag::I64 {
        let len = (size as usize) >> 3;
        if idx < len {
            unsafe {
                (&*data.add(idx << 3).cast::<AtomicU64>()).store(val.payload, Ordering::Relaxed);
            }
            return true;
        }
    } else if mode_u8 == layout.arr_mode_f64 && val.tag == value_tag::F64 {
        let len = (size as usize) >> 3;
        if idx < len {
            unsafe {
                (&*data.add(idx << 3).cast::<AtomicU64>()).store(val.payload, Ordering::Relaxed);
            }
            return true;
        }
    } else if mode_u8 == layout.arr_mode_chars && val.tag == value_tag::CHAR {
        let len = (size as usize) >> 2;
        if idx < len {
            unsafe {
                (&*data.add(idx << 2).cast::<AtomicU32>())
                    .store(val.payload as u32, Ordering::Relaxed);
            }
            return true;
        }
    }
    false
}
