//! ⚠️ `debug_validate_invariants` 是 `#[cfg(debug_assertions)]` 的 —— 本文件对它的
//! 每个调用点都必须同样门控，否则 **`cargo test --release --lib` 整个编不过**
//! （实测：6 处漏了门控，导致该模式在本仓长期不可用；发现于给 P2 做
//! release 下的开销测量时）。debug 才是 `--lib` 的正确模式，但「跑不了」和
//! 「编不过」是两回事 —— 后者会把一个无关的失败摆在任何想用 release 量性能的人面前。
//! add-incremental-major-gc M2a: the SATB deletion barrier and the weak / soft read barrier.
//!
//! These drive a major cycle **by hand** — open, snapshot the roots, let a "mutator" act, drain,
//! close, sweep — so the interleaving that loses an object without the barrier is deterministic.
//! Liveness is observed through weak references, never by dereferencing a handle that might have
//! been swept.

use super::*;
use crate::gc::GcMode;

#[test]
fn dropping_a_marking_heap_retires_its_satb_registration() {
    let heap = Heap::default();
    let td = dummy_type_desc("Live");
    let live: Vec<_> = (0..100).map(|_| heap.alloc_object(td.clone(), vec![], NativeData::None)).collect();
    heap.pin_root(heap.alloc_array(live));
    let epoch = heap.heap_epoch();
    assert!(!heap.run_major_slice_for_test(1));
    assert!(crate::gc::satb::heap_is_marking(epoch).is_some());
    drop(heap);
    assert!(crate::gc::satb::heap_is_marking(epoch).is_none(), "a disposed heap must not keep the process-wide mark gate open");
}

fn is_alive(heap: &Heap, weak: &crate::gc::WeakRef) -> bool {
    // `upgrade_weak` shades while a mark is in progress; every call here is after the cycle closed.
    heap.upgrade_weak(weak).is_some()
}

/// Root → holder, holder.f0 → x. After the snapshot the mutator takes `x` out of `holder` (into a
/// Rust local — a register as far as the collector is concerned, and one it already scanned) and
/// clears the field. Returns whether `x` survived the cycle.
fn run_moved_into_register(barrier_on: bool) -> bool {
    let heap = Heap::default();
    heap.set_mode(GcMode::StwMarkSweep);
    let _bound = Bound::to(&heap);
    crate::gc::satb::set_disabled_for_test(!barrier_on);

    let holder = heap.alloc_object(dummy_type_desc("Holder"), vec![Value::Null], NativeData::None);
    let x = heap.alloc_object(dummy_type_desc("X"), vec![], NativeData::None);
    let Value::Object(holder_gc) = &holder else { panic!() };
    holder_gc.borrow().set_ref_raw_for_test(0, &x.clone());
    let _root = heap.pin_root(holder.clone());
    let weak_x = heap.make_weak(&x).expect("object");

    heap.open_major_cycle();
    heap.snapshot_roots_into_mark_queue(); // holder is grey, not yet traced
    // The mutator: `x` stays in a local, the only edge to it is cut.
    let held = x;
    holder_gc.borrow().set_field_value(0, &Value::Null);
    heap.drain_mark_queue(); // traces holder — its field is Null now
    heap.close_major_marking();
    heap.sweep_phase();

    let alive = is_alive(&heap, &weak_x);
    std::mem::forget(held); // never dereference a possibly-swept handle
    alive
}

#[test]
fn satb_keeps_an_object_moved_from_an_unscanned_field_into_a_register() {
    assert!(run_moved_into_register(true), "the overwritten reference must be recorded and marked");
}

/// Negative control: without the barrier the very same interleaving loses the object. This is the
/// hole a Dijkstra (insertion) barrier alone leaves open when the roots are not rescanned.
#[test]
fn without_satb_the_same_interleaving_sweeps_a_live_object() {
    assert!(!run_moved_into_register(false), "control: the test must be able to lose the object");
}

/// The 8 B reference-word path (`set_field_value` on a composed layout) records too: during a
/// mark the store is a `swap` whose old word goes to the barrier.
#[test]
fn satb_records_through_set_field_value() {
    let heap = Heap::default();
    heap.set_mode(GcMode::StwMarkSweep);
    let _bound = Bound::to(&heap);

    let holder = heap.alloc_object(
        crate::object::value::ref_word::ref_word_tests::ref_cell_td(1), vec![], NativeData::None);
    let x = heap.alloc_object(dummy_type_desc("X"), vec![], NativeData::None);
    let Value::Object(holder_gc) = &holder else { panic!() };
    holder_gc.borrow().set_field_value(0, &x);
    let _root = heap.pin_root(holder.clone());
    let weak_x = heap.make_weak(&x).expect("object");

    heap.open_major_cycle();
    heap.snapshot_roots_into_mark_queue();
    let held = x;
    holder_gc.borrow().set_field_value(0, &Value::Null);
    heap.drain_mark_queue();
    heap.close_major_marking();
    heap.sweep_phase();

    assert!(is_alive(&heap, &weak_x));
    std::mem::forget(held);
}

/// A type-parameter cell (`T F;`, object model R2) whose tag word holds `x` is overwritten
/// during a mark — by `null` (a CAS on a cell that never held a primitive) or by a primitive
/// once its variant is fixed (a boxed value is replaced through `publish`). Returns whether `x`
/// survived the cycle.
fn run_type_param_overwrite(barrier_on: bool, claimed: bool) -> bool {
    let heap = Heap::default();
    heap.set_mode(GcMode::StwMarkSweep);
    let _bound = Bound::to(&heap);
    let _ambient = crate::gc::ambient::HeapGuard::enter(&heap);
    crate::gc::satb::set_disabled_for_test(!barrier_on);

    let td = crate::object::value::tparam_cell::tparam_cell_tests::tparam_td(1);
    let holder = heap.alloc_object(td, vec![], NativeData::None);
    let x = heap.alloc_object(dummy_type_desc("X"), vec![], NativeData::None);
    let Value::Object(holder_gc) = &holder else { panic!() };
    if claimed {
        holder_gc.borrow().set_field_value(1, &Value::I64(1)); // fix the variant: `int`
    }
    holder_gc.borrow().set_field_value(1, &x); // direct tag word, or a box when claimed
    let _root = heap.pin_root(holder.clone());
    let weak_x = heap.make_weak(&x).expect("object");

    heap.open_major_cycle();
    heap.snapshot_roots_into_mark_queue();
    let held = x;
    let next = if claimed { Value::I64(2) } else { Value::Null };
    holder_gc.borrow().set_field_value(1, &next);
    heap.drain_mark_queue();
    heap.close_major_marking();
    heap.sweep_phase();

    let alive = is_alive(&heap, &weak_x);
    std::mem::forget(held);
    alive
}

#[test]
fn satb_records_an_overwritten_type_parameter_cell() {
    assert!(run_type_param_overwrite(true, false), "reference in the tag word, overwritten by null");
    assert!(run_type_param_overwrite(true, true), "box in the tag word, overwritten by the fixed variant");
}

/// Negative control for the pair above.
#[test]
fn without_satb_an_overwritten_type_parameter_cell_loses_its_referent() {
    assert!(!run_type_param_overwrite(false, false));
    assert!(!run_type_param_overwrite(false, true));
}

/// Array elements go through `ArrayObject::set_boxed`.
#[test]
fn satb_records_an_overwritten_array_element() {
    let heap = Heap::default();
    heap.set_mode(GcMode::StwMarkSweep);
    let _bound = Bound::to(&heap);

    let x = heap.alloc_object(dummy_type_desc("X"), vec![], NativeData::None);
    let arr = heap.alloc_array(vec![x.clone()]);
    let _root = heap.pin_root(arr.clone());
    let weak_x = heap.make_weak(&x).expect("object");

    heap.open_major_cycle();
    heap.snapshot_roots_into_mark_queue();
    let held = x;
    let Value::Array(arr_gc) = &arr else { panic!() };
    arr_gc.borrow().set_boxed(0, Value::Null);
    heap.drain_mark_queue();
    heap.close_major_marking();
    heap.sweep_phase();

    assert!(is_alive(&heap, &weak_x));
    std::mem::forget(held);
}

/// Outside a mark the barrier records nothing — the fast path, and no stray queue entries.
#[test]
fn satb_records_nothing_outside_a_mark() {
    let heap = Heap::default();
    heap.set_mode(GcMode::StwMarkSweep);
    let _bound = Bound::to(&heap);

    let holder = heap.alloc_object(dummy_type_desc("Holder"), vec![Value::Null], NativeData::None);
    let x = heap.alloc_object(dummy_type_desc("X"), vec![], NativeData::None);
    let Value::Object(holder_gc) = &holder else { panic!() };
    holder_gc.borrow().set_field_value(0, &x);
    holder_gc.borrow().set_field_value(0, &Value::Null);
    heap.retire_thread_tlab();
    assert!(heap.satb_queue.lock().is_empty());
}

/// A record belongs to the heap the writing thread is bound to: another heap marking at the same
/// time must not receive it (it would grey a foreign object with its own epoch).
#[test]
fn satb_records_stay_with_the_writing_threads_heap() {
    let mine = Heap::default();
    let other = Heap::default();
    let _bound = Bound::to(&mine);

    let holder = mine.alloc_object(dummy_type_desc("Holder"), vec![Value::Null], NativeData::None);
    let x = mine.alloc_object(dummy_type_desc("X"), vec![], NativeData::None);
    let Value::Object(holder_gc) = &holder else { panic!() };
    holder_gc.borrow().set_field_value(0, &x);

    other.open_major_cycle(); // only the other heap is marking
    holder_gc.borrow().set_field_value(0, &Value::Null);
    other.retire_thread_tlab();
    mine.retire_thread_tlab();
    assert!(other.satb_queue.lock().is_empty(), "the other heap must not receive this thread's record");
    assert!(mine.satb_queue.lock().is_empty(), "this heap is not marking — nothing to record");
    other.close_major_marking();
}

/// A weakly-reachable object handed back to a register during a mark must survive the cycle.
fn run_weak_read(read_during_mark: bool) -> bool {
    let heap = Heap::default();
    heap.set_mode(GcMode::StwMarkSweep);
    let x = heap.alloc_object(dummy_type_desc("X"), vec![], NativeData::None);
    let weak_x = heap.make_weak(&x).expect("object");
    std::mem::forget(x); // only the weak reference remains

    heap.open_major_cycle();
    heap.snapshot_roots_into_mark_queue();
    // A diagnostic identity check alone must not shade the target in the control case.
    assert!(heap.weak_target_address(&weak_x).is_some());
    let revived = if read_during_mark { heap.upgrade_weak(&weak_x) } else { None };
    heap.drain_mark_queue();
    heap.close_major_marking();
    heap.sweep_phase();

    let alive = is_alive(&heap, &weak_x);
    assert_eq!(heap.weak_target_address(&weak_x).is_some(), alive);
    std::mem::forget(revived);
    alive
}

#[test]
fn a_weak_read_during_a_mark_keeps_the_object() {
    assert!(run_weak_read(true));
}

#[test]
fn without_the_weak_read_the_object_is_collected() {
    assert!(!run_weak_read(false), "control: nothing else keeps it alive");
}

/// A minor that runs while a major mark is outstanding treats the SATB records as roots — a young
/// object the barrier recorded must not be swept out from under the marker.
fn run_minor_with_record(recorded: bool) -> bool {
    let heap = Heap::default();
    heap.set_mode(GcMode::GenerationalMarkSweep);
    let young = heap.alloc_object(dummy_type_desc("Young"), vec![], NativeData::None);
    let weak = heap.make_weak(&young).expect("object");
    if recorded {
        heap.satb_queue.lock().push(young.clone());
    }
    std::mem::forget(young);

    heap.run_cycle_collection_minor();
    let alive = is_alive(&heap, &weak);
    heap.satb_queue.lock().clear();
    alive
}

#[test]
fn a_minor_keeps_what_the_satb_barrier_recorded() {
    assert!(run_minor_with_record(true));
}

#[test]
fn a_minor_collects_the_same_object_when_nothing_recorded_it() {
    assert!(!run_minor_with_record(false), "control: the record is what keeps it");
}

/// The recorded value is what the cycle marks: it must carry the cycle's epoch afterwards.
#[test]
fn close_major_marking_marks_recorded_values_with_the_cycle_epoch() {
    let heap = Heap::default();
    heap.set_mode(GcMode::StwMarkSweep);
    let x = heap.alloc_object(dummy_type_desc("X"), vec![], NativeData::None);
    let kind = heap.open_major_cycle();
    heap.satb_queue.lock().push(x.clone());
    heap.close_major_marking();
    let Value::Object(gc) = &x else { panic!() };
    assert!(crate::object::ObjRef::is_marked(gc, kind));
    assert!(crate::gc::satb::heap_is_marking(heap.heap_epoch()).is_none(), "recording stopped");
}

/// `ArrayObject::copy_elems_from` (the `Array.Copy` bulk path) overwrites references in one clone —
/// it must record them like `set_boxed` does. Missed by the first barrier audit; found by the
/// `Z42_GC_SLICE_MS=0.05` stress run of the incremental major as a SIGSEGV in the compiler.
fn run_bulk_copy_over_live_element(barrier_on: bool) -> bool {
    let heap = Heap::default();
    heap.set_mode(GcMode::StwMarkSweep);
    let _bound = Bound::to(&heap);
    crate::gc::satb::set_disabled_for_test(!barrier_on);

    let x = heap.alloc_object(dummy_type_desc("X"), vec![], NativeData::None);
    let dst = heap.alloc_array(vec![x.clone(), Value::Null]);
    let src = heap.alloc_array(vec![Value::Null, Value::Null]);
    let _root = heap.pin_root(dst.clone());
    let _src_root = heap.pin_root(src.clone());
    let weak_x = heap.make_weak(&x).expect("object");

    heap.open_major_cycle();
    heap.snapshot_roots_into_mark_queue();
    let held = x;
    let (Value::Array(dst_gc), Value::Array(src_gc)) = (&dst, &src) else { panic!() };
    dst_gc.borrow().copy_elems_from(&src_gc.borrow(), 0, 0, 2);
    heap.drain_mark_queue();
    heap.close_major_marking();
    heap.sweep_phase();

    let alive = is_alive(&heap, &weak_x);
    std::mem::forget(held);
    alive
}

#[test]
fn satb_records_references_overwritten_by_a_bulk_array_copy() {
    assert!(run_bulk_copy_over_live_element(true));
}

#[test]
fn without_satb_a_bulk_array_copy_loses_the_overwritten_reference() {
    assert!(!run_bulk_copy_over_live_element(false), "control");
}

/// The same for a value-struct array (`StructBytes`): a bulk copy overwrites the destination
/// elements' **reference leaves**, which must be recorded — between two arrays (`copy_elems_from`)
/// and within one (`copy_elems_within`, the overlapping `Array.Copy`).
fn run_struct_copy_over_live_leaf(barrier_on: bool, within: bool) -> bool {
    use crate::object::{ArrayObject, ElemType, StructTypeLayout, STRUCT_REF_GCREF};
    let heap = Heap::default();
    heap.set_mode(GcMode::StwMarkSweep);
    let _bound = Bound::to(&heap);
    crate::gc::satb::set_disabled_for_test(!barrier_on);

    // struct S { int N; object O; } — one reference leaf at byte offset 8.
    let layout = std::sync::Arc::new(StructTypeLayout { union_layout: None, embedded_unions: Box::new([]), float_field_ranges: Default::default(),
        size: 16, ref_offsets: Box::new([8]), ref_kinds: Box::new([STRUCT_REF_GCREF]), fields: Box::new([]),
    });
    let new_arr = |len| ArrayObject::alloc_struct(&heap, ElemType::intern("Demo.S"), len, layout.clone());
    let x = heap.alloc_object(dummy_type_desc("X"), vec![], NativeData::None);
    let dst = new_arr(2);
    let src = new_arr(2);
    let (Value::Array(dst_gc), Value::Array(src_gc)) = (&dst, &src) else { panic!() };
    dst_gc.borrow().write_struct_elem(0, &[0u8; 16], &[x], &mut |_| {}).unwrap();   // dst[0].O = x
    let _root = heap.pin_root(dst.clone());
    let _src_root = heap.pin_root(src.clone());
    let weak_x = heap.make_weak(&x).expect("object");

    heap.open_major_cycle();
    heap.snapshot_roots_into_mark_queue();
    let held = x;
    if within {
        dst_gc.borrow().copy_elems_within(1, 0, 1);   // dst[0] = dst[1] (O = null)
    } else {
        dst_gc.borrow().copy_elems_from(&src_gc.borrow(), 0, 0, 2);
    }
    heap.drain_mark_queue();
    heap.close_major_marking();
    heap.sweep_phase();

    let alive = is_alive(&heap, &weak_x);
    std::mem::forget(held);
    alive
}

#[test]
fn satb_records_reference_leaves_overwritten_by_a_struct_array_copy() {
    assert!(run_struct_copy_over_live_leaf(true, false));
    assert!(run_struct_copy_over_live_leaf(true, true));
}

#[test]
fn without_satb_a_struct_array_copy_loses_the_overwritten_leaf() {
    assert!(!run_struct_copy_over_live_leaf(false, false), "control");
    assert!(!run_struct_copy_over_live_leaf(false, true), "control");
}

// ── add-incremental-major-gc M2b: the slice scheduler ─────────────────────────────────────────────
//
// Slices are driven by hand with a **work-unit** budget (`run_major_slice_for_test(units)`: one unit
// per traced value, `CHUNK_SIZE` per swept chunk), so every interleaving below is deterministic.
// `u64::MAX` units = run the cycle to completion in one slice.

const WHOLE: u64 = u64::MAX;

fn generational_heap() -> Heap {
    let heap = Heap::default();
    heap.set_mode(GcMode::GenerationalMarkSweep);
    // No inline auto-collections in the middle of a hand-driven interleaving.
    heap.set_nursery_bytes_for_test(1 << 40);
    heap
}

fn obj(heap: &Heap, name: &str) -> Value {
    heap.alloc_object(dummy_type_desc(name), vec![Value::Null], NativeData::None)
}

fn raw_alive(heap: &Heap, weak: &crate::gc::WeakRef) -> bool {
    match &weak.inner {
        // Object model R6 / R9: a weak reference is upgraded by the heap (chunk epoch).
        crate::gc::types::WeakRefInner::Object(w) => heap.upgrade_weak_object(w).is_some(),
        crate::gc::types::WeakRefInner::Array(w) => heap.upgrade_weak_array(w).is_some(),
    }
}

#[test]
fn an_incremental_cycle_spans_several_slices_and_collects_garbage() {
    let heap = generational_heap();
    // A rooted chain of 50 and 600 unreachable objects.
    let head = obj(&heap, "Node");
    let _root = heap.pin_root(head.clone());
    let mut tail = head.clone();
    let mut chain = Vec::new();
    for _ in 0..50 {
        let next = obj(&heap, "Node");
        let Value::Object(t) = &tail else { panic!() };
        t.borrow().set_field_value(0, &next);
        chain.push(heap.make_weak(&next).unwrap());
        tail = next;
    }
    // A slice is charged per chunk swept, so the garbage spans several 64 KB chunks.
    let garbage: Vec<_> = (0..8_000).map(|_| heap.make_weak(&obj(&heap, "G")).unwrap()).collect();

    let mut slices = 1;
    while !heap.run_major_slice_for_test(16) {
        slices += 1;
        assert!(heap.major_cycle_active());
    }
    assert!(slices > 4, "a 16-unit budget must split this cycle (took {slices} slices)");
    assert!(!heap.major_cycle_active());
    assert!(chain.iter().all(|w| heap.upgrade_weak(w).is_some()), "the rooted chain survives");
    assert!(garbage.iter().all(|w| !raw_alive(&heap, w)), "everything unreachable is reclaimed");
    #[cfg(debug_assertions)]
    heap.debug_validate_invariants();
}

#[test]
fn incremental_mark_slices_keep_pending_queue_storage() {
    let heap = generational_heap();
    let leaves = (0..256).map(|_| obj(&heap, "Leaf")).collect();
    heap.pin_root(heap.alloc_array(leaves));

    assert!(!heap.run_major_slice_for_test(1));
    let first_buffer = {
        let queue = heap.mark_queue_for_test_mut();
        assert_eq!(queue.len(), 256);
        queue.as_ptr()
    };

    assert!(!heap.run_major_slice_for_test(1));
    {
        let queue = heap.mark_queue_for_test_mut();
        assert_eq!(queue.len(), 255);
        assert_eq!(queue.as_ptr(), first_buffer);
    }
    assert!(heap.finish_major_cycle_for_test());
}

#[test]
fn last_grey_value_releases_oversized_storage_without_closing_satb() {
    let heap = generational_heap();
    let _bound = Bound::to(&heap);
    let holder = obj(&heap, "Holder");
    let target = obj(&heap, "Target");
    let weak = heap.make_weak(&target).unwrap();
    let Value::Object(owner) = holder else { panic!() };
    owner.borrow().set_field_value(0, &target);
    heap.pin_root(heap.alloc_array(vec![holder]));

    // Simulate the capacity left by a wide graph with one grey object remaining.
    heap.mark_queue_for_test_mut().reserve(32_768);
    assert!(!heap.run_major_slice_for_test(1));
    let (pending, bytes) = heap.worklist_usage()[1].unwrap();
    assert_eq!(pending, 1);
    assert!(bytes > 256 * 1024);
    owner.borrow().set_field_value(0, &Value::Null);
    assert!(!heap.run_major_slice_for_test(1));
    assert_eq!(heap.worklist_usage()[1], Some((0, 0)));
    assert!(heap.major_cycle_marking_for_test());
    assert!(heap.finish_major_cycle_for_test());
    assert!(is_alive(&heap, &weak), "the pending SATB record must still be traced");
}

#[test]
#[ignore = "measure grey storage held between slices with --ignored --nocapture"]
fn vm_cost_empty_mark_queue() {
    for width in [256, 16_384, 32_768, 65_536] {
        let heap = generational_heap();
        let td = dummy_type_desc("Leaf");
        let leaves = (0..width).map(|_| heap.alloc_object(td.clone(), vec![], NativeData::None)).collect();
        heap.pin_root(heap.alloc_array(leaves));
        assert!(!heap.run_major_slice_for_test(1));
        assert_eq!(heap.worklist_usage()[1].unwrap().0, width);
        assert!(!heap.run_major_slice_for_test(width as u64));
        let (len, bytes) = heap.worklist_usage()[1].unwrap();
        assert_eq!(len, 0);
        println!("width={width} retained_bytes={bytes}");
        assert!(heap.finish_major_cycle_for_test());
    }
}

/// Root → holder → x. The first slice traces only the root (holder is grey, unscanned); between
/// slices the mutator moves `x` out of holder into a register and clears the field.
fn run_satb_across_slices(barrier_on: bool) -> bool {
    let heap = generational_heap();
    let _bound = Bound::to(&heap);
    crate::gc::satb::set_disabled_for_test(!barrier_on);
    let root = obj(&heap, "Root");
    let holder = obj(&heap, "Holder");
    let x = obj(&heap, "X");
    let (Value::Object(root_gc), Value::Object(holder_gc)) = (&root, &holder) else { panic!() };
    root_gc.borrow().set_field_value(0, &holder);
    holder_gc.borrow().set_field_value(0, &x);
    let _pin = heap.pin_root(root.clone());
    let weak_x = heap.make_weak(&x).unwrap();

    assert!(!heap.run_major_slice_for_test(1), "one unit: root traced, holder still grey");
    let held = x;
    holder_gc.borrow().set_field_value(0, &Value::Null);
    drop(holder);
    while !heap.run_major_slice_for_test(1) {}
    let alive = raw_alive(&heap, &weak_x);
    std::mem::forget(held);
    alive
}

#[test]
fn satb_keeps_an_object_moved_into_a_register_between_real_slices() {
    assert!(run_satb_across_slices(true));
}

#[test]
fn without_satb_the_same_slice_interleaving_loses_the_object() {
    assert!(!run_satb_across_slices(false), "control: the test must be able to lose it");
}

#[test]
fn objects_born_while_marking_or_sweeping_survive_their_cycle() {
    let heap = generational_heap();
    let keep = obj(&heap, "Keep");
    let _pin = heap.pin_root(keep);
    for _ in 0..12_000 {
        obj(&heap, "G"); // enough garbage for a sweep that spans slices (chunks are charged each)
    }
    assert!(!heap.run_major_slice_for_test(1));
    assert!(heap.major_cycle_marking_for_test());
    let born_marking = heap.make_weak(&obj(&heap, "BornMarking")).unwrap();

    assert!(!heap.run_major_slice_for_test(300), "marking completes, the sweep does not");
    assert!(heap.major_cycle_sweeping_for_test());
    let born_sweeping = heap.make_weak(&obj(&heap, "BornSweeping")).unwrap();

    while !heap.run_major_slice_for_test(300) {}
    assert!(raw_alive(&heap, &born_marking) && raw_alive(&heap, &born_sweeping), "allocate-black covers the whole cycle");

    // One cycle of retention, not forever: the next cycle sees them white.
    assert!(heap.run_major_slice_for_test(WHOLE));
    assert!(!raw_alive(&heap, &born_marking) && !raw_alive(&heap, &born_sweeping));
}

#[test]
fn a_doomed_object_is_not_handed_out_while_the_sweep_has_not_reached_it() {
    let heap = generational_heap();
    let keep = obj(&heap, "Keep");
    let _pin = heap.pin_root(keep);
    let garbage: Vec<_> = (0..12_000).map(|_| heap.make_weak(&obj(&heap, "G")).unwrap()).collect();

    assert!(!heap.run_major_slice_for_test(300));
    assert!(heap.major_cycle_sweeping_for_test());
    let unswept = garbage.iter().filter(|w| raw_alive(&heap, w)).count();
    assert!(unswept > 0, "the budget must leave some garbage unswept for this test to mean anything");
    assert!(garbage.iter().all(|w| heap.upgrade_weak(w).is_none()), "weak reads refuse doomed objects");
    let mut listed = 0;
    heap.iterate_live_objects(&mut |_| listed += 1);
    assert_eq!(listed, 1, "heap iteration lists only the live object");

    assert!(heap.finish_major_cycle_for_test());
    assert!(garbage.iter().all(|w| !raw_alive(&heap, w)));
}

/// Root → holder → young `y`. Between slices the mutator cuts the edge (the barrier records `y`)
/// and a minor runs before the marker gets to it.
fn run_minor_between_slices(barrier_on: bool) -> bool {
    let heap = generational_heap();
    let _bound = Bound::to(&heap);
    crate::gc::satb::set_disabled_for_test(!barrier_on);
    let root = obj(&heap, "Root");
    let holder = obj(&heap, "Holder");
    let y = obj(&heap, "Young");
    let (Value::Object(root_gc), Value::Object(holder_gc)) = (&root, &holder) else { panic!() };
    root_gc.borrow().set_field_value(0, &holder);
    holder_gc.borrow().set_field_value(0, &y);
    let _pin = heap.pin_root(root.clone());
    let weak_y = heap.make_weak(&y).unwrap();

    assert!(!heap.run_major_slice_for_test(1));
    let held = y;
    holder_gc.borrow().set_field_value(0, &Value::Null);
    heap.run_cycle_collection_minor();
    let after_minor = raw_alive(&heap, &weak_y);
    while !heap.run_major_slice_for_test(1) {}
    let alive = after_minor && raw_alive(&heap, &weak_y);
    std::mem::forget(held);
    alive
}

#[test]
fn a_minor_between_slices_keeps_what_the_barrier_recorded() {
    assert!(run_minor_between_slices(true));
}

#[test]
fn without_satb_a_minor_between_slices_reclaims_it() {
    assert!(!run_minor_between_slices(false), "control");
}

/// Regression for `Region::sweep_chunks(delist_young = true)`: the incremental sweep has no aging
/// pass after it, so a dead entry left in `young_list` gets listed a second time once its slot is
/// reused — and the next minor keeps the new object on the first visit, then reclaims it on the
/// second.
#[test]
fn slots_freed_by_an_incremental_sweep_are_safe_to_reuse_before_the_next_minor() {
    let heap = generational_heap();
    for _ in 0..300 {
        obj(&heap, "YoungGarbage");
    }
    assert!(heap.run_major_slice_for_test(WHOLE));
    let reused: Vec<Value> = (0..300).map(|_| obj(&heap, "Reused")).collect();
    let pins: Vec<_> = reused.iter().map(|v| heap.pin_root(v.clone())).collect();
    let weaks: Vec<_> = reused.iter().map(|v| heap.make_weak(v).unwrap()).collect();
    #[cfg(debug_assertions)]
    heap.debug_validate_invariants();
    heap.run_cycle_collection_minor();
    assert!(weaks.iter().all(|w| raw_alive(&heap, w)), "a pinned object in a reused slot must survive the minor");
    #[cfg(debug_assertions)]
    heap.debug_validate_invariants();
    drop(pins);
}

#[test]
fn an_explicit_collection_finishes_the_open_cycle() {
    let heap = generational_heap();
    // More than one chunk of garbage, so a one-unit slice cannot finish the sweep.
    let garbage: Vec<_> = (0..3_000).map(|_| heap.make_weak(&obj(&heap, "G")).unwrap()).collect();
    assert!(!heap.run_major_slice_for_test(1));
    assert!(heap.finish_major_cycle_for_test());
    assert!(!heap.major_cycle_active());
    assert!(garbage.iter().all(|w| !raw_alive(&heap, w)));
}

#[test]
fn the_pause_does_what_the_policy_asked_for() {
    use super::super::incremental::GenWork;
    use std::sync::atomic::Ordering::Relaxed;
    let heap = generational_heap();
    let s = &heap.incremental;
    // No cycle open.
    assert_eq!(heap.choose_generational_work(false), GenWork::Minor);
    assert_eq!(heap.choose_generational_work(true), GenWork::Slice, "a major trip opens a cycle");
    s.pending_minor.store(true, Relaxed);
    assert_eq!(heap.choose_generational_work(true), GenWork::Minor,
        "opening a cycle never displaces a requested minor (minors do the aging)");
    assert_eq!(heap.choose_generational_work(false), GenWork::Slice, "the deferred cycle opens next");
    s.pending_slice.store(true, Relaxed);
    assert_eq!(heap.choose_generational_work(false), GenWork::Minor,
        "a slice request with no cycle open is stale and opens nothing");
    // A cycle open (more than one chunk to sweep, so a one-unit slice leaves it open).
    for _ in 0..3_000 { obj(&heap, "G"); }
    assert!(!heap.run_major_slice_for_test(1));
    s.pending_minor.store(true, Relaxed);
    assert_eq!(heap.choose_generational_work(false), GenWork::Minor);
    s.pending_slice.store(true, Relaxed);
    assert_eq!(heap.choose_generational_work(false), GenWork::Slice);
    assert_eq!(heap.choose_generational_work(true), GenWork::Slice, "escalation while open = keep slicing");
    assert_eq!(heap.choose_generational_work(false), GenWork::Finish, "nothing asked for = GC.Collect()");
    s.pending_minor.store(true, Relaxed);
    s.pending_finish.store(true, Relaxed);
    assert_eq!(heap.choose_generational_work(false), GenWork::Finish, "soft cap beats everything");
    heap.finish_major_cycle_for_test();
}

/// Random writes, register moves, minors and tiny slices, interleaved for several cycles. Every
/// object reachable from the roots at the end must still be dereferenceable (a dangling handle
/// panics in `ArrRef::borrow`), and the heap invariants must hold.
#[test]
fn incremental_cycles_interleaved_with_writes_and_minors_keep_the_graph_intact() {
    const SLOTS: usize = 48;
    let heap = generational_heap();
    let _bound = Bound::to(&heap);
    let roots = heap.alloc_array(vec![Value::Null; SLOTS]);
    let _roots_pin = heap.pin_root(roots.clone());
    let Value::Array(roots_gc) = &roots else { panic!() };
    let mut registers: Vec<(Value, crate::gc::RootHandle)> = Vec::new();
    let mut rng = 0x9E37_79B9_7F4A_7C15u64;
    let mut next = || { rng ^= rng << 13; rng ^= rng >> 7; rng ^= rng << 17; rng };
    let (mut cycles, mut minors) = (0, 0);

    for _ in 0..6000 {
        let r = next();
        let slot = (r >> 8) as usize % SLOTS;
        let pick = roots_gc.borrow().get_boxed((r >> 20) as usize % SLOTS);
        match r % 16 {
            0..=5 => {
                let o = heap.alloc_object(dummy_type_desc("N"), vec![pick.clone(), Value::Null], NativeData::None);
                roots_gc.borrow().set_boxed(slot, o.clone());
                heap.write_barrier_array_elem(&roots, slot, &o);
            }
            6..=8 => {
                if let Value::Object(target) = roots_gc.borrow().get_boxed(slot) {
                    let field = (r >> 32) as usize % 2;
                    target.borrow().set_field_value(field, &pick);
                    if pick.is_heap_ref() {
                        heap.write_barrier_field(&Value::Object(target.clone()), field, &pick);
                    }
                }
            }
            9 => {
                // Load a field into a register and clear the field (the SATB case).
                if let Value::Object(target) = roots_gc.borrow().get_boxed(slot) {
                    let v = target.borrow().field_value(0);
                    if v.is_heap_ref() {
                        registers.push((v.clone(), heap.pin_root(v)));
                    }
                    target.borrow().set_field_value(0, &Value::Null);
                }
            }
            10 => {
                if !registers.is_empty() {
                    let (_, h) = registers.swap_remove((r >> 40) as usize % registers.len());
                    heap.unpin_root(h);
                }
            }
            11..=13 => {
                if heap.run_major_slice_for_test(1 + (r >> 48) % 40) {
                    cycles += 1;
                }
            }
            _ => {
                heap.run_cycle_collection_minor();
                minors += 1;
            }
        }
    }
    heap.finish_major_cycle_for_test();
    #[cfg(debug_assertions)]
    heap.debug_validate_invariants();
    assert!(cycles >= 3 && minors >= 50, "the interleaving must actually happen ({cycles} cycles, {minors} minors)");

    let mut stack: Vec<Value> = roots_gc.borrow().iter_boxed().collect();
    stack.extend(registers.iter().map(|(v, _)| v.clone()));
    let mut seen = std::collections::HashSet::new();
    while let Some(v) = stack.pop() {
        let Value::Object(gc) = &v else { continue };
        if !seen.insert(crate::object::ObjRef::as_ptr(gc) as usize) {
            continue;
        }
        v.visit_gc_children(None, &mut |c| stack.push(c.clone()));
    }
    assert!(!seen.is_empty());
    // One more whole cycle over the surviving graph, validated again.
    assert!(heap.run_major_slice_for_test(WHOLE));
    #[cfg(debug_assertions)]
    heap.debug_validate_invariants();
}

/// The doomed-owner hazard in a minor's remembered-set seeding. A remembered old object `d` points
/// at a young `y`; both become garbage. The incremental sweep reaches `y`'s chunk first and reclaims it,
/// the slot is reused, and a minor runs before the sweep reaches `d`. Tracing `d` from the set
/// would follow a dangling edge into the new object.
#[test]
fn a_minor_during_the_sweep_does_not_trace_through_a_doomed_remembered_owner() {
    let heap = generational_heap();
    let chunk_of = |v: &Value| {
        let Value::Object(o) = v else { panic!() };
        heap.region_var_for_test().lock().chunk_of(o.var_ref().addr())
    };
    // Chunk 0: garbage fillers plus a few survivors (so the chunk is not pooled and its free
    // slots are reused in place). Fill it exactly: the first object that lands past it is `d`.
    let mut fillers: Vec<Value> = Vec::new();
    let d = loop {
        let v = obj(&heap, "Filler");
        if chunk_of(&v) != chunk_of(fillers.first().unwrap_or(&v)) { break v; }
        fillers.push(v);
    };
    let keepers: Vec<_> = fillers.split_off(fillers.len() - 6).into_iter().map(|v| heap.pin_root(v)).collect();
    drop(fillers);
    // Chunk 1: `d`, made old by three minors.
    let d_pin = heap.pin_root(d.clone());
    for _ in 0..3 {
        heap.run_cycle_collection_minor();
    }
    assert!(Heap::gen_age_of(&d) >= heap.promotion_age(), "d must be old");
    // `y` reuses a filler slot in chunk 0; `d.f0 = y` remembers d.
    let y = obj(&heap, "Young");
    assert!(chunk_of(&y) < chunk_of(&d), "test setup: the sweep must reach y's chunk first");
    let Value::Object(d_gc) = &d else { panic!() };
    d_gc.borrow().set_field_value(0, &y);
    heap.write_barrier_field(&d, 0, &y);
    drop(y);
    heap.unpin_root(d_pin);
    std::mem::forget(d);

    // Mark the 6 keepers, then sweep exactly chunk 0 (y reclaimed; d doomed, unswept): a chunk
    // costs 64 units, so the budget runs out right after the first one.
    assert!(!heap.run_major_slice_for_test(64));
    assert!(heap.major_cycle_sweeping_for_test());
    // Refill chunk 0's free slots — one of them is y's.
    let refill: Vec<_> = (0..256).map(|_| heap.pin_root(obj(&heap, "Refill"))).collect();
    heap.run_cycle_collection_minor();
    assert!(heap.finish_major_cycle_for_test());
    #[cfg(debug_assertions)]
    heap.debug_validate_invariants();
    drop((keepers, refill));
}

/// **P1-7**: the young generation belongs to the minor. A young object the open cycle has marked
/// but that nothing a minor can see refers to — roots, dirty cards, the grey queue, SATB records —
/// is reclaimed by a minor inside the cycle, exactly as if it were unmarked. The test holds `x`
/// only in a Rust local, which no root set covers: the runtime has no such place (a mutator's
/// registers are minor roots), which is why the epoch need not keep it.
fn run_minor_inside_cycle(mark_it: bool) -> bool {
    let heap = generational_heap();
    let _bound = Bound::to(&heap);
    let root = obj(&heap, "Root");
    let _pin = heap.pin_root(root.clone());

    // A young object the cycle marks, reachable from nothing a minor would find.
    let x = obj(&heap, "X");
    let weak_x = heap.make_weak(&x).expect("object");
    assert!(!heap.run_major_slice_for_test(1), "cycle open");
    if mark_it {
        assert!(heap.mark_if_unmarked_for_test(&x), "the marker takes it for this cycle");
    }
    let held = x;
    heap.run_cycle_collection_minor();

    let alive = raw_alive(&heap, &weak_x);
    std::mem::forget(held);
    heap.finish_major_cycle_for_test();
    alive
}

/// **trim-minor-cycle-roots **: seeding the grey queue into a minor carries the grey
/// entry's **untraced children**, not just the entry. A grey entry is *marked and not yet
/// traced*, so a child reachable only through it is still white, and a minor would take it.
///
/// The grey state is the natural one, not a faked queue: a budget-1 slice snapshots the pinned
/// root and traces exactly one entry, leaving `g` marked-but-untraced and `c` white. The mutator
/// then cuts the only edge a minor could find `g` by, with SATB off so the cut records nothing —
/// the grey queue is the sole claim under test. `seeded = false` removes *just* `g` from the
/// queue and changes nothing else, which is what makes this a control rather than a coincidence.
fn run_grey_subtree(seeded: bool) -> bool {
    let heap = generational_heap();
    let _bound = Bound::to(&heap);
    let root = obj(&heap, "Root");
    let g = obj(&heap, "Grey");
    let c = obj(&heap, "Child");
    let (Value::Object(root_gc), Value::Object(g_gc)) = (&root, &g) else { panic!() };
    root_gc.borrow().set_field_value(0, &g);
    g_gc.borrow().set_field_value(0, &c);
    let _pin = heap.pin_root(root.clone());
    let weak_c = heap.make_weak(&c).expect("object");
    drop(c);

    assert!(!heap.run_major_slice_for_test(1), "cycle open");
    let is_g = |v: &Value| matches!(v, Value::Object(o) if crate::object::ObjRef::ptr_eq(o, g_gc));
    assert!(heap.mark_queue_for_test().iter().any(is_g),
        "g must be grey after a budget-1 slice");
    if !seeded {
        heap.mark_queue_for_test_mut().retain(|v| !is_g(v));
    }

    crate::gc::satb::set_disabled_for_test(true);
    root_gc.borrow().set_field_value(0, &Value::Null);
    heap.run_cycle_collection_minor();
    let alive = raw_alive(&heap, &weak_c);
    std::mem::forget(g);
    heap.finish_major_cycle_for_test();
    alive
}

#[test]
fn a_young_grey_entry_is_seeded_so_its_untraced_child_survives() {
    assert!(run_grey_subtree(true));
}

#[test]
fn a_child_of_an_unseeded_grey_entry_is_reclaimed() {
    assert!(!run_grey_subtree(false),
        "control: the young half of the rule is what carries the child");
}

/// **trim-minor-cycle-roots **: an **old** grey entry is *not* seeded — its young
/// children are already reachable from the dirty-card set, the same invariant that lets the BFS
/// skip old *children*. `dirty_card` is the control: with the card clean the young child is
/// reclaimed, which is what proves this exercises the card path and not some other root.
///
/// Before this change the old grey entry was a root itself, so the child survived either way —
/// and the card scan re-traced that very entry on every minor (measured: 118 690 old entries
/// re-copied per minor on `13_gc_large_heap --large`, 68% of all grey roots).
///
/// `y` is born **before** the cycle opens on purpose: that makes it a white child behind the grey
/// holder, the shape the rule is about (an object allocated during marking is born black).
fn run_old_grey_entry_child(dirty_card: bool) -> bool {
    let heap = generational_heap();
    let _bound = Bound::to(&heap);
    let root = obj(&heap, "Root");
    let holder = obj(&heap, "OldHolder");
    let (Value::Object(root_gc), Value::Object(holder_gc)) = (&root, &holder) else { panic!() };
    root_gc.borrow().set_field_value(0, &holder);
    let _pin = heap.pin_root(root.clone());
    for _ in 0..4 {
        heap.run_cycle_collection_minor();
    }
    assert!(Heap::gen_age_of(&holder) >= heap.promotion_age(), "holder must be old");

    // The young child, and the old→young edge — with or without the card that records it.
    let y = obj(&heap, "Young");
    let weak_y = heap.make_weak(&y).expect("object");
    holder_gc.borrow().set_field_value(0, &y);
    if dirty_card {
        heap.write_barrier_field(&holder, 0, &y);
    }
    drop(y);

    // A budget-1 slice traces the root and leaves `holder` marked-but-untraced: an old grey
    // entry, with `y` still white behind it.
    assert!(!heap.run_major_slice_for_test(1), "cycle open");
    assert!(heap.mark_queue_for_test().iter()
            .any(|v| matches!(v, Value::Object(o) if crate::object::ObjRef::ptr_eq(o, holder_gc))),
        "holder must be grey after a budget-1 slice");

    crate::gc::satb::set_disabled_for_test(true);
    root_gc.borrow().set_field_value(0, &Value::Null);
    heap.run_cycle_collection_minor();
    let alive = raw_alive(&heap, &weak_y);
    if !alive {
        // The control manufactured a state the card invariant rules out — an old→young edge with
        // no card — so the edge is now dangling. Cut it before letting the marker trace `holder`,
        // or the cycle finishes by dereferencing it. That panic *is* the finding, but a control
        // should report it, not crash on it.
        holder_gc.borrow().set_field_value(0, &Value::Null);
    }
    std::mem::forget(holder);
    heap.finish_major_cycle_for_test();
    alive
}

#[test]
fn an_old_grey_entrys_young_child_survives_on_its_card() {
    assert!(run_old_grey_entry_child(true));
}

#[test]
fn without_the_card_an_old_grey_entry_no_longer_carries_its_child() {
    assert!(!run_old_grey_entry_child(false),
        "control: with old grey entries dropped, the card is what carries the child");
}

#[test]
fn a_minor_inside_a_cycle_reclaims_what_it_cannot_reach_even_if_the_marker_marked_it() {
    assert!(!run_minor_inside_cycle(true), "the cycle's mark must not keep a young entry");
}

#[test]
fn a_minor_inside_a_cycle_reclaims_what_the_marker_never_marked() {
    assert!(!run_minor_inside_cycle(false));
}

/// **P1-7**: an object born **dead** during an open cycle is reclaimed by the next minor inside
/// that cycle. It is born black (allocate-black), but the epoch only labels it "born during the
/// cycle" for the major sweep; the minor judges young entries by its own reachability alone.
///
/// The old rule kept every in-cycle newborn through every in-cycle minor; the minors reclaimed
/// nothing, were judged futile, and their backoff climbed to ×64 on `13_gc_large_heap`.
///
/// One unreferenced newborn per region (object, array, string), plus a rooted control born in the
/// same cycle that must survive and age as usual.
#[test]
fn a_minor_inside_a_cycle_reclaims_what_was_born_dead_in_it() {
    let heap = generational_heap();
    let _bound = Bound::to(&heap);
    let root = obj(&heap, "Root");
    let _pin = heap.pin_root(root.clone());
    assert!(!heap.run_major_slice_for_test(1), "cycle open");

    // Born black, referenced by nothing a minor can see.
    let x = obj(&heap, "X");
    let arr = heap.alloc_array(vec![Value::I64(0); 4]);
    let s = heap.alloc_str("born dead in the cycle");
    let (weak_x, weak_arr) = (heap.make_weak(&x).unwrap(), heap.make_weak(&arr).unwrap());
    let kind = heap.major_mark_for_test();
    assert!(Heap::is_marked_value(&x, kind) && s.is_marked(kind), "born black");
    // The control: born in the same cycle, but rooted — a minor finds it on its own.
    let kept = obj(&heap, "Kept");
    let _kept_pin = heap.pin_root(kept.clone());

    heap.run_cycle_collection_minor();
    assert!(heap.major_cycle_active(), "still inside the cycle");
    assert!(!raw_alive(&heap, &weak_x), "an in-cycle newborn object nothing refers to is reclaimed");
    assert!(!raw_alive(&heap, &weak_arr), "an in-cycle newborn array nothing refers to is reclaimed");
    assert!(!s.var_ref().is_live(), "an in-cycle newborn var block nothing refers to is reclaimed");
    assert_eq!(Heap::gen_age_of(&kept), 1, "control: the rooted newborn survives and ages");

    for _ in 1..heap.promotion_age() {
        heap.run_cycle_collection_minor();
    }
    assert!(Heap::gen_age_of(&kept) >= heap.promotion_age(),
        "control: a minor-reachable newborn is promoted as usual");
    std::mem::forget((x, arr));
    heap.finish_major_cycle_for_test();
}

/// Clear nine distinct references before the grey array is scanned.
fn run_bulk_reference_clear(barrier_on: bool, ref_offsets: &[u32]) -> usize {
    use crate::object::{ArrayObject, ElemType, StructTypeLayout, STRUCT_REF_GCREF};
    use std::sync::Arc;

    let heap = Heap::default();
    heap.set_mode(GcMode::StwMarkSweep);
    let _bound = Bound::to(&heap);
    crate::gc::satb::set_disabled_for_test(!barrier_on);
    let target = dummy_type_desc("BulkTarget");
    let objects: Vec<_> = (0..9)
        .map(|_| heap.alloc_object(target.clone(), vec![], NativeData::None))
        .collect();
    let weak: Vec<_> = objects.iter().map(|object| heap.make_weak(object).unwrap()).collect();
    let (holder, length) = if let Some(&last) = ref_offsets.last() {
        let size = last as usize + 8;
        let layout = Arc::new(StructTypeLayout {
            size,
            ref_offsets: ref_offsets.into(),
            ref_kinds: vec![STRUCT_REF_GCREF; ref_offsets.len()].into_boxed_slice(),
            ..Default::default()
        });
        let length = objects.len() / ref_offsets.len();
        let holder = ArrayObject::alloc_struct(&heap, ElemType::intern("StructRefs"), length, layout);
        let Value::Array(array) = holder else { panic!("struct array") };
        // Primitive gaps are not tagged reference words, even during marking.
        let bytes = vec![0xa5; size];
        for (index, refs) in objects.chunks_exact(ref_offsets.len()).enumerate() {
            array.borrow().write_struct_elem(index, &bytes, refs, &mut |_| {}).unwrap();
        }
        (holder, length)
    } else {
        (heap.alloc_array_typed("object", objects), 9)
    };
    let Value::Array(array) = holder else { panic!("array allocation") };
    let _root = heap.pin_root(holder);
    heap.open_major_cycle();
    heap.snapshot_roots_into_mark_queue();
    assert!(array.borrow().try_clear_elems(0, length).unwrap());
    heap.drain_mark_queue();
    heap.close_major_marking();
    heap.sweep_phase();
    weak.iter().filter(|reference| is_alive(&heap, reference)).count()
}
#[test]
fn satb_bulk_clear_records_every_overwritten_reference() {
    for offsets in [&[][..], &[0, 8, 16], &[8], &[0, 16, 24], &[16, 0, 32]] {
        assert_eq!(run_bulk_reference_clear(true, offsets), 9, "{offsets:?}");
    }
}
#[test]
fn without_satb_bulk_clear_loses_the_unscanned_referents() {
    for offsets in [&[][..], &[0, 8, 16], &[8], &[0, 16, 24], &[16, 0, 32]] {
        assert_eq!(run_bulk_reference_clear(false, offsets), 0, "{offsets:?}");
    }
}

fn reference_union_clear_plan(size: u32) -> std::sync::Arc<crate::zpkg::ir::UnionLayoutDesc> {
    use crate::zpkg::ir::{UnionLayoutDesc, UnionLayoutEntry, UnionLayoutNode};
    std::sync::Arc::new(UnionLayoutDesc {
        nodes: Box::new([UnionLayoutNode {
            size,
            align: 8,
            tag_bytes: 1,
            reference_count: 1,
            cases: vec![
                Box::new([]) as Box<[UnionLayoutEntry]>,
                Box::new([UnionLayoutEntry { offset: 8, slot: 0, child: None }]),
            ].into_boxed_slice(),
        }]),
    })
}

#[test]
fn clearing_inline_union_elements_preserves_active_references_during_a_major_snapshot() {
    use crate::object::{ArrayObject, ElemType, StructTypeLayout, STRUCT_REF_GCREF};
    use crate::object::value::{ref_word, union_blob};
    use std::sync::Arc;

    let heap = Heap::default();
    heap.set_mode(GcMode::StwMarkSweep);
    let _bound = Bound::to(&heap);
    let layout = Arc::new(StructTypeLayout {
        size: 16,
        ref_offsets: Box::new([8]),
        ref_kinds: Box::new([STRUCT_REF_GCREF]),
        union_layout: Some(reference_union_clear_plan(16)),
        ..Default::default()
    });
    let owner = ArrayObject::alloc_struct(&heap, ElemType::intern("$union.Test"), 2, layout);
    let Value::Array(array) = owner else { panic!("array allocation") };
    let _root = heap.pin_root(owner);
    let active = heap.alloc_object(dummy_type_desc("Active"), vec![], NativeData::None);
    let inactive = heap.alloc_object(dummy_type_desc("Inactive"), vec![], NativeData::None);
    let weak_active = heap.make_weak(&active).unwrap();
    let weak_inactive = heap.make_weak(&inactive).unwrap();

    let mut image = [0; 16];
    image[0] = 1;
    image[8..].copy_from_slice(&ref_word::encode(&active).unwrap().to_le_bytes());
    array.borrow().write_inline_union_encoded(1, &image).unwrap();
    // The scalar branch can have bits identical to a reference at the same offset.
    image[0] = 0;
    image[8..].copy_from_slice(&ref_word::encode(&inactive).unwrap().to_le_bytes());
    array.borrow().write_inline_union_encoded(0, &image).unwrap();

    {
        let array = array.borrow();
        let (cells, _) = array.struct_cells().unwrap();
        assert!(union_blob::clear(&cells, 16, &reference_union_clear_plan(24)).is_err());
        let mut bytes = [0; 16];
        let mut refs = [Value::Null];
        array.read_inline_union(1, &mut bytes, &mut refs).unwrap();
        assert_eq!(bytes[0], 1);
        assert_eq!(refs, [active]);
    }

    heap.open_major_cycle();
    heap.snapshot_roots_into_mark_queue(); // array is queued but its slots have not been traced
    assert!(array.borrow().try_clear_elems(0, 2).unwrap());
    heap.drain_mark_queue();
    heap.close_major_marking();
    heap.sweep_phase();

    assert!(is_alive(&heap, &weak_active));
    assert!(!is_alive(&heap, &weak_inactive));
    for i in 0..2 {
        let mut bytes = [0xff; 16];
        let mut refs = [Value::Bool(true)];
        array.borrow().read_inline_union(i, &mut bytes, &mut refs).unwrap();
        assert_eq!(bytes, [0; 16]);
        assert_eq!(refs, [Value::Null]);
    }

    heap.open_major_cycle();
    heap.snapshot_roots_into_mark_queue();
    heap.drain_mark_queue();
    heap.close_major_marking();
    heap.sweep_phase();
    assert!(!is_alive(&heap, &weak_active));
}

#[test]
fn clearing_structs_with_embedded_unions_records_only_live_reference_slots() {
    use crate::object::{ArrayObject, ElemType, EmbeddedUnion, StructTypeLayout, STRUCT_REF_GCREF};
    use crate::object::value::ref_word;
    use std::sync::Arc;

    let heap = Heap::default();
    heap.set_mode(GcMode::StwMarkSweep);
    let _bound = Bound::to(&heap);
    let layout = Arc::new(StructTypeLayout {
        size: 32,
        ref_offsets: Box::new([24]),
        ref_kinds: Box::new([STRUCT_REF_GCREF]),
        embedded_unions: Box::new([EmbeddedUnion {
            offset: 8, first_ref: 1, plan: reference_union_clear_plan(16),
        }]),
        ..Default::default()
    });
    let owner = ArrayObject::alloc_struct(&heap, ElemType::intern("EmbeddedUnionEntry"), 3, layout);
    let Value::Array(array) = owner else { panic!("struct array") };
    let _root = heap.pin_root(owner);
    let active = obj(&heap, "Active");
    let inactive = obj(&heap, "Inactive");
    let ordinary = obj(&heap, "OrdinaryField");
    let weak_active = heap.make_weak(&active).unwrap();
    let weak_inactive = heap.make_weak(&inactive).unwrap();
    let weak_ordinary = heap.make_weak(&ordinary).unwrap();

    let mut image = [0; 32];
    image[0] = 7;
    array.borrow().write_struct_elem(0, &image, &[], &mut |_| {}).unwrap();
    image[8] = 1;
    array.borrow().write_struct_elem(1, &image, &[ordinary, active], &mut |_| {}).unwrap();
    image[8] = 0;
    image[16..24].copy_from_slice(&ref_word::encode(&inactive).unwrap().to_le_bytes());
    array.borrow().write_struct_elem(2, &image, &[], &mut |_| {}).unwrap();

    heap.open_major_cycle();
    heap.snapshot_roots_into_mark_queue();
    assert!(array.borrow().try_clear_elems(1, 2).unwrap());
    heap.drain_mark_queue();
    heap.close_major_marking();
    heap.sweep_phase();

    assert!(is_alive(&heap, &weak_active));
    assert!(is_alive(&heap, &weak_ordinary));
    assert!(!is_alive(&heap, &weak_inactive));
    assert_eq!(array.borrow().struct_elem(0).unwrap().0[0], 7);
    for i in 1..3 {
        let (bytes, refs) = array.borrow().struct_elem(i).unwrap();
        assert_eq!(bytes, [0; 32]);
        assert_eq!(refs, [Value::Null; 2]);
    }
}

#[test]
fn nested_satb_park_preserves_the_outer_heaps_records() {
    let outer = Heap::default();
    let inner = Heap::default();
    let x = outer.alloc_object(dummy_type_desc("Outer"), vec![], NativeData::None);
    let y = inner.alloc_object(dummy_type_desc("Inner"), vec![], NativeData::None);
    let _outer = Bound::to(&outer);
    outer.open_major_cycle();
    inner.open_major_cycle();
    crate::gc::satb::record_overwrite(&x);
    {
        let _inner = Bound::to(&inner);
        crate::gc::satb::record_overwrite(&y);
        let slot = crate::gc::tlab::ParkedTlabSlot::default();
        inner.park_thread_tlab(&slot);
        inner.retire_parked_tlab(&slot);
    }
    outer.retire_thread_tlab();
    // Inspect the queues before either marker consumes its input.
    assert_eq!(&*inner.satb_queue.lock(), &[y]);
    assert_eq!(&*outer.satb_queue.lock(), &[x]);
    inner.close_major_marking();
    outer.close_major_marking();
}

#[test]
fn nested_satb_retire_drains_all_bindings_of_only_the_requested_heap() {
    let a = Heap::default();
    let b = Heap::default();
    let x = a.alloc_array(vec![]);
    let y = b.alloc_array(vec![]);
    let z = a.alloc_array(vec![]);
    let _outer = Bound::to(&a);
    a.open_major_cycle();
    b.open_major_cycle();
    crate::gc::satb::record_overwrite(&x);
    {
        let _middle = Bound::to(&b);
        crate::gc::satb::record_overwrite(&y);
        {
            let _inner = Bound::to(&a);
            crate::gc::satb::record_overwrite(&z);
            b.retire_thread_tlab();
            a.retire_thread_tlab();
        }
        b.retire_thread_tlab();
    }
    a.retire_thread_tlab();
    assert_eq!(&*b.satb_queue.lock(), &[y]);
    let records = a.satb_queue.lock();
    assert_eq!(records.len(), 2);
    assert!(records.contains(&x) && records.contains(&z));
    drop(records);
    a.close_major_marking();
    b.close_major_marking();
}

#[test]
fn nested_satb_same_heap_publishes_once_and_keeps_weak_read_records() {
    let heap = Heap::default();
    let _outer = Bound::to(&heap);
    let x = heap.alloc_array(vec![]);
    let y = heap.alloc_array(vec![]);
    let z = heap.alloc_array(vec![]);
    heap.open_major_cycle();
    heap.shade_if_marking(&x);
    crate::gc::satb::record_overwrite(&y);
    {
        let _inner = Bound::to(&heap);
        crate::gc::satb::record_overwrite(&z);
        heap.retire_thread_tlab();
    }
    heap.retire_thread_tlab();
    assert_eq!(&*heap.satb_queue.lock(), &[x, y, z]);
    heap.close_major_marking();
}

#[test]
fn nested_satb_peak_records_survive_a_foreign_pause_then_release_storage() {
    let a = Heap::default();
    let b = Heap::default();
    let _outer = Bound::to(&a);
    let x = a.alloc_array(vec![]);
    let weak = a.make_weak(&x).expect("array");
    a.open_major_cycle();
    let count = 32_768;
    for _ in 0..count {
        crate::gc::satb::record_overwrite(&x);
    }
    {
        let _inner = Bound::to(&b);
        b.retire_thread_tlab();
    }
    a.retire_thread_tlab();
    assert!(b.satb_queue.lock().is_empty());
    assert_eq!(a.satb_queue.lock().len(), count);
    a.close_major_marking();
    assert_eq!(a.satb_queue.lock().capacity(), 0);
    a.sweep_phase();
    assert!(is_alive(&a, &weak));
    a.open_major_cycle();
    a.close_major_marking();
    a.sweep_phase();
    assert!(!is_alive(&a, &weak));
}

#[test]
fn nested_satb_host_reentry_uses_the_executing_heap_and_restores_the_caller() {
    use crate::gc::ambient::HeapGuard;
    let a = Heap::default();
    let b = Heap::default();
    let x = a.alloc_array(vec![]);
    let y = b.alloc_array(vec![]);
    let z = a.alloc_array(vec![]);
    let _a = Bound::to(&a);
    let _b = Bound::to(&b);
    a.open_major_cycle();
    b.open_major_cycle();
    {
        let _first = HeapGuard::enter(&a);
        crate::gc::satb::record_overwrite(&x);
        {
            let _callback = HeapGuard::enter(&b);
            crate::gc::satb::record_overwrite(&y);
        }
        crate::gc::satb::record_overwrite(&z);
    }
    b.retire_thread_tlab();
    a.retire_thread_tlab();
    assert_eq!(&*a.satb_queue.lock(), &[x, z]);
    assert_eq!(&*b.satb_queue.lock(), &[y]);
    b.close_major_marking();
    a.close_major_marking();
}

#[test]
fn nested_satb_inactive_last_context_cannot_hide_a_live_snapshot() {
    let a = Heap::default();
    let b = Heap::default();
    let x = a.alloc_array(vec![]);
    let weak = a.make_weak(&x).unwrap();
    let _a = Bound::to(&a);
    let _b = Bound::to(&b);
    a.open_major_cycle();
    {
        let _active = crate::gc::ambient::HeapGuard::enter(&a);
        crate::gc::satb::record_overwrite(&x);
    }
    a.close_major_marking();
    a.sweep_phase();
    assert!(is_alive(&a, &weak));
}

#[test]
fn nested_satb_detaching_an_older_context_keeps_the_remaining_binding() {
    let a = Heap::default();
    let b = Heap::default();
    let x = b.alloc_array(vec![]);
    let older = Bound::to(&a);
    let _remaining = Bound::to(&b);
    drop(older);
    b.open_major_cycle();
    crate::gc::satb::record_overwrite(&x);
    b.retire_thread_tlab();
    assert_eq!(&*b.satb_queue.lock(), &[x]);
    b.close_major_marking();
}

/// Reuse the heap across bursts. The foreign heap parks before the owner
/// publishes its records. No root is allowed to rescue a missed deletion.
fn clear_snapshot_wave(heap: &Heap, other: &Heap, offsets: &[u32], rows: usize, step: usize) -> u128 {
    use crate::object::{ArrayObject, ElemType, StructTypeLayout, STRUCT_REF_GCREF};

    let width = offsets.len().max(1);
    let values: Vec<_> = (0..rows * width).map(|i| {
        if i % step == 0 { heap.alloc_array(Vec::new()) } else { Value::Null }
    }).collect();
    let weak: Vec<_> = values.iter().step_by(step).map(|v| heap.make_weak(v).unwrap()).collect();
    let holder = if offsets.is_empty() {
        heap.alloc_array_typed("object", values)
    } else {
        let size = *offsets.iter().max().unwrap() as usize + 8;
        let layout = std::sync::Arc::new(StructTypeLayout {
            size, ref_offsets: offsets.into(),
            ref_kinds: vec![STRUCT_REF_GCREF; width].into_boxed_slice(),
            ..Default::default()
        });
        let holder = ArrayObject::alloc_struct(heap, ElemType::intern("Wave"), rows, layout);
        let Value::Array(array) = holder else { panic!("expected struct array") };
        let bytes = vec![0x55; size];
        for (i, refs) in values.chunks_exact(width).enumerate() {
            array.borrow().write_struct_elem(i, &bytes, refs, &mut |_| {}).unwrap();
        }
        holder
    };
    let Value::Array(array) = holder else { panic!("expected array") };
    let root = heap.pin_root(holder);
    heap.open_major_cycle();
    heap.snapshot_roots_into_mark_queue();
    let start = std::time::Instant::now();
    assert!(array.borrow().try_clear_elems(0, rows).unwrap());
    let elapsed = start.elapsed().as_nanos();
    {
        let _inner = Bound::to(other);
        other.retire_thread_tlab();
        assert!(other.satb_queue.lock().is_empty());
    }
    heap.retire_thread_tlab();
    assert_eq!(heap.satb_queue.lock().len(), weak.len());
    heap.drain_mark_queue();
    heap.close_major_marking();
    assert_eq!(heap.satb_queue.lock().capacity(), 0);
    heap.sweep_phase();
    assert!(weak.iter().all(|w| is_alive(heap, w)));
    heap.unpin_root(root);
    heap.open_major_cycle();
    heap.close_major_marking();
    heap.sweep_phase();
    assert!(weak.iter().all(|w| !is_alive(heap, w)));
    elapsed
}

#[test]
fn bulk_barrier_keeps_partial_batches_across_foreign_parks() {
    let heap = Heap::default();
    let other = Heap::default();
    let _outer = Bound::to(&heap);
    for offsets in [&[][..], &[8], &[16, 0, 32]] {
        for (rows, step) in [(31, 1), (32, 1), (33, 1), (259, 4), (513, 16), (1, 1)] {
            clear_snapshot_wave(&heap, &other, offsets, rows, step);
        }
    }
}

#[test]
#[ignore = "isolated SATB burst probe; run optimized and single-threaded"]
fn snapshot_clear_pressure() {
    let heap = Heap::default();
    // Like a VM mutator, defer automatic collection while the temporary Rust
    // vector still owns the only references. Each wave drives both pauses below.
    heap.defer_auto_collect_until_safepoint(Default::default(), std::sync::Arc::new(|| {}));
    let other = Heap::default();
    let _outer = Bound::to(&heap);
    for offsets in [&[][..], &[8], &[16, 0, 32]] {
        for step in [1, 16] {
            // Nearest-rank P99 must leave multiple upper-tail observations.
            const SAMPLES: usize = 512;
            let mut ns = Vec::with_capacity(SAMPLES);
            for _ in 0..SAMPLES {
                ns.push(clear_snapshot_wave(&heap, &other, offsets, 4096, step));
                clear_snapshot_wave(&heap, &other, offsets, 3, 1);
            }
            ns.sort_unstable();
            let percentile = |p: usize| ns[(p * SAMPLES).div_ceil(100) - 1];
            let rss = std::fs::read_to_string("/proc/self/status").ok()
                .and_then(|s| s.lines().find(|l| l.starts_with("VmRSS:")).map(str::to_owned));
            println!("layout={} step={step} mean={} p50={} p95={} p99={} rss={rss:?}",
                offsets.len(), ns.iter().sum::<u128>() / SAMPLES as u128, percentile(50), percentile(95), percentile(99));
        }
    }
}
