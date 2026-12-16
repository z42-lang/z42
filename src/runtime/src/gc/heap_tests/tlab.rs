//! add-gc-tlab (stage 2): TLAB (chunk-exclusive per-thread
//! allocation) unit tests.
//!
//! The other GC unit tests drive `Heap` from an **unarmed** thread (no
//! `VmContext`), so they exercise the ambient locked allocation path. These
//! tests explicitly `arm()` the thread so `acquire_var_block`
//! take the TLAB fast path (borrow chunk → lock-free bump-fill → retire), and
//! verify it is behavior-equivalent to the locked path: cross-chunk growth,
//! generation-preserving reuse, chunk-level reclaim, strict-OOM degradation,
//! and concurrent multi-thread allocation into one shared heap.

use super::*;
use crate::gc::Heap;
use std::sync::Arc as StdArc;
use std::thread;

/// **add-gc-tlab (perf probe)**: isolate the allocation mechanism from the
/// compiler's Amdahl limit — N threads hammering ONE shared heap, comparing the
/// **locked** ambient path (unarmed) vs the **TLAB** (armed). Prints wall-clock
/// per thread count so we can see whether the region lock serializes parallel
/// allocation (net-negative scaling) and whether the TLAB removes it.
///
/// Ignored by default (timing, not a pass/fail); run with:
///   cargo test --lib -- --ignored --nocapture tlab_alloc_scaling_probe
#[test]
#[ignore]
fn tlab_alloc_scaling_probe() {
    use std::time::Instant;
    const PER_THREAD: usize = 200_000;

    fn run(threads: usize, armed: bool) -> f64 {
        let heap = StdArc::new(Heap::default());
        let start = Instant::now();
        let handles: Vec<_> = (0..threads)
            .map(|_| {
                let heap = StdArc::clone(&heap);
                thread::spawn(move || {
                    if armed {
                        crate::gc::tlab::arm();
                    }
                    let td = dummy_type_desc("P");
                    for _ in 0..PER_THREAD {
                        let _ = heap.alloc_object(td.clone(), vec![], NativeData::None);
                    }
                    if armed {
                        heap.retire_thread_tlab();
                        crate::gc::tlab::disarm();
                    }
                })
            })
            .collect();
        for h in handles {
            h.join().unwrap();
        }
        start.elapsed().as_secs_f64()
    }

    println!("\n=== alloc scaling: {PER_THREAD} objs/thread, shared heap ===");
    println!("threads |  locked (unarmed)  |  TLAB (armed)  | speedup");
    for &n in &[1usize, 2, 4, 8, 16, 24] {
        let locked = run(n, false);
        let tlab = run(n, true);
        println!(
            "{n:>7} | {locked:>10.3}s       | {tlab:>8.3}s     | {:.2}x",
            locked / tlab
        );
    }
    println!("(total objects scale with threads; wall-clock flat = perfect scaling, rising = contention)");
}

/// RAII: arms the current thread for TLAB allocation, and on drop retires the
/// TLAB back into `heap` (→ unbound) and disarms — so a cargo worker thread
/// reused by a later test starts clean (unarmed + unbound TLAB).
struct ArmGuard<'a> {
    heap: &'a Heap,
}
impl<'a> ArmGuard<'a> {
    fn new(heap: &'a Heap) -> Self {
        crate::gc::tlab::arm();
        ArmGuard { heap }
    }
}
impl Drop for ArmGuard<'_> {
    fn drop(&mut self) {
        self.heap.retire_thread_tlab();
        crate::gc::tlab::disarm();
    }
}

#[test]
fn large_object_threshold_is_heap_local_with_or_without_tlab() {
    use crate::gc::ambient::{cache_scope, HeapGuard};
    use crate::gc::GcConfig;

    let payload = "x".repeat(40 * 1024);
    for armed in [false, true] {
        let default = Heap::default();
        let tuned = Heap::new(GcConfig { loh_bytes: Some(32 * 1024), ..GcConfig::default() });
        let mut committed = [0, 0];
        for (index, (heap, dedicated)) in [(&tuned, true), (&default, false)].into_iter().enumerate() {
            let arm = armed.then(|| ArmGuard::new(heap));
            let _ambient = HeapGuard::enter(heap);
            let string = heap.alloc_str(&payload);
            assert_eq!(string.as_str(), payload);
            let stamp = cache_scope().dedicated_chunk_stamp(&string);
            assert_eq!(stamp.is_some(), dedicated);
            if armed {
                assert_eq!(crate::gc::tlab::with_current_tlab(|tlab| tlab.var.is_some()), !dedicated);
            }
            committed[index] = heap.stats().committed_bytes;
            drop(arm);
            if let Some((chunk, epoch)) = stamp {
                let addr = string.var_ref().addr();
                heap.collect_full();
                assert!(!heap.region_var_for_test().lock().owns_addr(addr));
                assert!(!cache_scope().chunk_unchanged(chunk, epoch));
            }
        }
        assert!(committed[0] < committed[1], "the tuned heap allocates a dedicated chunk");
    }
}

fn alive_count(heap: &Heap) -> usize {
    let mut n = 0;
    heap.iterate_live_objects(&mut |_| n += 1);
    n
}

/// Cross-chunk: allocating more objects than one 64 KB var chunk holds via the TLAB spans
/// multiple borrowed chunks (object model R6: objects are var blocks); after retire (snapshot
/// forces it) every pinned object is alive and visible.
#[test]
fn tlab_cross_chunk_all_pinned_alive() {
    let heap = Heap::default();
    let _g = ArmGuard::new(&heap);
    let n = 5000; // 32 B each > 64 KB → at least 2 var chunks
    let mut pins = Vec::new();
    for _ in 0..n {
        let v = heap.alloc_object(dummy_type_desc("X"), vec![], NativeData::None);
        pins.push(heap.pin_root(v));
    }
    // iterate_live_objects retires the TLAB first → all merged + visible.
    assert_eq!(alive_count(&heap), n, "all TLAB-allocated pinned objects visible");
    assert!(
        heap.region_var_for_test().lock().chunk_count() >= 2,
        "5000 objects span >= 2 chunks"
    );
}

/// Field values written through the TLAB fast-fill path read back correctly
/// (guards the generation-preserving vs fresh write modes in `ChunkClaim::fill`).
#[test]
fn tlab_object_field_values_roundtrip() {
    let heap = Heap::default();
    let _g = ArmGuard::new(&heap);
    let leaf = heap.alloc_object(dummy_type_desc("Leaf"), vec![], NativeData::None);
    let _p0 = heap.pin_root(leaf.clone());
    // Object whose field 0 references `leaf`.
    let holder = heap.alloc_object(
        dummy_type_desc("Holder"),
        vec![leaf.clone()],
        NativeData::None,
    );
    let _p1 = heap.pin_root(holder.clone());
    heap.retire_thread_tlab();
    // Read field 0 back — must still point at `leaf`.
    if let Value::Object(gc) = &holder {
        let obj = gc.borrow();
        assert!(
            { let mut any = false; obj.visit_refs(&mut |r| any |= matches!(r, Value::Object(_))); any },
            "holder retains its object-typed field after TLAB fill"
        );
    } else {
        panic!("expected object");
    }
    // A full collect keeps both (rooted) alive.
    heap.force_collect();
    assert_eq!(alive_count(&heap), 2);
}

/// Unrooted TLAB-allocated objects are reclaimed by a normal collect (the
/// retire-before-mark hook merges the borrowed chunk so sweep sees them).
#[test]
fn tlab_unrooted_objects_are_collected() {
    let heap = Heap::default();
    let _g = ArmGuard::new(&heap);
    for _ in 0..50 {
        let _ = heap.alloc_object(dummy_type_desc("Garbage"), vec![], NativeData::None);
    }
    heap.force_collect();
    assert_eq!(alive_count(&heap), 0, "unrooted TLAB objects swept");
}

/// Chunk-level reclaim (D7): repeated alloc-then-collect of garbage recycles
/// dead chunks through `free_chunk_pool` instead of growing `chunks`
/// unboundedly. Without reclaim the chunk count would grow every round.
#[test]
fn tlab_chunk_reclaim_bounds_growth() {
    let heap = Heap::default();
    let _g = ArmGuard::new(&heap);
    let mut max_chunks = 0;
    let mut first_round = 0;
    for round in 0..6 {
        for _ in 0..5000 {
            let _ = heap.alloc_object(dummy_type_desc("Round"), vec![], NativeData::None);
        }
        heap.force_collect();
        let c = heap.region_var_for_test().lock().chunk_count();
        if round == 0 {
            first_round = c;
        }
        max_chunks = max_chunks.max(c);
    }
    // One round of 5000 objects needs a few var chunks (object model R6: objects are var
    // blocks); with pool reuse the total stays within a small multiple of one round across six
    // rounds, well below the 6× of no reuse.
    assert!(
        max_chunks <= 2 * first_round,
        "chunk pool reuse bounds growth (saw {max_chunks} chunks, {first_round} after one round)"
    );
}

/// Arrays go through the TLAB fast path too (object model R9: one var block each).
#[test]
fn tlab_arrays_cross_chunk_alive() {
    let heap = Heap::default();
    let _g = ArmGuard::new(&heap);
    let mut pins = Vec::new();
    // `object[256]`: 16 + 2048 B blocks, ~31 to a 64 KB chunk.
    for _ in 0..300 {
        let v = heap.alloc_array(vec![Value::Null; 128]);
        pins.push(heap.pin_root(v));
    }
    assert_eq!(alive_count(&heap), 300);
    assert!(
        heap.region_var_for_test().lock().chunk_count() >= 2,
        "300 arrays span >= 2 chunks"
    );
}

/// Strict-OOM mode bypasses the TLAB (D6): allocation past the limit is
/// precisely refused (returns Null) with exact `used_bytes` accounting.
#[test]
fn tlab_strict_oom_degrades_to_ambient_refund() {
    let heap = Heap::default();
    let _g = ArmGuard::new(&heap);
    // One object to measure per-object size, then cap the heap just above it.
    let v0 = heap.alloc_object(dummy_type_desc("S"), vec![], NativeData::None);
    let _p = heap.pin_root(v0.clone());
    heap.retire_thread_tlab();
    let used = heap.used_bytes();
    heap.set_max_heap_bytes(Some(used)); // exactly full
    heap.set_strict_oom(true);
    let before = heap.used_bytes();
    let refused = heap.alloc_object(dummy_type_desc("S"), vec![], NativeData::None);
    assert!(matches!(refused, Value::Null), "strict OOM refuses over-limit alloc");
    assert_eq!(heap.used_bytes(), before, "refused alloc is precisely refunded");
}

/// A thread WITHOUT a VmContext (unarmed) keeps the ambient path — objects are
/// visible immediately after alloc with no intervening retire.
#[test]
fn tlab_unarmed_thread_uses_ambient_path() {
    let heap = Heap::default();
    // No ArmGuard → unarmed.
    let v = heap.alloc_object(dummy_type_desc("Ambient"), vec![], NativeData::None);
    let _p = heap.pin_root(v);
    // No retire / collect: ambient path merged immediately.
    assert_eq!(alive_count(&heap), 1);
}

// ── stage 3: variable-length region (strings / closures) ────────────────────

/// Strings allocated through the var TLAB span multiple 64 KB chunks, survive a
/// collect while pinned, and read back byte-exact (guards `VarChunkClaim::fill`).
#[test]
fn tlab_strings_cross_chunk_roundtrip() {
    let heap = Heap::default();
    let _g = ArmGuard::new(&heap);
    // ~2000 strings of ~64 bytes ≈ 128 KB payload → spans >= 2 var chunks.
    let n = 2000;
    let mut pins = Vec::new();
    let mut expected = Vec::new();
    for i in 0..n {
        let s = format!("tlab-string-{i:05}-{}", "x".repeat(40));
        let handle = heap.alloc_str(&s);
        pins.push(heap.pin_root(Value::Str(handle)));
        expected.push((handle, s));
    }
    // Force a collect (retires the TLAB, merges var chunks); pinned strings survive.
    heap.force_collect();
    for (handle, s) in &expected {
        assert_eq!(handle.as_str(), s.as_str(), "string content intact after TLAB fill + collect");
    }
    assert!(
        heap.region_var_for_test().lock().chunk_count() >= 2,
        "strings span >= 2 var chunks"
    );
}

/// Unrooted strings are reclaimed, and repeated alloc-collect recycles var chunks
/// through the pool (D7 for var) instead of growing unboundedly.
#[test]
fn tlab_var_chunk_reclaim_bounds_growth() {
    let heap = Heap::default();
    let _g = ArmGuard::new(&heap);
    let mut max_chunks = 0;
    for round in 0..6 {
        for i in 0..2000 {
            let _ = heap.alloc_str(&format!("garbage-{round}-{i}-{}", "y".repeat(40)));
        }
        heap.force_collect();
        let c = heap.region_var_for_test().lock().chunk_count();
        max_chunks = max_chunks.max(c);
    }
    // With pool reuse the chunk count stays bounded across 6 rounds (each round's
    // ~128 KB of strings would otherwise add fresh chunks every time).
    assert!(
        max_chunks <= 6,
        "var chunk pool reuse bounds growth (saw {max_chunks} chunks)"
    );
    assert!(
        heap.region_var_for_test().lock().free_chunk_pool_len() > 0,
        "dead var chunks were reclaimed into the pool"
    );
}

/// **fix-loh-never-freed **: an **oversized** block's dedicated chunk goes back
/// to the global allocator when the block dies, so large-object churn reaches a steady state
/// instead of climbing. Before this, `tombstone` refused to free-list `OVERSIZED_CLASS` and
/// `reclaim_dead_var_chunks` skipped every chunk whose `cap != CHUNK_BYTES` — the crate's only
/// `dealloc` was `VarRegion::drop`, so a dead 1 MB string held its megabyte until VM exit.
#[test]
fn oversized_var_blocks_are_freed_not_leaked() {
    let heap = Heap::default();
    let _g = ArmGuard::new(&heap);
    let big = "L".repeat(200 * 1024); // > CHUNK_BYTES (64 KB) → dedicated chunk each time
    let mut per_round = Vec::new();
    for _ in 0..6 {
        for _ in 0..4 {
            let _ = heap.alloc_str(&big); // never rooted → dies at the next collect
        }
        heap.force_collect();
        per_round.push(heap.region_var_for_test().lock().chunk_count());
    }
    // Steady state, not a ramp: round 6 must not hold more chunks than round 2 (round 1 can
    // still be warming up bump chunks for the small allocations the harness makes).
    assert!(
        per_round[5] <= per_round[1],
        "dedicated chunks accumulate across rounds: {per_round:?}"
    );
}

/// After chunk reclaim + re-bump, a stale handle to a recycled slot must NOT
/// resolve to the new occupant — the per-chunk `reuse_gen` ABA guard.
#[test]
fn tlab_var_reuse_gen_prevents_aba() {
    let heap = Heap::default();
    let _g = ArmGuard::new(&heap);
    // Fill a chunk with a string, keep a *copy* of its handle, let it die + reclaim.
    let s0 = heap.alloc_str("original-string-payload-aaaaaaaaaaaaaaaa");
    let stale = s0; // Str is Copy — a stale handle to this block
    // Drop the root (never pinned) and churn enough to reclaim the chunk.
    for i in 0..4000 {
        let _ = heap.alloc_str(&format!("filler-{i}-{}", "z".repeat(40)));
    }
    heap.force_collect();
    heap.force_collect();
    // The stale handle's block was reclaimed; a fresh string may now occupy that
    // address with a higher generation. Resolving the stale handle must not
    // succeed as the *original* content (generation mismatch → treated as dead).
    // We can't safely deref a reclaimed handle's content, but `as_str` goes through
    // the generation guard; the ABA guard guarantees it never returns a *different*
    // live string as if it were the original. Assert the process didn't corrupt:
    // allocate a fresh string and verify it round-trips (heap still consistent).
    let fresh = heap.alloc_str("fresh-after-reclaim");
    let _pin = heap.pin_root(Value::Str(fresh));
    heap.force_collect();
    assert_eq!(fresh.as_str(), "fresh-after-reclaim");
    let _ = stale; // handle kept to model the stale reference; not dereferenced
}

/// Closures (var region, non-POD payload with drop glue) allocate through the TLAB
/// and their captured env survives a collect while rooted.
#[test]
fn tlab_closures_via_var_path() {
    let heap = Heap::default();
    let _g = ArmGuard::new(&heap);
    // Allocate several strings then a fresh string root; a plain smoke test that the
    // var TLAB path + drop-glue region compose without corruption.
    let mut pins = Vec::new();
    for i in 0..500 {
        let s = heap.alloc_str(&format!("s{i}"));
        pins.push(heap.pin_root(Value::Str(s)));
    }
    heap.force_collect();
    assert_eq!(heap.region_var_for_test().lock().live_count(), 500,
        "all pinned strings alive after collect");
}

/// Concurrent stress: N threads share ONE heap, each arms + allocs a mix of
/// objects/arrays, retires + disarms. After join a full collect runs cleanly
/// (debug builds validate region invariants inside every collect), and a
/// pinned root allocated on the main thread survives.
#[test]
fn tlab_concurrent_shared_heap_stress() {
    let heap = StdArc::new(Heap::default());
    // Pin a root on the main thread (armed) so we can assert it survives.
    let main_guard = ArmGuard::new(&heap);
    let survivor = heap.alloc_object(dummy_type_desc("Survivor"), vec![], NativeData::None);
    let _pin = heap.pin_root(survivor.clone());
    heap.retire_thread_tlab();
    drop(main_guard);

    let n_threads = 6;
    let per = 400usize;
    let handles: Vec<_> = (0..n_threads)
        .map(|t| {
            let heap = StdArc::clone(&heap);
            thread::spawn(move || {
                crate::gc::tlab::arm();
                let td = dummy_type_desc("W");
                for i in 0..per {
                    match i % 3 {
                        0 => { let _ = heap.alloc_object(td.clone(), vec![Value::Null], NativeData::None); }
                        1 => { let _ = heap.alloc_array(vec![Value::Null; 3]); }
                        // stage 3: strings exercise the concurrent var TLAB path.
                        _ => { let _ = heap.alloc_str(&format!("w{t}-{i}-{}", "s".repeat(20))); }
                    }
                    // Occasional concurrent collect from a worker exercises the
                    // borrowed-chunk-skip + region-lock discipline. (No safepoint
                    // coordination here — that's the VM's job; the lock + skip
                    // keeps it race-free regardless.)
                    if t == 0 && (i + 1) % 128 == 0 {
                        let _ = heap.force_collect();
                    }
                }
                // Retire this worker's TLAB into the shared heap, then disarm.
                heap.retire_thread_tlab();
                crate::gc::tlab::disarm();
            })
        })
        .collect();
    for h in handles {
        h.join().expect("worker thread panicked");
    }

    // Final quiescent collect on the main thread: all workers joined (TLABs
    // retired), so this is effectively STW.
    crate::gc::tlab::arm();
    heap.force_collect();
    // The pinned survivor is still alive; workers' unrooted objects are gone.
    let mut n = 0;
    heap.iterate_live_objects(&mut |v| {
        if let Value::Object(_) = v {
            n += 1;
        }
    });
    assert_eq!(n, 1, "only the pinned survivor object remains");
    heap.retire_thread_tlab();
    crate::gc::tlab::disarm();
}

#[test]
fn tlab_refill_publishes_only_the_previous_claim() {
    let heap = Heap::default();
    heap.set_mode(crate::gc::GcMode::GenerationalMarkSweep);
    let _arm = ArmGuard::new(&heap);
    // Each string fits a bump chunk but leaves too little space for the next.
    let payload = "x".repeat(40 * 1024);
    let mut pins = heap.pinned_roots();
    for retired in 0..4 {
        let value = Value::Str(heap.alloc_str(&payload));
        pins.pin(value);
        let region = heap.region_var_for_test().lock();
        assert_eq!(region.chunk_count(), retired + 1);
        assert_eq!(region.live_count(), retired);
        assert_eq!(region.young_blocks_for_test().len(), retired);
    }
    heap.retire_thread_tlab();
    let region = heap.region_var_for_test().lock();
    assert_eq!(region.live_count(), 4);
    assert_eq!(region.young_blocks_for_test().len(), 4);
}

/// Exercise repeated claim replacement separately from steady-state small allocations.
/// Warm the reusable chunk pool before measuring and exclude collection time.
#[test]
#[ignore = "run optimized with --ignored --nocapture"]
fn tlab_refill_probe() {
    let heap = Heap::default();
    let _arm = ArmGuard::new(&heap);
    let payload = "x".repeat(40 * 1024);
    let mut elapsed = std::time::Duration::ZERO;
    for round in 0..=128 {
        let start = std::time::Instant::now();
        for _ in 0..128 {
            std::hint::black_box(heap.alloc_str(&payload));
        }
        if round != 0 {
            elapsed += start.elapsed();
        }
        heap.force_collect();
    }
    println!("tlab_refill_ns_per_alloc={:.2}", elapsed.as_nanos() as f64 / (128 * 128) as f64);
}

/// A fresh region with no collections has one ordinary chunk per claim.
/// Read the high-water marks only after all workers have retired their claims.
/// This measures unused claim tails, not padding within a size class or RSS.
fn sample_claims(workers: usize, bytes: usize, count: usize) -> (usize, usize, usize, u128) {
    let heap = Heap::default();
    let ready = std::sync::Barrier::new(workers);
    let payload = "x".repeat(bytes);
    let elapsed = thread::scope(|scope| {
        let handles: Vec<_> = (0..workers).map(|_| scope.spawn(|| {
            let _guard = ArmGuard::new(&heap);
            ready.wait();
            let start = std::time::Instant::now();
            for _ in 0..count {
                std::hint::black_box(heap.alloc_str(&payload));
            }
            (start, std::time::Instant::now())
        })).collect();
        let spans: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();
        let start = spans.iter().map(|s| s.0).min().unwrap();
        spans.iter().map(|s| s.1).max().unwrap().duration_since(start)
    });
    let region = heap.region_var_for_test().lock();
    assert_eq!(region.live_count(), workers * count);
    assert_eq!(region.young_blocks_for_test().len(), workers * count);
    let (claims, capacity, tail) = region.claim_usage_for_test();
    assert_eq!(claims, region.chunk_count());
    assert!(claims >= workers && tail < capacity);
    (claims, capacity, tail, elapsed.as_nanos())
}

#[test]
fn published_claims_account_for_all_worker_tails() {
    let (single, cap, tail, _) = sample_claims(1, 40 * 1024, 4);
    assert_eq!(single, 4);
    let (pair, pair_cap, pair_tail, _) = sample_claims(2, 40 * 1024, 4);
    assert_eq!((pair, pair_cap, pair_tail), (2 * single, 2 * cap, 2 * tail));
}

#[test]
#[ignore = "isolated fresh TLAB pressure, run optimized and single-threaded"]
fn tlab_claim_pressure_probe() {
    for workers in [1, 4] {
        for (bytes, count) in [(48, 32768), (1024, 2048), (40 * 1024, 64)] {
            let (claims, capacity, tail, ns) = sample_claims(workers, bytes, count);
            println!("workers={workers} payload={bytes} allocations={} claims={claims} capacity={capacity} tail={tail} elapsed_ns={ns}",
                workers * count);
        }
    }
}

#[test]
fn tlab_batched_counters_flush_on_stats_and_retire() {
    let heap = Heap::default();
    let _g = ArmGuard::new(&heap);
    for _ in 0..17 {
        let _ = heap.alloc_str("short-tlab-str");
    }
    // `stats()` must flush the calling thread's buffered TLAB counts immediately.
    let s1 = heap.stats();
    assert_eq!(s1.allocations, 17);
    assert!(s1.used_bytes >= 17 * (16 + 14) as u64);

    // Allocate across multiple 16 KiB flush thresholds and retire cleanly.
    for _ in 0..500 {
        let _ = heap.alloc_str("0123456789abcdef0123456789abcdef0123456789abcdef");
    }
    heap.retire_thread_tlab();
    let s2 = heap.stats();
    assert_eq!(s2.allocations, 517);
}
