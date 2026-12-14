//! Value structs resident on the heap (object model R3): an inline struct field of an object, a
//! boxed struct, a `struct[]` element.
//!
//! A heap blob has exactly the compiler's struct layout (`StructTypeLayout`): primitive leaves at
//! their natural width, and every reference leaf an 8 B self-describing reference word
//! (`ref_word`) in the 8 B slot the compiler reserves for it. An object's inline struct is
//! therefore byte-identical to the standalone blob of a boxed struct or a `struct[]` element —
//! one layout, one set of offsets.
//!
//! The frame arena (`exec::call::struct_arena`) keeps the register-side form instead: `bytes` plus
//! the reference leaves as 16 B `Value`s, in `ref_offsets` order (it is a GC root, like the
//! registers). [`read`] / [`write`] convert between the two; every reference store goes through
//! [`ref_word::store`] (SATB on the replaced word, a box when the value does not fit 8 B), and the
//! caller hands each stored reference to its write barrier.

use super::{ref_word, union_blob};
use crate::object::{Cells, StructTypeLayout, Value};
use crate::zpkg::ir::UnionLayoutDesc;
use anyhow::{ensure, Result};
use smallvec::SmallVec;

pub(crate) fn read_layout(c: &Cells, base: usize, layout: &StructTypeLayout) -> (Vec<u8>, Vec<Value>) {
    if let Some(plan) = layout.union_layout.as_deref().filter(|_| layout.ref_count() != 0) {
        let mut bytes = vec![0; layout.size];
        let mut refs = vec![Value::Null; layout.ref_count()];
        union_blob::snapshot(c, base, plan, &mut bytes, &mut refs).expect("validated union layout");
        return (bytes, refs);
    }
    let (mut bytes, mut refs) = read(c, base, layout.size, &layout.ref_offsets);
    refs.resize(layout.ref_count(), Value::Null);
    for region in &layout.embedded_unions {
        let offset = region.offset as usize;
        let end = offset + region.plan.root().size as usize;
        union_blob::snapshot(c, base + offset, &region.plan, &mut bytes[offset..end], &mut refs[region.refs()])
            .expect("validated embedded union layout");
    }
    (bytes, refs)
}

pub(crate) fn write_layout(
    c: &Cells, base: usize, layout: &StructTypeLayout, bytes: &[u8], refs: &[Value],
    barrier: &mut dyn FnMut(&Value),
) -> Result<()> {
    if let Some(plan) = layout.union_layout.as_deref().filter(|_| layout.ref_count() != 0) {
        return write_union(c, base, plan, bytes, refs, barrier);
    }
    if layout.embedded_unions.is_empty() {
        return write(c, base, layout.size, bytes, refs, &layout.ref_offsets, barrier);
    }
    write_embedded_gaps(c, base, layout, bytes)?;
    write_refs(c, base, &layout.ref_offsets, refs, barrier)?;
    for region in &layout.embedded_unions {
        let offset = region.offset as usize;
        let end = offset + region.plan.root().size as usize;
        write_union(c, base + offset, &region.plan, &bytes[offset..end],
            refs.get(region.refs()).unwrap_or(&[]), barrier)?;
    }
    Ok(())
}

fn write_embedded_gaps(c: &Cells, base: usize, layout: &StructTypeLayout, bytes: &[u8]) -> Result<()> {
    ensure!(layout.size == bytes.len() && base.checked_add(layout.size).is_some_and(|end| end <= c.len()),
        "invalid embedded struct image size");
    for_each_embedded_gap(layout, |gap| {
        c.copy_in(base + gap.start, &bytes[gap]);
    })
}

fn for_each_embedded_gap(layout: &StructTypeLayout, mut visit: impl FnMut(std::ops::Range<usize>)) -> Result<()> {
    let mut occupied = SmallVec::<[(usize, usize); 8]>::new();
    occupied.extend(layout.ref_offsets.iter().map(|&off| (off as usize, off as usize + 8)));
    occupied.extend(layout.embedded_unions.iter().map(|region| {
        let start = region.offset as usize;
        (start, start + region.plan.root().size as usize)
    }));
    occupied.sort_unstable();
    let mut cursor = 0;
    for (start, end) in occupied {
        ensure!(end <= layout.size, "struct reference exceeds storage");
        if cursor < start { visit(cursor..start); }
        cursor = cursor.max(end);
    }
    if cursor < layout.size { visit(cursor..layout.size); }
    Ok(())
}

pub(crate) fn clear_embedded_range(
    c: &Cells, index: usize, count: usize, layout: &StructTypeLayout,
) -> Result<()> {
    let end = index.checked_add(count).ok_or_else(|| anyhow::anyhow!("struct clear range overflow"))?;
    ensure!(end.checked_mul(layout.size).is_some_and(|end| end <= c.len()), "invalid embedded struct clear range");
    if count == 0 { return Ok(()); }
    let mut gaps = SmallVec::<[std::ops::Range<usize>; 8]>::new();
    for_each_embedded_gap(layout, |gap| gaps.push(gap))?;
    for element in index..end {
        let base = element * layout.size;
        for gap in &gaps {
            ensure!(c.clear_bytes(base + gap.start, gap.len()), "invalid embedded struct primitive gap");
        }
        for &offset in &layout.ref_offsets {
            ref_word::store_word_recorded(c, base + offset as usize, 0);
        }
        for region in &layout.embedded_unions {
            union_blob::clear(c, base + region.offset as usize, &region.plan)?;
        }
    }
    Ok(())
}

/// Copy an encoded snapshot without allocating reference boxes or exposing a torn tag.
pub(crate) fn read_image(c: &Cells, base: usize, layout: &StructTypeLayout, bytes: &mut [u8]) -> Result<()> {
    ensure!(bytes.len() == layout.size && c.copy_out(base, bytes), "invalid struct snapshot bounds");
    for region in &layout.embedded_unions {
        let offset = region.offset as usize;
        let end = offset + region.plan.root().size as usize;
        union_blob::read(c, base + offset, &mut bytes[offset..end])?;
    }
    Ok(())
}

pub(crate) fn write_image(c: &Cells, base: usize, layout: &StructTypeLayout, bytes: &[u8]) -> Result<()> {
    write_embedded_gaps(c, base, layout, bytes)?;
    for &offset in &layout.ref_offsets {
        let offset = offset as usize;
        let word = u64::from_le_bytes(bytes[offset..offset + 8].try_into()?);
        ref_word::store_word_recorded(c, base + offset, word);
    }
    for region in &layout.embedded_unions {
        let offset = region.offset as usize;
        let end = offset + region.plan.root().size as usize;
        union_blob::replace_encoded(c, base + offset, &region.plan, &bytes[offset..end])?;
    }
    Ok(())
}

pub(crate) fn visit_embedded(
    c: &Cells, base: usize, layout: &StructTypeLayout, visit: &mut dyn FnMut(&Value),
) {
    for region in &layout.embedded_unions {
        union_blob::visit_refs(c, base + region.offset as usize, &region.plan, &mut |_, value| visit(value))
            .expect("validated embedded union layout");
    }
}

#[cfg(test)]
pub(crate) fn clear_embedded_for_sweep(c: &Cells, base: usize, layout: &StructTypeLayout) {
    for region in &layout.embedded_unions {
        union_blob::clear_for_sweep(c, base + region.offset as usize, &region.plan)
            .expect("validated embedded union layout");
    }
}

fn write_union(
    c: &Cells, base: usize, plan: &UnionLayoutDesc, bytes: &[u8], refs: &[Value],
    barrier: &mut dyn FnMut(&Value),
) -> Result<()> {
    let mut image = SmallVec::<[u8; 64]>::from_slice(bytes);
    union_blob::with_encoded_payload(crate::gc::ambient::current_heap(), plan, &mut image, refs, |encoded| {
        union_blob::replace_encoded(c, base, plan, encoded)?;
        union_blob::visit_refs(c, base, plan, &mut |_, value| barrier(value))
    })
}

/// Copy the blob of `size` bytes at `base` out into the arena form: the bytes (with every
/// reference slot zeroed — the copy never carries handle bits) and the reference leaves decoded
/// in `ref_offsets` order (offsets are blob-relative).
pub(crate) fn read(c: &Cells, base: usize, size: usize, ref_offsets: &[u32]) -> (Vec<u8>, Vec<Value>) {
    let mut bytes = vec![0u8; size];
    let mut refs = vec![Value::Null; ref_offsets.len()];
    read_into(c, base, &mut bytes, &mut refs, ref_offsets);
    (bytes, refs)
}

/// [`read`] into storage the caller provides: `bytes` is the blob, `refs` takes the reference
/// leaves in `ref_offsets` order. Nothing is allocated, so a reader can copy straight from a
/// heap object into a destination it already owns.
pub(crate) fn read_into(c: &Cells, base: usize, bytes: &mut [u8], refs: &mut [Value], ref_offsets: &[u32]) {
    c.copy_out(base, bytes);
    for (out, &ro) in refs.iter_mut().zip(ref_offsets) {
        let ro = ro as usize;
        if let Some(slot) = bytes.get_mut(ro..ro + 8) {
            slot.fill(0);
        }
        *out = ref_word::load(c, base + ro);
    }
}

/// Copy the arena form `(src_bytes, src_refs)` into the blob of `size` bytes at `base`.
/// Primitive bytes are copied around the reference slots; each reference leaf is stored as a
/// reference word and the reference that landed (the box, for a value that did not fit) goes to
/// `barrier`. A missing `src_refs` entry stores `null`.
pub(crate) fn write(
    c: &Cells, base: usize, size: usize, src_bytes: &[u8], src_refs: &[Value], ref_offsets: &[u32],
    barrier: &mut dyn FnMut(&Value),
) -> anyhow::Result<()> {
    let n = size.min(src_bytes.len());
    let gaps = |from: usize, to: usize| {
        if from < to.min(n) {
            c.copy_in(base + from, &src_bytes[from..to.min(n)]);
        }
    };
    if ref_offsets.windows(2).all(|w| w[0] < w[1]) {
        let mut cur = 0usize;
        for &ro in ref_offsets {
            gaps(cur, ro as usize);
            cur = ro as usize + 8;
        }
        gaps(cur, n);
    } else {
        let mut sorted = ref_offsets.to_vec();
        sorted.sort_unstable();
        let mut cur = 0usize;
        for ro in sorted {
            gaps(cur, ro as usize);
            cur = ro as usize + 8;
        }
        gaps(cur, n);
    }
    write_refs(c, base, ref_offsets, src_refs, barrier)
}

fn write_refs(c: &Cells, base: usize, ref_offsets: &[u32], src_refs: &[Value],
    barrier: &mut dyn FnMut(&Value),
) -> Result<()> {
    for (k, &ro) in ref_offsets.iter().enumerate() {
        let v = src_refs.get(k).copied().unwrap_or(Value::Null);
        ref_word::store(c, base + ro as usize, &v)?.with_barrier_value(&v, |s| barrier(s));
    }
    Ok(())
}

/// Clear a checked sequence of blobs without materializing zero buffers. Primitive
/// gaps retain the normal atomic chunk protocol; each reference deletion uses SATB.
pub(crate) fn clear_range(c: &Cells, index: usize, count: usize, size: usize,
    ref_offsets: &[u32]) -> anyhow::Result<()> {
    let base = index.checked_mul(size).ok_or_else(|| anyhow::anyhow!("struct clear start overflow"))?;
    let len = count.checked_mul(size).ok_or_else(|| anyhow::anyhow!("struct clear length overflow"))?;
    anyhow::ensure!(base.checked_add(len).is_some_and(|end| end <= c.len()), "invalid struct clear range");
    if count == 0 { return Ok(()); }
    for &offset in ref_offsets {
        let offset = offset as usize;
        anyhow::ensure!(offset % 8 == 0 && offset.checked_add(8).is_some_and(|end| end <= size)
            && (base + offset) % 8 == 0 && (count <= 1 || size % 8 == 0), "invalid struct reference offset");
    }
    if size == 0 { return Ok(()); }
    // Reuse the contiguous reference clear only when the leaves cover the
    // entire row in address order, preserving the order of SATB deletions.
    if size % 8 == 0 && ref_offsets.len() == size / 8
        && ref_offsets.iter().enumerate().all(|(word, &offset)| offset as usize == word * 8)
    {
        anyhow::ensure!(ref_word::clear_range(c, base / 8, len / 8), "invalid struct reference clear range");
        return Ok(());
    }
    // Aligned leaves divide a whole-word row into whole-word gaps. A single
    // pass keeps the existing 8-byte stores and strengthens gaps to Release.
    if !ref_offsets.is_empty() && size % 8 == 0 && c.try_clear_unmarked_words(base / 8, len / 8) {
        return Ok(());
    }
    // Layouts are immutable: check/order their gaps once for the complete range.
    let sorted = if ref_offsets.windows(2).all(|pair| pair[0] <= pair[1]) {
        std::borrow::Cow::Borrowed(ref_offsets)
    } else {
        let mut offsets = ref_offsets.to_vec();
        offsets.sort_unstable();
        std::borrow::Cow::Owned(offsets)
    };
    // Select each primitive gap once for all elements. References remain
    // untouched until their individual SATB deletion below.
    let mut cursor = 0;
    for &offset in sorted.iter() {
        let offset = offset as usize;
        if cursor < offset {
            anyhow::ensure!(c.clear_strided_bytes(base + cursor, count, size, offset - cursor), "invalid struct primitive gap");
        }
        cursor = offset + 8;
    }
    if cursor < size {
        anyhow::ensure!(c.clear_strided_bytes(base + cursor, count, size, size - cursor), "invalid struct primitive tail");
    }
    // SAFETY: the full range and every reference offset were checked above.
    unsafe { ref_word::clear_struct_refs(c, base, count, size, ref_offsets); }
    Ok(())
}

/// Visit the blob's reference edges (GC tracing — a boxed value yields its box).
#[inline]
pub(crate) fn visit(c: &Cells, base: usize, ref_offsets: &[u32], visit: &mut dyn FnMut(&Value)) {
    for &ro in ref_offsets {
        ref_word::visit(c, base + ro as usize, visit);
    }
}
