//! Endianness-explicit byte-array / UTF-8 read-write builtins (`Std.Buffers.BinaryPrimitives`)
//! and 128-bit portable SIMD lane builtins (`Std.Numerics.Vector128`).

use crate::exec::builtin_abi::BuiltinError;
use crate::object::{ArrRef, ArrayMode, Str, Value};

fn require_byte_array(v: &Value, param: &'static str) -> Result<ArrRef, BuiltinError> {
    match v {
        Value::Null => Err(BuiltinError::ArgumentNull(param.into())),
        Value::Array(arr) => {
            if arr.borrow().mode() != ArrayMode::Bytes {
                return Err(BuiltinError::InvalidCast(format!(
                    "{param} must be a packed byte[]"
                )));
            }
            Ok(*arr)
        }
        _ => Err(BuiltinError::InvalidCast(format!(
            "{param} must be a byte[]"
        ))),
    }
}

fn check_offset(offset: i64, width: usize, len: usize) -> Result<usize, BuiltinError> {
    let off = usize::try_from(offset).map_err(|_| {
        BuiltinError::ArgumentOutOfRange("byte offset must be non-negative".into())
    })?;
    let end = off
        .checked_add(width)
        .filter(|&e| e <= len)
        .ok_or_else(|| {
            BuiltinError::ArgumentOutOfRange("byte slice is too small for requested width".into())
        })?;
    let _ = end;
    Ok(off)
}

fn read_bytes<const N: usize>(source: &Value, offset: i64) -> Result<[u8; N], BuiltinError> {
    let arr = require_byte_array(source, "source")?;
    let borrowed = arr.borrow();
    let off = check_offset(offset, N, borrowed.len())?;
    let mut buf = [0u8; N];
    if !borrowed.copy_byte_range(off, &mut buf) {
        return Err(BuiltinError::Internal(
            "validated BinaryPrimitives source range changed".into(),
        ));
    }
    Ok(buf)
}

fn write_bytes<const N: usize>(
    destination: &Value,
    offset: i64,
    bytes: [u8; N],
) -> Result<(), BuiltinError> {
    let arr = require_byte_array(destination, "destination")?;
    let borrowed = arr.borrow();
    let off = check_offset(offset, N, borrowed.len())?;
    if !borrowed.write_byte_range(off, &bytes) {
        return Err(BuiltinError::Internal(
            "validated BinaryPrimitives destination range changed".into(),
        ));
    }
    Ok(())
}

#[inline]
fn map_u8x8(a: i64, b: i64, f: impl Fn(u8, u8) -> u8) -> i64 {
    let ab = (a as u64).to_le_bytes();
    let bb = (b as u64).to_le_bytes();
    let mut out = [0u8; 8];
    let mut i = 0;
    while i < 8 {
        out[i] = f(ab[i], bb[i]);
        i += 1;
    }
    u64::from_le_bytes(out) as i64
}

#[inline]
fn map_u32x2(a: i64, b: i64, f: impl Fn(u32, u32) -> u32) -> i64 {
    let ua = a as u64;
    let ub = b as u64;
    let r0 = f(ua as u32, ub as u32) as u64;
    let r1 = f((ua >> 32) as u32, (ub >> 32) as u32) as u64;
    (r0 | (r1 << 32)) as i64
}

#[z42_rs::builtins]
pub(crate) mod typed {
    use super::*;

    // ── BinaryPrimitives ─────────────────────────────────────────────────────

    #[builtin(name = "__binprim_read_u16_le")]
    pub(crate) fn read_u16_le(source: &Value, offset: i64) -> Result<i64, BuiltinError> {
        Ok(i64::from(u16::from_le_bytes(read_bytes::<2>(source, offset)?)))
    }

    #[builtin(name = "__binprim_read_u32_le")]
    pub(crate) fn read_u32_le(source: &Value, offset: i64) -> Result<i64, BuiltinError> {
        Ok(i64::from(u32::from_le_bytes(read_bytes::<4>(source, offset)?)))
    }

    #[builtin(name = "__binprim_read_u64_le")]
    pub(crate) fn read_u64_le(source: &Value, offset: i64) -> Result<i64, BuiltinError> {
        Ok(u64::from_le_bytes(read_bytes::<8>(source, offset)?) as i64)
    }

    #[builtin(name = "__binprim_write_u16_le")]
    pub(crate) fn write_u16_le(
        destination: &Value,
        offset: i64,
        value: i64,
    ) -> Result<(), BuiltinError> {
        write_bytes::<2>(destination, offset, (value as u16).to_le_bytes())
    }

    #[builtin(name = "__binprim_write_u32_le")]
    pub(crate) fn write_u32_le(
        destination: &Value,
        offset: i64,
        value: i64,
    ) -> Result<(), BuiltinError> {
        write_bytes::<4>(destination, offset, (value as u32).to_le_bytes())
    }

    #[builtin(name = "__binprim_write_u64_le")]
    pub(crate) fn write_u64_le(
        destination: &Value,
        offset: i64,
        value: i64,
    ) -> Result<(), BuiltinError> {
        write_bytes::<8>(destination, offset, (value as u64).to_le_bytes())
    }

    #[builtin(name = "__binprim_read_utf8_u64_le", pure)]
    pub(crate) fn read_utf8_u64_le(
        source: Option<&Str>,
        byte_offset: i64,
    ) -> Result<i64, BuiltinError> {
        let s = source.ok_or_else(|| BuiltinError::ArgumentNull("source".into()))?;
        let bytes = s.as_bytes();
        let off = check_offset(byte_offset, 8, bytes.len())?;
        let mut buf = [0u8; 8];
        buf.copy_from_slice(&bytes[off..off + 8]);
        Ok(u64::from_le_bytes(buf) as i64)
    }

    // ── Vector128 pure 64-bit / 128-bit lane primitives ──────────────────────

    #[builtin(name = "__simd128_movemask8", pure)]
    pub(crate) fn movemask8(lo: i64, hi: i64) -> i64 {
        let lb = (lo as u64).to_le_bytes();
        let hb = (hi as u64).to_le_bytes();
        let mut mask = 0u32;
        let mut i = 0;
        while i < 8 {
            mask |= u32::from(lb[i] >> 7) << i;
            mask |= u32::from(hb[i] >> 7) << (i + 8);
            i += 1;
        }
        i64::from(mask)
    }

    #[builtin(name = "__simd128_add8", pure)]
    pub(crate) fn add8(a: i64, b: i64) -> i64 {
        map_u8x8(a, b, u8::wrapping_add)
    }

    #[builtin(name = "__simd128_sub8", pure)]
    pub(crate) fn sub8(a: i64, b: i64) -> i64 {
        map_u8x8(a, b, u8::wrapping_sub)
    }

    #[builtin(name = "__simd128_cmpeq8", pure)]
    pub(crate) fn cmpeq8(a: i64, b: i64) -> i64 {
        map_u8x8(a, b, |x, y| if x == y { 0xFF } else { 0 })
    }

    #[builtin(name = "__simd128_cmplt_u8", pure)]
    pub(crate) fn cmplt_u8(a: i64, b: i64) -> i64 {
        map_u8x8(a, b, |x, y| if x < y { 0xFF } else { 0 })
    }

    #[builtin(name = "__simd128_cmplt_s8", pure)]
    pub(crate) fn cmplt_s8(a: i64, b: i64) -> i64 {
        map_u8x8(a, b, |x, y| if (x as i8) < (y as i8) { 0xFF } else { 0 })
    }

    #[builtin(name = "__simd128_shl8", pure)]
    pub(crate) fn shl8(a: i64, count: i64) -> i64 {
        let sh = (count as u32) & 7;
        map_u8x8(a, 0, |x, _| x << sh)
    }

    #[builtin(name = "__simd128_shr_u8", pure)]
    pub(crate) fn shr_u8(a: i64, count: i64) -> i64 {
        let sh = (count as u32) & 7;
        map_u8x8(a, 0, |x, _| x >> sh)
    }

    #[builtin(name = "__simd128_shuffle8", pure)]
    pub(crate) fn shuffle8(v_lo: i64, v_hi: i64, idx_half: i64) -> i64 {
        let mut table = [0u8; 16];
        table[0..8].copy_from_slice(&(v_lo as u64).to_le_bytes());
        table[8..16].copy_from_slice(&(v_hi as u64).to_le_bytes());
        let idxs = (idx_half as u64).to_le_bytes();
        let mut out = [0u8; 8];
        let mut i = 0;
        while i < 8 {
            let k = idxs[i];
            out[i] = if k < 16 { table[k as usize] } else { 0 };
            i += 1;
        }
        u64::from_le_bytes(out) as i64
    }

    #[builtin(name = "__simd128_add32", pure)]
    pub(crate) fn add32(a: i64, b: i64) -> i64 {
        map_u32x2(a, b, u32::wrapping_add)
    }

    #[builtin(name = "__simd128_sub32", pure)]
    pub(crate) fn sub32(a: i64, b: i64) -> i64 {
        map_u32x2(a, b, u32::wrapping_sub)
    }

    #[builtin(name = "__simd128_mul32", pure)]
    pub(crate) fn mul32(a: i64, b: i64) -> i64 {
        map_u32x2(a, b, u32::wrapping_mul)
    }

    #[builtin(name = "__simd128_cmpeq32", pure)]
    pub(crate) fn cmpeq32(a: i64, b: i64) -> i64 {
        map_u32x2(a, b, |x, y| if x == y { u32::MAX } else { 0 })
    }

    #[builtin(name = "__simd128_cmplt_s32", pure)]
    pub(crate) fn cmplt_s32(a: i64, b: i64) -> i64 {
        map_u32x2(a, b, |x, y| if (x as i32) < (y as i32) { u32::MAX } else { 0 })
    }

    #[builtin(name = "__simd128_cmplt_u32", pure)]
    pub(crate) fn cmplt_u32(a: i64, b: i64) -> i64 {
        map_u32x2(a, b, |x, y| if x < y { u32::MAX } else { 0 })
    }

    #[builtin(name = "__simd128_shl32", pure)]
    pub(crate) fn shl32(a: i64, count: i64) -> i64 {
        let sh = (count as u32) & 31;
        map_u32x2(a, 0, |x, _| x << sh)
    }

    #[builtin(name = "__simd128_shr_u32", pure)]
    pub(crate) fn shr_u32(a: i64, count: i64) -> i64 {
        let sh = (count as u32) & 31;
        map_u32x2(a, 0, |x, _| x >> sh)
    }
}
