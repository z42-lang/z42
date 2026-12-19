use super::*;
use std::sync::Arc;

#[test]
fn inline_union_stride_is_exact_and_copy_and_clear_change_only_the_selected_elements() {
    for size in [1, 2, 3, 4, 8, 12, 24, 72] {
        let union_layout = Arc::new(crate::zpkg::ir::UnionLayoutDesc {
            nodes: Box::new([crate::zpkg::ir::UnionLayoutNode {
                size: size as u32, align: 1, tag_bytes: 1, reference_count: 0,
                cases: vec![Box::new([]) as Box<[crate::zpkg::ir::UnionLayoutEntry]>].into_boxed_slice(),
            }]),
        });
        let layout = Arc::new(StructTypeLayout { size, union_layout: Some(union_layout), ..Default::default() });
        let backing = ArrayObject::struct_leaked("$union.Example", 4, layout);
        let array = backing.borrow();
        assert_eq!(array.elem_storage_bytes(), 4 * size);
        let value = vec![0x7a; size];
        array.write_inline_union_encoded(1, &value).unwrap();
        array.copy_elems_within(0, 1, 3);
        assert_eq!(array.struct_elem(2).unwrap().0, value);
        assert_eq!(array.struct_elem(3).unwrap().0, vec![0; size]);
        assert!(array.try_clear_elems(2, 1).unwrap());
        assert_eq!(array.struct_elem(2).unwrap().0, vec![0; size]);
    }
}

#[test]
fn a_wide_union_read_matches_one_complete_concurrent_write() {
    const SIZE: usize = 24;
    let layout = Arc::new(StructTypeLayout {
        size: SIZE,
        union_layout: Some(Arc::new(crate::zpkg::ir::UnionLayoutDesc {
            nodes: Box::new([crate::zpkg::ir::UnionLayoutNode {
                size: SIZE as u32,
                align: 8,
                tag_bytes: 1,
                reference_count: 0,
                cases: vec![Box::new([]) as Box<[crate::zpkg::ir::UnionLayoutEntry]>; 2]
                    .into_boxed_slice(),
            }]),
        })),
        ..Default::default()
    });
    let array = ArrayObject::struct_leaked("$union.Test", 1, layout);
    let zero = [0; SIZE];
    let one = [1; SIZE];
    std::thread::scope(|scope| {
        scope.spawn(move || {
            let array = array.borrow();
            for _ in 0..2048 {
                array.write_inline_union_encoded(0, &one).unwrap();
                array.write_inline_union_encoded(0, &zero).unwrap();
            }
        });
        let array = array.borrow();
        let mut value = [0; SIZE];
        for _ in 0..4096 {
            array.read_inline_union(0, &mut value, &mut []).unwrap();
            assert!(value == zero || value == one);
        }
    });
}

#[test]
fn inline_union_reference_slot_accepts_i64_values() {
    use crate::gc::{ambient::HeapGuard, GcConfig, Heap};
    use crate::object::value::union_blob;
    let heap = Heap::new(GcConfig::default());
    let _guard = HeapGuard::enter(&heap);
    let layout = crate::zpkg::ir::UnionLayoutDesc {
        nodes: Box::new([crate::zpkg::ir::UnionLayoutNode {
            size: 16,
            align: 8,
            tag_bytes: 1,
            reference_count: 1,
            cases: vec![Box::new([crate::zpkg::ir::UnionLayoutEntry {
                offset: 8,
                slot: 0,
                child: None,
            }]) as Box<[crate::zpkg::ir::UnionLayoutEntry]>]
            .into_boxed_slice(),
        }]),
    };
    let mut raw = [0u8; 16];
    let refs = [Value::I64(123_456)];
    let mut encoded = Vec::new();
    union_blob::with_encoded_payload(Some(&heap), &layout, &mut raw, &refs, |bytes| {
        encoded.extend_from_slice(bytes);
        Ok(())
    })
    .expect("Value::I64 must encode into an inline union reference slot");
    assert_eq!(encoded.len(), 16);
}

#[test]
fn boxed_union_snapshot_skips_null_and_rejects_a_wrong_value_after_wrap() {
    use crate::gc::{GcConfig, Heap};
    let heap = Heap::new(GcConfig::default());
    let plan = crate::zpkg::ir::UnionLayoutDesc {
        nodes: Box::new([crate::zpkg::ir::UnionLayoutNode {
            size: 3, align: 1, tag_bytes: 1, reference_count: 0,
            cases: vec![Box::new([]) as Box<[crate::zpkg::ir::UnionLayoutEntry]>].into_boxed_slice(),
        }]),
    };
    let layout = Arc::new(StructTypeLayout { size: 3, union_layout: Some(Arc::new(plan)), ..Default::default() });
    let source = ArrayObject::leaked(vec![Value::I64(17), Value::Null]);
    let elem = ElemType::intern("$union.Example");
    let snapshot = |count| source.borrow().alloc_union_snapshot(&heap, elem, layout.clone(), 1, count).unwrap();
    let Some(Value::Array(array)) = snapshot(1) else { panic!("missing snapshot") };
    assert_eq!(array.borrow().struct_elem(0).unwrap().0, [0, 0, 0]);
    assert!(snapshot(2).is_none());
}
