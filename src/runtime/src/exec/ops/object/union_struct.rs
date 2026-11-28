//! Whole-value reads and writes of reference-free union fields in structs.
use super::error::{OpError, OpResult};
use super::struct_leaf::as_struct_ref;
use crate::exec::call::transient_arena::StructView;
use crate::exec::ops::{structs::qualify_field_type, union_heap};
use crate::object::value::{Cells, union_blob};
use crate::object::{STRUCT_LEAF_STRUCT, ScriptObject, StructFieldLayout, TypeDesc, Value};
use crate::vm::VmContext;
use anyhow::{Result, anyhow, bail, ensure};
use smallvec::SmallVec;
use std::sync::Arc;

struct Field {
    offset: usize,
    size: usize,
    ty: Arc<TypeDesc>,
}

/// Resolve against the actual owner's layout. Every hop is an inline field;
/// the final hop must name a complete union region.
fn resolve(ctx: &VmContext, owner: &TypeDesc, path: &str, size: usize) -> Result<Field> {
    let mut current = None;
    let mut offset = 0usize;
    let mut extent = size;
    let mut indices = path.split('/').peekable();
    while let Some(index) = indices.next() {
        let i = index.parse::<u16>()? as usize;
        let ty = current.as_deref().unwrap_or(owner);
        let field = ty
            .fields
            .get(i)
            .ok_or_else(|| anyhow!("invalid union field path on {}", ty.name))?;
        let layout = if ty.is_struct() {
            ty.struct_layout_ref().and_then(|layout| layout.field_at(i))
        } else if current.is_none() {
            ty.composed_object_layout_ref().and_then(|layout| {
                Some(StructFieldLayout {
                    offset: *layout.field_offsets.get(i)?,
                    size: *layout.field_sizes.get(i)?,
                    kind: *layout.field_kinds.get(i)?,
                })
            })
        } else {
            None
        }
        .ok_or_else(|| anyhow!("missing inline field layout on {}", ty.name))?;
        ensure!(
            layout.kind == STRUCT_LEAF_STRUCT
                && layout
                    .offset
                    .checked_add(layout.size)
                    .is_some_and(|end| end as usize <= extent),
            "union field path leaves inline storage"
        );
        offset += layout.offset as usize;
        extent = layout.size as usize;
        if indices.peek().is_some() {
            ensure!(
                !union_blob::is_storage_name(&field.type_tag),
                "union field path enters a union"
            );
            let name = qualify_field_type(ctx, &field.type_tag, &ty.name)
                .ok_or_else(|| anyhow!("unknown inline struct field type {}", field.type_tag))?;
            current = ctx.loader().try_lookup_type(&name);
            ensure!(
                current.as_ref().is_some_and(|td| td.is_struct()),
                "expected inline struct field"
            );
        } else {
            ensure!(
                ty.is_struct() && union_blob::is_storage_name(&field.type_tag),
                "field is not an inline struct union"
            );
            let union = ctx
                .loader()
                .try_lookup_type(&field.type_tag)
                .ok_or_else(|| anyhow!("unknown union field type {}", field.type_tag))?;
            let root = union
                .struct_layout_ref()
                .and_then(|layout| layout.union_layout.as_ref())
                .ok_or_else(|| anyhow!("missing union field layout for {}", union.name))?
                .root();
            ensure!(
                root.reference_count == 0 && extent == root.size as usize,
                "invalid reference-free union field layout"
            );
            return Ok(Field {
                offset,
                size: extent,
                ty: union,
            });
        }
    }
    bail!("empty union field path")
}

enum Storage<'a> {
    Frame(u32, u32),
    Cells(Cells<'a>, usize),
}

impl Storage<'_> {
    fn read(&self, ctx: &VmContext, field: &Field, bytes: &mut [u8]) -> Result<()> {
        match self {
            Self::Frame(index, frame) => ctx.exec().with_struct_bytes(*index, *frame, |source| {
                bytes.copy_from_slice(&source[field.offset..field.offset + field.size]);
            }),
            Self::Cells(cells, base) => union_blob::read(cells, base + field.offset, bytes),
        }
    }

    fn write(&self, ctx: &VmContext, field: &Field, bytes: &[u8]) -> Result<()> {
        match self {
            Self::Frame(index, frame) => {
                ctx.exec().with_struct_bytes_mut(*index, *frame, |target| {
                    target[field.offset..field.offset + field.size].copy_from_slice(bytes);
                })
            }
            Self::Cells(cells, base) => union_blob::write(cells, base + field.offset, bytes),
        }
    }
}

fn access<R>(
    ctx: &VmContext,
    owner: &Value,
    path: &str,
    op: impl FnOnce(Storage<'_>, Field) -> Result<R>,
) -> Result<R> {
    let object_field =
        |object: &ScriptObject| resolve(ctx, &object.type_desc, path, object.cells().len());
    match owner {
        Value::StructRef { idx, frame_id } => {
            let (name, size) = ctx.exec().with_struct_slot(*idx, *frame_id, |slot| {
                (slot.type_name.clone(), slot.bytes.len())
            })?;
            let ty = ctx
                .loader()
                .try_lookup_type(&name)
                .ok_or_else(|| anyhow!("unknown struct field owner {name}"))?;
            let field = resolve(ctx, &ty, path, size)?;
            op(Storage::Frame(*idx, *frame_id), field)
        }
        Value::Object(object) | Value::BoxedStruct(object) => {
            let object = object.borrow();
            op(Storage::Cells(object.cells(), 0), object_field(&object)?)
        }
        Value::StackObject { idx, frame_id } => {
            let (ty, size) = ctx.exec().with_stack_object(*idx, *frame_id, |object| {
                (object.clone_type_desc(), object.cells().len())
            })?;
            let field = resolve(ctx, &ty, path, size)?;
            ctx.exec().with_stack_object(*idx, *frame_id, |object| {
                op(Storage::Cells(object.cells(), 0), field)
            })?
        }
        Value::StructRefHeap { idx, frame_id } => match ctx.exec().struct_view(*idx, *frame_id)? {
            StructView::Element(element) => {
                let array = element.arr.borrow();
                let name = array.element_type();
                let ty = ctx
                    .loader()
                    .try_lookup_type(name.as_str())
                    .ok_or_else(|| anyhow!("unknown struct array element {}", name.as_str()))?;
                let (cells, layout) = array
                    .struct_cells()
                    .ok_or_else(|| anyhow!("union field access requires a struct array"))?;
                ensure!(
                    (element.index as usize) < array.len(),
                    "struct array index out of range"
                );
                op(
                    Storage::Cells(cells, element.index as usize * layout.size),
                    resolve(ctx, &ty, path, layout.size)?,
                )
            }
            StructView::Inline {
                owner,
                offset,
                descriptor,
            } => {
                let layout = descriptor
                    .struct_layout_ref()
                    .ok_or_else(|| anyhow!("missing inline struct layout"))?;
                let field = resolve(ctx, &descriptor, path, layout.size)?;
                match owner {
                    Value::Object(object) => op(
                        Storage::Cells(object.borrow().cells(), offset as usize),
                        field,
                    ),
                    Value::StackObject { idx, frame_id } => {
                        ctx.exec().with_stack_object(idx, frame_id, |object| {
                            op(Storage::Cells(object.cells(), offset as usize), field)
                        })?
                    }
                    _ => bail!("invalid inline struct owner"),
                }
            }
        },
        _ => bail!("invalid receiver for inline struct union"),
    }
}

pub(crate) fn read_word(ctx: &VmContext, owner: &Value, path: &str) -> OpResult<i64> {
    if matches!(owner, Value::Null) {
        return Err(OpError::null_field_read(path));
    }
    Ok(access(ctx, owner, path, |storage, field| {
        let mut bytes = [0; 8];
        ensure!(field.size <= bytes.len(), "expected packed union field");
        storage.read(ctx, &field, &mut bytes[..field.size])?;
        Ok(i64::from_le_bytes(bytes))
    })?)
}

pub(crate) fn read(ctx: &VmContext, owner: &Value, path: &str, target: &Value) -> OpResult<()> {
    if matches!(owner, Value::Null) {
        return Err(OpError::null_field_read(path));
    }
    Ok(access(ctx, owner, path, |storage, field| {
        let (index, frame) = as_struct_ref(target, "union field destination")?;
        let mut snapshot = SmallVec::<[u8; 64]>::new();
        if matches!(storage, Storage::Frame(..)) {
            snapshot.resize(field.size, 0);
            storage.read(ctx, &field, &mut snapshot)?;
        }
        ctx.exec().with_struct_slot_mut(index, frame, |slot| {
            ensure!(
                slot.type_name.as_ref() == field.ty.name
                    && slot.bytes.len() == field.size
                    && slot.refs.is_empty(),
                "union field destination type mismatch"
            );
            if matches!(storage, Storage::Frame(..)) {
                slot.bytes.copy_from_slice(&snapshot);
                Ok(())
            } else {
                storage.read(ctx, &field, &mut slot.bytes)
            }
        })?
    })?)
}

pub(crate) fn write(ctx: &VmContext, owner: &Value, path: &str, value: &Value) -> OpResult<()> {
    if matches!(owner, Value::Null) {
        return Err(OpError::null_field_write(path));
    }
    Ok(access(ctx, owner, path, |storage, field| {
        if let Value::I64(bits) = value {
            ensure!(field.size <= 8, "expected wide union field value");
            return storage.write(ctx, &field, &bits.to_le_bytes()[..field.size]);
        }
        if let Storage::Cells(..) = storage {
            return union_heap::with_encoded(
                ctx,
                value,
                &field.ty.name,
                field.size,
                None,
                |bytes| storage.write(ctx, &field, bytes),
            );
        }
        // The field and source may share a frame arena, so release the source
        // slot borrow before taking another arena lock.
        let mut bytes = SmallVec::<[u8; 64]>::new();
        union_heap::with_encoded(ctx, value, &field.ty.name, field.size, None, |source| {
            bytes.extend_from_slice(source);
            Ok(())
        })?;
        storage.write(ctx, &field, &bytes)
    })?)
}
