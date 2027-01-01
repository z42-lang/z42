//! Shared reference reads, writes, struct live-view/snapshot loads, and cross-frame return promotion.

use anyhow::{anyhow, bail, Result};
use z42_abi::types::AbiRefWriteback;

use crate::exec::call::transient_arena::StructView;
use crate::exec::ops::object::{
    array as array_ops, field as field_ops, struct_field_get_val, struct_field_set_val, OpError,
};
use crate::exec::ops::structs::{
    box_struct_slot, copy_struct_view_out, qualify_field_type, read_region, snapshot_struct_view,
    unbox_struct, write_region,
};
use crate::object::{
    is_ref_tag, prim_width, ArrayMode, FieldCell, InlineRefOwner, RefKind, StructArrayElem, Value,
};
use crate::vm::VmContext;

fn inline_owner_val(owner: &InlineRefOwner, byte_offset: u32) -> Result<(Value, u32)> {
    match owner {
        InlineRefOwner::FrameStruct { idx, frame_id } => {
            Ok((Value::StructRef { idx: *idx, frame_id: *frame_id }, byte_offset))
        }
        InlineRefOwner::HeapObject { gc_ref, is_boxed_struct: false } => {
            Ok((Value::Object(*gc_ref), byte_offset))
        }
        InlineRefOwner::HeapObject { gc_ref, is_boxed_struct: true } => {
            Ok((Value::BoxedStruct(*gc_ref), byte_offset))
        }
        InlineRefOwner::StackObject { idx, frame_id } => {
            Ok((Value::StackObject { idx: *idx, frame_id: *frame_id }, byte_offset))
        }
        InlineRefOwner::StructArray { gc_ref, index } => {
            let esz = gc_ref
                .borrow()
                .struct_layout_ref()
                .map(|l| l.size)
                .filter(|&s| s > 0)
                .ok_or_else(|| anyhow!("InlineElem StructArray owner has no struct layout"))?;
            let abs = (*index as usize)
                .checked_mul(esz)
                .and_then(|base| base.checked_add(byte_offset as usize))
                .and_then(|off| u32::try_from(off).ok())
                .ok_or_else(|| anyhow!("InlineElem StructArray byte offset overflow"))?;
            Ok((Value::Array(*gc_ref), abs))
        }
    }
}

/// Dereference a `Value::Ref { kind }` into its underlying value.
pub fn deref_ref(kind: &RefKind, ctx: &VmContext) -> Result<Value> {
    match kind {
        RefKind::Stack { frame_idx, slot } => {
            let (ptr, len) = ctx.exec().frame_regs_at(*frame_idx as usize).ok_or_else(|| {
                anyhow!("ref points to popped frame (frame_idx={frame_idx})")
            })?;
            let slot_idx = *slot as usize;
            if ptr.is_null() || slot_idx >= len {
                bail!("ref target slot %{slot} out of frame range");
            }
            // SAFETY: target frame is active on the current thread's call stack.
            let v = unsafe { &*ptr.add(slot_idx) };
            if let Value::Ref { .. } = v {
                bail!("ref-to-ref nesting not supported");
            }
            Ok(*v)
        }
        RefKind::Array { gc_ref, idx } => array_ops::elem_load(ctx, gc_ref, *idx).map_err(OpError::into_anyhow),
        RefKind::Field { gc_ref, field_name } => {
            field_ops::load_named(ctx, gc_ref, field_name).map_err(OpError::into_anyhow)
        }
        RefKind::InlineElem { owner, byte_offset, struct_type, leaf_tag } => {
            if let Some(sname) = struct_type {
                return deref_ref_struct(kind, sname, false, ctx);
            }
            if let InlineRefOwner::StructArray { gc_ref, index } = owner {
                let arr = gc_ref.borrow();
                let i = *index as usize;
                return if is_ref_tag(*leaf_tag) {
                    arr.struct_elem_ref(i, *byte_offset)
                } else {
                    arr.struct_elem_prim(i, *byte_offset, prim_width(*leaf_tag)?, *leaf_tag)
                };
            }
            let (owner_val, abs_off) = inline_owner_val(owner, *byte_offset)?;
            struct_field_get_val(ctx, &owner_val, abs_off, *leaf_tag)
        }
    }
}

/// Load a value-struct through a `Value::Ref`, returning either a live writable handle
/// (`live_view == true`) for in-place field mutation / method calls, or an independent
/// current-frame `StructRef` snapshot (`live_view == false`) with zero heap boxing.
pub(crate) fn deref_ref_struct(
    kind: &RefKind,
    layout_name: &str,
    live_view: bool,
    ctx: &VmContext,
) -> Result<Value> {
    let fid = ctx.exec().next_frame_id();
    match kind {
        RefKind::Stack { frame_idx, slot } => {
            let v = deref_ref(kind, ctx)?;
            let _ = (frame_idx, slot);
            if live_view {
                return Ok(v);
            }
            match v {
                Value::StructRef { idx, frame_id } => {
                    let (desc, name, layout, bytes, refs) =
                        ctx.exec().with_struct_slot(idx, frame_id, |s| {
                            (
                                s.descriptor.cloned(),
                                s.shared_name(),
                                s.shared_layout(),
                                s.bytes.to_vec(),
                                s.refs.to_vec(),
                            )
                        })?;
                    let Some(layout) = layout else {
                        bail!("__ref_load_struct: missing struct layout for `{name}`");
                    };
                    Ok(ctx.exec().alloc_initialized_struct(
                        fid,
                        desc,
                        name,
                        layout,
                        |ob, or| {
                            let nb = bytes.len().min(ob.len());
                            let nr = refs.len().min(or.len());
                            ob[..nb].copy_from_slice(&bytes[..nb]);
                            or[..nr].copy_from_slice(&refs[..nr]);
                        },
                    ))
                }
                Value::StructRefHeap { idx, frame_id } => copy_struct_view_out(ctx, fid, idx, frame_id),
                Value::BoxedStruct(gc) => unbox_struct(ctx, fid, &gc),
                other => Ok(other),
            }
        }
        RefKind::Array { gc_ref, idx } => {
            let is_struct = {
                let a = gc_ref.borrow();
                if *idx >= a.len() {
                    return Err(OpError::index_out_of_range(*idx as i64, a.len()).into_anyhow());
                }
                a.mode() == ArrayMode::Struct
            };
            if is_struct {
                if live_view {
                    return Ok(ctx.exec().alloc_struct_elem(
                        fid,
                        StructArrayElem { arr: *gc_ref, index: *idx as u32 },
                    ));
                }
                let elem = StructArrayElem { arr: *gc_ref, index: *idx as u32 };
                let (bytes, refs, layout, name) = crate::object::snapshot_struct_element(&elem)?;
                let desc = ctx.loader().resolve_type(&name).filter(|td| td.is_struct());
                return Ok(ctx.exec().alloc_initialized_struct(fid, desc, name, layout, |ob, or| {
                    let nb = bytes.len().min(ob.len());
                    let nr = refs.len().min(or.len());
                    ob[..nb].copy_from_slice(&bytes[..nb]);
                    or[..nr].copy_from_slice(&refs[..nr]);
                }));
            }
            let v = array_ops::elem_load(ctx, gc_ref, *idx).map_err(OpError::into_anyhow)?;
            if !live_view {
                if let Value::BoxedStruct(b) = v {
                    return unbox_struct(ctx, fid, &b);
                }
            }
            Ok(v)
        }
        RefKind::Field { gc_ref, field_name } => {
            let (access, field_tag, owner_name) = {
                let o = gc_ref.borrow();
                let slot = *o.type_desc.field_index.get(field_name.as_str()).ok_or_else(|| {
                    anyhow!("ref field `{field_name}` not found on type `{}`", o.type_desc.name)
                })?;
                let access = o.field_access_of(slot);
                let tag = o.type_desc.fields.get(slot).map(|f| f.type_tag.clone()).unwrap_or_default();
                (access, tag, o.type_desc.name.clone())
            };
            if let Some(access) = access.filter(|a| a.cell == FieldCell::Struct) {
                let target_name = if !layout_name.is_empty() {
                    std::sync::Arc::from(layout_name)
                } else {
                    qualify_field_type(ctx, &field_tag, &owner_name)
                        .ok_or_else(|| anyhow!("__ref_load_struct: unknown struct `{field_tag}`"))?
                };
                let descriptor = ctx
                    .loader()
                    .resolve_type(&target_name)
                    .filter(|td| td.is_struct())
                    .ok_or_else(|| anyhow!("__ref_load_struct: `{target_name}` is not a struct"))?;
                if live_view {
                    return Ok(ctx.exec().alloc_struct_view(
                        fid,
                        StructView::Inline {
                            owner: Value::Object(*gc_ref),
                            offset: access.offset,
                            descriptor,
                        },
                    ));
                }
                let layout = descriptor
                    .struct_layout()
                    .ok_or_else(|| anyhow!("__ref_load_struct: missing layout for `{target_name}`"))?;
                let (bytes, refs) = read_region(ctx, &Value::Object(*gc_ref), access.offset as usize, &layout)?;
                let name = descriptor.shared_name();
                return Ok(ctx.exec().alloc_initialized_struct(fid, Some(descriptor), name, layout, |ob, or| {
                    let nb = bytes.len().min(ob.len());
                    let nr = refs.len().min(or.len());
                    ob[..nb].copy_from_slice(&bytes[..nb]);
                    or[..nr].copy_from_slice(&refs[..nr]);
                }));
            }
            let v = field_ops::load_named(ctx, gc_ref, field_name).map_err(OpError::into_anyhow)?;
            if !live_view {
                if let Value::BoxedStruct(b) = v {
                    return unbox_struct(ctx, fid, &b);
                }
            }
            Ok(v)
        }
        RefKind::InlineElem { owner, byte_offset, struct_type, .. } => {
            let target_name = struct_type.as_deref().unwrap_or(layout_name);
            let descriptor = ctx
                .loader()
                .resolve_type(target_name)
                .filter(|td| td.is_struct())
                .ok_or_else(|| anyhow!("__ref_load_struct: unknown struct `{target_name}`"))?;
            let (owner_val, abs_off) = inline_owner_val(owner, *byte_offset)?;
            if live_view {
                return Ok(ctx.exec().alloc_struct_view(
                    fid,
                    StructView::Inline {
                        owner: owner_val,
                        offset: abs_off,
                        descriptor,
                    },
                ));
            }
            let layout = descriptor
                .struct_layout()
                .ok_or_else(|| anyhow!("__ref_load_struct: missing layout for `{target_name}`"))?;
            let (bytes, refs) = read_region(ctx, &owner_val, abs_off as usize, &layout)?;
            let name = descriptor.shared_name();
            Ok(ctx.exec().alloc_initialized_struct(fid, Some(descriptor), name, layout, |ob, or| {
                let nb = bytes.len().min(ob.len());
                let nr = refs.len().min(or.len());
                ob[..nb].copy_from_slice(&bytes[..nb]);
                or[..nr].copy_from_slice(&refs[..nr]);
            }))
        }
    }
}

/// Store a value through a `Value::Ref` to the underlying location.
pub fn store_thru_ref(kind: &RefKind, val: Value, ctx: &VmContext) -> Result<()> {
    match kind {
        RefKind::Stack { frame_idx, slot } => {
            let (ptr, len) = ctx.exec().frame_regs_at(*frame_idx as usize).ok_or_else(|| {
                anyhow!("ref points to popped frame (frame_idx={frame_idx})")
            })?;
            let slot_idx = *slot as usize;
            if ptr.is_null() || slot_idx >= len {
                bail!("ref target slot %{slot} out of frame range");
            }
            // SAFETY: target frame is active and uniquely owned by this thread's activation chain.
            let existing = unsafe { *ptr.add(slot_idx) };
            if let Value::StructRef { idx: dst_idx, frame_id: dst_fid } = existing {
                if matches!(
                    val,
                    Value::StructRef { .. } | Value::StructRefHeap { .. } | Value::BoxedStruct(_)
                ) {
                    let (bytes, refs) = match val {
                        Value::StructRef { idx, frame_id } => {
                            if idx == dst_idx && frame_id == dst_fid {
                                return Ok(());
                            }
                            ctx.exec().with_struct_slot(idx, frame_id, |s| {
                                (s.bytes.to_vec(), s.refs.to_vec())
                            })?
                        }
                        Value::StructRefHeap { idx, frame_id } => {
                            let (b, r, _, _) = snapshot_struct_view(ctx, idx, frame_id)?;
                            (b, r)
                        }
                        Value::BoxedStruct(b) => b.borrow().boxed_blob(),
                        _ => unreachable!(),
                    };
                    return ctx.exec().with_struct_slot_mut(dst_idx, dst_fid, |dst| {
                        let nb = bytes.len().min(dst.bytes.len());
                        dst.bytes[..nb].copy_from_slice(&bytes[..nb]);
                        let nr = refs.len().min(dst.refs.len());
                        dst.refs[..nr].copy_from_slice(&refs[..nr]);
                    });
                }
            }
            let stored = match val {
                Value::StructRef { idx, frame_id } => box_struct_slot(ctx, idx, frame_id)?,
                Value::StructRefHeap { idx, frame_id } => {
                    let (b, r, _, name) = snapshot_struct_view(ctx, idx, frame_id)?;
                    crate::exec::ops::box_struct_blob(ctx, &name, &b, &r)?
                }
                other => other,
            };
            unsafe { *ptr.add(slot_idx) = stored };
            Ok(())
        }
        RefKind::Array { gc_ref, idx } => {
            array_ops::elem_store(ctx, gc_ref, *idx, &val).map_err(OpError::into_anyhow)
        }
        RefKind::Field { gc_ref, field_name } => {
            field_ops::store_named(ctx, gc_ref, field_name, &val).map_err(OpError::into_anyhow)
        }
        RefKind::InlineElem { owner, byte_offset, struct_type, leaf_tag } => {
            if let Some(sname) = struct_type {
                let layout = ctx
                    .loader()
                    .resolve_type(sname)
                    .and_then(|td| td.struct_layout())
                    .ok_or_else(|| anyhow!("store_thru_ref: missing layout for `{sname}`"))?;
                let (bytes, refs) = match val {
                    Value::StructRef { idx, frame_id } => ctx.exec().with_struct_slot(idx, frame_id, |s| {
                        (s.bytes.to_vec(), s.refs.to_vec())
                    })?,
                    Value::StructRefHeap { idx, frame_id } => {
                        let (b, r, _, _) = snapshot_struct_view(ctx, idx, frame_id)?;
                        (b, r)
                    }
                    Value::BoxedStruct(b) => b.borrow().boxed_blob(),
                    other => bail!("store_thru_ref: expected struct value for `{sname}`, got {other:?}"),
                };
                let (owner_val, abs_off) = inline_owner_val(owner, *byte_offset)?;
                return write_region(ctx, &owner_val, abs_off as usize, &layout, &bytes, &refs);
            }
            if let InlineRefOwner::StructArray { gc_ref, index } = owner {
                return crate::object::store_struct_element_leaf(
                    ctx.heap(),
                    &StructArrayElem { arr: *gc_ref, index: *index },
                    *byte_offset,
                    *leaf_tag,
                    &val,
                );
            }
            let (owner_val, abs_off) = inline_owner_val(owner, *byte_offset)?;
            struct_field_set_val(ctx, &owner_val, abs_off, *leaf_tag, &val)
        }
    }
}

/// Resolve and stage a returned `Value::Ref` BEFORE `pop_frame` truncates the callee's
/// `TransientArena`, translating `RefKind::Stack` pointing at a callee `ref` parameter slot
/// back to the caller's original `RefKind`.
pub(crate) fn stage_return_ref(
    ctx: &VmContext,
    idx: u32,
    ref_frame_id: u32,
    writebacks: &[AbiRefWriteback],
) -> Result<()> {
    let kind = ctx.exec().ref_kind(idx, ref_frame_id)?;
    let depth = ctx.exec().frame_stack_depth();
    let popping_frame_idx = depth.saturating_sub(1) as u32;
    let resolved = match kind {
        RefKind::Stack { frame_idx, slot } if frame_idx >= popping_frame_idx => {
            let wb = writebacks
                .iter()
                .find(|w| w.reg == slot)
                .ok_or_else(|| {
                    anyhow!(
                        "returned ref points to popping frame local slot %{slot} (frame_idx={frame_idx})"
                    )
                })?;
            ctx.exec().ref_kind(wb.idx, wb.frame_id)?
        }
        RefKind::InlineElem {
            owner: InlineRefOwner::FrameStruct { idx: sidx, .. },
            ..
        } if sidx >= ctx.exec().top_frame_struct_base() => {
            bail!("returned ref points to a value struct allocated in the popping frame");
        }
        other => other,
    };
    ctx.exec().stage_pending_return_ref(resolved);
    Ok(())
}

/// Re-allocate a staged `RefKind` in the caller's `TransientArena` immediately AFTER `pop_frame`.
pub(crate) fn finish_return_ref(ctx: &VmContext) -> Result<Value> {
    let kind = ctx
        .exec()
        .take_pending_return_ref()
        .ok_or_else(|| anyhow!("finish_return_ref called with no staged return ref"))?;
    let caller_fid = ctx.exec().next_frame_id();
    Ok(ctx.exec().alloc_ref(caller_fid, kind))
}
