use super::*;

#[test]
fn independent_heap_policy_controls_mode_nursery_and_pause_window() {
    use crate::gc::{GcConfig, GcMode};
    let a = Heap::new(GcConfig {
        mode: GcMode::StwMarkSweep, nursery_bytes: Some(1024), pause_window: 2,
        promotion_age: Some(1), minor_threshold: 0.5, ..GcConfig::default()
    });
    let b = Heap::new(GcConfig {
        nursery_bytes: Some(4096), pause_window: 5, ..GcConfig::default()
    });
    assert_eq!(a.mode(), GcMode::StwMarkSweep);
    assert_eq!(b.mode(), GcMode::GenerationalMarkSweep);
    assert_eq!(a.nursery_bytes.load(Ordering::Relaxed), 1024);
    assert_eq!(b.nursery_bytes.load(Ordering::Relaxed), 4096);
    assert_eq!(a.configured_promotion_age, 1);
    assert_eq!(b.configured_promotion_age, crate::gc::PROMOTION_THRESHOLD);
    assert_eq!(a.minor_escalation_threshold_for_test(), 0.5);
    assert_eq!(b.minor_escalation_threshold_for_test(), 0.75);
    for _ in 0..4 { a.collect_full(); b.collect_full(); }
    assert_eq!(a.pause_histogram.lock().recent_pauses.len(), 2);
    assert_eq!(b.pause_histogram.lock().recent_pauses.len(), 4);
    a.set_mode(GcMode::GenerationalMarkSweep);
    assert_eq!(b.mode(), GcMode::GenerationalMarkSweep);
    assert_eq!(b.pause_histogram.lock().window_cap, 5);
}

#[test]
fn incremental_toggle_selects_the_existing_major_paths_per_heap() {
    use crate::gc::{heap::incremental::GenWork, GcConfig};
    let synchronous = Heap::new(GcConfig { incremental: false, ..GcConfig::default() });
    let sliced = Heap::new(GcConfig::default());
    assert!(matches!(synchronous.choose_generational_work(true), GenWork::Major));
    assert!(matches!(sliced.choose_generational_work(true), GenWork::Slice));
    assert!(matches!(synchronous.choose_generational_work(false), GenWork::Minor));
}

#[test]
fn explicit_nursery_disables_adaptation_only_for_that_heap() {
    use crate::gc::GcConfig;
    let manual = Heap::new(GcConfig {
        nursery_bytes: Some(2048), ..GcConfig::default()
    });
    let adaptive = Heap::new(GcConfig::default());
    assert!(!manual.pause_budget.enabled());
    assert_eq!(adaptive.pause_budget.enabled(), crate::pal::time::HAS_CLOCK);
    assert_eq!(manual.allowance_unit_bytes.load(Ordering::Relaxed), 2048);
}

#[test]
fn soft_reference_threshold_is_heap_local_for_full_and_incremental_collection() {
    use crate::gc::GcConfig;
    for incremental in [false, true] {
        let keep = Heap::new(GcConfig { soft_threshold: 1.0, ..GcConfig::default() });
        let clear = Heap::new(GcConfig { soft_threshold: 0.0, ..GcConfig::default() });
        let kept = keep.alloc_object(dummy_type_desc("Kept"), vec![], NativeData::None);
        let cleared = clear.alloc_object(dummy_type_desc("Cleared"), vec![], NativeData::None);
        let a = keep.register_soft_ref(&kept);
        let b = clear.register_soft_ref(&cleared);
        assert_ne!(a, 0); assert_ne!(b, 0);
        if incremental {
            assert!(keep.run_major_slice_for_test(u64::MAX));
            assert!(clear.run_major_slice_for_test(u64::MAX));
        } else {
            keep.collect_full(); clear.collect_full();
        }
        assert!(matches!(keep.soft_ref_get(a), Value::Object(_)));
        assert!(matches!(clear.soft_ref_get(b), Value::Null));
    }
}

// ── 6. Heap config ───────────────────────────────────────────────────────────

#[test]
fn set_max_heap_bytes_reflects_in_stats() {
    let heap = Heap::default();
    heap.set_max_heap_bytes(Some(1_000_000));
    assert_eq!(heap.stats().max_bytes, Some(1_000_000));
    heap.set_max_heap_bytes(None);
    assert_eq!(heap.stats().max_bytes, None);
}

#[test]
fn full_collection_under_soft_cap_pressure_releases_empty_free_list_capacity() {
    const SOFT_CAP: u64 = 256 * 1024;

    fn collect_after_burst(cap: Option<u64>) -> u64 {
        let heap = Heap::default();
        heap.pause();
        for _ in 0..32_768 {
            let _ = heap.alloc_str("sixteen-byte-str");
        }
        // The variable-size region keeps the current bump chunk. Advance it to
        // another class so the small class has no remaining reusable slots.
        let tail = "x".repeat(48 * 1024);
        let _ = heap.alloc_str(&tail);
        let _ = heap.alloc_str(&tail);
        heap.resume();
        heap.set_max_heap_bytes(cap);
        heap.collect_full();
        let occupied = heap.stats().occupied_bytes;
        assert_eq!(heap.alloc_str("sixteen-byte-str").as_str(), "sixteen-byte-str");
        occupied
    }

    let retained = collect_after_burst(None);
    assert!(
        retained <= SOFT_CAP,
        "chunk-local hole bitmaps must not retain >256 KiB of stale free-list buffers: {retained}"
    );
    let released = collect_after_burst(Some(1));
    assert!(released <= retained, "occupied bytes after GC: {released} vs {retained}");
}

#[test]
fn used_bytes_increases_with_alloc() {
    let heap = Heap::default();
    assert_eq!(heap.used_bytes(), 0);
    let _ = heap.alloc_array(vec![Value::I64(1); 10]);
    assert!(heap.used_bytes() > 0);
}

// ── 11. Stats ────────────────────────────────────────────────────────────────

#[test]
fn stats_allocations_monotonically_increases() {
    let heap = Heap::default();
    assert_eq!(heap.stats().allocations, 0);
    let _ = heap.alloc_array(vec![]);
    assert_eq!(heap.stats().allocations, 1);
    let _ = heap.alloc_array(vec![Value::I64(1)]);
    let _ = heap.alloc_object(dummy_type_desc("Foo"), vec![], NativeData::None);
    assert_eq!(heap.stats().allocations, 3);
}

#[test]
fn stats_gc_cycles_increments_on_collect_cycles() {
    let heap = Heap::default();
    assert_eq!(heap.stats().gc_cycles, 0);
    heap.collect_cycles();
    assert_eq!(heap.stats().gc_cycles, 1);
    heap.collect_cycles();
    heap.collect_cycles();
    assert_eq!(heap.stats().gc_cycles, 3);
}

// extend-runtime-counters P1a: the non-generational cycle collector
// classifies every collection as **major** — minor stays 0, major tracks
// gc_cycles. (The mode is explicit: the default is generational, where both
// entry points run a minor — see `collection.rs`.)
#[test]
fn stats_major_collections_track_non_generational_cycles() {
    let heap = Heap::default();
    heap.set_mode(crate::gc::GcMode::StwMarkSweep);
    let s0 = heap.stats();
    assert_eq!((s0.minor_collections, s0.major_collections), (0, 0));

    heap.collect_cycles();
    heap.force_collect();
    let s = heap.stats();
    assert_eq!(s.gc_cycles, 2);
    assert_eq!(s.major_collections, 2, "collect_cycles + force_collect are both major");
    assert_eq!(s.minor_collections, 0, "no generational minor in default mode");
}

#[test]
fn stats_struct_has_all_expected_fields() {
    let heap = Heap::default();
    let s = heap.stats();
    // Just access every field — compile time check that all fields exist
    let _ = (
        s.allocations,
        s.gc_cycles,
        s.minor_collections,
        s.major_collections,
        s.reclaimed_bytes,
        s.used_bytes,
        s.committed_bytes,
        s.max_bytes,
        s.roots_pinned,
        s.finalizers_pending,
        s.observers,
    );
}


/// **P0-16 (gc-strategy-stopgap)**: `committed_bytes` is the memory the regions hold, which is not
/// what `used_bytes` counts. Chunks are pooled rather than handed back, so when everything dies the
/// live estimate falls and the committed view does not — exactly the gap between `used` and RSS
/// the runtime audit measured.
#[test]
fn committed_bytes_counts_the_chunks_the_regions_hold() {
    let heap = Heap::default();
    heap.set_mode(crate::gc::GcMode::StwMarkSweep);
    heap.set_nursery_bytes_for_test(1 << 40);
    let before = heap.stats().committed_bytes;
    let pins: Vec<_> = (0..2000)
        .map(|_| heap.pin_root(heap.alloc_object(dummy_type_desc("C"), vec![], NativeData::None)))
        .collect();
    let full = heap.stats();
    // Object model R6: an object is one var block, at least the 32 B smallest size class.
    let slot = 32u64;
    assert!(full.committed_bytes >= before + 2000 * slot,
        "2000 object blocks are at least 2000 × {slot} B of chunk ({} → {})", before, full.committed_bytes);
    for p in pins {
        heap.unpin_root(p);
    }
    heap.force_collect();
    let after = heap.stats();
    assert!(after.used_bytes < full.used_bytes, "the objects are gone from the live estimate");
    // The side tables are re-measured at the sweep tail (free-slot buckets fill up as the dead
    // are tombstoned), so the reading moves by a few hundred bytes; the chunks themselves stay.
    assert!(after.committed_bytes + 4096 >= full.committed_bytes,
        "but their chunks are still held ({} → {})", full.committed_bytes, after.committed_bytes);
    assert!(after.pooled_bytes > full.pooled_bytes, "empty chunks enter the reuse pool");
    assert!(after.occupied_bytes < full.occupied_bytes, "fewer bytes are occupied");
    assert_eq!(after.committed_bytes, after.occupied_bytes + after.pooled_bytes);
}

/// `committed_bytes` is the true footprint. Object model R6: an object's fields live in its own
/// GC block, so filling a chunk that already exists charges nothing more — the only thing an
/// object still holds outside the GC chunks is a native backing's extras box, charged at birth
/// and credited when the object's block dies (its drop glue frees the box).
#[test]
fn committed_bytes_charges_extras_while_the_object_lives() {
    let heap = Heap::default();
    heap.set_mode(crate::gc::GcMode::StwMarkSweep);
    heap.set_nursery_bytes_for_test(1 << 40);
    let one = heap.alloc_object(dummy_type_desc("C"), vec![], NativeData::None);
    let _p = heap.pin_root(one);
    let base = heap.stats().committed_bytes;
    // Fields only: the existing chunk takes them, nothing is charged.
    let plain: Vec<_> = (0..100)
        .map(|_| heap.pin_root(heap.alloc_object(dummy_type_desc("C"), vec![], NativeData::None)))
        .collect();
    assert_eq!(heap.stats().committed_bytes, base, "fields live in the chunk — no payload malloc");
    // Native-backed: each carries an extras box outside the chunk.
    let native = || NativeData::LoadContextHandle(crate::loader::contexts::ContextId(1));
    let boxed: Vec<_> = (0..100)
        .map(|_| heap.pin_root(heap.alloc_object(dummy_type_desc("C"), vec![], native())))
        .collect();
    let full = heap.stats().committed_bytes;
    assert!(full >= base + 100 * 16, "100 extras boxes are charged ({base} → {full})");
    for p in boxed.into_iter().chain(plain) {
        heap.unpin_root(p);
    }
    heap.force_collect();
    let after = heap.stats().committed_bytes;
    assert!(after + 100 * 16 <= full + 4096, "the dead objects' extras boxes are credited ({full} → {after})");
}
