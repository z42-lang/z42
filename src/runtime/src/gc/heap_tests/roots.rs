use super::*;

// ── 2. Roots ─────────────────────────────────────────────────────────────────

#[test]
fn pin_root_increments_count_and_for_each_visits() {
    let heap = Heap::default();
    let v = heap.alloc_array(vec![Value::I64(7)]);
    let _h = heap.pin_root(v);
    assert_eq!(heap.stats().roots_pinned, 1);

    let mut count = 0;
    heap.for_each_root(&mut |_v| count += 1);
    assert_eq!(count, 1);
}

#[test]
fn unpin_root_decrements_count() {
    let heap = Heap::default();
    let v = heap.alloc_array(vec![]);
    let h = heap.pin_root(v);
    heap.unpin_root(h);
    assert_eq!(heap.stats().roots_pinned, 0);
    let mut count = 0;
    heap.for_each_root(&mut |_| count += 1);
    assert_eq!(count, 0);
}

#[test]
fn enter_leave_frame_drops_intra_frame_pins() {
    let heap = Heap::default();
    let mark = heap.enter_frame();
    let _ = heap.pin_root(heap.alloc_array(vec![]));
    let _ = heap.pin_root(heap.alloc_array(vec![]));
    assert_eq!(heap.stats().roots_pinned, 2);
    heap.leave_frame(mark);
    assert_eq!(heap.stats().roots_pinned, 0);
}

#[test]
fn nested_frames_unwind_correctly() {
    let heap = Heap::default();
    let m1 = heap.enter_frame();
    let _  = heap.pin_root(heap.alloc_array(vec![]));
    let m2 = heap.enter_frame();
    let _  = heap.pin_root(heap.alloc_array(vec![]));
    let _  = heap.pin_root(heap.alloc_array(vec![]));
    assert_eq!(heap.stats().roots_pinned, 3);
    heap.leave_frame(m2);
    assert_eq!(heap.stats().roots_pinned, 1);
    heap.leave_frame(m1);
    assert_eq!(heap.stats().roots_pinned, 0);
}

#[test]
fn pin_outside_frame_persists() {
    let heap = Heap::default();
    let v = heap.alloc_array(vec![]);
    let _h = heap.pin_root(v);
    let mark = heap.enter_frame();
    heap.leave_frame(mark);
    // Outside-frame pin survives leave_frame
    assert_eq!(heap.stats().roots_pinned, 1);
}

// ── Interp stack scanning (Phase 3f) ─────────────────────────────────────────

#[test]
fn frame_held_outer_with_inner_chain_protected_by_stack_scan() {
    // Phase 3f bug 场景：frame.regs 持 outer，outer 通过 slot 间接持 inner
    // （inner 没在 reg 里）。如果 scanner 不扫 frame regs，outer 在 unreachable
    // 集里，inner 通过 outer.slot 引用被算 internal 减除 → tentative=0 → inner
    // 被错误清空。Phase 3f 把 frame regs 暴露给 scanner 修复此问题。
    //
    // 本测试用 set_external_root_scanner 直接模拟：把"frame regs Vec" 通过
    // Rc<RefCell> 共享给 scanner 闭包（与 vm/mod.rs 中实际 raw-ptr 实现等价）。
    let heap = Heap::default();

    let inner = heap.alloc_object(dummy_type_desc("Inner"), vec![Value::I64(42)], NativeData::None);
    let outer = heap.alloc_object(dummy_type_desc("Outer"), vec![Value::Null], NativeData::None);
    {
        let Value::Object(g) = &outer else { panic!() };
        g.borrow().set_ref_raw_for_test(0, &inner.clone());
    }

    let frame_regs: std::sync::Arc<parking_lot::Mutex<Vec<Value>>>
        = std::sync::Arc::new(parking_lot::Mutex::new(vec![outer.clone()]));

    {
        let fr = frame_regs.clone();
        heap.set_external_root_scanner(Box::new(move |visit: &mut dyn FnMut(&Value)| {
            for v in fr.lock().iter() {
                visit(v);
            }
        }));
    }

    drop(outer);
    drop(inner);

    heap.collect_cycles();

    // Verify: outer / inner 数据 intact（inner.refs[0] = 42 未被错误清空）
    let regs = frame_regs.lock();
    let Value::Object(outer_gc) = &regs[0] else { panic!() };
    let inner_val = outer_gc.borrow().field_value(0);
    let Value::Object(inner_gc) = &inner_val else {
        panic!("inner should still be Object, got {:?}", inner_val);
    };
    assert_eq!(inner_gc.borrow().field_value(0), Value::I64(42),
        "Phase 3f: transitively reachable inner survives collect when outer in frame regs");
}

// ── External root scanner (Phase 3d.1) ───────────────────────────────────────

#[test]
fn standalone_root_scanner_is_called_only_for_marking() {
    let heap = Heap::default();
    let calls = Arc::new(AtomicUsize::new(0));
    let c = calls.clone();
    heap.set_external_root_scanner(Box::new(move |_visit: &mut dyn FnMut(&Value)| {
        c.fetch_add(1, Ordering::SeqCst);
    }));

    // SAFETY: this standalone heap has no VM mutators.
    unsafe { heap.walk_diagnostic_roots(&mut |_, _| panic!("no diagnostic roots")); }
    assert_eq!(calls.load(Ordering::SeqCst), 0);

    heap.collect_cycles();
    assert!(calls.load(Ordering::SeqCst) >= 1, "scanner invoked during mark phase");
}

#[test]
fn cycle_reachable_via_external_scanner_is_preserved() {
    use parking_lot::Mutex as StdMutex;
    use std::sync::Arc as StdArc;

    let heap = Heap::default();

    // 模拟 VmContext.static_fields 风格的外部容器
    let external: StdArc<StdMutex<Vec<Value>>> = StdArc::new(StdMutex::new(Vec::new()));

    // scanner 把 external 中所有 Value 暴露为 roots
    {
        let ext = external.clone();
        heap.set_external_root_scanner(Box::new(move |visit: &mut dyn FnMut(&Value)| {
            for v in ext.lock().iter() {
                visit(v);
            }
        }));
    }

    // 构造一个 a-b 环
    let a = heap.alloc_object(dummy_type_desc("A"), vec![Value::Null], NativeData::None);
    let b = heap.alloc_object(dummy_type_desc("B"), vec![Value::Null], NativeData::None);
    {
        let Value::Object(g) = &a else { panic!() };
        g.borrow().set_ref_raw_for_test(0, &b.clone());
        let Value::Object(g) = &b else { panic!() };
        g.borrow().set_ref_raw_for_test(0, &a.clone());
    }

    // 把 a 放到 external（模拟 static_fields 持有），drop 本地强引用
    external.lock().push(a.clone());
    drop(a);
    drop(b);

    heap.collect_cycles();

    // a 应该仍然存活（external scanner 把它喂进 reachable）
    // b 也存活（a.refs[0] = b 链可达）
    let mut count = 0;
    heap.iterate_live_objects(&mut |_| count += 1);
    assert_eq!(count, 2, "external-rooted cycle survives collect");

    // 关键：a 的 slots 应该 intact（不被误清）
    let alive_a = external.lock()[0].clone();
    let Value::Object(g) = &alive_a else { panic!() };
    let slot0 = g.borrow().field_value(0);
    assert!(matches!(slot0, Value::Object(_)),
        "a.refs[0] still references b (NOT cleared by collector)");
}

#[test]
fn cycle_unreachable_from_external_scanner_still_collected() {
    use parking_lot::Mutex as StdMutex;
    use std::sync::Arc as StdArc;

    let heap = Heap::default();
    let external: StdArc<StdMutex<Vec<Value>>> = StdArc::new(StdMutex::new(Vec::new()));
    {
        let ext = external.clone();
        heap.set_external_root_scanner(Box::new(move |visit: &mut dyn FnMut(&Value)| {
            for v in ext.lock().iter() { visit(v); }
        }));
    }

    // 构造 a-b 环但**不**把 a 放进 external
    let a = heap.alloc_object(dummy_type_desc("A"), vec![Value::Null], NativeData::None);
    let b = heap.alloc_object(dummy_type_desc("B"), vec![Value::Null], NativeData::None);
    {
        let Value::Object(g) = &a else { panic!() };
        g.borrow().set_ref_raw_for_test(0, &b.clone());
        let Value::Object(g) = &b else { panic!() };
        g.borrow().set_ref_raw_for_test(0, &a.clone());
    }
    drop(a); drop(b);

    heap.collect_cycles();

    // 没在 external 里 → 仍是 unreachable → 被收集
    let mut count = 0;
    heap.iterate_live_objects(&mut |_| count += 1);
    assert_eq!(count, 0, "non-rooted cycle still collected");
}

// ── GC handle table as a mark root ──────────────────────────────────────────

/// A **strong** `GCHandle` must anchor its target across a collection — that is the entire
/// difference between `AllocStrong` and `AllocWeak`, and it is what `HandleEntry`'s own doc
/// comment claims ("strong slots store cloneable references that anchor their target across
/// collection").
///
/// It did not. `handle_slab` lives in `RcHeapInner` and is touched by exactly four methods in
/// `heap/interface.rs`; **no mark phase ever scanned it**. So `GCHandle.AllocStrong(x)`
/// left `x` collectable the moment nothing else referenced it, and the only observable
/// difference between the two kinds was whether `downgrade` was possible.
#[test]
fn a_strong_handle_anchors_its_target_across_a_collection() {
    use crate::gc::types::GcHandleKind;
    let heap = Heap::default();

    let obj = heap.alloc_object(dummy_type_desc("Anchored"), vec![], NativeData::None);
    let slot = heap.handle_alloc(&obj, GcHandleKind::Strong);
    assert_ne!(slot, 0, "test setup: the handle must allocate");
    drop(obj); // the handle is now the only thing referring to it

    heap.force_collect();

    let mut alive = 0;
    heap.iterate_live_objects(&mut |_| alive += 1);
    assert_eq!(alive, 1, "a strong GC handle must keep its target alive across a collection");
}

/// A diagnostic walk reports the roots the collector marks: pinned roots plus the targets of
/// strong handles. A heap snapshot built from `for_each_root` must not leave the handles out.
#[test]
fn strong_handle_targets_are_enumerated_as_roots() {
    use crate::gc::types::GcHandleKind;
    let heap = Heap::default();
    let strong = heap.alloc_object(dummy_type_desc("Anchored"), vec![], NativeData::None);
    assert_ne!(heap.handle_alloc(&strong, GcHandleKind::Strong), 0);
    let weak = heap.alloc_object(dummy_type_desc("NotAnchored"), vec![], NativeData::None);
    assert_ne!(heap.handle_alloc(&weak, GcHandleKind::Weak), 0);

    let mut roots = 0;
    heap.for_each_root(&mut |_| roots += 1);
    assert_eq!(roots, 1, "pinned roots plus strong handle targets; a weak handle is not a root");
}

#[test]
fn collector_collapses_adjacent_aliases_without_hiding_handle_slots() {
    let heap = Heap::default();
    let a = heap.alloc_array(vec![Value::I64(7)]);
    let b = heap.alloc_array(vec![Value::I64(7)]);
    let obj = heap.alloc_object(dummy_type_desc("RootAlias"), vec![], NativeData::None);
    let targets = [a, a, b, obj, obj, a, Value::I64(7), Value::I64(7)];
    let slots = targets.map(|target| heap.handle_alloc(&target, GcHandleKind::Strong));
    let mut seen = Vec::new();
    heap.for_each_root(&mut |v| seen.push(*v));
    assert_eq!(seen, targets);
    let copy = heap.snapshot_roots();
    assert_eq!(copy, [a, b, obj, a, Value::I64(7), Value::I64(7)]);
    let weak = [a, b, obj].map(|target| heap.handle_alloc(&target, GcHandleKind::Weak));
    heap.force_collect();
    assert!(weak.iter().all(|&s| heap.handle_target(s).is_some()));
    for slot in slots { heap.handle_free(slot); }
    heap.force_collect();
    assert!(weak.iter().all(|&s| heap.handle_target(s).is_none()));
}

#[test]
fn aliases_after_the_snapshot_probe_still_keep_the_target_alive() {
    let heap = Heap::default();
    for i in 0..12 { heap.handle_alloc(&Value::I64(i), GcHandleKind::Strong); }
    let array = heap.alloc_array(vec![Value::I64(42)]);
    let weak = heap.handle_alloc(&array, GcHandleKind::Weak);
    let a = heap.handle_alloc(&array, GcHandleKind::Strong);
    let b = heap.handle_alloc(&array, GcHandleKind::Strong);
    heap.force_collect();
    assert_eq!(heap.handle_target(weak), Some(array));
    heap.handle_free(a);
    heap.handle_free(b);
    heap.force_collect();
    assert!(heap.handle_target(weak).is_none());
}

#[test]
fn sparse_handle_summary_tracks_word_boundaries_and_reuse() {
    use GcHandleKind::{Strong, Weak};
    let heap = Heap::default();
    let array = heap.alloc_array(vec![Value::I64(42)]);
    let slots: Vec<_> = (1..=8193).map(|_| heap.handle_alloc(&array, Weak)).collect();
    let snapshot = || heap.inner.lock().copy_roots();
    assert!(heap.inner.lock().handle_slab.strong_words.is_empty());
    for slot in [1, 63, 64, 65, 4095, 4096, 8192] {
        heap.handle_free(slots[slot - 1]);
        assert_eq!(heap.handle_alloc(&Value::I64(slot as i64), Strong), slot as u64);
    }
    assert_eq!(snapshot(), [1, 63, 64, 65, 4095, 4096, 8192].map(Value::I64));
    for slot in [64, 4095, 8192] {
        heap.handle_free(slot);
        heap.handle_free(slot);
        assert_eq!(heap.handle_alloc(&array, Weak), slot);
    }
    assert_eq!(snapshot(), [1, 63, 65, 4096].map(Value::I64));
    heap.handle_free(65);
    assert_eq!(snapshot(), [1, 63, 4096].map(Value::I64));
    assert_eq!(heap.handle_alloc(&array, Strong), 65);
    heap.force_collect();
    assert_eq!(heap.handle_target(8192), Some(array));
    heap.handle_free(65);
    heap.force_collect();
    assert!(heap.handle_target(8192).is_none());
}

#[test]
fn dense_handles_can_drain_to_one_high_slot_then_repopulate() {
    let heap = Heap::default();
    for i in 1..=4096 {
        heap.handle_alloc(&Value::I64(i), GcHandleKind::Strong);
    }
    assert_eq!(heap.inner.lock().copy_roots().len(), 4096);
    for i in 1..4096 { heap.handle_free(i); }
    assert_eq!(heap.inner.lock().copy_roots(), [Value::I64(4096)]);
    heap.handle_free(4096);
    assert!(heap.inner.lock().copy_roots().is_empty());
    for i in 1..=4096 {
        heap.handle_alloc(&Value::I64(i), GcHandleKind::Strong);
    }
    let expected: Vec<_> = (1..=4096).rev().map(Value::I64).collect();
    assert_eq!(heap.inner.lock().copy_roots(), expected);
}

#[test]
fn reused_handle_slots_are_roots_only_while_strong() {
    use crate::gc::types::GcHandleKind::{Strong, Weak};
    let heap = Heap::default();
    let array = heap.alloc_array(vec![Value::I64(42)]);
    let slots: Vec<_> = (0..130).map(|_| heap.handle_alloc(&array, Weak)).collect();
    let indices = [62, 63, 64, 127, 128];
    for index in indices {
        heap.handle_free(slots[index]);
        assert_eq!(heap.handle_alloc(&Value::I64(index as i64), Strong), slots[index]);
    }

    let mut roots = Vec::new();
    heap.for_each_root(&mut |value| roots.push(*value));
    assert_eq!(roots, indices.map(|index| Value::I64(index as i64)));

    heap.handle_free(slots[63]);
    heap.handle_free(slots[63]);
    assert_eq!(heap.handle_alloc(&array, Weak), slots[63]);
    heap.handle_free(slots[127]);
    roots.clear();
    heap.for_each_root(&mut |value| roots.push(*value));
    assert_eq!(roots, [Value::I64(62), Value::I64(64), Value::I64(128)]);
    heap.force_collect();
    assert!(heap.handle_target(slots[63]).is_none());
}

/// The other side of the contract: a **weak** handle must *not* anchor. Without this, "fix the
/// strong case" could be done by anchoring every slot, which would silently break `AllocWeak`.
#[test]
fn a_weak_handle_does_not_anchor_its_target() {
    use crate::gc::types::GcHandleKind;
    let heap = Heap::default();

    let obj = heap.alloc_object(dummy_type_desc("NotAnchored"), vec![], NativeData::None);
    let slot = heap.handle_alloc(&obj, GcHandleKind::Weak);
    assert_ne!(slot, 0, "test setup: the handle must allocate");
    drop(obj);

    heap.force_collect();

    let mut alive = 0;
    heap.iterate_live_objects(&mut |_| alive += 1);
    assert_eq!(alive, 0, "a weak handle must not keep its target alive");
    assert!(heap.handle_target(slot).is_none(), "a collected weak slot reads back as None");
}

/// The same contract on the **minor** path. `mark_phase_minor` has its own root set (pinned +
/// external scanner + dirty cards), so fixing the full mark alone would leave a strong handle
/// anchoring nothing under the default collector — where minors are most of the collections.
#[test]
fn a_strong_handle_anchors_its_target_across_a_minor() {
    use crate::gc::types::GcHandleKind;
    use crate::gc::GcMode;
    use crate::vm::VmContext;
    let ctx = VmContext::new();
    ctx.heap().set_mode(GcMode::GenerationalMarkSweep);
    let heap = ctx.heap();

    let obj = heap.alloc_object(dummy_type_desc("AnchoredYoung"), vec![], NativeData::None);
    let slot = heap.handle_alloc(&obj, GcHandleKind::Strong);
    assert_ne!(slot, 0, "test setup: the handle must allocate");
    drop(obj); // young, unrooted except for the handle — exactly what a minor sweeps

    heap.collect_cycles_with_vm(&*ctx);

    let mut alive = 0;
    heap.iterate_live_objects(&mut |_| alive += 1);
    assert_eq!(alive, 1, "a strong GC handle must anchor its target across a minor too");
}

#[test]
fn persistent_root_outlives_abi_frame_and_releases_replaced_values() {
    let heap = Heap::default();
    let frame = heap.enter_frame();
    let mut root = crate::gc::PersistentRoot::empty(&heap);
    assert_eq!(heap.stats().roots_pinned, 0);
    let first = heap.alloc_array(vec![]);
    let old = heap.make_weak(&first).unwrap();
    root.store(first);
    heap.leave_frame(frame);
    heap.collect_full();
    assert_eq!(root.read(), Some(first));
    assert!(heap.upgrade_weak(&old).is_some());

    let next = heap.alloc_array(vec![]);
    let current = heap.make_weak(&next).unwrap();
    root.store(next);
    assert_eq!(heap.stats().roots_pinned, 1);
    heap.collect_full();
    assert!(heap.upgrade_weak(&old).is_none());
    assert!(heap.upgrade_weak(&current).is_some());
    drop(root);
    heap.collect_full();
    assert_eq!(heap.stats().roots_pinned, 0);
    assert!(heap.upgrade_weak(&current).is_none());
}

#[test]
fn adopted_root_reuses_existing_handle_and_releases_it_on_error() {
    let heap = Heap::default();
    let handle = heap.pin_persistent_root(Value::I64(1));
    let update = || -> Result<(), ()> {
        let mut guard = crate::gc::PersistentRoot::adopt(&heap, Some(handle));
        guard.store(Value::Null);
        assert_eq!(heap.read_root(handle), Some(Value::Null));
        assert_eq!(heap.stats().roots_pinned, 1);
        Err(())
    };
    assert!(update().is_err());
    assert_eq!(heap.read_root(handle), None);
    assert_eq!(heap.stats().roots_pinned, 0);
}

// ── PinnedRoots guard ───────────────────────────────────────────────────────

#[test]
fn pinned_roots_guard_releases_every_handle_when_it_drops() {
    let heap = Heap::default();
    let a = heap.alloc_array(vec![Value::I64(1)]);
    let b = heap.alloc_array(vec![Value::I64(2)]);
    {
        let mut roots = heap.pinned_roots();
        assert_eq!(heap.stats().roots_pinned, 0, "an empty guard pins nothing");
        roots.pin(a);
        roots.extend([b, a]);
        assert_eq!(heap.stats().roots_pinned, 3);
        let mut count = 0;
        heap.for_each_root(&mut |_| count += 1);
        assert_eq!(count, 3);
    }
    assert_eq!(heap.stats().roots_pinned, 0, "dropping the guard releases them all");
    heap.for_each_root(&mut |_| panic!("no root is left behind"));

    {
        let _roots = heap.pin_all([a, b]);
        assert_eq!(heap.stats().roots_pinned, 2);
    }
    assert_eq!(heap.stats().roots_pinned, 0);
}

#[test]
fn a_value_held_only_by_the_guard_survives_a_collection() {
    let heap = Heap::default();
    let roots = heap.pin_all([heap.alloc_array(vec![Value::I64(42)])]);
    heap.force_collect();
    let mut seen = Vec::new();
    heap.for_each_root(&mut |value| seen.push(*value));
    assert_eq!(seen.len(), 1);
    let Value::Array(array) = seen[0] else { panic!("the array is still a root") };
    assert_eq!(array.borrow().len(), 1);
    drop(roots);
}

#[test]
fn snapshot_storage_reuses_capacity_without_retaining_old_targets() {
    let heap = Heap::default();
    let slots: Vec<_> = (0..129).map(|i| heap.handle_alloc(&Value::I64(i), GcHandleKind::Strong)).collect();
    let first = heap.inner.lock().copy_roots();
    assert_eq!(first.len(), slots.len());
    let ptr = first.as_ptr();
    heap.recycle_roots(first);
    for slot in slots {
        heap.handle_free(slot);
        heap.handle_free(slot);
    }
    let mut inner = heap.inner.lock();
    assert_eq!(inner.handle_slab.strong_count, 0);
    let next = inner.copy_roots();
    assert!(next.is_empty());
    assert_eq!(ptr, next.as_ptr());
}

#[test]
#[ignore = "run optimized with --ignored --nocapture"]
fn vm_cost_root_snapshot() {
    for count in [64, 4096, 65536] {
        let heap = Heap::default();
        for i in 0..count {
            heap.handle_alloc(&Value::I64(i), GcHandleKind::Strong);
        }
        let start = std::time::Instant::now();
        for _ in 0..(1_048_576 / count) {
            heap.force_collect();
        }
        println!("roots {count} {:?}", start.elapsed());
    }
}

#[test]
fn pinned_roots_skips_non_heap_primitives_and_preserves_heap_refs() {
    let heap = Heap::default();
    let arr = heap.alloc_array(vec![Value::I64(7)]);
    {
        let mut guard = heap.pinned_roots();
        guard.pin(Value::Null);
        guard.pin(Value::I64(123));
        guard.pin(Value::Bool(true));
        assert_eq!(heap.stats().roots_pinned, 0, "primitives require no GC root");
        guard.pin(arr);
        assert_eq!(heap.stats().roots_pinned, 1);
        guard.extend([Value::I64(9), arr, Value::F64(1.5)]);
        assert_eq!(heap.stats().roots_pinned, 2);
    }
    assert_eq!(heap.stats().roots_pinned, 0);
}

#[test]
fn sharded_persistent_roots_survive_concurrent_churn_and_collection() {
    let heap = std::sync::Arc::new(Heap::default());
    let mut threads = Vec::new();
    for t in 0..4usize {
        let h = std::sync::Arc::clone(&heap);
        threads.push(std::thread::spawn(move || {
            let mut handles = Vec::with_capacity(64);
            for i in 0..64i64 {
                let v = h.alloc_array(vec![Value::I64(i + (t as i64) * 1000)]);
                let root = h.pin_persistent_root(v);
                assert_eq!(h.read_root(root), Some(v));
                handles.push(root);
            }
            for (idx, &root) in handles.iter().enumerate() {
                if idx % 2 == 0 {
                    h.replace_root(root, Value::I64(idx as i64));
                    assert_eq!(h.read_root(root), Some(Value::I64(idx as i64)));
                }
            }
            for root in handles {
                h.unpin_root(root);
                assert_eq!(h.read_root(root), None);
            }
        }));
    }
    for th in threads {
        th.join().unwrap();
    }
    assert_eq!(heap.stats().roots_pinned, 0);
}
