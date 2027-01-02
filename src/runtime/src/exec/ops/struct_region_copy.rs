//! Whole-region byte + reference copy for inline/standalone structs with custom layouts
//! (`CUnion`, `Explicit`, or explicit `Size`).
//!
//! Preserves overlapping union bit patterns (including signaling NaN bits written through an
//! integer union arm) and tail padding bytes while maintaining GC SATB and generational barriers.

use crate::exec::call::transient_arena::StructView;
use crate::exec::ops::object::struct_leaf::as_struct_ref;
use crate::object::value::struct_blob;
use crate::object::{StructTypeLayout, Value};
use crate::vm::VmContext;
use anyhow::{anyhow, bail, ensure, Result};
use smallvec::SmallVec;

pub(crate) fn copy_struct_region(
    ctx: &VmContext,
    src_base: &Value,
    src_root: &str,
    src_path: &str,
    dst_base: &Value,
    dst_root: &str,
    dst_path: &str,
    struct_type: &str,
) -> Result<()> {
    let struct_td = ctx
        .loader()
        .resolve_type(struct_type)
        .filter(|td| td.is_struct())
        .ok_or_else(|| anyhow!("__struct_copy_region: unknown struct type `{struct_type}`"))?;
    let layout = struct_td
        .struct_layout()
        .ok_or_else(|| anyhow!("__struct_copy_region: missing layout for `{struct_type}`"))?;
    if layout.size == 0 {
        return Ok(());
    }
    let src_off = resolve_opt_path(ctx, src_root, src_path, src_base, "__struct_copy_region src")?;
    let dst_off = resolve_opt_path(ctx, dst_root, dst_path, dst_base, "__struct_copy_region dst")?;
    let (bytes, refs) = read_region(ctx, src_base, src_off as usize, &layout)?;
    write_region(ctx, dst_base, dst_off as usize, &layout, &bytes, &refs)
}

pub(super) fn resolve_opt_path(
    ctx: &VmContext,
    root: &str,
    path_str: &str,
    base_val: &Value,
    who: &str,
) -> Result<u32> {
    if path_str.is_empty() {
        return Ok(0);
    }
    let mut indices = SmallVec::<[u16; 4]>::new();
    for seg in path_str.split('/') {
        indices.push(seg.parse::<u16>()?);
    }
    super::resolve_for_access(ctx, root, &indices, base_val, who)
}

pub(crate) fn read_region(
    ctx: &VmContext,
    base_val: &Value,
    off: usize,
    layout: &StructTypeLayout,
) -> Result<(Vec<u8>, Vec<Value>)> {
    match base_val {
        Value::Object(gc) | Value::BoxedStruct(gc) => Ok(gc.borrow().read_struct_blob(off, layout)),
        Value::StackObject { idx, frame_id } => {
            ctx.exec()
                .with_stack_object(*idx, *frame_id, |obj| obj.read_struct_blob(off, layout))
        }
        Value::Array(arr_ref) => {
            let arr = arr_ref.borrow();
            let elem_layout = arr
                .struct_layout_ref()
                .filter(|l| l.size > 0)
                .ok_or_else(|| anyhow!("__struct_copy_region: expected non-empty struct array"))?;
            let i = off / elem_layout.size;
            let sub_off = off % elem_layout.size;
            ensure!(i < arr.len(), "struct array index out of range");
            ensure!(
                sub_off
                    .checked_add(layout.size)
                    .is_some_and(|end| end <= elem_layout.size),
                "__struct_copy_region: source region exceeds struct array element"
            );
            let (cells, _) = arr
                .struct_cells()
                .ok_or_else(|| anyhow!("__struct_copy_region: missing struct array cells"))?;
            Ok(struct_blob::read_layout(&cells, off, layout))
        }
        Value::StructRefHeap { idx, frame_id } => match ctx.exec().struct_view(*idx, *frame_id)? {
            StructView::Element(elem) => {
                let arr = elem.arr.borrow();
                let elem_layout = arr
                    .struct_layout_ref()
                    .ok_or_else(|| anyhow!("__struct_copy_region: expected struct array"))?;
                let i = elem.index as usize;
                ensure!(i < arr.len(), "struct array index out of range");
                let (cells, _) = arr
                    .struct_cells()
                    .ok_or_else(|| anyhow!("__struct_copy_region: missing struct array cells"))?;
                let base = i * elem_layout.size + off;
                ensure!(
                    off.checked_add(layout.size)
                        .is_some_and(|end| end <= elem_layout.size),
                    "__struct_copy_region: source region exceeds struct array element"
                );
                Ok(struct_blob::read_layout(&cells, base, layout))
            }
            StructView::Inline { owner, offset, .. } => {
                read_region(ctx, &owner, offset as usize + off, layout)
            }
        },
        _ => {
            let (idx, fid) = as_struct_ref(base_val, "__struct_copy_region src")?;
            ctx.exec().with_struct_slot(idx, fid, |slot| {
                let end = off
                    .checked_add(layout.size)
                    .filter(|&e| e <= slot.bytes.len())
                    .ok_or_else(|| anyhow!("__struct_copy_region: source out of frame slot bounds"))?;
                let bytes = slot.bytes[off..end].to_vec();
                let mut refs = Vec::with_capacity(layout.ref_offsets.len());
                for &ro in layout.ref_offsets.iter() {
                    let ri = slot.layout.ref_index(off as u32 + ro).ok_or_else(|| {
                        anyhow!("__struct_copy_region: missing ref leaf in source frame slot")
                    })?;
                    refs.push(slot.refs[ri]);
                }
                Ok((bytes, refs))
            })?
        }
    }
}

pub(crate) fn write_region(
    ctx: &VmContext,
    base_val: &Value,
    off: usize,
    layout: &StructTypeLayout,
    bytes: &[u8],
    refs: &[Value],
) -> Result<()> {
    match base_val {
        Value::Object(gc) | Value::BoxedStruct(gc) => {
            let owner = Value::Object(*gc);
            let mut stored_refs = SmallVec::<[Value; 4]>::new();
            gc.borrow()
                .write_struct_blob(off, layout, bytes, refs, &mut |v| {
                    if v.is_heap_ref() {
                        stored_refs.push(*v);
                    }
                })?;
            for v in &stored_refs {
                ctx.heap().write_barrier_field(&owner, off, v);
            }
            Ok(())
        }
        Value::StackObject { idx, frame_id } => ctx.exec().with_stack_object(*idx, *frame_id, |obj| {
            obj.write_struct_blob(off, layout, bytes, refs, &mut |_| {})
        })?,
        Value::Array(arr_ref) => {
            let mut stored_refs = SmallVec::<[Value; 4]>::new();
            let i = {
                let arr = arr_ref.borrow();
                let elem_layout = arr
                    .struct_layout_ref()
                    .filter(|l| l.size > 0)
                    .ok_or_else(|| anyhow!("__struct_copy_region: expected non-empty struct array"))?;
                let i = off / elem_layout.size;
                let sub_off = off % elem_layout.size;
                ensure!(i < arr.len(), "struct array index out of range");
                ensure!(
                    sub_off
                        .checked_add(layout.size)
                        .is_some_and(|end| end <= elem_layout.size),
                    "__struct_copy_region: destination region exceeds struct array element"
                );
                let (cells, _) = arr
                    .struct_cells()
                    .ok_or_else(|| anyhow!("__struct_copy_region: missing struct array cells"))?;
                struct_blob::write_layout(&cells, off, layout, bytes, refs, &mut |v| {
                    if v.is_heap_ref() {
                        stored_refs.push(*v);
                    }
                })?;
                i
            };
            let owner = Value::Array(*arr_ref);
            for v in &stored_refs {
                ctx.heap().write_barrier_array_elem(&owner, i, v);
            }
            Ok(())
        }
        Value::StructRefHeap { idx, frame_id } => match ctx.exec().struct_view(*idx, *frame_id)? {
            StructView::Element(elem) => {
                let i = elem.index as usize;
                let mut stored_refs = SmallVec::<[Value; 4]>::new();
                {
                    let arr = elem.arr.borrow();
                    let elem_layout = arr
                        .struct_layout_ref()
                        .ok_or_else(|| anyhow!("__struct_copy_region: expected struct array"))?;
                    ensure!(i < arr.len(), "struct array index out of range");
                    ensure!(
                        off.checked_add(layout.size)
                            .is_some_and(|end| end <= elem_layout.size),
                        "__struct_copy_region: destination region exceeds struct array element"
                    );
                    let (cells, _) = arr.struct_cells().ok_or_else(|| {
                        anyhow!("__struct_copy_region: missing struct array cells")
                    })?;
                    let base = i * elem_layout.size + off;
                    struct_blob::write_layout(&cells, base, layout, bytes, refs, &mut |v| {
                        if v.is_heap_ref() {
                            stored_refs.push(*v);
                        }
                    })?;
                }
                let owner = Value::Array(elem.arr);
                for v in &stored_refs {
                    ctx.heap().write_barrier_array_elem(&owner, i, v);
                }
                Ok(())
            }
            StructView::Inline { owner, offset, .. } => {
                write_region(ctx, &owner, offset as usize + off, layout, bytes, refs)
            }
        },
        Value::Null => bail!("__struct_copy_region: null destination"),
        _ => {
            let (idx, fid) = as_struct_ref(base_val, "__struct_copy_region dst")?;
            ctx.exec().with_struct_slot_mut(idx, fid, |slot| {
                let end = off
                    .checked_add(layout.size)
                    .filter(|&e| e <= slot.bytes.len())
                    .ok_or_else(|| {
                        anyhow!("__struct_copy_region: destination out of frame slot bounds")
                    })?;
                slot.bytes[off..end].copy_from_slice(&bytes[..layout.size]);
                for (k, &ro) in layout.ref_offsets.iter().enumerate() {
                    let ri = slot.as_ref().layout.ref_index(off as u32 + ro).ok_or_else(|| {
                        anyhow!("__struct_copy_region: missing ref leaf in destination frame slot")
                    })?;
                    slot.refs[ri] = refs.get(k).copied().unwrap_or(Value::Null);
                }
                Ok(())
            })?
        }
    }
}
