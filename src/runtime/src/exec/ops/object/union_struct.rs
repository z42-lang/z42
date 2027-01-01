//! Whole-value reads and writes of union fields in structs.
use super::error::{OpError, OpResult};
use super::struct_leaf::as_struct_ref;
use crate::exec::call::transient_arena::StructView;
use crate::exec::ops::{structs::qualify_field_type, union_heap};
use crate::object::value::{Cells, union_blob};
use crate::object::{
    ArrRef, ObjRef, STRUCT_LEAF_STRUCT, ScriptObject, StructFieldLayout, TypeDesc, Value,
};
use crate::vm::VmContext;
use crate::zpkg::ir::UnionLayoutDesc;
use anyhow::{Result, anyhow, bail, ensure};
use smallvec::SmallVec;
use std::sync::Arc;

struct Field {
    offset: usize,
    size: usize,
    ty: Arc<TypeDesc>,
}

impl Field {
    fn plan(&self) -> Option<&UnionLayoutDesc> {
        self.ty
            .struct_layout_ref()?
            .union_layout
            .as_deref()
            .filter(|plan| plan.root().reference_count != 0)
    }

    fn ref_count(&self) -> usize {
        self.plan()
            .map_or(0, |plan| plan.root().reference_count as usize)
    }

    fn frame_refs(
        &self,
        slot: &crate::exec::call::struct_arena::StructSlotRef<'_>,
    ) -> Result<std::ops::Range<usize>> {
        let Some(plan) = self.plan() else {
            return Ok(0..0);
        };
        let region = slot
            .layout
            .embedded_union(self.offset as u32)
            .filter(|region| {
                std::ptr::eq(region.plan.as_ref(), plan) || region.plan.as_ref() == plan
            })
            .ok_or_else(|| anyhow!("missing embedded union frame reference slots"))?;
        Ok(region.refs())
    }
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
            current = ctx.loader().resolve_type(&name);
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
                .resolve_type(&field.type_tag)
                .ok_or_else(|| anyhow!("unknown union field type {}", field.type_tag))?;
            let root = union
                .struct_layout_ref()
                .and_then(|layout| layout.union_layout.as_ref())
                .ok_or_else(|| anyhow!("missing union field layout for {}", union.name))?
                .root();
            ensure!(
                extent == root.size as usize,
                "invalid inline union field layout"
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

enum Storage {
    Frame(u32, u32),
    Object(ObjRef, usize),
    StackObject(u32, u32, usize),
    Element(ArrRef, usize, usize),
}

impl Storage {
    fn with_cells<R>(
        &self,
        ctx: &VmContext,
        f: impl FnOnce(Cells<'_>, usize) -> Result<R>,
    ) -> Result<R> {
        match self {
            Self::Object(object, offset) => f(object.borrow().cells(), *offset),
            Self::StackObject(index, frame, offset) => {
                ctx.exec()
                    .with_stack_object(*index, *frame, |object| f(object.cells(), *offset))?
            }
            Self::Element(array, _, offset) => {
                let (cells, _) = array
                    .borrow()
                    .struct_cells()
                    .ok_or_else(|| anyhow!("union field access requires a struct array"))?;
                f(cells, *offset)
            }
            Self::Frame(..) => bail!("heap union access requires heap-style storage"),
        }
    }

    fn read(
        &self,
        ctx: &VmContext,
        field: &Field,
        bytes: &mut [u8],
        refs: &mut [Value],
    ) -> Result<()> {
        if let Self::Frame(index, frame) = self {
            return ctx.exec().with_struct_slot(*index, *frame, |slot| {
                bytes.copy_from_slice(&slot.bytes[field.offset..field.offset + field.size]);
                refs.copy_from_slice(&slot.refs[field.frame_refs(&slot)?]);
                Ok(())
            })?;
        }
        self.with_cells(ctx, |cells, base| {
            let offset = base + field.offset;
            if let Some(plan) = field.plan() {
                union_blob::snapshot(&cells, offset, plan, bytes, refs)
            } else {
                union_blob::read(&cells, offset, bytes)
            }
        })
    }

    fn write_frame(
        &self,
        ctx: &VmContext,
        field: &Field,
        bytes: &[u8],
        refs: &[Value],
    ) -> Result<()> {
        let Self::Frame(index, frame) = self else {
            bail!("expected frame union storage")
        };
        ctx.exec().with_struct_slot_mut(*index, *frame, |slot| {
            let range = field.frame_refs(&slot.as_ref())?;
            slot.bytes[field.offset..field.offset + field.size].copy_from_slice(bytes);
            slot.refs[range].copy_from_slice(refs);
            Ok(())
        })?
    }

    fn publish(&self, ctx: &VmContext, field: &Field, bytes: &[u8]) -> Result<()> {
        self.with_cells(ctx, |cells, base| {
            let offset = base + field.offset;
            let Some(plan) = field.plan() else {
                return union_blob::write(&cells, offset, bytes);
            };
            union_blob::replace_encoded(&cells, offset, plan, bytes)?;
            if !matches!(self, Self::StackObject(..)) {
                union_blob::visit_refs(&cells, offset, plan, &mut |offset, value| match self {
                    Self::Object(owner, _) if value.is_heap_ref() => {
                        ctx.heap()
                            .write_barrier_field(&Value::Object(*owner), offset, value)
                    }
                    Self::Element(owner, index, _) if value.is_heap_ref() => ctx
                        .heap()
                        .write_barrier_array_elem(&Value::Array(*owner), *index, value),
                    _ => {}
                })?;
            }
            Ok(())
        })
    }

    fn write_word(&self, ctx: &VmContext, field: &Field, bytes: &[u8]) -> Result<()> {
        if matches!(self, Self::Frame(..)) {
            return self.write_frame(ctx, field, bytes, &[]);
        }
        self.publish(ctx, field, bytes)
    }
}

fn access<R>(
    ctx: &VmContext,
    owner: &Value,
    path: &str,
    op: impl FnOnce(Storage, Field) -> Result<R>,
) -> Result<R> {
    let object_field =
        |object: &ScriptObject| resolve(ctx, &object.type_desc, path, object.cells().len());
    match owner {
        Value::StructRef { idx, frame_id } => {
            let (descriptor, name, size) = ctx.exec().with_struct_slot(*idx, *frame_id, |slot| {
                (slot.descriptor.cloned(), slot.shared_name(), slot.bytes.len())
            })?;
            // Generic method slots can belong to a different module from the entry.
            let ty = descriptor.or_else(|| ctx.loader().resolve_type(&name))
                .ok_or_else(|| anyhow!("unknown struct field owner {name}"))?;
            let field = resolve(ctx, &ty, path, size)?;
            op(Storage::Frame(*idx, *frame_id), field)
        }
        Value::Object(object) | Value::BoxedStruct(object) => {
            op(Storage::Object(*object, 0), object_field(&object.borrow())?)
        }
        Value::StackObject { idx, frame_id } => {
            let (ty, size) = ctx.exec().with_stack_object(*idx, *frame_id, |object| {
                (object.clone_type_desc(), object.cells().len())
            })?;
            let field = resolve(ctx, &ty, path, size)?;
            op(Storage::StackObject(*idx, *frame_id, 0), field)
        }
        Value::StructRefHeap { idx, frame_id } => match ctx.exec().struct_view(*idx, *frame_id)? {
            StructView::Element(element) => {
                let array = element.arr.borrow();
                let name = array.element_type();
                let ty = super::array::element_descriptor(ctx, name.as_str())
                    .ok_or_else(|| anyhow!("unknown struct array element {}", name.as_str()))?;
                let layout = array
                    .struct_layout_ref()
                    .ok_or_else(|| anyhow!("union field access requires a struct array"))?;
                ensure!(
                    (element.index as usize) < array.len(),
                    "struct array index out of range"
                );
                op(
                    Storage::Element(
                        element.arr,
                        element.index as usize,
                        element.index as usize * layout.size,
                    ),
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
                    Value::Object(object) | Value::BoxedStruct(object) => {
                        op(Storage::Object(object, offset as usize), field)
                    }
                    Value::StackObject { idx, frame_id } => {
                        op(Storage::StackObject(idx, frame_id, offset as usize), field)
                    }
                    Value::Array(arr) => {
                        let esz = arr
                            .borrow()
                            .struct_layout_ref()
                            .map(|l| l.size)
                            .filter(|&s| s > 0)
                            .ok_or_else(|| anyhow!("union field access requires a struct array"))?;
                        op(
                            Storage::Element(arr, offset as usize / esz, offset as usize),
                            field,
                        )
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
        ensure!(
            field.size <= bytes.len() && field.ref_count() == 0,
            "expected packed union field"
        );
        storage.read(ctx, &field, &mut bytes[..field.size], &mut [])?;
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
        let mut refs = SmallVec::<[Value; 4]>::new();
        let in_frame = matches!(storage, Storage::Frame(..));
        if in_frame {
            snapshot.resize(field.size, 0);
            refs.resize(field.ref_count(), Value::Null);
            storage.read(ctx, &field, &mut snapshot, &mut refs)?;
        }
        ctx.exec().with_struct_slot_mut(index, frame, |slot| {
            ensure!(
                slot.type_name == field.ty.name
                    && slot.bytes.len() == field.size
                    && slot.refs.len() == field.ref_count(),
                "union field destination type mismatch"
            );
            if in_frame {
                slot.bytes.copy_from_slice(&snapshot);
                slot.refs.copy_from_slice(&refs);
                Ok(())
            } else {
                storage.read(ctx, &field, slot.bytes, slot.refs)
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
            ensure!(
                field.size <= 8 && field.ref_count() == 0,
                "expected wide union field value"
            );
            return storage.write_word(ctx, &field, &bits.to_le_bytes()[..field.size]);
        }
        if !matches!(storage, Storage::Frame(..)) {
            return union_heap::with_encoded(
                ctx,
                value,
                &field.ty.name,
                field.size,
                field.plan(),
                |bytes| storage.publish(ctx, &field, bytes),
            );
        }
        // The field and source may share a frame arena, so release the source
        // slot borrow before taking another arena borrow.
        let mut bytes = SmallVec::<[u8; 64]>::new();
        let mut refs = SmallVec::<[Value; 4]>::new();
        let (index, frame) = as_struct_ref(value, "union field source")?;
        ctx.exec().with_struct_slot(index, frame, |slot| {
            ensure!(
                slot.type_name == field.ty.name
                    && slot.bytes.len() == field.size
                    && slot.refs.len() == field.ref_count(),
                "union field source type mismatch"
            );
            bytes.extend_from_slice(slot.bytes);
            refs.extend_from_slice(slot.refs);
            Ok(())
        })??;
        storage.write_frame(ctx, &field, &bytes, &refs)
    })?)
}
