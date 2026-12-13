use super::*;

// ── 7-1. Finalization (add-custom-allocator P1: sweep-time triggering) ──────
//
// **Behavioral contract change **: with the Arc backing
// removed (P1), `ArrRef::drop` is a no-op — finalizers no longer fire
// at scope exit. The finalizer now fires only when sweep_phase tombstones
// an unreachable entry, OR when the user calls `Std.GC.Finalize(x)`
// (P2 builtin). Tests migrated from "drop fires" → "force_collect fires".

#[test]
fn finalizer_fires_on_sweep_when_unreachable() {
    // Was `finalizer_fires_on_normal_rc_drop_no_cycle_no_collect`.
    // New contract: finalizer fires at next sweep, not at Drop.
    let heap = Heap::default();
    let fired = Arc::new(AtomicUsize::new(0));
    let f = fired.clone();

    {
        let v = heap.alloc_object(dummy_type_desc("Drop"), vec![], NativeData::None);
        heap.register_finalizer(&v, Arc::new(move || {
            f.fetch_add(1, Ordering::SeqCst);
        }));
        // v 出 scope，ArrRef::drop is no-op now; entry still alive in region.
    }

    // Trigger sweep — entry is unreachable (not pinned, no root) → tombstoned + finalizer fires.
    heap.force_collect();
    assert_eq!(fired.load(Ordering::SeqCst), 1, "finalizer fires at sweep");
}

#[test]
fn finalizer_one_shot_across_multiple_collects() {
    // Was `finalizer_one_shot_via_drop_then_collect`. New contract:
    // first collect fires the finalizer + tombstones; subsequent
    // collects find nothing for that slot.
    let heap = Heap::default();
    let fired = Arc::new(AtomicUsize::new(0));
    let f = fired.clone();

    {
        let v = heap.alloc_object(dummy_type_desc("OneShot"), vec![], NativeData::None);
        heap.register_finalizer(&v, Arc::new(move || {
            f.fetch_add(1, Ordering::SeqCst);
        }));
    }

    heap.collect_cycles();
    heap.collect_cycles();
    heap.collect_cycles();

    assert_eq!(fired.load(Ordering::SeqCst), 1, "one-shot finalizer fires exactly once");
}

#[test]
fn finalizers_pending_reflects_alive_with_finalizer() {
    // Stats.finalizers_pending counts currently-alive entries with
    // a registered finalizer. After P1 the count only decreases via
    // sweep (no drop-time decrement).
    let heap = Heap::default();
    let v1 = heap.alloc_object(dummy_type_desc("F1"), vec![], NativeData::None);
    let v2 = heap.alloc_object(dummy_type_desc("F2"), vec![], NativeData::None);
    let _v3_pin = heap.pin_root(
        heap.alloc_object(dummy_type_desc("F3"), vec![], NativeData::None)
    );
    let _v1_pin = heap.pin_root(v1.clone());
    let _v2_pin = heap.pin_root(v2.clone());
    heap.register_finalizer(&v1, Arc::new(|| {}));
    heap.register_finalizer(&v2, Arc::new(|| {}));
    // _v3 没 finalizer
    assert_eq!(heap.stats().finalizers_pending, 2);

    heap.cancel_finalizer(&v1);
    assert_eq!(heap.stats().finalizers_pending, 1);

    // Unpin v2 to make it unreachable; collect; verify finalizer count goes to 0.
    drop(v2);
    heap.unpin_root(_v2_pin);
    heap.force_collect();
    assert_eq!(heap.stats().finalizers_pending, 0,
        "after sweep tombstones v2, no pending finalizers remain");
}

// ── 7. Finalization (Phase 3d: real triggering) ──────────────────────────────

#[test]
fn finalizer_fires_when_object_freed_via_cycle_collect() {
    let heap = Heap::default();
    let fired = Arc::new(AtomicUsize::new(0));
    let f = fired.clone();

    let a = heap.alloc_object(dummy_type_desc("F"), vec![Value::Null], NativeData::None);
    let b = heap.alloc_object(dummy_type_desc("G"), vec![Value::Null], NativeData::None);
    {
        let Value::Object(g) = &a else { panic!() };
        g.borrow().set_ref_raw_for_test(0, &b.clone());
        let Value::Object(g) = &b else { panic!() };
        g.borrow().set_ref_raw_for_test(0, &a.clone());
    }
    heap.register_finalizer(&a, Arc::new(move || {
        f.fetch_add(1, Ordering::SeqCst);
    }));
    drop(a);
    drop(b);

    heap.collect_cycles();

    assert_eq!(fired.load(Ordering::SeqCst), 1, "finalizer fires on cycle break");
    assert_eq!(heap.stats().finalizers_pending, 0, "finalizer removed after fire");
}

#[test]
fn finalizer_does_not_fire_when_object_kept_alive() {
    // **add-custom-allocator P1 **: under pure-tracing GC
    // (post-add-mark-sweep-collector), Rust-local Value strong refs are
    // NOT roots. To preserve the object across collect we must pin it
    // explicitly; otherwise sweep tombstones it and fires the finalizer.
    let heap = Heap::default();
    let fired = Arc::new(AtomicUsize::new(0));
    let f = fired.clone();
    let alive = heap.alloc_object(dummy_type_desc("Alive"), vec![], NativeData::None);
    let _pin = heap.pin_root(alive.clone());
    heap.register_finalizer(&alive, Arc::new(move || {
        f.fetch_add(1, Ordering::SeqCst);
    }));

    heap.collect_cycles();

    assert_eq!(fired.load(Ordering::SeqCst), 0, "finalizer not fired for pinned object");
    assert_eq!(heap.stats().finalizers_pending, 1);
}

// ── add-custom-allocator P2 : Std.GC.Finalize / finalize_now ──

#[test]
fn finalize_now_fires_registered_finalizer_immediately() {
    let heap = Heap::default();
    let fired = Arc::new(AtomicUsize::new(0));
    let f = fired.clone();

    let v = heap.alloc_object(dummy_type_desc("FinalizeNow"), vec![], NativeData::None);
    heap.register_finalizer(&v, Arc::new(move || {
        f.fetch_add(1, Ordering::SeqCst);
    }));

    assert_eq!(fired.load(Ordering::SeqCst), 0,
        "no fire before Finalize call");

    let returned = heap.finalize_now(&v);
    assert!(returned, "finalize_now returns true when finalizer fires");
    assert_eq!(fired.load(Ordering::SeqCst), 1,
        "finalizer fires immediately via finalize_now");
}

#[test]
fn finalize_now_returns_false_without_finalizer() {
    let heap = Heap::default();
    let v = heap.alloc_object(dummy_type_desc("NoFin"), vec![], NativeData::None);

    let returned = heap.finalize_now(&v);
    assert!(!returned,
        "finalize_now returns false when no finalizer registered");
}

#[test]
fn finalize_now_returns_false_on_primitive() {
    let heap = Heap::default();
    assert!(!heap.finalize_now(&Value::I64(42)));
    assert!(!heap.finalize_now(&Value::Null));
    assert!(!heap.finalize_now(&Value::Str("x".into())));
}

#[test]
fn finalize_now_tombstones_the_entry() {
    let heap = Heap::default();
    let v = heap.alloc_object(dummy_type_desc("Tomb"), vec![], NativeData::None);
    let _pin = heap.pin_root(v.clone());

    // Before Finalize: object alive.
    let mut alive_before = 0;
    heap.iterate_live_objects(&mut |_| alive_before += 1);
    assert_eq!(alive_before, 1);

    heap.finalize_now(&v);

    // After Finalize: object tombstoned despite being pinned.
    let mut alive_after = 0;
    heap.iterate_live_objects(&mut |_| alive_after += 1);
    assert_eq!(alive_after, 0,
        "finalize_now tombstones the entry; iterate_alive no longer visits it");
}

#[test]
fn finalize_now_idempotent_on_already_tombstoned() {
    let heap = Heap::default();
    let fired = Arc::new(AtomicUsize::new(0));
    let f = fired.clone();
    let v = heap.alloc_object(dummy_type_desc("Idem"), vec![], NativeData::None);
    heap.register_finalizer(&v, Arc::new(move || {
        f.fetch_add(1, Ordering::SeqCst);
    }));

    let first = heap.finalize_now(&v);
    let second = heap.finalize_now(&v);

    assert!(first, "first call fires");
    assert!(!second, "second call does not re-fire (finalizer was taken)");
    assert_eq!(fired.load(Ordering::SeqCst), 1, "one-shot semantics");
}

#[test]
fn finalize_now_works_on_array_value() {
    let heap = Heap::default();
    let fired = Arc::new(AtomicUsize::new(0));
    let f = fired.clone();
    let arr = heap.alloc_array(vec![Value::I64(1), Value::I64(2)]);
    heap.register_finalizer(&arr, Arc::new(move || {
        f.fetch_add(1, Ordering::SeqCst);
    }));

    let returned = heap.finalize_now(&arr);
    assert!(returned);
    assert_eq!(fired.load(Ordering::SeqCst), 1);
}

#[test]
fn finalize_now_does_not_disturb_other_objects() {
    let heap = Heap::default();
    let target = heap.alloc_object(dummy_type_desc("Target"), vec![], NativeData::None);
    let other  = heap.alloc_object(dummy_type_desc("Other"),  vec![], NativeData::None);
    let _pin1 = heap.pin_root(target.clone());
    let _pin2 = heap.pin_root(other.clone());

    let fired = Arc::new(AtomicUsize::new(0));
    let f = fired.clone();
    heap.register_finalizer(&target, Arc::new(move || {
        f.fetch_add(1, Ordering::SeqCst);
    }));

    heap.finalize_now(&target);

    // `other` is unaffected — still pinned + alive.
    let mut alive = 0;
    heap.iterate_live_objects(&mut |_| alive += 1);
    assert_eq!(alive, 1, "only `target` tombstoned; `other` survives");
    assert_eq!(fired.load(Ordering::SeqCst), 1);
}

#[test]
fn finalizer_is_one_shot_after_fire() {
    let heap = Heap::default();
    let fired = Arc::new(AtomicUsize::new(0));
    let f = fired.clone();
    let a = heap.alloc_object(dummy_type_desc("F"), vec![Value::Null], NativeData::None);
    {
        let Value::Object(g) = &a else { panic!() };
        g.borrow().set_ref_raw_for_test(0, &a.clone());
    }
    heap.register_finalizer(&a, Arc::new(move || {
        f.fetch_add(1, Ordering::SeqCst);
    }));
    drop(a);

    heap.collect_cycles();
    heap.collect_cycles();  // second call should not re-fire

    assert_eq!(fired.load(Ordering::SeqCst), 1, "one-shot");
}

// ── 7-existing. Finalization counter tests (Phase 3a baseline) ───────────────

#[test]
fn register_finalizer_increments_pending_count() {
    let heap = Heap::default();
    let v = heap.alloc_array(vec![]);
    heap.register_finalizer(&v, Arc::new(|| {}));
    assert_eq!(heap.stats().finalizers_pending, 1);
}

#[test]
fn cancel_finalizer_decrements_pending_count() {
    let heap = Heap::default();
    let v = heap.alloc_array(vec![]);
    heap.register_finalizer(&v, Arc::new(|| {}));
    heap.cancel_finalizer(&v);
    assert_eq!(heap.stats().finalizers_pending, 0);
}

#[test]
fn register_finalizer_on_atomic_value_is_noop() {
    let heap = Heap::default();
    heap.register_finalizer(&Value::I64(1), Arc::new(|| {}));
    assert_eq!(heap.stats().finalizers_pending, 0);
}

#[test]
fn allocation_pressure_drains_cancel_handles_and_object_finalizers() {
    use crate::corelib::core::task::typed;
    use crate::gc::GcMode;
    use crate::threads::safepoint::check_safepoint;

    for mode in [GcMode::GenerationalMarkSweep, GcMode::StwMarkSweep] {
        let mut config = crate::config::RuntimeConfig::from_getter(|_| None);
        config.gc_mode = mode;
        config.gc_nursery_bytes = Some(4096);
        // Compare pending registrations and callbacks at completed sweep boundaries.
        config.gc_incremental = false;
        config.safepoint_throttle = 1;
        let ctx = crate::vm::jit_test_context(config);
        let heap = ctx.heap();
        let rt = &ctx.core().exec().task_runtime;
        let node = rt.new_cancel_node(0);
        ctx.exec().set_ambient_cancel_node(node);
        let token = typed::cancel_current_handle(&ctx);
        let weak = heap.make_weak(&token).unwrap();
        let original = heap.pin_persistent_root(token);
        let copy = heap.pin_persistent_root(token);
        heap.unpin_root(original);

        let td = dummy_type_desc("Finalizable");
        let mut callbacks = Vec::new();
        let mut previous = (0, 0, 0);
        for _ in 0..4 {
            for _ in 0..256 {
                typed::cancel_source_owned(&ctx);
                typed::cancel_current_handle(&ctx);
                let obj = heap.alloc_object(td.clone(), vec![], NativeData::None);
                let fired = Arc::new(AtomicUsize::new(0));
                callbacks.push(fired.clone());
                heap.register_finalizer(&obj, Arc::new(move || {
                    assert_eq!(fired.fetch_add(1, Ordering::SeqCst), 0);
                }));
                check_safepoint(&ctx);
            }

            assert!(heap.upgrade_weak(&weak).is_some());
            // One ambient node, one pinned export shared by both token copies.
            let sources = rt.diagnostic_counts()[2].unwrap() - 1;
            let exports = rt.cancellation().with_exports(node, |count| count).unwrap();
            assert!(exports >= 1);
            let fired: usize = callbacks.iter().map(|n| n.load(Ordering::SeqCst)).sum();
            let registered = 3 * callbacks.len() + 1;
            let completed = (callbacks.len() - sources, callbacks.len() + 1 - exports, fired);
            let stats = heap.stats();
            let pending = stats.finalizers_pending as usize;
            assert_eq!(registered, pending + completed.0 + completed.1 + fired);
            assert!(completed.0 > previous.0 && completed.1 > previous.1 && fired > previous.2,
                "{mode:?} stalled at {completed:?} after {previous:?}");
            previous = completed;
            eprintln!("{mode:?} cycles={} registered={registered} pending={pending} completed={completed:?}",
                stats.gc_cycles);
        }

        ctx.exec().set_ambient_cancel_node(0);
        rt.cancellation().release_owner(node);
        heap.collect_full();
        assert_eq!(heap.stats().finalizers_pending, 1);
        assert_eq!(rt.cancellation().with_exports(node, |count| count), Some(1));
        assert!(heap.upgrade_weak(&weak).is_some());
        heap.unpin_root(copy);
        for _ in 0..2 {
            heap.collect_full();
            assert_eq!(heap.stats().finalizers_pending, 0);
            assert_eq!(rt.diagnostic_counts()[2], Some(0));
            assert!(heap.upgrade_weak(&weak).is_none());
            assert!(callbacks.iter().all(|n| n.load(Ordering::SeqCst) == 1));
        }
    }
}
