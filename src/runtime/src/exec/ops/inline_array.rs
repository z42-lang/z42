//! Runtime indexing and element addressing for `[InlineArray(N)]` value structs.

use std::sync::Arc;

use anyhow::anyhow;
use smallvec::SmallVec;

use crate::exec::call::transient_arena::StructView;
use crate::exec::ops::object::error::OpResult;
use crate::exec::ops::object::{struct_field_get_val, struct_field_set_val, OpError};
use crate::object::{
    InlineRefOwner, RefKind, StructTypeLayout, TypeDesc, Value, STRUCT_LEAF_ARCSTRING,
    STRUCT_LEAF_PRIM, STRUCT_LEAF_STRUCT, TAG_OBJECT, TAG_STR, TAG_UNKNOWN,
};
use crate::vm::VmContext;

use super::{
    alloc_from_snapshot, qualify_field_type, read_region, resolve_struct_path_on_owner,
    snapshot_struct_view, write_region,
};

enum ElemTarget {
    Struct {
        byte_offset: u32,
        descriptor: Arc<TypeDesc>,
        layout: Arc<StructTypeLayout>,
    },
    Leaf {
        byte_offset: u32,
        leaf_tag: u8,
    },
}

fn resolve_inline_array_elem(
    ctx: &VmContext,
    base: &Value,
    root_type: &str,
    path_str: &str,
    index: i64,
    who: &str,
) -> OpResult<ElemTarget> {
    if matches!(base, Value::Null) {
        return Err(OpError::null_field_read(root_type));
    }
    let (base_off, ia_type_name): (u32, Arc<str>) = if path_str.is_empty() {
        (0, Arc::from(root_type))
    } else {
        let mut indices = SmallVec::<[u16; 4]>::new();
        for seg in path_str.split('/') {
            let idx = seg
                .parse::<u16>()
                .map_err(|e| OpError::internal(format!("{who}: invalid path `{path_str}`: {e}")))?;
            indices.push(idx);
        }
        resolve_struct_path_on_owner(ctx, root_type, &indices, base, true)
            .map_err(|e| OpError::internal(format!("{who}: {e}")))?
    };

    let ia_td = ctx
        .loader()
        .resolve_type(&ia_type_name)
        .filter(|td| td.is_struct())
        .ok_or_else(|| OpError::internal(format!("{who}: unknown inline array struct `{ia_type_name}`")))?;
    let sl = ia_td
        .struct_layout_ref()
        .ok_or_else(|| OpError::internal(format!("{who}: missing layout for `{ia_type_name}`")))?;
    let len = sl.field_count();
    if index < 0 || (index as usize) >= len {
        return Err(OpError::index_out_of_range(index, len));
    }
    let elem_idx = index as usize;
    let fl = sl.fields[elem_idx];
    let byte_offset = base_off
        .checked_add(fl.offset)
        .ok_or_else(|| OpError::internal(format!("{who}: element byte offset overflow")))?;

    if fl.kind == STRUCT_LEAF_STRUCT {
        let fslot = ia_td
            .fields
            .get(elem_idx)
            .or_else(|| ia_td.fields.first())
            .ok_or_else(|| OpError::internal(format!("{who}: missing element field on `{ia_type_name}`")))?;
        let elem_fq = qualify_field_type(ctx, &fslot.type_tag, &ia_td.name).ok_or_else(|| {
            OpError::internal(format!(
                "{who}: unknown element struct `{}` on `{ia_type_name}`",
                fslot.type_tag
            ))
        })?;
        let descriptor = ctx
            .loader()
            .resolve_type(&elem_fq)
            .filter(|td| td.is_struct())
            .ok_or_else(|| OpError::internal(format!("{who}: element `{elem_fq}` is not a struct")))?;
        let layout = descriptor
            .struct_layout()
            .ok_or_else(|| OpError::internal(format!("{who}: missing layout for `{elem_fq}`")))?;
        return Ok(ElemTarget::Struct {
            byte_offset,
            descriptor,
            layout,
        });
    }

    let leaf_tag = if fl.kind == STRUCT_LEAF_PRIM {
        let type_tag = ia_td
            .fields
            .get(elem_idx)
            .or_else(|| ia_td.fields.first())
            .map(|f| f.type_tag.as_ref())
            .unwrap_or("");
        crate::object::resolve_prim_tag(type_tag, fl.size)
    } else if fl.kind == STRUCT_LEAF_ARCSTRING {
        TAG_STR
    } else {
        TAG_OBJECT
    };
    Ok(ElemTarget::Leaf {
        byte_offset,
        leaf_tag,
    })
}

fn resolve_inline_owner(
    ctx: &VmContext,
    base: &Value,
    byte_offset: u32,
) -> anyhow::Result<(InlineRefOwner, u32)> {
    match base {
        Value::StructRef { idx, frame_id } => Ok((
            InlineRefOwner::FrameStruct {
                idx: *idx,
                frame_id: *frame_id,
            },
            byte_offset,
        )),
        Value::Object(gc) => Ok((
            InlineRefOwner::HeapObject {
                gc_ref: *gc,
                is_boxed_struct: false,
            },
            byte_offset,
        )),
        Value::BoxedStruct(gc) => Ok((
            InlineRefOwner::HeapObject {
                gc_ref: *gc,
                is_boxed_struct: true,
            },
            byte_offset,
        )),
        Value::StackObject { idx, frame_id } => Ok((
            InlineRefOwner::StackObject {
                idx: *idx,
                frame_id: *frame_id,
            },
            byte_offset,
        )),
        Value::Array(arr) => {
            let esz = arr
                .borrow()
                .struct_layout_ref()
                .map(|l| l.size)
                .filter(|&s| s > 0)
                .ok_or_else(|| anyhow!("__inline_array_addr: expected struct array"))?;
            Ok((
                InlineRefOwner::StructArray {
                    gc_ref: *arr,
                    index: (byte_offset as usize / esz) as u32,
                },
                (byte_offset as usize % esz) as u32,
            ))
        }
        Value::StructRefHeap { idx, frame_id } => match ctx.exec().struct_view(*idx, *frame_id)? {
            StructView::Element(e) => Ok((
                InlineRefOwner::StructArray {
                    gc_ref: e.arr,
                    index: e.index,
                },
                byte_offset,
            )),
            StructView::Inline { owner, offset, .. } => {
                let next = offset
                    .checked_add(byte_offset)
                    .ok_or_else(|| anyhow!("__inline_array_addr: offset overflow"))?;
                resolve_inline_owner(ctx, &owner, next)
            }
        },
        other => anyhow::bail!("__inline_array_addr: unsupported base {other:?}"),
    }
}

pub(crate) fn inline_array_get(
    ctx: &VmContext,
    base: &Value,
    root_type: &str,
    path_str: &str,
    index: i64,
) -> OpResult<Value> {
    match resolve_inline_array_elem(ctx, base, root_type, path_str, index, "__inline_array_get")? {
        ElemTarget::Struct {
            byte_offset,
            descriptor,
            layout,
        } => {
            let (bytes, refs) = read_region(ctx, base, byte_offset as usize, &layout)?;
            let fid = ctx.exec().next_frame_id();
            let name = descriptor.shared_name();
            Ok(alloc_from_snapshot(
                ctx,
                fid,
                Some(descriptor),
                name,
                layout,
                &bytes,
                &refs,
            ))
        }
        ElemTarget::Leaf {
            byte_offset,
            leaf_tag,
        } => Ok(struct_field_get_val(ctx, base, byte_offset, leaf_tag)?),
    }
}

pub(crate) fn inline_array_set(
    ctx: &VmContext,
    base: &Value,
    root_type: &str,
    path_str: &str,
    index: i64,
    val: &Value,
) -> OpResult<()> {
    match resolve_inline_array_elem(ctx, base, root_type, path_str, index, "__inline_array_set")? {
        ElemTarget::Struct {
            byte_offset,
            layout,
            ..
        } => {
            let (bytes, refs) = match val {
                Value::StructRef { idx, frame_id } => ctx.exec().with_struct_slot(*idx, *frame_id, |s| {
                    (s.bytes.to_vec(), s.refs.to_vec())
                })?,
                Value::StructRefHeap { idx, frame_id } => {
                    let (b, r, _, _) = snapshot_struct_view(ctx, *idx, *frame_id)?;
                    (b, r)
                }
                Value::BoxedStruct(b) => b.borrow().boxed_blob(),
                other => {
                    return Err(OpError::internal(format!(
                        "__inline_array_set: expected struct value, got {other:?}"
                    )));
                }
            };
            write_region(ctx, base, byte_offset as usize, &layout, &bytes, &refs)?;
            Ok(())
        }
        ElemTarget::Leaf {
            byte_offset,
            leaf_tag,
        } => {
            struct_field_set_val(ctx, base, byte_offset, leaf_tag, val)?;
            Ok(())
        }
    }
}

pub(crate) fn inline_array_addr(
    ctx: &VmContext,
    base: &Value,
    root_type: &str,
    path_str: &str,
    index: i64,
) -> OpResult<Value> {
    let target =
        resolve_inline_array_elem(ctx, base, root_type, path_str, index, "__inline_array_addr")?;
    let (byte_offset, struct_type, leaf_tag) = match target {
        ElemTarget::Struct {
            byte_offset,
            descriptor,
            ..
        } => (byte_offset, Some(descriptor.shared_name()), TAG_UNKNOWN),
        ElemTarget::Leaf {
            byte_offset,
            leaf_tag,
        } => (byte_offset, None, leaf_tag),
    };
    let (owner, abs_off) = resolve_inline_owner(ctx, base, byte_offset)?;
    let fid = ctx.exec().next_frame_id();
    Ok(ctx.exec().alloc_ref(
        fid,
        RefKind::InlineElem {
            owner,
            byte_offset: abs_off,
            struct_type,
            leaf_tag,
        },
    ))
}
