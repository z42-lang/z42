//! Object model R6: objects are variable-length GC blocks — block header, object header and
//! fields in one allocation. Layout and size class, the remembered set that replaces object
//! cards, weak references across chunk reuse (including a large object's dedicated chunk),
//! finalizers / soft references through the side tables, drop glue, and the detached
//! (`OwnedObject`) form used by stack objects.

use super::*;
use crate::gc::PROMOTION_THRESHOLD;
use crate::{
    gc::var_region::class_for,
    object::header::{BlockType, GcBlockHeader},
};
use crate::{gc::GcMode, object::ObjRef};
use crate::object::{OwnedObject, ScriptObject};

fn generational_heap() -> Heap {
    let heap = Heap::default();
    heap.set_mode(GcMode::GenerationalMarkSweep);
    heap.set_nursery_bytes_for_test(1 << 40);
    heap
}

fn stw_heap() -> Heap {
    let heap = Heap::default();
    heap.set_mode(GcMode::StwMarkSweep);
    heap.set_nursery_bytes_for_test(1 << 40);
    heap
}

fn obj_of(v: &Value) -> ObjRef {
    match v {
        Value::Object(o) => *o,
        other => panic!("expected an object, got {other:?}"),
    }
}

/// An object whose field area is exactly `n` bytes (the boxed-primitive shape).
fn sized(heap: &Heap, n: usize) -> ObjRef {
    obj_of(&heap.alloc_boxed_prim(dummy_type_desc("Sized"), &vec![0u8; n]))
}

#[test]
fn an_object_is_one_block_header_then_fields() {
    let heap = stw_heap();
    let o = sized(&heap, 8);
    let v = o.var_ref();
    assert_eq!(v.block_type(), BlockType::Object);
    assert_eq!(v.payload_size(), 8, "payload = the fields (R8: the block header is the object header)");
    let hdr = ObjRef::as_ptr(&o) as usize;
    assert_eq!(hdr, v.addr(), "the object header is the block header");
    assert_eq!(o.borrow().cells().base_ptr() as usize, hdr + GcBlockHeader::DATA_OFFSET, "fields follow it");
    assert_eq!(o.borrow().payload_len(), 8);
    assert!(!o.borrow().has_meta(), "a boxed primitive carries no meta word");
}

#[test]
fn small_objects_land_in_the_smallest_size_classes() {
    // Object model R8: one 16 B header + fields, rounded to a size class (16 / 24, then
    // quarter-octave steps).
    assert_eq!(class_for(0).0, 16, "a field-less object is 16 B");
    assert_eq!(class_for(4).0, 24, "`{{int}}` is 24 B");
    assert_eq!(class_for(8).0, 24, "`{{long}}` is 24 B");
    assert_eq!(class_for(16).0, 32, "`{{int; string}}` is 32 B");
    // A generic instance pays one meta word on top.
    assert_eq!(class_for(8 + 8).0, 32, "`Box<T>{{T}}`-shaped: 16 + 8 + meta 8");
    // And the heap charges exactly the block it carved.
    let heap = stw_heap();
    let before = heap.used_bytes();
    let o = sized(&heap, 4);
    assert_eq!(heap.used_bytes() - before, (GcBlockHeader::DATA_OFFSET + 4) as u64);
    assert_eq!(heap.object_size_bytes(&Value::Object(o)), GcBlockHeader::DATA_OFFSET + 4);
}

#[test]
fn heap_objects_borrow_type_descriptor_without_per_object_arc_refs() {
    let td = dummy_type_desc("Counted");
    let base = Arc::strong_count(&td);
    {
        let heap = stw_heap();
        for _ in 0..10 {
            let _ = heap.alloc_object(td.clone(), vec![], NativeData::None);
        }
        assert_eq!(
            Arc::strong_count(&td),
            base + 1,
            "heap retains one shared TypeDesc Arc across all instances"
        );
        heap.force_collect();
        assert_eq!(Arc::strong_count(&td), base + 1, "GC sweep touches no TypeDesc refcount");
    }
    assert_eq!(Arc::strong_count(&td), base, "dropping the heap releases retained TypeDescs");
}

#[test]
fn heap_non_generic_subclass_initializes_inherited_generic_zeros() {
    use crate::object::{FieldSlot, TAG_I32, TypeArgs, TypeDescCold};

    let mut td = (*dummy_type_desc("DerivedIntBox")).clone();
    td.fields = vec![FieldSlot {
        name: "value".into(),
        type_tag: "T".into(),
        visibility: 0,
    }];
    td.cold = Some(Box::new(TypeDescCold {
        inherited_generic_zeros: Some(vec![(0, TAG_I32)].into_boxed_slice()),
        ..Default::default()
    }));
    let td = Arc::new(td);
    let heap = stw_heap();
    let val = unsafe { heap.alloc_instance_borrowed(&td, TypeArgs::empty()) };
    let obj = obj_of(&val);
    assert_eq!(
        obj.borrow().field_value(0),
        Value::I64(0),
        "non-generic subclass must initialize inherited generic primitive fields"
    );
}


#[test]
fn a_dead_native_backed_object_frees_its_extras() {
    let heap = stw_heap();
    let monitor = Arc::new(crate::object::Monitor::default());
    let probe = Arc::downgrade(&monitor);
    let _ = heap.alloc_object(dummy_type_desc("Mutex"), vec![], NativeData::Monitor(monitor));
    assert!(probe.upgrade().is_some());
    heap.force_collect();
    assert!(probe.upgrade().is_none(), "the extras box (and the Arc it holds) died with the block");
}

// ── remembered set ───────────────────────────────────────────────────────────

/// An old object reachable only from another old object: a minor traces neither (a pinned
/// root is traced *through*, but its old children are not queued), so the remembered set is the
/// only thing that can reach what the inner one holds.
fn old_pair(heap: &Heap) -> (Value, Value) {
    let holder = heap.alloc_object(dummy_type_desc("Holder"), vec![], NativeData::None);
    let owner = heap.alloc_object(dummy_type_desc("Owner"), vec![], NativeData::None);
    obj_of(&holder).borrow().set_ref_raw_for_test(0, &owner);
    let _ = heap.pin_root(holder);
    for _ in 0..PROMOTION_THRESHOLD {
        heap.force_collect();
    }
    assert!(ObjRef::gen_age(&obj_of(&owner)) >= PROMOTION_THRESHOLD, "owner is old");
    (holder, owner)
}

#[test]
fn barrier_remembers_an_old_object_once_and_a_minor_keeps_its_young_child() {
    let heap = generational_heap();
    let (_holder, owner) = old_pair(&heap);
    let o = obj_of(&owner);
    assert!(!o.var_ref().is_remembered());

    let child = heap.alloc_object(dummy_type_desc("Child"), vec![], NativeData::None);
    let weak_child = heap.make_weak(&child).expect("object");
    o.borrow().set_ref_raw_for_test(0, &child);
    heap.write_barrier_field(&owner, 0, &child);
    heap.write_barrier_field(&owner, 0, &child);
    assert!(o.var_ref().is_remembered(), "old → young store remembers the owner");
    assert_eq!(heap.remembered_len_for_test(), 1, "the bit makes the push happen once");

    // Nothing reaches the child but the old owner, which nothing young reaches.
    heap.force_collect();
    assert!(heap.upgrade_weak(&weak_child).is_some(), "the minor re-rooted from the remembered owner");
    assert!(o.var_ref().is_remembered(), "still holds a young child → stays remembered");
    assert!(heap.verify_card_invariant().is_ok());

    // Once the child is old too, a minor drops the owner from the set.
    for _ in 0..PROMOTION_THRESHOLD {
        heap.force_collect();
    }
    assert!(!o.var_ref().is_remembered(), "nothing young left → forgotten");
    assert_eq!(heap.remembered_len_for_test(), 0);
    assert!(heap.upgrade_weak(&weak_child).is_some());
}

#[test]
fn promotion_remembers_an_object_that_becomes_old_holding_a_young_one() {
    let heap = generational_heap();
    // An old, pinned holder; a young owner stored into it (the holder is remembered for it).
    let holder = heap.alloc_object(dummy_type_desc("Holder"), vec![], NativeData::None);
    let _pin = heap.pin_root(holder);
    for _ in 0..PROMOTION_THRESHOLD {
        heap.force_collect();
    }
    let owner = heap.alloc_object(dummy_type_desc("Owner"), vec![], NativeData::None);
    obj_of(&holder).borrow().set_ref_raw_for_test(0, &owner);
    heap.write_barrier_field(&holder, 0, &owner);
    // One minor short of promoting the owner, then hand it a fresh child — young → young, so
    // no barrier record.
    for _ in 0..(PROMOTION_THRESHOLD - 1) {
        heap.force_collect();
    }
    let child = heap.alloc_object(dummy_type_desc("Child"), vec![], NativeData::None);
    let weak_child = heap.make_weak(&child).expect("object");
    obj_of(&owner).borrow().set_ref_raw_for_test(0, &child);
    heap.write_barrier_field(&owner, 0, &child);
    assert!(!obj_of(&owner).var_ref().is_remembered(), "young owner: nothing to remember");

    heap.force_collect(); // promotes the owner while its child is age 1
    assert!(obj_of(&owner).var_ref().is_remembered(), "promotion did the barrier's job");
    assert!(heap.verify_card_invariant().is_ok());
    heap.force_collect();
    assert!(heap.upgrade_weak(&weak_child).is_some(),
        "the child survives the next minor — only the remembered owner reaches it");
}

/// Lowering the promotion line makes a cohort old at once; one of them already holding a young
/// child got there with no barrier record (it was young when it was written). The lowering must
/// remember it — and only needs to look at the cohort, not at objects that were old before.
#[test]
fn lowering_the_promotion_line_remembers_the_cohort_that_holds_young_children() {
    let heap = generational_heap();
    let old = heap.alloc_object(dummy_type_desc("Old"), vec![], NativeData::None);
    let _p0 = heap.pin_root(old);
    for _ in 0..PROMOTION_THRESHOLD {
        heap.force_collect();
    }
    let owner = heap.alloc_object(dummy_type_desc("Owner"), vec![], NativeData::None);
    let _p1 = heap.pin_root(owner);
    for _ in 0..(PROMOTION_THRESHOLD - 1) {
        heap.force_collect(); // owner at the age just below the line
    }
    let child = heap.alloc_object(dummy_type_desc("Child"), vec![], NativeData::None);
    obj_of(&owner).borrow().set_ref_raw_for_test(0, &child);
    heap.write_barrier_field(&owner, 0, &child);
    assert!(!obj_of(&owner).var_ref().is_remembered(), "young → young: no barrier record");

    heap.apply_promotion_age_for_test(PROMOTION_THRESHOLD - 1);
    assert!(obj_of(&owner).var_ref().is_remembered(), "the cohort's old → young edge is remembered");
    assert!(!obj_of(&old).var_ref().is_remembered(), "an object with no young child is not");
    assert_eq!(heap.remembered_len_for_test(), 1);
    assert!(heap.verify_card_invariant().is_ok());
}

/// Adaptive promotion lowers the line **in the minor that settles it**, with no major: the cohort
/// the new line makes old leaves the young set, and the ones holding a young child get exactly the
/// promotion barrier (remembered set for objects, a dirty card for arrays). The young children —
/// reachable only through the cohort — survive the next minor.
#[test]
fn a_lower_promotion_line_goes_into_force_after_the_minor_that_settles_it() {
    let heap = generational_heap();
    // root (pinned) → owner → child: `owner` is mid-graph, so only a record can re-root it.
    let root = heap.alloc_object(dummy_type_desc("Root"), vec![Value::Null], NativeData::None);
    let owner = heap.alloc_object(dummy_type_desc("Owner"), vec![Value::Null], NativeData::None);
    let arr = heap.alloc_array(vec![Value::Null]);
    let _p0 = heap.pin_root(root);
    let _p1 = heap.pin_root(arr.clone());
    obj_of(&root).borrow().set_ref_raw_for_test(0, &owner);
    heap.write_barrier_field(&root, 0, &owner);
    for _ in 0..(PROMOTION_THRESHOLD - 2) {
        heap.force_collect(); // owner and arr at two below the configured line
    }
    let child = heap.alloc_object(dummy_type_desc("Child"), vec![Value::Null], NativeData::None);
    let elem = heap.alloc_object(dummy_type_desc("Elem"), vec![Value::Null], NativeData::None);
    obj_of(&owner).borrow().set_ref_raw_for_test(0, &child);
    heap.write_barrier_field(&owner, 0, &child); // young → young: no record
    {
        let Value::Array(g) = &arr else { panic!() };
        g.borrow().set_boxed(0, elem.clone());
    }
    heap.write_barrier_array_elem(&arr, 0, &elem);

    // The tier below the line survives wholesale: the policy settles a lower line in this minor.
    for _ in 0..8192 {
        heap.promotion_policy.observe(true);
    }
    heap.force_collect();
    assert_eq!(heap.promotion_age(), PROMOTION_THRESHOLD - 1, "the line is lowered by the minor");
    assert_eq!(heap.stats().major_collections, 0, "no major was needed");
    assert!(obj_of(&owner).var_ref().is_remembered(), "the cohort's old → young edge is remembered");
    assert!(heap.verify_card_invariant().is_ok(), "and the array's has a dirty card");

    // `child` / `elem` are plain values, not roots: only the cohort reaches them now.
    heap.force_collect();
    let Value::Object(c) = obj_of(&owner).borrow().field_value(0) else { panic!("child swept") };
    assert_eq!(c.borrow().type_desc.name, "Child");
    let Value::Array(a) = &arr else { panic!() };
    let Some(Value::Object(e)) = a.borrow().get(0) else { panic!("element swept") };
    assert_eq!(e.borrow().type_desc.name, "Elem");
}

#[test]
fn a_remembered_object_that_dies_leaves_the_set_before_its_chunk_is_reclaimed() {
    let heap = generational_heap();
    let owner = heap.alloc_object(dummy_type_desc("Owner"), vec![], NativeData::None);
    let pin = heap.pin_root(owner);
    for _ in 0..PROMOTION_THRESHOLD {
        heap.force_collect();
    }
    let child = heap.alloc_object(dummy_type_desc("Child"), vec![], NativeData::None);
    obj_of(&owner).borrow().set_ref_raw_for_test(0, &child);
    heap.write_barrier_field(&owner, 0, &child);
    assert_eq!(heap.remembered_len_for_test(), 1);
    heap.unpin_root(pin);
    // A major reclaims the old owner; the flagged-dead drain drops it from the set.
    heap.run_cycle_collection_major();
    assert_eq!(heap.remembered_len_for_test(), 0, "a dead object is not left in the remembered set");
    heap.force_collect(); // a minor must not trip over anything stale
}

// ── weak references ─────────────────────────────────────────────────────────

#[test]
fn a_weak_reference_to_a_dead_object_reads_none_after_its_chunk_is_reused() {
    let heap = stw_heap();
    let dead = heap.alloc_object(dummy_type_desc("Dead"), vec![], NativeData::None);
    let weak = heap.make_weak(&dead).expect("object");
    assert!(heap.upgrade_weak(&weak).is_some());
    heap.force_collect(); // the object dies: its slot is free-listed or its chunk pooled
    assert!(heap.upgrade_weak(&weak).is_none());
    // Refill: the old address now holds another object, or sits inside another block.
    let keep: Vec<_> = (0..4000)
        .map(|_| heap.pin_root(heap.alloc_object(dummy_type_desc("Fill"), vec![], NativeData::None)))
        .collect();
    assert!(heap.upgrade_weak(&weak).is_none(), "the chunk's reuse epoch moved — never resurrected");
    let _ = keep;
}

#[test]
fn a_weak_reference_to_a_dead_large_object_reads_none_after_its_chunk_is_freed() {
    let heap = stw_heap();
    // Past the large-object threshold: the object gets a dedicated chunk, returned to the
    // allocator outright when it dies.
    let big = sized(&heap, 2 * heap.loh_bytes);
    let addr = big.var_ref().addr();
    let weak = heap.make_weak(&Value::Object(big)).expect("object");
    assert!(heap.upgrade_weak(&weak).is_some());
    assert!(heap.region_var_for_test().lock().owns_addr(addr));
    heap.force_collect();
    assert!(!heap.region_var_for_test().lock().owns_addr(addr), "the dedicated chunk was freed");
    assert!(heap.upgrade_weak(&weak).is_none(), "upgrade reads the epoch, never the freed memory");
    // The chunk slot is reused by the next large object; the old reference stays dead.
    let again = sized(&heap, 2 * heap.loh_bytes);
    let _pin = heap.pin_root(Value::Object(again));
    assert!(heap.upgrade_weak(&weak).is_none());
}

#[test]
fn a_weak_handle_slot_to_an_object_clears_when_it_dies() {
    let heap = stw_heap();
    let o = heap.alloc_object(dummy_type_desc("W"), vec![], NativeData::None);
    let slot = heap.handle_alloc(&o, GcHandleKind::Weak);
    assert!(matches!(heap.handle_target(slot), Some(Value::Object(_))));
    heap.force_collect();
    assert!(heap.handle_target(slot).is_none());
}

// ── finalizers / soft references ────────────────────────────────────────────

#[test]
fn an_object_finalizer_fires_once_when_a_minor_reclaims_it() {
    let heap = generational_heap();
    let hits = Arc::new(AtomicUsize::new(0));
    let o = heap.alloc_object(dummy_type_desc("F"), vec![], NativeData::None);
    let h = Arc::clone(&hits);
    heap.register_finalizer(&o, Arc::new(move || { h.fetch_add(1, Ordering::SeqCst); }));
    assert_eq!(heap.stats().finalizers_pending, 1);
    heap.force_collect(); // minor
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    assert_eq!(heap.stats().finalizers_pending, 0);
    heap.force_collect();
    assert_eq!(hits.load(Ordering::SeqCst), 1, "fire-once");
}

#[test]
fn a_cancelled_object_finalizer_never_fires_and_finalize_now_fires_it_eagerly() {
    let heap = stw_heap();
    let hits = Arc::new(AtomicUsize::new(0));
    let a = heap.alloc_object(dummy_type_desc("A"), vec![], NativeData::None);
    let h = Arc::clone(&hits);
    heap.register_finalizer(&a, Arc::new(move || { h.fetch_add(1, Ordering::SeqCst); }));
    heap.cancel_finalizer(&a);
    heap.force_collect();
    assert_eq!(hits.load(Ordering::SeqCst), 0);

    let b = heap.alloc_object(dummy_type_desc("B"), vec![], NativeData::None);
    let _pin = heap.pin_root(b);
    let h = Arc::clone(&hits);
    heap.register_finalizer(&b, Arc::new(move || { h.fetch_add(1, Ordering::SeqCst); }));
    assert!(heap.finalize_now(&b));
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    assert!(!obj_of(&b).var_ref().is_live(), "finalize_now tombstones the object");
}

#[test]
fn a_soft_referenced_object_survives_without_pressure_and_its_entry_dies_with_it() {
    let heap = stw_heap();
    let o = heap.alloc_object(dummy_type_desc("S"), vec![], NativeData::None);
    let key = heap.register_soft_ref(&o);
    heap.force_collect(); // no cap ⇒ no pressure ⇒ revived
    assert!(matches!(heap.soft_ref_get(key), Value::Object(_)));
    // Under pressure (a cap already exceeded) the soft target is reclaimed and its entry with it.
    heap.set_max_heap_bytes(Some(1));
    heap.force_collect();
    assert!(matches!(heap.soft_ref_get(key), Value::Null));
    heap.unregister_soft_ref(key);
}

// ── detached objects (stack-allocated) ──────────────────────────────────────

#[test]
fn an_owned_object_reads_like_a_heap_object() {
    let heap = stw_heap();
    let td = dummy_type_desc("Twin");
    let leaf = heap.alloc_object(dummy_type_desc("Leaf"), vec![], NativeData::None);
    let _pin = heap.pin_root(leaf);

    let owned = OwnedObject::of_type(td.clone());
    owned.set_field_value(0, &leaf);
    owned.set_field_value(1, &Value::I64(42));
    let heaped = obj_of(&heap.alloc_object(td, vec![leaf, Value::I64(42)], NativeData::None));

    let (a, b) = (&*owned, heaped.borrow());
    assert_eq!(a.payload_len(), b.payload_len());
    assert_eq!(
        a.cells().base_ptr() as usize - (a as *const ScriptObject).cast::<u8>() as usize,
        b.cells().base_ptr() as usize - (b as *const ScriptObject).cast::<u8>() as usize,
        "fields sit at the same offset from the header"
    );
    assert!(a.field_value(0) == b.field_value(0));
    assert!(matches!(a.field_value(1), Value::I64(42)) && matches!(b.field_value(1), Value::I64(42)));
}
