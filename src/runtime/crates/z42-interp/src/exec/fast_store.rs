//! Inline array-store, reference-barrier elision, and static-field access fast paths
//! for `z42-interp` (re-exported through [`super::fast_mem`]).

use core::ffi::c_void;
#[cfg(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little")))]
use core::sync::atomic::{AtomicU32, AtomicU64, AtomicU8, AtomicUsize, Ordering};

use z42_abi::types::{value_tag, AbiValue, ThreadHandle};
use z42_rs::engine::ir::IrFunction;
use z42_rs::engine::layout::VmLayout;

#[cfg(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little")))]
use super::fast_mem::{both_i64, guard_array_payload, reg_payload, reg_tag, write_reg_raw};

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

/// Pack a `Value` into a tagged `RefWord` and check SATB + generational write-barrier
/// elision preconditions. Returns `None` when the store must fall back to Core's barrier.
///
/// Object fields pass `ALLOW_REMEMBERED_ELISION = true`; reference arrays pass `false`
/// because large carded arrays require per-card dirtying on old->young writes.
#[cfg(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little")))]
#[inline(always)]
pub(super) unsafe fn try_pack_ref_word_for_store<const ALLOW_REMEMBERED_ELISION: bool>(
    layout: &VmLayout,
    ir: &IrFunction,
    owner_hdr: *const u8,
    val_tag: u8,
    val_payload: u64,
) -> Option<u64> {
    if ir.barrier_mode_ptr.is_null() || ir.barrier_promo_ptr.is_null() || val_tag >= 32 {
        return None;
    }
    let vkind = unsafe { *layout.value_tag_to_kind_ptr.add(val_tag as usize) };
    if vkind == layout.ref_word_slow_path_kind {
        return None;
    }
    let marking = unsafe {
        (&*layout.satb_marking_heaps_addr.cast::<AtomicUsize>()).load(Ordering::Relaxed)
    };
    if marking != 0 {
        return None;
    }
    if vkind == 0 {
        return Some(0u64);
    }
    let mode = unsafe { (&*ir.barrier_mode_ptr.cast::<AtomicU8>()).load(Ordering::Relaxed) };
    if mode == layout.gc_mode_generational {
        let promo = unsafe { (&*ir.barrier_promo_ptr.cast::<AtomicU8>()).load(Ordering::Relaxed) };
        let tt = unsafe {
            (&*owner_hdr
                .offset(layout.obj_type_tag_offset as isize)
                .cast::<AtomicU8>())
            .load(Ordering::Relaxed)
        };
        let owner_age = ((tt as u64) >> layout.obj_age_shift) & (layout.obj_age_mask as u64);
        let skip_remembered =
            ALLOW_REMEMBERED_ELISION && ((tt as u64) & (layout.obj_remembered_bit as u64)) != 0;
        if owner_age >= promo as u64 && !skip_remembered {
            if vkind as u64 == layout.ref_word_rk_array {
                return None;
            }
            let vhdr = (val_payload & layout.obj_handle_addr_mask) as *const u8;
            let vtt = unsafe {
                (&*vhdr
                    .offset(layout.obj_type_tag_offset as isize)
                    .cast::<AtomicU8>())
                .load(Ordering::Relaxed)
            };
            let vage = ((vtt as u64) >> layout.obj_age_shift) & (layout.obj_age_mask as u64);
            if vage < promo as u64 {
                return None;
            }
        }
    }
    Some(val_payload | (vkind as u64))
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
    if idx_u64 >= (size >> 3) as u64 {
        return false;
    }
    // Small ref arrays (`<= 2048` bytes, matching Core's `CARD_THRESHOLD_BYTES`)
    // are uncarded and use the object-level `REMEMBERED_BIT` directly, so once
    // remembered they can elide repeated old->young write-barrier slow calls.
    let Some(word) = (unsafe {
        if size <= 2048 {
            try_pack_ref_word_for_store::<true>(layout, ir, hdr, val_tag, val_payload)
        } else {
            try_pack_ref_word_for_store::<false>(layout, ir, hdr, val_tag, val_payload)
        }
    }) else {
        return false;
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
    ir: &IrFunction,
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
    } else if mode_u8 == layout.arr_mode_ref {
        return unsafe {
            try_array_set_ref_hdr(layout, ir, hdr, size, data, idx_u64, val_tag, val_payload)
        };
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
    ir: &IrFunction,
    regs: *const AbiValue,
    arr: u16,
    idx: u16,
    val: u16,
) -> bool {
    #[cfg(not(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little"))))]
    {
        let _ = (layout, ir, regs, arr, idx, val);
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
                ir,
                reg_payload(regs, arr),
                reg_payload(regs, idx),
                reg_tag(regs, val),
                reg_payload(regs, val),
            )
        }
    }
}

#[inline(always)]
pub(crate) unsafe fn try_array_set_fast_reg(
    services: &crate::runtime::ServiceBundle,
    thread: ThreadHandle,
    ir: &IrFunction,
    regs: *const AbiValue,
    arr: u16,
    idx: u16,
    val: u16,
) -> bool {
    if unsafe { try_array_set_prim_reg(&services.layout, ir, regs, arr, idx, val) } {
        return true;
    }
    #[cfg(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little")))]
    {
        if unsafe { reg_tag(regs, idx) } == value_tag::I64
            && unsafe { reg_tag(regs, arr) } == value_tag::ARRAY
        {
            let arr_handle = unsafe { reg_payload(regs, arr) };
            let idx_u64 = unsafe { reg_payload(regs, idx) };
            if let Some((_, mode, size)) = unsafe { guard_array_payload(&services.layout, arr_handle) }
            {
                if (mode as u8) == services.layout.arr_mode_ref && idx_u64 < (size >> 3) as u64 {
                    let val_abi = unsafe { *regs.add(usize::from(val)) };
                    if unsafe {
                        (services.array.array_set_ref_fast)(
                            thread,
                            arr_handle,
                            idx_u64 as usize,
                            val_abi,
                        )
                    } == 0
                    {
                        return true;
                    }
                }
            }
        }
    }
    #[cfg(not(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little"))))]
    {
        let _ = thread;
    }
    false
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
        unsafe {
            try_array_set_prim_raw(layout, ir, arr.payload, idx_val.payload, val.tag, val.payload)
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
