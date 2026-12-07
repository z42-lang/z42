//! Struct boxing and snapshots after the caller resolves type and frame identities.
use crate::gc::Heap;
use super::{StructArrayElem, StructTypeLayout, TypeDesc, Value};
use anyhow::Result;
use std::sync::Arc;

pub(crate) fn box_struct(heap: &Heap, td: Arc<TypeDesc>, bytes: &[u8], refs: &[Value]) -> Result<Value> {
    box_struct_with_args(heap, td, bytes, refs, super::TypeArgs::empty())
}

pub(crate) fn box_struct_with_args(
    heap: &Heap, td: Arc<TypeDesc>, bytes: &[u8], refs: &[Value], args: super::TypeArgs,
) -> Result<Value> {
    let obj_val = heap.alloc_instance(td, args);
    fill_boxed_struct(heap, obj_val, bytes, refs)
}

/// Write a struct blob in the arena form into the box `obj_val` names — the object
/// `alloc_instance` just returned for it, still unreachable, so its reference stores need no
/// barrier except in the union arm, whose encoding can move the box. An allocation refused under
/// the strict limit arrives as `Null` and is handed on unchanged.
pub(crate) fn fill_boxed_struct(heap: &Heap, obj_val: Value, bytes: &[u8], refs: &[Value]) -> Result<Value> {
    match obj_val {
        Value::Object(gc) => {
            {
                let o = gc.borrow();
                let layout = o.type_desc.struct_layout_ref();
                if let Some(layout) = layout.filter(|layout| !layout.embedded_unions.is_empty() || layout.union_layout.is_some()) {
                    // Encoding a dynamic reference can allocate and promote the new box.
                    let mut roots = super::value::union_blob::PinnedValues::new(heap);
                    roots.pin(obj_val);
                    o.write_struct_blob(0, layout, bytes, refs, &mut |value| {
                        if value.is_heap_ref() {
                            heap.write_barrier_field(&obj_val, 0, value);
                        }
                    })?;
                } else {
                    let offsets = layout.map_or(&[][..], |layout| layout.ref_offsets.as_ref());
                    o.write_blob(0, o.payload_len(), bytes, refs, offsets, &mut |_| {})?;
                }
            }
            Ok(Value::BoxedStruct(gc))
        }
        // alloc_object returns Null under strict-OOM refusal.
        other => Ok(other),
    }
}

/// A box `obj_val` whose blob is one plain region (no union, whose encoding can allocate),
/// with its layout. `None` for any other box, or for a refused allocation.
pub(crate) fn plain_blob_box(obj_val: &Value) -> Option<(crate::object::ObjRef, Arc<StructTypeLayout>)> {
    let Value::Object(gc) = obj_val else { return None };
    let layout = gc.borrow().type_desc.struct_layout()?;
    (layout.embedded_unions.is_empty() && layout.union_layout.is_none()).then(|| (*gc, layout))
}

/// Whether every reference leaf of an arena-form blob stores as one reference word, so that
/// [`write_plain_blob`] cannot take the boxing escape (which allocates).
pub(crate) fn refs_store_as_words(refs: &[Value]) -> bool {
    refs.iter().all(|value| super::value::ref_word::encode(value).is_some())
}

/// Copy the blob `(bytes, refs)` in the arena form into a box of a plain layout
/// ([`plain_blob_box`]). With word-sized references nothing is allocated: the bytes are copied
/// and the handles cloned, so the slices may be lent from under another lock.
pub(crate) fn write_plain_blob(gc: &crate::object::ObjRef, layout: &StructTypeLayout, bytes: &[u8], refs: &[Value]) -> Result<()> {
    let o = gc.borrow();
    o.write_blob(0, o.payload_len(), bytes, refs, &layout.ref_offsets, &mut |_| {})
}

/// 装箱 struct 的整块快照（类型名、字节、引用叶子）——拆箱时拷进帧 arena。
pub(crate) fn snapshot_struct_box(gc: &crate::object::ObjRef) -> (Arc<str>, Vec<u8>, Vec<Value>) {
    let o = gc.borrow();
    let (bytes, refs) = o.boxed_blob();
    (Arc::from(&*o.type_desc.name), bytes, refs)
}

/// `struct[]` 元素的整块快照（字节、引用叶子、元素布局、元素类型名）——值语义拷出时用。
pub(crate) fn snapshot_struct_element(e: &StructArrayElem) -> Result<(Vec<u8>, Vec<Value>, Arc<StructTypeLayout>, Arc<str>)> {
    let arr = e.arr.borrow();
    let layout = arr.struct_layout()
        .ok_or_else(|| anyhow::anyhow!("as-cast on a non-value-struct array element"))?;
    let (bytes, refs) = arr.struct_elem(e.index as usize)
        .ok_or_else(|| anyhow::anyhow!("struct array element on a non-value-struct array"))?;
    Ok((bytes, refs, layout, arr.element_type().arc()))
}

