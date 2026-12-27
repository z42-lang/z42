//! Inline string intrinsics and equality helpers for the baseline interpreter.

use core::sync::atomic::{AtomicU64, Ordering};
use z42_abi::types::{value_tag, AbiValue, ThreadHandle};
use z42_rs::engine::ir::IrStrIntrinsic;
use z42_rs::engine::layout::VmLayout;

/// Inline string `Length` / `ByteLength` / `CharAt` / `IndexOf` intrinsic
/// mirroring `z42-jit/src/translate/str_intrinsics.rs`.
#[inline(always)]
pub(crate) unsafe fn try_inline_str_intrinsic(
    layout: &VmLayout,
    thread: ThreadHandle,
    kind: IrStrIntrinsic,
    recv: AbiValue,
    idx_val: AbiValue,
    gated: bool,
) -> Option<AbiValue> {
    #[cfg(not(any(
        target_pointer_width = "64",
        all(target_pointer_width = "32", target_endian = "little")
    )))]
    {
        let _ = (layout, thread, kind, recv, idx_val, gated);
        return None;
    }
    #[cfg(any(
        target_pointer_width = "64",
        all(target_pointer_width = "32", target_endian = "little")
    ))]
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
                (&*reg
                    .offset(layout.cctor_module_pending_offset as isize)
                    .cast::<AtomicU64>())
                    .load(Ordering::Relaxed)
            };
            let failed = unsafe {
                (&*reg
                    .offset(layout.cctor_module_failed_offset as isize)
                    .cast::<AtomicU64>())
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
        if kind == IrStrIntrinsic::ByteAt {
            if idx_val.tag != value_tag::I64 {
                return None;
            }
            let idx = idx_val.payload;
            if idx >= len {
                return None;
            }
            let byte = unsafe { *hdr.add(idx as usize).offset(layout.str_data_offset as isize) };
            return Some(AbiValue::from_i64(byte as i64));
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
                let byte =
                    unsafe { *hdr.add(idx as usize).offset(layout.str_data_offset as isize) };
                Some(AbiValue {
                    tag: value_tag::CHAR,
                    _pad: [0; 7],
                    payload: byte as u64,
                })
            }
            IrStrIntrinsic::IndexOf => {
                if idx_val.tag != value_tag::STR {
                    return None;
                }
                let n_hdr = (idx_val.payload & layout.str_handle_addr_mask) as *const u8;
                let n_len =
                    unsafe { *(n_hdr.offset(layout.str_len_offset as isize).cast::<u32>()) }
                        as usize;
                if n_len == 0 {
                    return Some(AbiValue::from_i64(0));
                }
                let h_len = len as usize;
                if n_len > h_len {
                    return Some(AbiValue::from_i64(-1));
                }
                let h_bytes = unsafe {
                    core::slice::from_raw_parts(
                        hdr.offset(layout.str_data_offset as isize),
                        h_len,
                    )
                };
                let n_bytes = unsafe {
                    core::slice::from_raw_parts(
                        n_hdr.offset(layout.str_data_offset as isize),
                        n_len,
                    )
                };
                let at = find_bytes_fast(h_bytes, n_bytes).map_or(-1, |i| i as i64);
                Some(AbiValue::from_i64(at))
            }
            IrStrIntrinsic::ByteLength
            | IrStrIntrinsic::ByteAt
            | IrStrIntrinsic::None
            | IrStrIntrinsic::FromUtf8 => None,
        }
    }
}

#[inline]
fn find_byte_swar(hay: &[u8], needle: u8) -> Option<usize> {
    let mut i = 0;
    let len = hay.len();
    let ptr = hay.as_ptr();
    let splat = u64::from_ne_bytes([needle; 8]);
    const LO: u64 = 0x0101_0101_0101_0101;
    const HI: u64 = 0x8080_8080_8080_8080;
    while i + 8 <= len {
        // SAFETY: `i + 8 <= len` guarantees 8 readable bytes.
        let word = unsafe { ptr.add(i).cast::<u64>().read_unaligned() };
        let x = word ^ splat;
        let has_zero = x.wrapping_sub(LO) & !x & HI;
        if has_zero != 0 {
            #[cfg(target_endian = "little")]
            let lane = (has_zero.trailing_zeros() >> 3) as usize;
            #[cfg(target_endian = "big")]
            let lane = (has_zero.leading_zeros() >> 3) as usize;
            return Some(i + lane);
        }
        i += 8;
    }
    while i < len {
        if hay[i] == needle {
            return Some(i);
        }
        i += 1;
    }
    None
}

#[inline]
fn find_bytes_fast(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    let nlen = needle.len();
    let first = needle[0];
    if nlen == 1 {
        return find_byte_swar(haystack, first);
    }
    let tail = &needle[1..];
    let limit = haystack.len() - nlen + 1;
    let mut off = 0;
    while off < limit {
        let rel = find_byte_swar(&haystack[off..limit], first)?;
        let pos = off + rel;
        if &haystack[pos + 1..pos + nlen] == tail {
            return Some(pos);
        }
        off = pos + 1;
    }
    None
}

/// Inline UTF-8 byte equality for two `STR` values without bouncing through Core FFI.
#[inline(always)]
pub(crate) unsafe fn try_str_eq(layout: &VmLayout, a: AbiValue, b: AbiValue) -> Option<bool> {
    #[cfg(not(any(
        target_pointer_width = "64",
        all(target_pointer_width = "32", target_endian = "little")
    )))]
    {
        let _ = (layout, a, b);
        return None;
    }
    #[cfg(any(
        target_pointer_width = "64",
        all(target_pointer_width = "32", target_endian = "little")
    ))]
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
        let sa =
            unsafe { core::slice::from_raw_parts(ha.offset(layout.str_data_offset as isize), la) };
        let sb =
            unsafe { core::slice::from_raw_parts(hb.offset(layout.str_data_offset as isize), lb) };
        Some(sa == sb)
    }
}

/// Fast path for `String.FromUtf8(byte[], int, int)` via `ArrayService::str_from_utf8_fast`.
#[inline(always)]
pub(crate) unsafe fn try_str_from_utf8(
    array_svc: &z42_rs::engine::services::ArrayService,
    thread: ThreadHandle,
    regs: &[AbiValue],
    args: &[u32],
) -> Option<AbiValue> {
    let (&av, &ov, &cv) = (
        regs.get(*args.first()? as usize)?,
        regs.get(*args.get(1)? as usize)?,
        regs.get(*args.get(2)? as usize)?,
    );
    if av.tag != value_tag::ARRAY || ov.tag != value_tag::I64 || cv.tag != value_tag::I64 {
        return None;
    }
    let mut out = AbiValue::NULL;
    let rc = unsafe {
        (array_svc.str_from_utf8_fast)(thread, av.payload, ov.payload as i64, cv.payload as i64, &mut out)
    };
    (rc == 0).then_some(out)
}
