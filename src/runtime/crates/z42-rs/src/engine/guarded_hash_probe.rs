//! Runtime open-addressed hash-table probing over [`VmLayout`] for [`super::guarded_hash::GuardedHashLookup`].

#[cfg(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little")))]
use core::sync::atomic::{AtomicU32, AtomicU64, AtomicU8, AtomicUsize, Ordering};

#[cfg(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little")))]
use crate::engine::guarded_hash::VALUES_NONE_OFFSET;
#[cfg(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little")))]
use crate::engine::index_get::try_array_get_raw;
#[cfg(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little")))]
use crate::engine::layout::VmLayout;
#[cfg(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little")))]
use z42_abi::types::{value_tag, AbiValue};

#[cfg(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little")))]
#[inline(always)]
unsafe fn guard_array(layout: &VmLayout, handle: u64) -> Option<(*const u8, u8, u32)> {
    let hdr = (handle & layout.arr_handle_addr_mask) as *const u8;
    let expected_gen = (handle >> layout.arr_handle_gen_shift) as u16;
    let actual_gen = unsafe { *(hdr.offset(layout.arr_gen_offset as isize).cast::<u16>()) };
    if actual_gen != expected_gen {
        return None;
    }
    let kind_word = unsafe { *(hdr.offset(layout.arr_kind_offset as isize).cast::<usize>()) } as u64;
    let mode_u8 = (kind_word & (layout.arr_mode_mask_bits as u64)) as u8;
    let size = unsafe { *(hdr.offset(layout.arr_size_offset as isize).cast::<u32>()) };
    let data = unsafe { hdr.offset(layout.arr_data_offset as isize) };
    Some((data, mode_u8, size))
}

#[cfg(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little")))]
#[inline(always)]
unsafe fn load_array_field(layout: &VmLayout, fields: *const u8, off: usize) -> Option<u64> {
    let raw = unsafe { (&*fields.add(off).cast::<AtomicU64>()).load(Ordering::Acquire) };
    if (raw & layout.ref_word_kind_mask) != layout.ref_word_rk_array {
        return None;
    }
    Some(raw & !layout.ref_word_kind_mask)
}

#[cfg(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little")))]
#[inline(always)]
fn mix_hash31(hc: i32) -> i32 {
    hc.wrapping_add(hc >> 31) & 0x7FFF_FFFF
}

#[cfg(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little")))]
#[inline]
unsafe fn str_hash31(layout: &VmLayout, str_hdr: *const u8, str_bytes: &[u8]) -> i32 {
    let memo_cell =
        unsafe { &*(str_hdr.offset(layout.arr_kind_offset as isize).cast::<AtomicUsize>()) };
    let memo = memo_cell.load(Ordering::Relaxed);
    if memo != 0 {
        return ((memo as u32) & 0x7FFF_FFFF) as i32;
    }
    let mut hash: u32 = 2_166_136_261;
    for &b in str_bytes {
        hash = (hash ^ u32::from(b)).wrapping_mul(16_777_619);
    }
    let h = hash & 0x7FFF_FFFF;
    if h != 0 {
        memo_cell.store(h as usize, Ordering::Relaxed);
    }
    h as i32
}

#[cfg(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little")))]
#[inline(always)]
unsafe fn probe_slots(
    index_cells: *const AtomicU32,
    index_len: usize,
    hashes_cells: *const AtomicU32,
    hashes_len: usize,
    keys_len: usize,
    h: i32,
    mut eq_at: impl FnMut(usize) -> Option<bool>,
) -> Option<Option<usize>> {
    let mask = index_len - 1;
    let mut s = (h as usize) & mask;
    let mut perturb = h as usize;
    let mut steps = 0usize;
    loop {
        if steps >= index_len {
            return None;
        }
        steps += 1;
        let e = unsafe { (&*index_cells.add(s)).load(Ordering::Relaxed) } as i32;
        if e > 0 {
            let idx = (e as usize) - 1;
            if idx >= hashes_len || idx >= keys_len {
                return None;
            }
            let eh = unsafe { (&*hashes_cells.add(idx)).load(Ordering::Relaxed) } as i32;
            if eh == h && eq_at(idx)? {
                return Some(Some(idx));
            }
        } else if e == 0 {
            return Some(None);
        }
        perturb >>= 5;
        s = (s.wrapping_mul(5).wrapping_add(perturb).wrapping_add(1)) & mask;
    }
}

#[cfg(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little")))]
#[inline]
pub(super) unsafe fn lookup_with_packed(
    layout: &VmLayout,
    fields: *const u8,
    mono: u64,
    key: AbiValue,
) -> Option<AbiValue> {
    let index_off = ((mono >> 24) & 0xFF) as usize;
    let hashes_off = ((mono >> 16) & 0xFF) as usize;
    let keys_off = ((mono >> 8) & 0xFF) as usize;
    let values_off = (mono & 0xFF) as u8;

    let index_handle = unsafe { load_array_field(layout, fields, index_off)? };
    let (index_data, index_mode, index_size) = unsafe { guard_array(layout, index_handle)? };
    if index_mode != layout.arr_mode_i32 {
        return None;
    }
    let index_len = (index_size >> 2) as usize;
    if index_len < 2 || !index_len.is_power_of_two() {
        return None;
    }

    let hashes_handle = unsafe { load_array_field(layout, fields, hashes_off)? };
    let (hashes_data, hashes_mode, hashes_size) = unsafe { guard_array(layout, hashes_handle)? };
    if hashes_mode != layout.arr_mode_i32 {
        return None;
    }
    let hashes_len = (hashes_size >> 2) as usize;

    let keys_handle = unsafe { load_array_field(layout, fields, keys_off)? };
    let (keys_data, keys_mode, keys_size) = unsafe { guard_array(layout, keys_handle)? };

    let index_cells = index_data.cast::<AtomicU32>();
    let hashes_cells = hashes_data.cast::<AtomicU32>();

    let hit_idx: Option<usize> = if keys_mode == layout.arr_mode_i32 && key.tag == value_tag::I64 {
        let k_i32 = i32::try_from(key.payload as i64).ok()?;
        let keys_cells = keys_data.cast::<AtomicU32>();
        unsafe {
            probe_slots(
                index_cells,
                index_len,
                hashes_cells,
                hashes_len,
                (keys_size >> 2) as usize,
                mix_hash31(k_i32),
                |idx| Some(((&*keys_cells.add(idx)).load(Ordering::Relaxed) as i32) == k_i32),
            )?
        }
    } else if keys_mode == layout.arr_mode_i64 && key.tag == value_tag::I64 {
        let k_u64 = key.payload;
        let keys_cells = keys_data.cast::<AtomicU64>();
        let h = mix_hash31((k_u64 ^ (k_u64 >> 32)) as i32);
        unsafe {
            probe_slots(
                index_cells,
                index_len,
                hashes_cells,
                hashes_len,
                (keys_size >> 3) as usize,
                h,
                |idx| Some((&*keys_cells.add(idx)).load(Ordering::Relaxed) == k_u64),
            )?
        }
    } else if keys_mode == layout.arr_mode_ref && key.tag == value_tag::STR {
        let q_hdr_addr = key.payload & layout.str_handle_addr_mask;
        let q_hdr = q_hdr_addr as *const u8;
        let q_len = unsafe { *(q_hdr.offset(layout.str_len_offset as isize).cast::<u32>()) } as usize;
        let q_bytes = unsafe {
            core::slice::from_raw_parts(q_hdr.offset(layout.str_data_offset as isize), q_len)
        };
        let keys_cells = keys_data.cast::<AtomicU64>();
        let h = unsafe { str_hash31(layout, q_hdr, q_bytes) };
        unsafe {
            probe_slots(
                index_cells,
                index_len,
                hashes_cells,
                hashes_len,
                (keys_size >> 3) as usize,
                h,
                |idx| {
                    let raw = (&*keys_cells.add(idx)).load(Ordering::Acquire);
                    let rk = (raw & layout.ref_word_kind_mask) as usize;
                    let etag = *layout.kind_to_value_tag_ptr.add(rk);
                    if etag != value_tag::STR {
                        return None;
                    }
                    let e_hdr_addr = (raw & !layout.ref_word_kind_mask) & layout.str_handle_addr_mask;
                    if e_hdr_addr == q_hdr_addr {
                        return Some(true);
                    }
                    let e_hdr = e_hdr_addr as *const u8;
                    let e_len =
                        *(e_hdr.offset(layout.str_len_offset as isize).cast::<u32>()) as usize;
                    if e_len != q_len {
                        return Some(false);
                    }
                    let e_bytes = core::slice::from_raw_parts(
                        e_hdr.offset(layout.str_data_offset as isize),
                        e_len,
                    );
                    Some(e_bytes == q_bytes)
                },
            )?
        }
    } else if keys_mode == layout.arr_mode_chars && key.tag == value_tag::CHAR {
        let k_u32 = key.payload as u32;
        let keys_cells = keys_data.cast::<AtomicU32>();
        unsafe {
            probe_slots(
                index_cells,
                index_len,
                hashes_cells,
                hashes_len,
                (keys_size >> 2) as usize,
                mix_hash31(k_u32 as i32),
                |idx| Some((&*keys_cells.add(idx)).load(Ordering::Relaxed) == k_u32),
            )?
        }
    } else if keys_mode == layout.arr_mode_bytes && key.tag == value_tag::I64 {
        let k_i64 = key.payload as i64;
        if !(0..=255).contains(&k_i64) {
            return None;
        }
        let k_u8 = k_i64 as u8;
        let keys_cells = keys_data.cast::<AtomicU8>();
        unsafe {
            probe_slots(
                index_cells,
                index_len,
                hashes_cells,
                hashes_len,
                keys_size as usize,
                mix_hash31(k_i64 as i32),
                |idx| Some((&*keys_cells.add(idx)).load(Ordering::Relaxed) == k_u8),
            )?
        }
    } else {
        return None;
    };

    if values_off == VALUES_NONE_OFFSET {
        return Some(AbiValue::from_bool(hit_idx.is_some()));
    }

    let values_handle = unsafe { load_array_field(layout, fields, usize::from(values_off))? };
    if let Some(idx) = hit_idx {
        return unsafe { try_array_get_raw(layout, values_handle, idx as u64) };
    }
    let (_, values_mode, _) = unsafe { guard_array(layout, values_handle)? };
    if values_mode == layout.arr_mode_i32
        || values_mode == layout.arr_mode_i64
        || values_mode == layout.arr_mode_bytes
    {
        Some(AbiValue::from_i64(0))
    } else if values_mode == layout.arr_mode_f64 {
        Some(AbiValue {
            tag: value_tag::F64,
            _pad: [0; 7],
            payload: 0,
        })
    } else if values_mode == layout.arr_mode_chars {
        Some(AbiValue {
            tag: value_tag::CHAR,
            _pad: [0; 7],
            payload: 0,
        })
    } else {
        None
    }
}
