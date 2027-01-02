//! Inline `Std.Buffers.BinaryPrimitives` byte-array read/write fast paths for `z42-interp`.

use z42_abi::types::{value_tag, AbiValue};
use z42_rs::engine::layout::{PackedArrayMode, VmLayout};

use super::fast_mem::{guard_array_payload, reg_payload, reg_tag, write_reg_i64};

#[inline(always)]
pub(crate) unsafe fn try_binprim_read_reg(
    layout: &VmLayout,
    regs: *mut AbiValue,
    kind: u8,
    dst: u16,
    arr: u16,
    off: u16,
) -> bool {
    #[cfg(not(all(target_pointer_width = "64", target_endian = "little")))]
    {
        let _ = (layout, regs, kind, dst, arr, off);
        false
    }
    #[cfg(all(target_pointer_width = "64", target_endian = "little"))]
    {
        if unsafe { reg_tag(regs, off) } != value_tag::I64
            || unsafe { reg_tag(regs, arr) } != value_tag::ARRAY
        {
            return false;
        }
        let Some((hdr, mode, size)) =
            (unsafe { guard_array_payload(layout, reg_payload(regs, arr)) })
        else {
            return false;
        };
        if mode as u8 != layout.array_mode_value(PackedArrayMode::Bytes) {
            return false;
        }
        let width: usize = match kind {
            0..=3 => 2,
            4..=7 => 4,
            8..=9 => 8,
            _ => return false,
        };
        let off_u64 = unsafe { reg_payload(regs, off) };
        if off_u64 > (usize::MAX as u64) {
            return false;
        }
        let Some(end) = (off_u64 as usize).checked_add(width) else {
            return false;
        };
        if end > (size as usize) {
            return false;
        }
        let ptr = unsafe { hdr.offset(layout.arr_data_offset as isize).add(off_u64 as usize) };
        let val: i64 = unsafe {
            match kind {
                0 => i64::from(u16::from_le(ptr.cast::<u16>().read_unaligned())),
                1 => i64::from(i16::from_le(ptr.cast::<i16>().read_unaligned())),
                2 => i64::from(u16::from_be(ptr.cast::<u16>().read_unaligned())),
                3 => i64::from(i16::from_be(ptr.cast::<i16>().read_unaligned())),
                4 => i64::from(u32::from_le(ptr.cast::<u32>().read_unaligned())),
                5 => i64::from(i32::from_le(ptr.cast::<i32>().read_unaligned())),
                6 => i64::from(u32::from_be(ptr.cast::<u32>().read_unaligned())),
                7 => i64::from(i32::from_be(ptr.cast::<i32>().read_unaligned())),
                8 => i64::from_le(ptr.cast::<i64>().read_unaligned()),
                _ => i64::from_be(ptr.cast::<i64>().read_unaligned()),
            }
        };
        unsafe { write_reg_i64(regs, dst, val) };
        true
    }
}

#[inline(always)]
pub(crate) unsafe fn try_binprim_write_reg(
    layout: &VmLayout,
    regs: *const AbiValue,
    kind: u8,
    arr: u16,
    off: u16,
    val: u16,
) -> bool {
    #[cfg(not(all(target_pointer_width = "64", target_endian = "little")))]
    {
        let _ = (layout, regs, kind, arr, off, val);
        false
    }
    #[cfg(all(target_pointer_width = "64", target_endian = "little"))]
    {
        if unsafe { reg_tag(regs, off) } != value_tag::I64
            || unsafe { reg_tag(regs, val) } != value_tag::I64
            || unsafe { reg_tag(regs, arr) } != value_tag::ARRAY
        {
            return false;
        }
        let Some((hdr, mode, size)) =
            (unsafe { guard_array_payload(layout, reg_payload(regs, arr)) })
        else {
            return false;
        };
        if mode as u8 != layout.array_mode_value(PackedArrayMode::Bytes) {
            return false;
        }
        let width: usize = match kind {
            0 | 1 => 2,
            2 | 3 => 4,
            4 | 5 => 8,
            _ => return false,
        };
        let off_u64 = unsafe { reg_payload(regs, off) };
        if off_u64 > (usize::MAX as u64) {
            return false;
        }
        let Some(end) = (off_u64 as usize).checked_add(width) else {
            return false;
        };
        if end > (size as usize) {
            return false;
        }
        let ptr = unsafe {
            (hdr as *mut u8)
                .offset(layout.arr_data_offset as isize)
                .add(off_u64 as usize)
        };
        let v = unsafe { reg_payload(regs, val) };
        unsafe {
            match kind {
                0 => ptr.cast::<u16>().write_unaligned((v as u16).to_le()),
                1 => ptr.cast::<u16>().write_unaligned((v as u16).to_be()),
                2 => ptr.cast::<u32>().write_unaligned((v as u32).to_le()),
                3 => ptr.cast::<u32>().write_unaligned((v as u32).to_be()),
                4 => ptr.cast::<u64>().write_unaligned(v.to_le()),
                _ => ptr.cast::<u64>().write_unaligned(v.to_be()),
            }
        }
        true
    }
}
