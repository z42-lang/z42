//! 8 B 自描述引用字：每个种类的编解码往返、null、种类表与 `Value` 判别值一致、基元装箱逃生口，
//! 以及 GC 经引用字追踪 / SATB 经引用字记录（R1）。

use crate::gc::Heap;
use super::*;
use crate::object::header::BlockType;
use crate::gc::GcMode;
use crate::object::{
    FieldAccess, FieldSlot, FieldWrite, NativeData, ObjectLayout, TypeDesc, TypeDescCold,
    STRUCT_LEAF_GCREF_CLOSURE, TAG_OBJECT,
};
use std::sync::Arc;

fn plain_td(name: &str) -> Arc<TypeDesc> {
    Arc::new(TypeDesc {
        class_flags: 0,
        visibility: 0,
        name: name.to_string(),
        base_name: None,
        fields: Vec::new(),
        field_index: crate::zpkg::NameIndex::new(),
        vtable: Vec::new(),
        owner_assembly: Default::default(), vtable_index: crate::zpkg::NameIndex::new(),
        cold: None,
        id: crate::object::tokens::TypeId::UNRESOLVED,
    })
}

/// `class Holder { object f0; object f1; … }` — `n` direct reference fields, each an 8 B
/// reference word at `8 * i`, as `compose_object_layout` lays them out.
pub(crate) fn ref_cell_td(n: usize) -> Arc<TypeDesc> {
    let offs: Vec<u32> = (0..n as u32).map(|i| i * 8).collect();
    let layout = Arc::new(ObjectLayout {
        size: 8 * n,
        field_offsets: offs.clone().into(),
        field_sizes: vec![8; n].into(),
        field_kinds: vec![STRUCT_LEAF_GCREF_CLOSURE; n].into(),
        ref_cells: offs.clone().into(),
        union_refs: Box::new([]),
        tparam_cells: Box::new([]),
        field_access: offs.iter().map(|&o| FieldAccess::ref_word(o, TAG_OBJECT)).collect(),
    });
    let fields: Vec<FieldSlot> = (0..n)
        .map(|i| FieldSlot { name: format!("f{i}").into(), type_tag: "object".into(), visibility: 0 })
        .collect();
    let field_index = fields.iter().enumerate().map(|(i, f)| (f.name.to_string(), i)).collect();
    Arc::new(TypeDesc {
        class_flags: 0,
        visibility: 0,
        name: "Holder".to_string(),
        base_name: None,
        fields,
        field_index,
        vtable: Vec::new(),
        owner_assembly: Default::default(), vtable_index: crate::zpkg::NameIndex::new(),
        cold: Some(Box::new(TypeDescCold { composed_object_layout: Some(layout), ..Default::default() })),
        id: crate::object::tokens::TypeId::UNRESOLVED,
    })
}

fn discriminant(v: &Value) -> u8 {
    // SAFETY: `Value` is `#[repr(C, u8)]` — the first byte is the discriminant.
    unsafe { *(v as *const Value as *const u8) }
}

fn payload(v: &Value) -> u64 {
    // SAFETY: `#[repr(C, u8)]` with every payload ≤ 8 B: payload at offset 8.
    unsafe { *((v as *const Value as *const u8).add(8) as *const u64) }
}

/// One live handle of every encodable kind.
fn one_of_each(heap: &Heap) -> Vec<(Value, u64)> {
    let obj = crate::object::ObjRef::leak(crate::object::OwnedObject::new(plain_td("O"), 0));
    let boxed = crate::object::ObjRef::leak(crate::object::OwnedObject::new(plain_td("S"), 0));
    let Value::Array(arr) = heap.alloc_array(vec![]) else { panic!() };
    let s = Str::new_leaked("text");
    let clo = VarGcRef::leak_block_for_test(16, BlockType::Closure);
    vec![
        (Value::Object(obj), RK_OBJECT),
        (Value::Array(arr), RK_ARRAY),
        (Value::Str(s), RK_STR),
        (Value::Closure(clo), RK_CLOSURE),
        (Value::BoxedStruct(boxed), RK_BOXED_STRUCT),
    ]
}

#[test]
fn every_kind_round_trips_with_its_tag_in_the_low_bits() {
    let heap = Heap::default();
    for (v, kind) in one_of_each(&heap) {
        let w = encode(&v).expect("a heap reference encodes");
        assert_eq!(w & KIND_MASK, kind, "{v:?}");
        assert_eq!(handle_bits(w), payload(&v), "{v:?}: the handle bits are the register payload");
        let back = unsafe { decode(w) };
        assert_eq!(discriminant(&back), discriminant(&v), "{v:?}");
        assert_eq!(payload(&back), payload(&v), "{v:?}: same handle");
        let traced = unsafe { decode_for_trace(w) };
        assert_eq!(payload(&traced), payload(&v), "{v:?}: tracing sees the same handle");
    }
}

/// `FuncRef` is not a heap handle: the word is `FnId << 3 | kind`, round-trips for every id
/// (including 0, which must not collide with the null word), and the JIT reads it via the slow path.
#[test]
fn func_ref_word_carries_the_fn_id_inline() {
    use crate::object::tokens::FnId;
    for id in [0u32, 1, 7, 123_456, (1 << 28) - 1] {
        let w = encode(&Value::FuncRef(FnId(id))).expect("a FuncRef encodes");
        assert_eq!(w & KIND_MASK, RK_FUNC_REF);
        assert_ne!(w, 0);
        for back in [unsafe { decode(w) }, unsafe { decode_for_trace(w) }] {
            assert!(matches!(back, Value::FuncRef(f) if f == FnId(id)), "{id}");
        }
    }
    assert_eq!(KIND_TO_VALUE_TAG[RK_FUNC_REF as usize], SLOW_PATH_TAG);
}

#[test]
fn null_is_the_zero_word() {
    assert_eq!(encode(&Value::Null), Some(0));
    assert!(matches!(unsafe { decode(0) }, Value::Null));
    assert!(matches!(unsafe { decode_for_trace(0) }, Value::Null));
}

/// The JIT encodes a register for a reference store as `payload | VALUE_TAG_TO_KIND[tag]` (a null's
/// word is 0): exactly `encode`'s word for every encodable variant, and the slow path for the rest.
#[test]
fn the_jit_store_table_matches_encode() {
    let heap = Heap::default();
    for (v, _) in one_of_each(&heap) {
        let kind = VALUE_TAG_TO_KIND[discriminant(&v) as usize];
        assert_ne!(kind, SLOW_PATH_KIND, "{v:?}");
        assert_eq!(Some(payload(&v) | kind as u64), encode(&v), "{v:?}");
    }
    assert_eq!(VALUE_TAG_TO_KIND[discriminant(&Value::Null) as usize], 0);
    let slow = [
        Value::I64(1), Value::F64(1.0), Value::Bool(true), Value::Char('x'),
        Value::FuncRef(crate::object::tokens::FnId(3)),
        Value::StackObject { idx: 0, frame_id: 0 }, Value::StackArray { idx: 0, frame_id: 0 },
        Value::StructRef { idx: 0, frame_id: 0 }, Value::Ref { idx: 0, frame_id: 0 },
    ];
    for v in slow {
        assert_eq!(VALUE_TAG_TO_KIND[discriminant(&v) as usize], SLOW_PATH_KIND, "{v:?}");
    }
}

/// The JIT decodes a word by looking its kind up in `KIND_TO_VALUE_TAG`; the table must name
/// exactly the discriminant `decode` produces, for every kind including `null`.
#[test]
fn the_jit_kind_table_matches_decode() {
    assert_eq!(KIND_TO_VALUE_TAG[0], discriminant(&Value::Null));
    let heap = Heap::default();
    for (v, kind) in one_of_each(&heap) {
        let w = encode(&v).expect("encodes");
        assert_eq!(KIND_TO_VALUE_TAG[kind as usize], discriminant(&unsafe { decode(w) }), "{v:?}");
    }
    assert_eq!(KIND_TO_VALUE_TAG[RK_BOXED_VALUE as usize], SLOW_PATH_TAG, "kind 7 goes to the helper");
}

#[test]
fn values_that_do_not_fit_eight_bytes_need_a_box() {
    for v in [Value::I64(7), Value::F64(1.5), Value::Bool(true), Value::Char('z'),
              Value::StackObject { idx: 1, frame_id: 2 }, Value::StructRef { idx: 0, frame_id: 1 }] {
        assert_eq!(encode(&v), None, "{v:?}");
    }
}

/// A raw primitive reaching an `object` field (erased generics) is boxed on store and comes
/// back unchanged; the tracer sees the box.
#[test]
fn a_boxed_primitive_reads_back_unchanged_and_traces_as_its_box() {
    let heap = Heap::default();
    let _g = crate::gc::ambient::HeapGuard::enter(&heap);
    for v in [Value::I64(-42), Value::F64(2.25), Value::Bool(true), Value::Char('é')] {
        let b = alloc_box_ambient(&v).expect("boxes");
        let w = encode_boxed(&b);
        assert_eq!(w & KIND_MASK, RK_BOXED_VALUE);
        assert_eq!(unsafe { decode(w) }, v, "user code sees the original value");
        assert!(matches!(unsafe { decode_for_trace(w) }, Value::Array(_)), "the tracer sees the box");
    }
}

#[test]
fn boxing_without_an_active_heap_is_an_error_not_a_crash() {
    assert!(alloc_box_ambient(&Value::I64(1)).is_err());
}

/// End to end through `ScriptObject`: a string, an object and a boxed int held only through
/// reference words survive a full collection, read back intact, and die once the fields drop.
#[test]
fn gc_traces_through_reference_words() {
    let heap = Heap::default();
    heap.set_mode(GcMode::StwMarkSweep);
    let _g = crate::gc::ambient::HeapGuard::enter(&heap);

    let holder = heap.alloc_object(ref_cell_td(3), vec![], NativeData::None);
    let Value::Object(h) = &holder else { panic!() };
    let _root = heap.pin_root(holder.clone());
    {
        let child = heap.alloc_object(plain_td("Child"), vec![], NativeData::None);
        let s = Value::Str(heap.alloc_str("kept by a reference word"));
        let o = h.borrow();
        assert!(matches!(o.try_set_field_value(0, &s), Ok(FieldWrite::Ref)));
        assert!(matches!(o.try_set_field_value(1, &child), Ok(FieldWrite::Ref)));
        assert!(matches!(o.try_set_field_value(2, &Value::I64(99)), Ok(FieldWrite::Boxed(_))),
            "a primitive into a reference word reports its box for the barrier");
    }
    let weak_child = heap.make_weak(&h.borrow().field_value(1)).expect("object");
    let mut edges = 0;
    h.borrow().visit_refs(&mut |_| edges += 1);
    assert_eq!(edges, 3, "visit_refs yields every non-null reference word");

    heap.force_collect();
    let o = h.borrow();
    match o.field_value(0) {
        Value::Str(s) => assert_eq!(s.as_str(), "kept by a reference word"),
        other => panic!("string field lost: {other:?}"),
    }
    assert!(heap.upgrade_weak(&weak_child).is_some(), "object reachable only through a word survives");
    assert_eq!(o.field_value(2), Value::I64(99), "boxed primitive survives");

    {
        let o = h.borrow();
        for i in 0..3 {
            assert!(matches!(o.try_set_field_value(i, &Value::Null), Ok(FieldWrite::Ref)));
        }
    }
    heap.force_collect();
    assert!(heap.upgrade_weak(&weak_child).is_none(), "cleared word drops the edge");
    assert!(matches!(h.borrow().field_value(1), Value::Null));
}

/// `clear_refs_for_sweep` zeroes every word (the sweep breaking a dead object's edges).
#[test]
fn clear_refs_for_sweep_zeroes_every_word() {
    let leaf = Value::Object(crate::object::ObjRef::leak(crate::object::OwnedObject::new(plain_td("Leaf"), 0)));
    let holder = crate::object::ObjRef::leak(crate::object::OwnedObject::new(ref_cell_td(2), 16));
    holder.borrow().set_field_value(0, &leaf);
    holder.borrow().set_field_value(1, &leaf);
    holder.borrow().clear_refs_for_sweep();
    let mut edges = 0;
    holder.borrow().visit_refs(&mut |_| edges += 1);
    assert_eq!(edges, 0);
    assert!(holder.borrow().snapshot_fields().iter().all(|&b| b == 0));
}

#[test]
fn interface_view_survives_roots_fields_and_array_elements() {
    use crate::object::{InterfaceRef, ObjRef, store_field_slot, try_store_array_element};
    for mode in [GcMode::StwMarkSweep, GcMode::GenerationalMarkSweep] {
        let heap = Heap::default();
        heap.set_mode(mode);
        let _guard = crate::gc::ambient::HeapGuard::enter(&heap);

        let holder = heap.alloc_object(ref_cell_td(1), vec![], NativeData::None);
        let array = ArrayObject::alloc_typed(&heap, "object", vec![Value::Null]);
        let (Value::Object(field_owner), Value::Array(array_owner)) = (holder, array) else {
            panic!("reference storage must allocate");
        };
        let holder_root = heap.pin_root(holder);
        let array_root = heap.pin_root(array);
        if mode == GcMode::GenerationalMarkSweep {
            for _ in 0..=crate::gc::PROMOTION_THRESHOLD {
                heap.force_collect();
            }
        }

        let make_view = |tag| {
            let receiver = heap.alloc_object(plain_td("Receiver"), vec![], NativeData::None);
            let Value::Object(object) = receiver else { panic!("object") };
            let weak = heap.make_weak(&receiver).unwrap();
            let source = heap.alloc_str(tag);
            let reference = InterfaceRef::new(&heap, object, source).unwrap();
            (Value::InterfaceRef(reference), weak)
        };
        let (direct, weak_direct) = make_view("Demo.IFoo<@Root>");
        assert_eq!(discriminant(&direct), 19);
        assert_eq!(VALUE_TAG_TO_KIND[19], SLOW_PATH_KIND);
        let direct_root = heap.pin_root(direct);
        let (field, weak_field) = make_view("Demo.IFoo<@Field>");
        store_field_slot(&heap, &field_owner, 0, &field).unwrap();
        let (elem, weak_elem) = make_view("Demo.IFoo<@Array>");
        try_store_array_element(&heap, &array_owner, 0, &elem).unwrap();

        for _ in 0..3 {
            heap.force_collect();
        }
        let check = |stored, expected, original| {
            let Value::InterfaceRef(view) = stored else { panic!("source interface lost") };
            let Value::Object(receiver) = view.receiver() else { panic!("object") };
            assert!(ObjRef::ptr_eq(&receiver, &original), "object identity changed");
            assert_eq!(view.source().as_str(), expected);
        };
        let upgrade = |weak| match heap.upgrade_weak(weak) {
            Some(Value::Object(object)) => object,
            _ => panic!("receiver must survive via its interface reference"),
        };
        check(direct, "Demo.IFoo<@Root>", upgrade(&weak_direct));
        check(field_owner.borrow().field_value(0), "Demo.IFoo<@Field>", upgrade(&weak_field));
        check(array_owner.borrow().get(0).unwrap(), "Demo.IFoo<@Array>", upgrade(&weak_elem));

        heap.unpin_root(direct_root);
        heap.unpin_root(holder_root);
        heap.unpin_root(array_root);
        heap.collect_full();
        assert!(heap.upgrade_weak(&weak_direct).is_none());
        assert!(heap.upgrade_weak(&weak_field).is_none());
        assert!(heap.upgrade_weak(&weak_elem).is_none());
    }
}

#[test]
fn interface_ref_uses_compact_ref_backing_without_wrapper_box() {
    use crate::object::{ArrayMode, InterfaceRef, NativeData, store_field_slot};

    let heap = Heap::default();
    let _guard = crate::gc::ambient::HeapGuard::enter(&heap);
    let holder = heap.alloc_object(ref_cell_td(1), vec![], NativeData::None);
    let Value::Object(owner) = holder else { panic!("object") };
    let receiver = heap.alloc_object(plain_td("Receiver"), vec![], NativeData::None);
    let Value::Object(obj) = receiver else { panic!("object") };

    let source = heap.alloc_str("Demo.ISource");
    let view = InterfaceRef::new(&heap, obj, source).unwrap();
    let backing = view.backing();
    assert_eq!(backing.borrow().mode(), ArrayMode::Ref);
    assert_eq!(backing.borrow().len(), 2);
    assert_eq!(backing.var_ref().payload_size(), 16, "2 x 8B ref_words = 16B payload (32B block)");

    // Storing into a ref_word field reuses `view.backing()` directly under RK_BOXED_VALUE
    // without allocating a second 32B single-element Frozen wrapper array.
    let val = Value::InterfaceRef(view);
    store_field_slot(&heap, &owner, 0, &val).unwrap();
    let raw_word = owner.borrow().cells().load_ref_word(0);
    assert_eq!(raw_word & KIND_MASK, RK_BOXED_VALUE);
    assert_eq!(handle_bits(raw_word), backing.to_tagged_bits());
    assert!(matches!(owner.borrow().field_value(0), Value::InterfaceRef(v) if v.source().as_str() == "Demo.ISource"));

    // Projected interface chains store cleanly in 5-slot ArrayMode::Ref and match targets.
    let legacy = heap.alloc_str("Demo.ILegacy");
    let target = heap.alloc_str("Demo.ITarget");
    let target2 = heap.alloc_str("Demo.ITarget2");
    let projected = InterfaceRef::project(&heap, Value::Object(obj), source, legacy, target).unwrap();
    assert_eq!(projected.backing().borrow().mode(), ArrayMode::Ref);
    assert_eq!(projected.backing().borrow().len(), 5);
    assert!(projected.matches_target("Demo.ITarget"));
    assert!(!projected.matches_target("Demo.IOther"));
    assert_eq!(projected.source().as_str(), "Demo.ISource");
    assert!(matches!(projected.legacy(), Value::Str(s) if s.as_str() == "Demo.ILegacy"));

    let chained = InterfaceRef::project(&heap, Value::InterfaceRef(projected), source, legacy, target2).unwrap();
    assert!(chained.matches_target("Demo.ITarget2"));
    assert!(chained.matches_target("Demo.ITarget"));
    assert!(!chained.matches_target("Demo.IOther"));
    assert!(matches!(chained.legacy(), Value::Str(s) if s.as_str() == "Demo.ILegacy"));
}
