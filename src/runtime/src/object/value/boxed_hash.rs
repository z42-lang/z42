//! Content hashing for a boxed value-struct payload.

use super::Value;

const FNV_OFFSET: u32 = 2_166_136_261;
const FNV_PRIME: u32 = 16_777_619;

fn is_negative_zero(bytes: &[u8]) -> bool {
    bytes.split_last().is_some_and(|(&sign, rest)| {
        sign == 0x80 && rest.iter().all(|&byte| byte == 0)
    })
}

/// Canonicalize negative zero in the float lanes of a value snapshot. Struct equality
/// treats both zeros as equal, so the default hash must see the same bytes for both.
pub(crate) fn normalize_signed_zero(
    bytes: &mut [u8], float_fields: &[std::ops::Range<usize>],
) -> anyhow::Result<()> {
    for range in float_fields {
        let field = bytes.get_mut(range.clone())
            .ok_or_else(|| anyhow::anyhow!("struct hash: invalid float field range {range:?}"))?;
        if is_negative_zero(field) {
            field[field.len() - 1] = 0;
        }
    }
    Ok(())
}

/// Hash borrowed arena storage, substituting zero for the sign byte of each negative zero.
/// Float ranges are cached in order of increasing offset and do not overlap.
#[inline]
pub(crate) fn hash_struct_with_floats(
    bytes: &[u8], refs: &[Value], float_fields: &[std::ops::Range<usize>],
) -> anyhow::Result<i64> {
    let mut h = FNV_OFFSET;
    let mut start = 0;
    for range in float_fields {
        let field = bytes.get(range.clone())
            .ok_or_else(|| anyhow::anyhow!("struct hash: invalid float field range {range:?}"))?;
        if is_negative_zero(field) {
            let sign = range.end - 1;
            h = hash_bytes(h, &bytes[start..sign]).wrapping_mul(FNV_PRIME);
            start = range.end;
        }
    }
    Ok(hash_refs(hash_bytes(h, &bytes[start..]), refs))
}

/// add-struct-value-eq-fastpath：payload 级哈希——boxed、frame arena `StructRef`、
/// `struct[]` 元素三种表示共用同一实现，同值 struct 无论从哪种表示进来哈希都相同
/// （值相等 ⇒ 哈希相等这条契约跨表示成立）。
pub(crate) fn hash_struct_payload(bytes: &[u8], refs: &[Value]) -> i64 {
    hash_refs(hash_bytes(FNV_OFFSET, bytes), refs)
}

/// Hash primitive-only boxes in storage order. Use the same aligned atomic
/// widths and ordering as Cells::copy_out, without staging the whole payload.
#[inline]
pub(crate) fn hash_primitive_cells(cells: super::Cells<'_>) -> i64 {
    use std::sync::atomic::Ordering;
    let mut h = FNV_OFFSET;
    let mut off = 0;
    while cells.len() - off >= 8 {
        h = hash_bytes(h, &cells.load_word(off, Ordering::Acquire).to_ne_bytes());
        off += 8;
    }
    for width in [4, 2, 1] {
        if cells.len() - off >= width {
            let bits = cells.load_bits(off, width).expect("aligned primitive tail");
            let bytes = bits.to_ne_bytes();
            let start = if cfg!(target_endian = "big") { 8 - width } else { 0 };
            h = hash_bytes(h, &bytes[start..start + width]);
            off += width;
        }
    }
    hash_refs(h, &[])
}

fn hash_bytes(mut h: u32, bytes: &[u8]) -> u32 {
    for &byte in bytes {
        h = (h ^ u32::from(byte)).wrapping_mul(FNV_PRIME);
    }
    h
}

fn hash_refs(mut h: u32, refs: &[Value]) -> i64 {
    for r in refs {
        let value = r.unproject_interface();
        // Erased type parameters store scalar values in reference slots. Integer
        // boxes compare equal to their unboxed representation.
        let scalar = match value {
            Value::BoxedStruct(boxed) => boxed.borrow().boxed_scalar().unwrap_or(value),
            _ => value,
        };
        let rh: u32 = match scalar {
            Value::I64(i) => hash_bytes(FNV_OFFSET, &i.to_le_bytes()),
            Value::F64(f) => hash_bytes(FNV_OFFSET, &(if f == 0.0 { 0 } else { f.to_bits() }).to_le_bytes()),
            Value::Bool(b) => u32::from(b),
            Value::Char(c) => c as u32,
            // `FNV_PRIME` is odd, so bit 31 of `rh` never influences bits 0..30 across modular
            // multiplications and is masked out by the final `& 0x7fff_ffff`; reusing the
            // memoized 31-bit FNV-1a hash is bit-for-bit identical while avoiding O(len) rescans.
            Value::Str(s) => s.hash_code() as u32,
            Value::Object(gc) if gc.type_desc().is_zero_payload_struct() => 0,
            Value::Object(gc) => gc.var_ref().identity_hash() as u32,
            Value::Array(gc) => gc.var_ref().identity_hash() as u32,
            _ => 0,
        };
        h = (h ^ rh).wrapping_mul(FNV_PRIME);
    }
    (h & 0x7fff_ffff) as i64
}


#[cfg(test)]
#[path = "boxed_hash_tests.rs"]
mod boxed_hash_tests;
