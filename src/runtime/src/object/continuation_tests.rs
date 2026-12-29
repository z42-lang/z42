use super::{
    alloc_continuation, continuation_live_values, continuation_meta, continuation_next,
    set_continuation_next, ContinuationInfo,
};
use crate::gc::{
    heap::{BarrierEvent, BarrierObserver},
    GcMode, Heap,
};
use crate::object::{FieldSlot, NativeData, TypeDesc, Value};
use std::sync::Arc;

fn payload_td() -> Arc<TypeDesc> {
    let fields = vec![FieldSlot {
        name: "tag".into(),
        type_tag: "int".into(),
        visibility: 0,
    }];
    let field_index = fields
        .iter()
        .enumerate()
        .map(|(i, f)| (f.name.to_string(), i))
        .collect();
    Arc::new(TypeDesc {
        class_flags: 0,
        visibility: 0,
        name: "ContPayload".into(),
        base_name: None,
        fields,
        field_index,
        vtable: Vec::new(),
        owner_assembly: Default::default(), vtable_index: Default::default(),
        cold: None,
        id: crate::object::tokens::TypeId::UNRESOLVED,
    })
}

#[test]
fn continuation_chain_survives_minor_promotion_write_barrier_and_major_gc() {
    let heap = Heap::default();
    heap.set_mode(GcMode::GenerationalMarkSweep);

    // Inner continuation with a live heap object in its frozen values slot.
    let inner_payload = heap.alloc_object(payload_td(), vec![Value::I64(41)], NativeData::None);
    let pin_inner_payload = heap.pin_root(inner_payload);
    let inner_meta = Arc::new(ContinuationInfo::new_frame(
        None,
        Arc::from("Demo.Inner"),
        1,
        2,
        4,
        (1u32 << 16) | 2,
        false,
        None,
        Arc::from([3, 7]),
        0,
        None,
        &[Arc::from("Std.Int32")],
    ));
    let inner_val = alloc_continuation(&heap, inner_meta, &[inner_payload, Value::I64(99)]);
    heap.unpin_root(pin_inner_payload);
    let Value::Object(inner_ref) = inner_val else {
        panic!("expected continuation object");
    };
    let root = heap.pin_root(inner_val);

    // Promote `inner_ref` to old generation across 4 minor collections.
    for _ in 0..4 {
        heap.collect_cycles();
    }

    // Install barrier observer and link a brand-new young outer continuation onto old `inner_ref.next`.
    let observer = Arc::new(BarrierObserver::new());
    heap.install_barrier_observer(observer.clone());

    let outer_payload = heap.alloc_object(payload_td(), vec![Value::I64(58)], NativeData::None);
    let pin_outer_payload = heap.pin_root(outer_payload);
    let outer_meta = Arc::new(ContinuationInfo::new_frame(
        None,
        Arc::from("Demo.Outer"),
        0,
        5,
        2,
        5,
        true,
        Some(0),
        Arc::from([1]),
        0,
        None,
        &[],
    ));
    let outer_val = alloc_continuation(&heap, outer_meta, &[outer_payload]);
    heap.unpin_root(pin_outer_payload);
    let Value::Object(outer_ref) = outer_val else {
        panic!("expected outer continuation object");
    };

    // Write-barrier link: old `inner_ref.next = young outer_ref` (unpinned young!).
    set_continuation_next(&heap, &inner_ref, Some(outer_ref));
    assert!(
        observer
            .events()
            .iter()
            .any(|e| matches!(e, BarrierEvent::Field { new_is_heap: true, .. })),
        "linking continuation.next must fire the heap field write barrier"
    );

    // Minor GC must keep unpinned young `outer_ref` + `outer_payload` alive via remembered old `inner_ref`!
    heap.collect_cycles();
    // Full Major GC must also preserve the entire chain and captured values!
    heap.collect_full();

    let next = continuation_next(&inner_ref).expect("outer continuation survived minor + major GC");
    let inner_vals = continuation_live_values(&inner_ref);
    assert_eq!(inner_vals.len(), 2);
    let Value::Object(ip) = inner_vals[0] else {
        panic!("inner payload object");
    };
    assert!(matches!(ip.borrow().field_value(0), Value::I64(41)));
    assert!(matches!(inner_vals[1], Value::I64(99)));

    let outer_vals = continuation_live_values(&next);
    assert_eq!(outer_vals.len(), 1);
    let Value::Object(op) = outer_vals[0] else {
        panic!("outer payload object");
    };
    assert!(matches!(op.borrow().field_value(0), Value::I64(58)));

    let meta = continuation_meta(&next).expect("continuation metadata intact");
    assert_eq!(meta.func_name.as_ref(), "Demo.Outer");
    assert_eq!(meta.return_sret_reg(), Some(0));
    assert!(meta.expects_sret);

    heap.unpin_root(root);
}

#[test]
fn continuation_meta_tracks_struct_bits_and_overflow_beyond_64_regs() {
    let mut overflow = vec![false; 10];
    overflow[3] = true; // index 67
    let meta = ContinuationInfo::new_frame(
        None,
        Arc::from("Demo.Wide"),
        0,
        1,
        0,
        0,
        false,
        None,
        (0u16..74).collect(),
        (1u64 << 2) | (1u64 << 63),
        Some(overflow.into_boxed_slice()),
        &[],
    );
    assert!(meta.has_struct_regs());
    assert!(!meta.is_struct_reg(0));
    assert!(meta.is_struct_reg(2));
    assert!(meta.is_struct_reg(63));
    assert!(!meta.is_struct_reg(64));
    assert!(meta.is_struct_reg(67));
    assert!(!meta.is_struct_reg(73));

    let y1 = ContinuationInfo::yield_sentinel_arc();
    let y2 = ContinuationInfo::yield_sentinel_arc();
    assert!(Arc::ptr_eq(&y1, &y2));
}

#[test]
fn repeated_generic_capture_shares_names_and_keeps_prior_instantiations_alive() {
    assert!(super::shared_method_args(&[]).is_none());
    let a = super::shared_method_args(&["A".into()]).unwrap();
    let b = super::shared_method_args(&["A".into()]).unwrap();
    assert!(Arc::ptr_eq(&a, &b));
    let c = super::shared_method_args(&["B".into()]).unwrap();
    assert_eq!(&*a[0], "A");
    assert_eq!(&*c[0], "B");
}
