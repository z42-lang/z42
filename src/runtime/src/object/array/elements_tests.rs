//! Array element modes (object model R3): REF / MIXED / PRIM / STRUCT cells.

use crate::gc::Heap;
use super::*;
use crate::object::ArrRef;
use crate::gc::ambient::HeapGuard;
use std::sync::atomic::Ordering;

fn heap() -> Heap {
    Heap::default()
}

fn obj(h: &Heap) -> Value {
    let td = std::sync::Arc::new(TypeDesc {
        class_flags: 0, visibility: 0, name: "O".into(), base_name: None, fields: Vec::new(),
        field_index: crate::zpkg::NameIndex::new(), vtable: Vec::new(),
        owner_assembly: Default::default(), vtable_index: crate::zpkg::NameIndex::new(), cold: None,
        id: crate::object::tokens::TypeId::UNRESOLVED,
    });
    h.alloc_object(td, Vec::new(), NativeData::None)
}

fn arr(_h: &Heap, a: Value) -> crate::object::ArrRef {
    match a {
        Value::Array(r) => r,
        other => panic!("{other:?}"),
    }
}

#[test]
fn element_kind_by_name() {
    assert_eq!(ElemKind::of("int"), ElemKind::I32);
    assert_eq!(ElemKind::of("double"), ElemKind::F64);
    assert_eq!(ElemKind::of("string"), ElemKind::Ref);
    assert_eq!(ElemKind::of("object"), ElemKind::Ref);
    assert_eq!(ElemKind::of("int[]"), ElemKind::Ref, "an array of arrays holds references");
    assert_eq!(ElemKind::of("Demo.Point"), ElemKind::Mixed, "a bare name needs the type registry");
    assert_eq!(ElemKind::of("T"), ElemKind::Mixed);
    assert_eq!(ElemKind::of(""), ElemKind::Mixed, "unknown element type");
}

#[test]
fn ref_array_is_eight_bytes_per_element_and_round_trips_every_reference_kind() {
    let h = heap();
    let _g = HeapGuard::enter(&h);
    let o = obj(&h);
    let s = Value::Str(h.alloc_str("hi"));
    let inner = h.alloc_array(vec![Value::I64(1)]);
    let a = arr(&h, ArrayObject::alloc_filled(&h, ElemType::intern("object"), ElemKind::Ref, 4, Value::Null));
    assert_eq!(a.borrow().mode(), ArrayMode::Ref);
    assert_eq!(a.var_ref().payload_size(), 4 * 8, "one block: the header, then the words");
    assert_eq!(a.borrow().elem_storage_bytes(), 4 * 8);
    for (i, v) in [o, s, inner, Value::Null].into_iter().enumerate() {
        let w = a.borrow().set_boxed(i, v);
        assert!(matches!(w, FieldWrite::Ref), "a reference fits the word");
        assert_eq!(a.borrow().get_boxed(i), v);
    }
}

#[test]
fn a_primitive_reaching_a_ref_array_is_boxed_transparently() {
    let h = heap();
    let _g = HeapGuard::enter(&h);
    let a = arr(&h, ArrayObject::alloc_filled(&h, ElemType::intern("object"), ElemKind::Ref, 2, Value::Null));
    let w = a.borrow().set_boxed(0, Value::I64(42));
    let FieldWrite::Boxed(b) = w else { panic!("a primitive needs the kind-7 box, got {w:?}") };
    assert_eq!(a.borrow().get_boxed(0), Value::I64(42), "reading unboxes");
    // The barrier / GC see the box itself.
    let (slots, per) = a.borrow().elem_ref_slots(0, 2);
    assert_eq!(per, 1);
    assert_eq!(slots[0], Value::Array(b));
    assert_eq!(slots[1], Value::Null);
}

#[test]
fn mixed_array_claims_a_primitive_kind_and_keeps_references_in_the_tag_word() {
    let h = heap();
    let _g = HeapGuard::enter(&h);
    // `new T[3]` with T = int: the zero fill writes nothing — a never-written cell reads as the
    // array's zero kind — and the first store claims the cell.
    let ints = arr(&h, ArrayObject::alloc_filled(&h, ElemType::intern("T"), ElemKind::Mixed, 3, Value::I64(0)));
    assert!(ints.borrow().mode() == ArrayMode::Mixed && ints.borrow().desc().zero != 0);
    assert!(matches!(ints.borrow().jit_refs(), (_, 3, s) if s == 16 | 1 << 8), "the JIT learns the zero kind (I64)");
    assert_eq!(ints.borrow().elem_storage_bytes(), 3 * 16);
    assert_eq!(ints.borrow().get_boxed(1), Value::I64(0));
    assert_eq!(ints.borrow().get_boxed(2), Value::I64(0));
    assert!(matches!(ints.borrow().set_boxed(1, Value::I64(-7)), FieldWrite::NotRef));
    assert_eq!(ints.borrow().get_boxed(1), Value::I64(-7));
    assert!(matches!(ints.borrow().set_boxed(1, Value::Null), FieldWrite::NotRef), "null keeps the claim");
    assert_eq!(ints.borrow().get_boxed(1), Value::Null);
    // Another primitive kind into a never-written cell of a zero-kind array: the cell counts as
    // claimed for the array's kind, so the value is boxed (no claim CAS on the hot path).
    let zs = arr(&h, ArrayObject::alloc_filled(&h, ElemType::intern("T"), ElemKind::Mixed, 1, Value::I64(0)));
    assert!(matches!(zs.borrow().set_boxed(0, Value::F64(2.5)), FieldWrite::Boxed(_)));
    assert_eq!(zs.borrow().get_boxed(0), Value::F64(2.5));
    // Another primitive kind into a claimed cell: boxed, read back unchanged.
    ints.borrow().set_boxed(2, Value::I64(9));
    assert!(matches!(ints.borrow().set_boxed(2, Value::F64(1.5)), FieldWrite::Boxed(_)));
    assert_eq!(ints.borrow().get_boxed(2), Value::F64(1.5));

    // `new T[2]` with T = string: references live in the tag word, never boxed.
    let strs = arr(&h, ArrayObject::alloc_filled(&h, ElemType::intern("T"), ElemKind::Mixed, 2, Value::Null));
    let s = Value::Str(h.alloc_str("x"));
    assert!(matches!(strs.borrow().set_boxed(0, s), FieldWrite::Ref));
    assert_eq!(strs.borrow().get_boxed(0), s);
    let mut seen = 0;
    strs.borrow().visit_refs(&mut |v| { assert_eq!(*v, s); seen += 1; });
    assert_eq!(seen, 1, "only the cell holding a reference is an edge");
}

#[test]
fn prim_arrays_use_same_width_cells() {
    let h = heap();
    let a = arr(&h, ArrayObject::alloc_typed(&h, "int", vec![Value::I64(1), Value::I64(-2)]));
    assert_eq!(a.borrow().elem_storage_bytes(), 8);
    a.borrow().set_boxed(1, Value::I64(i32::MIN as i64));
    assert_eq!(a.borrow().get_boxed(1), Value::I64(i32::MIN as i64));
    let c = arr(&h, ArrayObject::alloc_typed(&h, "char", vec![Value::Char('é')]));
    assert_eq!(c.borrow().get_boxed(0), Value::Char('é'));
    let b = arr(&h, ArrayObject::alloc_typed(&h, "bool", vec![Value::Bool(false), Value::Bool(true)]));
    assert_eq!(b.borrow().get_boxed(1), Value::Bool(true));
}

#[test]
fn bulk_copies_keep_every_mode_intact() {
    let h = heap();
    let _g = HeapGuard::enter(&h);
    let (o1, o2) = (obj(&h), obj(&h));
    let src = arr(&h, ArrayObject::alloc_from_iter(&h, ElemType::intern("object"), ElemKind::Ref, 3,
        [o1, Value::Null, o2].into_iter()));
    let dst = arr(&h, ArrayObject::alloc_filled(&h, ElemType::intern("object"), ElemKind::Ref, 4, Value::Null));
    dst.borrow().copy_elems_from(&src.borrow(), 0, 1, 3);
    assert_eq!(dst.borrow().to_boxed_vec(), vec![Value::Null, o1, Value::Null, o2]);
    // memmove within: shift right by one.
    dst.borrow().copy_elems_within(1, 0, 3);
    assert_eq!(dst.borrow().to_boxed_vec(), vec![o1, Value::Null, o2, o2]);
    // MIXED → REF: element-wise.
    let mixed = arr(&h, ArrayObject::alloc_untyped(&h, vec![o2, Value::I64(5)]));
    dst.borrow().copy_elems_from(&mixed.borrow(), 0, 0, 2);
    assert_eq!(dst.borrow().get_boxed(0), o2);
    assert_eq!(dst.borrow().get_boxed(1), Value::I64(5));
    // deep copy shares the referents.
    let copy = arr(&h, dst.borrow().deep_copy(&h));
    assert!(!crate::object::ArrRef::ptr_eq(&copy, &dst));
    assert_eq!(copy.borrow().to_boxed_vec(), dst.borrow().to_boxed_vec());
}

#[test]
fn struct_array_copies_blob_by_blob() {
    let h = heap();
    let layout = std::sync::Arc::new(StructTypeLayout { union_layout: None, embedded_unions: Box::new([]), float_field_ranges: Default::default(),
        size: 16, ref_offsets: Box::new([8]), ref_kinds: Box::new([STRUCT_REF_GCREF]), fields: Box::new([]),
    });
    let o = obj(&h);
    let src = arr(&h, ArrayObject::alloc_struct(&h, ElemType::intern("P"), 2, layout.clone()));
    let (src, dst_ref) = (src.borrow(), arr(&h, ArrayObject::alloc_struct(&h, ElemType::intern("P"), 3, layout.clone())));
    // One block: the layout word, then the blobs; the layout is counted once more per array.
    assert_eq!(dst_ref.var_ref().payload_size(), 8 + 3 * 16);
    assert_eq!(std::sync::Arc::strong_count(&layout), 3);
    assert_eq!(src.len(), 2);
    let mut b = [0u8; 16];
    b[0..4].copy_from_slice(&7i32.to_le_bytes());
    src.write_struct_elem(1, &b, &[o], &mut |_| {}).unwrap();
    let dst = dst_ref.borrow();
    dst.copy_elems_from(src, 0, 1, 2);
    let (bytes, refs) = dst.struct_elem(2).unwrap();
    assert_eq!(&bytes[0..4], &7i32.to_le_bytes());
    assert_eq!(refs, vec![o]);
    assert_eq!(dst.struct_elem(1).unwrap().1, vec![Value::Null]);
    let (slots, per) = dst.elem_ref_slots(0, 3);
    assert_eq!((per, slots), (1, vec![Value::Null, Value::Null, o]));
}

#[test]
fn frozen_arrays_hold_any_value_raw() {
    let h = heap();
    let a = arr(&h, ArrayObject::alloc_frozen(&h, &[Value::StructRef { idx: 3, frame_id: 9 }, Value::I64(1)]));
    assert_eq!(a.borrow().mode(), ArrayMode::Frozen);
    assert_eq!(a.borrow().len(), 2);
    assert!(matches!(a.borrow().get_boxed(0), Value::StructRef { idx: 3, frame_id: 9 }),
        "a box can carry a stack handle no cell encodes");
    assert_eq!(a.borrow().elem_storage_bytes(), 2 * std::mem::size_of::<Value>());
}

#[test]
fn a_fresh_mixed_cell_encodes_like_one_store() {
    // `init_words` must leave exactly what the CAS protocol would after one write into a zeroed cell.
    let h = heap();
    let _g = HeapGuard::enter(&h);
    let o = obj(&h);
    let built = arr(&h, ArrayObject::alloc_untyped(&h, vec![Value::I64(3), o, Value::Null, Value::Char('z')]));
    let stored = arr(&h, ArrayObject::alloc_filled(&h, ElemType::empty(), ElemKind::Mixed, 4, Value::Null));
    for (i, v) in built.borrow().to_boxed_vec().into_iter().enumerate() {
        stored.borrow().set_boxed(i, v);
    }
    let words = |a: &crate::object::ArrRef| {
        let g = a.borrow();
        assert_eq!(g.mode(), ArrayMode::Mixed);
        let c = g.cells();
        (0..g.len() * 2).map(|k| c.load_word(k * 8, Ordering::Relaxed)).collect::<Vec<_>>()
    };
    assert_eq!(words(&built), words(&stored));
}

#[test]
fn an_array_is_one_block_header_then_elements() {
    // Object model R9: no separate header object — the kind word is the descriptor, the elements
    // start right after the 16 B header, and the length is the payload length over the width.
    let h = heap();
    let a = arr(&h, ArrayObject::alloc_typed_filled(&h, ElemType::intern("long"), 8, Value::I64(0)));
    let v = a.var_ref();
    assert_eq!(v.block_type(), crate::object::header::BlockType::ArrayPrim);
    assert_eq!(v.payload_size(), 64);
    let g = a.borrow();
    assert_eq!((g.len(), g.mode(), &*g.element_type()), (8, ArrayMode::I64, "long"));
    let (p, len, w) = g.jit_packed();
    assert_eq!((p as usize, len, w), (ArrRef::as_ptr(&a) as usize + 16, 8, 8));
    assert!(std::ptr::eq(g.desc(), ElemType::intern("long").array_desc(ArrayMode::I64, 0)), "descriptors are interned");
    let b = arr(&h, ArrayObject::alloc_typed_filled(&h, ElemType::intern("byte"), 12, Value::I64(0xFF)));
    let bg = b.borrow();
    assert_eq!((bg.len(), bg.mode(), &*bg.element_type()), (12, ArrayMode::Bytes, "byte"));
    let (bp, blen, bw) = bg.jit_packed();
    assert_eq!((bp as usize, blen, bw), (ArrRef::as_ptr(&b) as usize + 16, 12, 1));
    assert_eq!(bg.get_boxed(11), Value::I64(255));
    for (et, fill) in [("int", Value::I64(0)), ("byte", Value::I64(0)), ("object", Value::Null)] {
        let e = arr(&h, ArrayObject::alloc_typed_filled(&h, ElemType::intern(et), 0, fill));
        assert_eq!((e.borrow().len(), e.var_ref().payload_size()), (0, 0), "`{et}[0]` is a bare header");
    }
}

#[test]
fn an_array_past_the_block_limit_is_refused() {
    let h = heap();
    let huge = (u32::MAX as usize) / 8 + 1;
    assert!(matches!(ArrayObject::alloc_typed_filled(&h, ElemType::intern("long"), huge, Value::I64(0)), Value::Null));
}

#[test]
fn ref_array_bulk_clear_checks_the_whole_range_and_preserves_neighbors() {
    let h = heap();
    let _g = HeapGuard::enter(&h);
    let value = obj(&h);
    for start in 0..5 {
        for length in 0..13 {
            let len = start + length + 3;
            let a = arr(&h, ArrayObject::alloc_filled(&h, ElemType::intern("object"), ElemKind::Ref, len, value));
            let array = a.borrow();
            assert!(array.try_clear_elems(start, length).unwrap());
            assert!(array.try_clear_elems(len - 1, 2).is_err());
            assert!(array.try_clear_elems(usize::MAX, 1).is_err());
            assert!(array.try_clear_elems(0, usize::MAX).is_err());
            for i in 0..len {
                let expected = if (start..start + length).contains(&i) { Value::Null } else { value };
                assert_eq!(array.get_boxed(i), expected);
            }
            assert!(array.try_clear_elems(len, 0).unwrap());
        }
    }
}

#[test]
fn primitive_bulk_clear_preserves_neighbors_for_each_cell_width() {
    let h = heap();
    let _g = HeapGuard::enter(&h);
    for (name, value) in [("bool", Value::Bool(true)), ("byte", Value::I64(7)),
        ("int", Value::I64(7)), ("long", Value::I64(7)),
        ("double", Value::F64(7.0)), ("char", Value::Char('x'))] {
        for start in 0..5 {
            for length in 0..13 {
                let len = start + length + 3;
                let a = arr(&h, ArrayObject::alloc_filled(&h, ElemType::intern(name), ElemKind::of(name), len, value));
                let array = a.borrow();
                let width = array.width();
                let original = array.cells().load_bits(0, width);
                assert!(array.try_clear_elems(start, length).unwrap());
                assert!(!array.cells().clear_prims(usize::MAX, 1, width));
                assert!(!array.cells().clear_prims(0, usize::MAX, width));
                assert!(!array.cells().clear_prims(0, 1, 3));
                assert!(!array.cells().clear_prims(len, 1, width));
                assert!(array.cells().clear_prims(len, 0, width));
                for i in 0..len {
                    let expected = if (start..start + length).contains(&i) { Some(0) } else { original };
                    assert_eq!(array.cells().load_bits(i * width, width), expected);
                }
            }
        }
    }
}

#[test]
fn byte_copy_batches_preserve_unaligned_prefixes_tails_and_bounds() {
    let h = heap();
    let _g = HeapGuard::enter(&h);
    for start in 0..16 {
        for length in 0..129 {
            let len = start + length + 9;
            let a = arr(&h, ArrayObject::alloc_filled(&h, ElemType::intern("byte"), ElemKind::Bytes, len, Value::I64(165)));
            let bytes: Vec<u8> = (0..length).map(|i| (i % 256) as u8).collect();
            assert!(a.borrow().write_byte_range(start, &bytes));
            let mut expected = vec![165; len];
            expected[start..start + length].copy_from_slice(&bytes);
            assert_eq!(a.borrow().byte_snapshot().unwrap(), expected);
            assert!(!a.borrow().write_byte_range(len, &[1]));
            assert!(!a.borrow().write_byte_range(usize::MAX, &[1]));
            assert_eq!(a.borrow().byte_snapshot().unwrap(), expected);
        }
    }
}

#[test]
fn primitive_cell_clear_supports_every_atomic_width() {
    let h = heap();
    let _g = HeapGuard::enter(&h);
    for width in [1, 2, 4, 8] {
        let a = arr(&h, ArrayObject::alloc_filled(&h, ElemType::intern("byte"), ElemKind::Bytes, 64, Value::I64(165)));
        assert!(a.borrow().cells().clear_prims(3, 3, width));
        let mut expected = vec![165; 64];
        expected[3 * width..6 * width].fill(0);
        assert_eq!(a.borrow().byte_snapshot().unwrap(), expected);
    }
}

#[test]
fn primitive_copy_dispatch_preserves_memmove_at_every_width_and_small_count() {
    let h = heap();
    let _g = HeapGuard::enter(&h);
    let initial: Vec<u8> = (0..256).map(|i| (i % 251) as u8).collect();
    for width in [1, 2, 4, 8] {
        for (source, destination) in [(0, 0), (0, 1), (1, 0), (1, 4), (4, 1)] {
            for count in [0, 1, 3, 4, 5, 16, 17] {
                let a = arr(&h, ArrayObject::alloc_filled(&h, ElemType::intern("byte"), ElemKind::Bytes, 256, Value::I64(0)));
                let _root = h.pin_root(Value::Array(a));
                let array = a.borrow();
                assert!(array.write_byte_range(0, &initial));
                let cells = array.cells();
                assert!(cells.copy_prims(destination, &cells, source, count, width));
                let mut expected = initial.clone();
                expected.copy_within(source * width..(source + count) * width, destination * width);
                assert_eq!(array.byte_snapshot().unwrap(), expected);
                assert!(!cells.copy_prims(usize::MAX, &cells, 0, 1, width));
                assert!(!cells.copy_prims(0, &cells, 0, usize::MAX, width));
                assert_eq!(array.byte_snapshot().unwrap(), expected);
            }
        }
    }
}

#[test]
fn struct_bulk_clear_zeros_only_the_requested_blobs_and_all_reference_leaves() {
    let h = heap(); let _g = HeapGuard::enter(&h);
    let value = obj(&h); let _value_root = h.pin_root(value);
    for (size, offsets) in [(8, vec![0]), (16, vec![0, 8]), (16, vec![8, 0]),
        (16, vec![8]), (16, vec![0]), (24, vec![8]), (24, vec![16, 0]),
        (40, vec![24, 8]), (16, vec![8, 8]), (4, vec![]), (12, vec![])] {
        let layout = std::sync::Arc::new(StructTypeLayout { union_layout: None, embedded_unions: Box::new([]), float_field_ranges: Default::default(),
            size, ref_kinds: vec![STRUCT_REF_GCREF; offsets.len()].into_boxed_slice(),
            ref_offsets: offsets.clone().into_boxed_slice(), fields: Box::new([]),
        });
        let a = arr(&h, ArrayObject::alloc_struct(&h, ElemType::intern("S"), 8, layout));
        let _root = h.pin_root(Value::Array(a));
        let source = vec![165; size]; let refs = vec![value; offsets.len()];
        for i in 0..8 { a.borrow().write_struct_elem(i, &source, &refs, &mut |_| {}).unwrap(); }
        assert!(a.borrow().try_clear_elems(1, 5).unwrap());
        for i in 0..8 {
            let cleared = (1..6).contains(&i);
            let (bytes, refs) = a.borrow().struct_elem(i).unwrap();
            let mut expected = if cleared { vec![0; size] } else { source.clone() };
            for &offset in &offsets { expected[offset as usize..offset as usize + 8].fill(0); }
            assert_eq!(bytes, expected);
            assert!(refs.iter().all(|r| *r == if cleared { Value::Null } else { value }));
        }
        assert!(a.borrow().try_clear_elems(8, 0).unwrap());
    }
}

#[test]
fn strided_primitive_gaps_preserve_padding_and_reject_invalid_ranges_before_writing() {
    let h = heap(); let _g = HeapGuard::enter(&h);
    let a = arr(&h, ArrayObject::alloc_filled(&h, ElemType::intern("byte"), ElemKind::Bytes, 256, Value::I64(165)));
    let _root = h.pin_root(Value::Array(a));
    let array = a.borrow(); let cells = array.cells();
    let initial = vec![165; 256];
    for start in 0..16 {
        for stride in [0, 1, 2, 4, 8, 12, 16, 24] {
            for length in 0..=24 {
                for count in [0, 1, 2, 5] {
                    assert!(cells.copy_in(0, &initial));
                    assert!(cells.clear_strided_bytes(start, count, stride, length));
                    let mut expected = initial.clone();
                    for row in 0..count {
                        let from = start + row * stride;
                        expected[from..from + length].fill(0);
                    }
                    assert_eq!(array.byte_snapshot().unwrap(), expected);
                }
            }
        }
    }
    assert!(cells.copy_in(0, &initial));
    for (off, count, stride, length) in [
        (240, 2, 16, 8), (0, usize::MAX, 16, 8), (0, usize::MAX, 4, 4),
        (248, 2, 8, 8), (8, usize::MAX, 8, 8),
        (usize::MAX, 1, 0, 1), (8, 2, usize::MAX, 8),
        (0, 1, 0, usize::MAX),
    ] {
        assert!(!cells.clear_strided_bytes(off, count, stride, length));
        assert_eq!(array.byte_snapshot().unwrap(), initial);
    }
}

#[test]
fn contiguous_twenty_byte_rows_clear_from_either_alignment() {
    let h = heap(); let _g = HeapGuard::enter(&h);
    let a = arr(&h, ArrayObject::alloc_filled(&h, ElemType::intern("byte"), ElemKind::Bytes, 128, Value::I64(165)));
    let _root = h.pin_root(Value::Array(a));
    let array = a.borrow(); let cells = array.cells();
    let initial = vec![165; 128];
    for start in [4, 8] {
        for count in [1, 2, 3] {
            assert!(cells.copy_in(0, &initial));
            assert!(cells.clear_strided_bytes(start, count, 20, 20));
            let mut expected = initial.clone();
            expected[start..start + count * 20].fill(0);
            assert_eq!(array.byte_snapshot().unwrap(), expected);
            assert!(!cells.clear_strided_bytes(start, usize::MAX, 20, 20));
            assert_eq!(array.byte_snapshot().unwrap(), expected);
        }
    }
}

#[test]
fn atomic_zero_bytes_and_invalid_struct_layouts_preserve_neighbors() {
    let h = heap(); let _g = HeapGuard::enter(&h);
    for start in 0..16 {
        for length in 0..65 {
            let len = start + length + 9;
            let a = arr(&h, ArrayObject::alloc_filled(&h, ElemType::intern("byte"), ElemKind::Bytes, len, Value::I64(165)));
            assert!(a.borrow().cells().clear_bytes(start, length));
            let mut expected = vec![165; len]; expected[start..start + length].fill(0);
            assert_eq!(a.borrow().byte_snapshot().unwrap(), expected);
            assert!(!a.borrow().cells().clear_bytes(usize::MAX, 1));
            assert!(!a.borrow().cells().clear_bytes(0, usize::MAX));
            assert_eq!(a.borrow().byte_snapshot().unwrap(), expected);
        }
    }
    let a = arr(&h, ArrayObject::alloc_filled(&h, ElemType::intern("byte"), ElemKind::Bytes, 64, Value::I64(165)));
    let array = a.borrow(); let cells = array.cells();
    for offsets in [vec![8, 24], vec![1], vec![u32::MAX]] {
        assert!(crate::object::value::struct_blob::clear_range(&cells, 0, 2, 16, &offsets).is_err());
        assert_eq!(array.byte_snapshot().unwrap(), vec![165; 64]);
    }
    assert!(crate::object::value::struct_blob::clear_range(&cells, usize::MAX, 1, 16, &[]).is_err());
    assert!(crate::object::value::struct_blob::clear_range(&cells, 0, usize::MAX, 16, &[]).is_err());
    assert!(!cells.try_clear_unmarked_words(1, 8));
    assert!(!cells.try_clear_unmarked_words(usize::MAX, 2));
    assert_eq!(array.byte_snapshot().unwrap(), vec![165; 64]);
}
