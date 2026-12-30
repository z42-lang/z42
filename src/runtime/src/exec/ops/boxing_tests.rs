//! Boxing from an arena slot and unboxing from the box: the direct paths and their fallbacks.
use super::*;
use crate::object::TypeDescCold;
use crate::object::{FieldSlot, StructTypeLayout, TypeDesc};
use crate::zpkg::index::name::NameIndex;

/// Register `name` as a struct type whose blob is `size` bytes with reference leaves at `refs`.
pub(crate) fn register_struct(ctx: &VmContext, name: &str, size: usize, refs: &[u32]) -> Arc<TypeDesc> {
    ctx.loader().install_lazy_loader(None, 0);
    let layout = StructTypeLayout {
        union_layout: None, embedded_unions: Box::new([]), float_field_ranges: Default::default(),
        size, ref_offsets: refs.to_vec().into_boxed_slice(), ref_kinds: Box::new([]), fields: Box::new([]),
    };
    let td = Arc::new(TypeDesc {
        name: name.to_string(),
        id: crate::object::tokens::TypeId(crate::object::tokens::alloc_type_id_block(1)),
        class_flags: crate::zpkg::ir::CLASS_FLAG_STRUCT,
        fields: Vec::<FieldSlot>::new(),
        field_index: NameIndex::new(),
        vtable: Vec::new(),
        owner_assembly: Default::default(), vtable_index: NameIndex::new(),
        base_name: None,
        visibility: 0,
        cold: Some(Box::new(TypeDescCold { struct_layout: Some(Arc::new(layout)), ..Default::default() })),
    });
    ctx.core().loader().lazy_loader.write().as_mut().unwrap().insert_type(name.to_string(), Arc::clone(&td));
    td
}

fn as_struct_ref(value: Value, what: &str) -> (u32, u32) {
    match value {
        Value::StructRef { idx, frame_id } => (idx, frame_id),
        other => panic!("{what}: not a struct reference: {other:?}"),
    }
}

#[test]
fn box_and_unbox_keep_the_bytes_and_the_reference_leaves() {
    let ctx = VmContext::new();
    let td = register_struct(&ctx, "Demo.Named", 16, &[0]);
    let site = crate::object::StructTypeCell::new();
    let (idx, frame_id) = as_struct_ref(struct_alloc_at(&ctx, 7, "Demo.Named", 16, &site), "alloc");
    assert!(site.get().is_some(), "the site keeps the type it resolved");
    ctx.exec().with_struct_slot_mut(idx, frame_id, |slot| {
        slot.refs[0] = Value::Str("abc".into());
        slot.bytes[8..12].copy_from_slice(&42i32.to_le_bytes());
    }).unwrap();

    let boxed = box_struct_slot(&ctx, idx, frame_id).unwrap();
    let Value::BoxedStruct(gc) = boxed else { panic!("boxed: {boxed:?}") };
    assert!(std::ptr::eq(&*gc.clone_type_desc(), &*td), "the box has the slot's type");
    let (to, to_frame) = as_struct_ref(unbox_struct(&ctx, 9, &gc).unwrap(), "unbox");
    assert_eq!(to_frame, 9);
    let (name, bytes, refs) = ctx.exec().snapshot_struct(to, to_frame).unwrap();
    assert_eq!(&*name, "Demo.Named");
    assert_eq!(&bytes[8..12], &42i32.to_le_bytes());
    assert!(matches!(&refs[0], Value::Str(s) if &**s == "abc"));
}

#[test]
fn a_boxed_struct_outlives_the_slot_and_a_collection() {
    let ctx = VmContext::new();
    register_struct(&ctx, "Demo.Named", 16, &[0]);
    let site = crate::object::StructTypeCell::new();
    let boxed = {
        let (idx, frame_id) = as_struct_ref(struct_alloc_at(&ctx, 7, "Demo.Named", 16, &site), "alloc");
        ctx.exec().with_struct_slot_mut(idx, frame_id, |slot| {
            slot.refs[0] = Value::Str("kept".into());
        }).unwrap();
        box_struct_slot(&ctx, idx, frame_id).unwrap()
    };
    // A value held only by Rust is no root here: keep the box alive as a register would.
    let _root = ctx.heap().pin_root(boxed);
    ctx.heap().force_collect();
    let Value::BoxedStruct(gc) = boxed else { panic!("boxed") };
    let (to, to_frame) = as_struct_ref(unbox_struct(&ctx, 8, &gc).unwrap(), "unbox");
    let (_, _, refs) = ctx.exec().snapshot_struct(to, to_frame).unwrap();
    assert!(matches!(&refs[0], Value::Str(s) if &**s == "kept"), "the reference leaf survived the collection");
}

#[test]
fn only_word_sized_reference_leaves_take_the_direct_copy() {
    use crate::object::refs_store_as_words;
    let ctx = VmContext::new();
    let td = register_struct(&ctx, "Demo.Plain", 4, &[]);
    let object = ctx.heap().alloc_instance(td, ty::TypeArgs::empty());
    let Value::Object(handle) = object else { panic!("object") };
    let word_sized = [Value::Null, Value::Str("abc".into()), object];
    assert!(refs_store_as_words(&word_sized), "null, a string and an object handle each fit a word");
    // `InterfaceRef` is a managed array behind a handle that encodes no kind of its own.
    let view = crate::object::InterfaceRef::new(ctx.heap(), handle, ctx.heap().alloc_str("Demo.IFace"));
    assert!(
        !refs_store_as_words(&[Value::InterfaceRef(view.unwrap())]),
        "an interface reference needs the escape box"
    );
}

#[test]
fn a_site_whose_type_is_not_loaded_yet_resolves_it_later() {
    let ctx = VmContext::new();
    ctx.loader().install_lazy_loader(None, 0);
    let site = crate::object::StructTypeCell::new();
    let (idx, frame_id) = as_struct_ref(struct_alloc_at(&ctx, 7, "Demo.Later", 4, &site), "alloc");
    assert!(site.get().is_none(), "nothing to keep yet");
    assert!(ctx.exec().with_struct_slot(idx, frame_id, |slot| slot.descriptor.is_none()).unwrap());
    assert_eq!(ctx.exec().with_struct_slot(idx, frame_id, |slot| slot.layout.size).unwrap(), 4);

    let td = register_struct(&ctx, "Demo.Later", 4, &[]);
    let (idx, frame_id) = as_struct_ref(struct_alloc_at(&ctx, 7, "Demo.Later", 4, &site), "alloc again");
    assert!(std::ptr::eq(&*site.get().unwrap(), &*td), "resolved and kept once loaded");
    let remembered = ctx.exec().with_struct_slot(idx, frame_id, |slot| slot.descriptor.cloned()).unwrap();
    assert!(remembered.is_some());
}

#[test]
fn a_struct_type_cell_keeps_the_first_descriptor_published() {
    let cell = crate::object::StructTypeCell::new();
    assert!(cell.get().is_none());
    let ctx = VmContext::new();
    let first = register_struct(&ctx, "Demo.First", 4, &[]);
    let second = register_struct(&ctx, "Demo.Second", 8, &[]);
    cell.publish(Arc::clone(&first));
    cell.publish(Arc::clone(&second));
    let kept = cell.get().unwrap();
    assert!(std::ptr::eq(&*kept, &*first));
    assert!(Arc::strong_count(&first) >= 3, "the cell holds one reference, the caller got another");
}
