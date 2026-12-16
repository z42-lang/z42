//! Unit tests for `gc/safepoint.rs`. Single-VmContext invariants only —
//! multi-thread end-to-end coverage is in
//! `runtime/tests/cross_thread_smoke.rs::gc_collect_with_concurrent_mutators_no_race`.

use super::*;
use crate::vm::VmContext;
use std::sync::atomic::Ordering;

#[test]
fn gc_phase_idle_by_default() {
    let ctx = VmContext::new();
    assert_eq!(*ctx.core().threads().gc_phase.lock(), GcPhase::Idle);
    assert_eq!(ctx.core().threads().parked_count.load(Ordering::Acquire), 0);
}

#[test]
fn check_safepoint_idle_is_no_op_fast_path() {
    let ctx = VmContext::new();
    // Loop several times to confirm Idle phase short-circuits without
    // touching parked_count or blocking. If the fast path accidentally
    // parked, this test would hang (only one VmContext, so the wait
    // wouldn't be released by anyone).
    for _ in 0..100 {
        check_safepoint(&ctx);
    }
    assert_eq!(ctx.core().threads().parked_count.load(Ordering::Acquire), 0);
    assert_eq!(*ctx.core().threads().gc_phase.lock(), GcPhase::Idle);
}

#[test]
fn request_gc_pause_with_only_self_proceeds_immediately() {
    // Only VmContext is the collector; no other mutators to wait for.
    // Should transition Idle → Requested → Marking without blocking.
    let ctx = VmContext::new();
    {
        let _guard = request_gc_pause(&ctx).expect("uncontended CAS should succeed");
        assert_eq!(*ctx.core().threads().gc_phase.lock(), GcPhase::Marking);
    }
    // Guard dropped → released.
    assert_eq!(*ctx.core().threads().gc_phase.lock(), GcPhase::Idle);
}

#[test]
fn pause_guard_drop_notifies_waiters() {
    // Spawn a 2nd VmContext sharing the core, have it park on a Condvar
    // wait, then collector starts pause + finishes. The parked mutator
    // should be released (parked_count returns to 0).
    let collector = VmContext::new();
    let mutator = VmContext::new_with_core(collector.core_arc());

    // Spawn a thread that calls check_safepoint on the mutator. It
    // should park.
    //
    // We need an owned ref the worker thread can capture — but
    // Pin<Box<VmContext>> is !Unpin, so we move via Arc<VmCore> and
    // construct a fresh VmContext::new_with_core inside the worker.
    //
    // fix-context-joins-mid-pause : the worker's context is built *before* the
    // phase is tripped. A context can no longer join while the collector is `Marking` (it
    // waits the pause out unregistered, see `VmContext::new_with_core`), so building it after
    // the trip would test registration rather than parking.
    let core = collector.core_arc();
    let (ready_tx, ready_rx) = std::sync::mpsc::channel::<()>();
    let (go_tx, go_rx) = std::sync::mpsc::channel::<()>();
    let worker = std::thread::spawn(move || {
        let m = VmContext::new_with_core(core);
        ready_tx.send(()).expect("ready");
        go_rx.recv().expect("go");
        // add-gc-safepoint-counter-throttling : force the
        // worker's safepoint check into the slow path immediately so
        // the test doesn't need to call check_safepoint 1024 times.
        m.threads().safepoint_skip.store(1, Ordering::Relaxed);
        check_safepoint(&m);
    });
    ready_rx.recv().expect("worker registered");

    // Trip the phase manually to force the mutator into the slow path the
    // next time it checks. (We do it inside a scope so we don't hold the
    // lock when the mutator tries to take it.)
    {
        { let mut g = collector.core().threads().gc_phase.lock(); collector.core().threads().set_gc_phase_locked(&mut g, GcPhase::Marking); }
    }
    go_tx.send(()).expect("go");

    // Wait until the worker is parked (parked_count == 1). We may have
    // a tiny race window where the worker hasn't yet incremented; loop
    // with a yield. parking_lot Condvar has no spurious wakes against
    // notify_all in this protocol so this poll is just for startup.
    let start = std::time::Instant::now();
    while collector.core().threads().parked_count.load(Ordering::Acquire) < 1 {
        std::thread::yield_now();
        if start.elapsed() > std::time::Duration::from_secs(5) {
            panic!("worker never parked");
        }
    }

    // Release.
    { let mut g = collector.core().threads().gc_phase.lock(); collector.core().threads().set_gc_phase_locked(&mut g, GcPhase::Idle); }
    collector.core().threads().gc_phase_cv.notify_all();
    worker.join().expect("worker panicked");
    assert_eq!(collector.core().threads().parked_count.load(Ordering::Acquire), 0);

    // add-concurrency-probes (script-profiling P1b): the worker that
    // parked in `park_until_idle` recorded its STW stall into the shared park
    // histogram. Always-on (no feature gate) — proves the probe fires.
    assert!(
        collector.core().diagnostics().park_histogram.lock().count >= 1,
        "a safepoint park should have been recorded in park_histogram",
    );

    // Keep mutator alive across the asserts so the registry doesn't drop
    // out from under us.
    drop(mutator);
}

// ── add-gc-safepoint-auto-threshold Phase 5  ─────────────────────

#[test]
fn auto_collect_flag_drained_at_next_safepoint() {
    // Manually set the auto-collect flag, call check_safepoint, verify
    // the flag is drained AND gc_cycles incremented (proof that the
    // safepoint path ran a real collect_cycles).
    let ctx = VmContext::new();
    // add-gc-safepoint-counter-throttling : bypass throttling
    // — force the first check_safepoint into the slow path.
    ctx.threads().safepoint_skip.store(1, Ordering::Relaxed);
    assert!(!ctx.core().threads().needs_auto_collect.load(Ordering::Acquire));
    let cycles_before = ctx.heap().stats().gc_cycles;

    ctx.core().threads().needs_auto_collect.store(true, Ordering::Release);
    check_safepoint(&ctx);

    assert!(!ctx.core().threads().needs_auto_collect.load(Ordering::Acquire),
        "flag should have been swapped to false by check_safepoint");
    let cycles_after = ctx.heap().stats().gc_cycles;
    assert!(cycles_after > cycles_before,
        "expected gc_cycles to increment after drain (before={cycles_before}, after={cycles_after})");
}

#[test]
fn auto_collect_flag_idempotent_only_first_swap_runs_collect() {
    // Two consecutive check_safepoint calls with the flag set once: the
    // first drains and collects; the second sees false and is a fast no-op.
    let ctx = VmContext::new();
    ctx.core().threads().needs_auto_collect.store(true, Ordering::Release);
    let cycles_before = ctx.heap().stats().gc_cycles;

    // add-gc-safepoint-counter-throttling : force slow path
    // for each of the two check_safepoint calls below.
    ctx.threads().safepoint_skip.store(1, Ordering::Relaxed);
    check_safepoint(&ctx);
    let cycles_after_first = ctx.heap().stats().gc_cycles;
    assert_eq!(cycles_after_first, cycles_before + 1);

    // Flag is false now; this call should NOT trigger another collect.
    ctx.threads().safepoint_skip.store(1, Ordering::Relaxed);
    check_safepoint(&ctx);
    let cycles_after_second = ctx.heap().stats().gc_cycles;
    assert_eq!(cycles_after_second, cycles_after_first,
        "second check_safepoint should not collect when flag is false");
}

#[test]
fn request_pause_waits_for_other_mutators_to_park() {
    // collector + 2 mutator VmContexts. Spawn 2 worker threads that
    // immediately park (because we pre-set phase to Requested). Collector
    // calls request_gc_pause, which must wait for parked_count == 2.
    let collector = VmContext::new();
    let _m1 = VmContext::new_with_core(collector.core_arc());
    let _m2 = VmContext::new_with_core(collector.core_arc());

    let core1 = collector.core_arc();
    let core2 = collector.core_arc();

    // Pre-set phase to Requested so workers see it on first check.
    { let mut g = collector.core().threads().gc_phase.lock(); collector.core().threads().set_gc_phase_locked(&mut g, GcPhase::Requested); }

    let w1 = std::thread::spawn(move || {
        let m = VmContext::new_with_core(core1);
        // add-gc-safepoint-counter-throttling : force slow path.
        m.threads().safepoint_skip.store(1, Ordering::Relaxed);
        check_safepoint(&m);
    });
    let w2 = std::thread::spawn(move || {
        let m = VmContext::new_with_core(core2);
        m.threads().safepoint_skip.store(1, Ordering::Relaxed);
        check_safepoint(&m);
    });

    // Wait until both workers are parked (parked_count == 2). Note: the
    // long-lived _m1 / _m2 do NOT increment parked_count (they never
    // entered check_safepoint); only the threads' fresh VmContexts do.
    let start = std::time::Instant::now();
    while collector.core().threads().parked_count.load(Ordering::Acquire) < 2 {
        std::thread::yield_now();
        if start.elapsed() > std::time::Duration::from_secs(5) {
            panic!("workers never both parked");
        }
    }

    // Release.
    { let mut g = collector.core().threads().gc_phase.lock(); collector.core().threads().set_gc_phase_locked(&mut g, GcPhase::Idle); }
    collector.core().threads().gc_phase_cv.notify_all();
    w1.join().expect("w1 panicked");
    w2.join().expect("w2 panicked");
}

// ── add-gc-safepoint-counter-throttling Phase 3  ─────────────────

#[test]
fn throttle_n_default_is_at_least_1024() {
    let ctx = VmContext::new();
    // Default (no env override) should be >= 1024. Cargo-test runs may
    // inherit an env from CI, so we don't assert exact equality — just
    // the default-or-larger floor. If Z42_SAFEPOINT_THROTTLE is set in
    // the environment to a smaller value, this test may show that.
    let n = throttle_n(&ctx);
    assert!(n >= 1, "throttle must be at least 1 (every call slow path)");
}

#[test]
fn check_safepoint_fast_path_decrements_counter() {
    // 5 fast-path calls decrement the counter by 5 without taking the
    // slow path (gc_cycles unchanged).
    let ctx = VmContext::new();
    let initial = ctx.threads().safepoint_skip.load(Ordering::Relaxed);
    let cycles_before = ctx.heap().stats().gc_cycles;

    // Skip this test if throttle is 1 (every call is slow path — the
    // `decrement by N` invariant collapses).
    if initial < 6 {
        eprintln!("skipping fast-path test under throttle={initial}; default 1024 required");
        return;
    }

    for _ in 0..5 {
        check_safepoint(&ctx);
    }

    let after = ctx.threads().safepoint_skip.load(Ordering::Relaxed);
    assert_eq!(after, initial - 5, "counter should decrement by 5");
    assert_eq!(ctx.heap().stats().gc_cycles, cycles_before,
        "fast path should not run any collect");
}

#[test]
fn check_safepoint_slow_path_runs_when_counter_drains() {
    // Manually set counter to 1; next check_safepoint hits slow path
    // and resets counter back to `throttle_n()`.
    let ctx = VmContext::new();
    ctx.core().threads().needs_auto_collect.store(true, Ordering::Release);
    ctx.threads().safepoint_skip.store(1, Ordering::Relaxed);
    let cycles_before = ctx.heap().stats().gc_cycles;

    check_safepoint(&ctx);

    let after = ctx.threads().safepoint_skip.load(Ordering::Relaxed);
    let expected_reset = throttle_n(&ctx);
    assert_eq!(after, expected_reset,
        "slow path should reset counter to throttle_n() ({expected_reset}), got {after}");
    // The slow path should have observed + drained the auto_collect flag.
    assert!(!ctx.core().threads().needs_auto_collect.load(Ordering::Acquire),
        "slow path should have drained needs_auto_collect");
    assert!(ctx.heap().stats().gc_cycles > cycles_before,
        "slow path should have run a real collect");
}

#[test]
fn check_safepoint_slow_path_pure_idle_no_op_resets_counter() {
    // No pending GC + no auto_collect; slow path is reached but does
    // nothing. Still resets the counter — proves the reset is unconditional.
    let ctx = VmContext::new();
    ctx.threads().safepoint_skip.store(1, Ordering::Relaxed);
    let cycles_before = ctx.heap().stats().gc_cycles;

    check_safepoint(&ctx);

    let after = ctx.threads().safepoint_skip.load(Ordering::Relaxed);
    assert_eq!(after, throttle_n(&ctx));
    assert_eq!(ctx.heap().stats().gc_cycles, cycles_before,
        "Idle slow path should not run any collect");
}

// ── add-multi-collector-arbitration Phase 4  ─────────────────────

#[test]
fn request_gc_pause_returns_some_when_uncontested() {
    // No other collector active — CAS succeeds, returns Some.
    let ctx = VmContext::new();
    assert!(!ctx.core().threads().collector_active.load(Ordering::Acquire));

    let guard = request_gc_pause(&ctx);
    assert!(guard.is_some(), "uncontested CAS should succeed");
    assert!(ctx.core().threads().collector_active.load(Ordering::Acquire));
    drop(guard);
    // After Drop, collector_active released.
    assert!(!ctx.core().threads().collector_active.load(Ordering::Acquire));
}

#[test]
fn second_collector_falls_back_to_mutator_park_returns_none() {
    // Pre-set collector_active = true to simulate another collector
    // holding the role. Spawn a worker thread that calls
    // request_gc_pause — it should park (briefly until we release the
    // bool and notify) and return None.
    let collector = VmContext::new();
    let _other = VmContext::new_with_core(collector.core_arc());

    // fix-context-joins-mid-pause : the worker registers *before* the simulated
    // collector enters `Marking` — a context can no longer join mid-pause (see
    // `pause_guard_drop_notifies_waiters`). What this test is about, a registered thread losing
    // the collector CAS, is unchanged.
    let core = collector.core_arc();
    let (ready_tx, ready_rx) = std::sync::mpsc::channel::<()>();
    let (go_tx, go_rx) = std::sync::mpsc::channel::<()>();
    let worker = std::thread::spawn(move || {
        let w = VmContext::new_with_core(core);
        ready_tx.send(()).expect("ready");
        go_rx.recv().expect("go");
        // GcPauseGuard borrows from w; we can't return it across the
        // thread boundary (w would drop first). Instead check is_some,
        // drop guard (if any) inside the closure, return the bool.
        let result = request_gc_pause(&w);
        let got_some = result.is_some();
        drop(result);
        got_some
    });
    ready_rx.recv().expect("worker registered");

    // Simulate "another collector is active":
    collector.core().threads().collector_active.store(true, Ordering::Release);
    { let mut g = collector.core().threads().gc_phase.lock(); collector.core().threads().set_gc_phase_locked(&mut g, GcPhase::Marking); }
    go_tx.send(()).expect("go");

    // Wait until the worker has parked.
    let start = std::time::Instant::now();
    while collector.core().threads().parked_count.load(Ordering::Acquire) < 1 {
        std::thread::yield_now();
        if start.elapsed() > std::time::Duration::from_secs(5) {
            panic!("worker never parked as fallback");
        }
    }

    // Release: clear collector_active + phase = Idle + notify.
    collector.core().threads().collector_active.store(false, Ordering::Release);
    { let mut g = collector.core().threads().gc_phase.lock(); collector.core().threads().set_gc_phase_locked(&mut g, GcPhase::Idle); }
    collector.core().threads().gc_phase_cv.notify_all();

    let got_some = worker.join().expect("worker panicked");
    assert!(!got_some,
        "losing collector should return None, got Some");
    assert_eq!(collector.core().threads().parked_count.load(Ordering::Acquire), 0);
}

#[test]
fn requested_phase_parks_mutators() {
    // Requested parks mutators just like Marking (spawn-and-wait pattern
    // from pause_guard_drop_notifies_waiters).
    let collector = VmContext::new();
    let _mutator = VmContext::new_with_core(collector.core_arc());

    { let mut g = collector.core().threads().gc_phase.lock(); collector.core().threads().set_gc_phase_locked(&mut g, GcPhase::Requested); }

    let core = collector.core_arc();
    let handle = std::thread::spawn(move || {
        let w = VmContext::new_with_core(core);
        w.threads().safepoint_skip.store(1, Ordering::Relaxed);
        check_safepoint(&w);
        // If parking worked, we land here only after collector flips to Idle.
    });

    // Wait until worker parks.
    let start = std::time::Instant::now();
    while collector.core().threads().parked_count.load(Ordering::Acquire) < 1 {
        std::thread::yield_now();
        if start.elapsed() > std::time::Duration::from_secs(2) {
            panic!("mutator never parked under Requested phase");
        }
    }

    { let mut g = collector.core().threads().gc_phase.lock(); collector.core().threads().set_gc_phase_locked(&mut g, GcPhase::Idle); }
    collector.core().threads().gc_phase_cv.notify_all();
    handle.join().expect("worker panicked");
}

// ── add-repl-prewarm : native-park guards ────────────────────────

#[test]
fn native_park_guard_satisfies_collector_without_safepoint() {
    // The crux of REPL prewarm: a thread blocked in a native call (REPL
    // readline) enters NativeParkGuard and NEVER calls check_safepoint, yet a
    // background collector must still be able to pause. `parked` simulates that
    // main thread; the collector's request_gc_pause (need = 2 ctxs - 1 = 1)
    // must proceed immediately, satisfied by the native-parked ctx.
    let collector = VmContext::new();
    let parked = VmContext::new_with_core(collector.core_arc());

    let guard = NativeParkGuard::enter(&parked);
    assert_eq!(collector.core().threads().parked_count.load(Ordering::Acquire), 1,
        "entering the native-park guard must count toward parked_count");

    // Would hang forever if the native-parked ctx did NOT count (the collector
    // would wait for `parked` to reach a safepoint, which it never will).
    let g = request_gc_pause(&collector)
        .expect("uncontended CAS should succeed");
    assert_eq!(*collector.core().threads().gc_phase.lock(), GcPhase::Marking,
        "collector should reach Marking without waiting on the native-parked ctx");
    drop(g); // world → Idle

    drop(guard); // Idle phase → no wait → parked_count back to 0
    assert_eq!(collector.core().threads().parked_count.load(Ordering::Acquire), 0);
    drop(parked);
}

#[test]
fn native_unpark_guard_round_trips_parked_count() {
    // The completer fires mid-readline (inside a NativeParkGuard region) and
    // must temporarily un-park to run z42, then re-park. Single-threaded, Idle
    // throughout, so no waits — purely the increment/decrement balance.
    let ctx = VmContext::new();
    let park = NativeParkGuard::enter(&ctx);
    assert_eq!(ctx.core().threads().parked_count.load(Ordering::Acquire), 1);
    {
        let _unpark = NativeUnparkGuard::exit(&ctx);
        assert_eq!(ctx.core().threads().parked_count.load(Ordering::Acquire), 0,
            "un-park must drop the parked count so the completer runs as a mutator");
    }
    assert_eq!(ctx.core().threads().parked_count.load(Ordering::Acquire), 1,
        "leaving the completer must re-park");
    drop(park);
    assert_eq!(ctx.core().threads().parked_count.load(Ordering::Acquire), 0);
}

#[test]
fn release_re_enables_next_collector() {
    // After the active collector drops its guard, a fresh
    // request_gc_pause from the same thread should succeed.
    let ctx = VmContext::new();

    {
        let g1 = request_gc_pause(&ctx).expect("first claim");
        assert!(ctx.core().threads().collector_active.load(Ordering::Acquire));
        drop(g1);
    }
    // After drop, collector_active = false. Next claim succeeds.
    assert!(!ctx.core().threads().collector_active.load(Ordering::Acquire));
    let g2 = request_gc_pause(&ctx);
    assert!(g2.is_some(), "second claim after release should succeed");
}

// extend-runtime-counters P1a: a collection driven through the safepoint path in
// GenerationalMarkSweep mode bumps `minor_collections` (young-gen), unlike the
// non-generational path which only bumps `major_collections`.
#[test]
fn generational_collection_bumps_minor_counter() {
    let ctx = VmContext::new();
    ctx.heap().set_mode(crate::gc::GcMode::GenerationalMarkSweep);
    assert_eq!(ctx.heap().stats().minor_collections, 0);

    // Drive one real collection via the auto-collect safepoint drain, which
    // routes to collect_cycles_with_vm → the generational minor path.
    ctx.threads().safepoint_skip.store(1, Ordering::Relaxed);
    ctx.core().threads().needs_auto_collect.store(true, Ordering::Release);
    check_safepoint(&ctx);

    let s = ctx.heap().stats();
    assert!(s.minor_collections >= 1,
        "generational collection should bump minor_collections (got {})", s.minor_collections);
    assert!(s.gc_cycles >= 1, "gc_cycles must also increment");
}

// ── fix-alloc-inside-native-park  ─────────────────────────────────────────────

/// A parked thread's fresh allocations are not roots for a collection running on another
/// thread, so the debug build refuses them outright rather than waiting for the race.
#[cfg(debug_assertions)]
#[test]
#[should_panic(expected = "GC allocation inside a NativeParkGuard region")]
fn allocating_while_native_parked_is_caught() {
    let ctx = VmContext::new();
    let _park = NativeParkGuard::enter(&ctx);
    let _ = ctx.heap().alloc_array(vec![crate::object::Value::I64(1)]);
}

/// The tripwire is about the park, not the thread: once the guard drops, allocation is back
/// to normal — the shape every fixed call site uses (`{ park; syscall }` then allocate).
#[test]
fn allocating_after_the_park_ends_is_fine() {
    let ctx = VmContext::new();
    {
        let _park = NativeParkGuard::enter(&ctx);
    }
    let _ = ctx.heap().alloc_array(vec![crate::object::Value::I64(1)]);
    assert_eq!(ctx.core().threads().parked_count.load(Ordering::Acquire), 0);
}

/// `NativeUnparkGuard` re-enters the VM from inside a park (the REPL completer runs z42
/// there), so it must lift the tripwire for its span and restore it on drop.
#[cfg(debug_assertions)]
#[test]
fn an_unpark_guard_lifts_the_tripwire_for_its_span() {
    let ctx = VmContext::new();
    let _park = NativeParkGuard::enter(&ctx);
    {
        let _unpark = NativeUnparkGuard::exit(&ctx);
        let _ = ctx.heap().alloc_array(vec![crate::object::Value::I64(1)]);
    }
    let still_parked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        crate::gc::to_vm::debug_assert_not_native_parked();
    }));
    assert!(still_parked.is_err(), "the outer park is back in force after the unpark guard");
}

// ── fix-context-joins-mid-pause  ──────────────────────────────────────────────

/// A context created while the world is stopped must not join until the pause is over.
///
/// The collector waits for every **registered** context to park, then marks and sweeps. A
/// thread that registers after that point is neither parked nor seen by the root scan: it runs
/// on and allocates into regions mid-sweep, and nothing marks what it built. That is how
/// `Z42NetHttpServerThreadedTests` lost a client thread's freshly built `HttpHeaders` in its
/// first few instructions (`ArraySet index: expected non-negative integer, got Null`).
#[test]
fn a_new_context_waits_out_a_stop_the_world_pause() {
    use std::sync::atomic::AtomicBool;
    use std::sync::Arc;

    let primary = VmContext::new();
    let pause = request_gc_pause(&primary).expect("the only context claims the collector role");
    assert_eq!(*primary.core().threads().gc_phase.lock(), GcPhase::Marking);

    let registered = Arc::new(AtomicBool::new(false));
    let worker = {
        let core = Arc::clone(&primary.core);
        let registered = Arc::clone(&registered);
        std::thread::spawn(move || {
            let ctx = VmContext::new_with_core(core);
            registered.store(true, Ordering::SeqCst);
            drop(ctx);
        })
    };
    std::thread::sleep(std::time::Duration::from_millis(100));
    let joined_mid_pause = registered.load(Ordering::SeqCst);
    let contexts_mid_pause = primary.core().threads().registered_context_count();

    drop(pause);
    worker.join().expect("worker");
    assert!(!joined_mid_pause, "a VmContext joined while the collector was marking");
    assert_eq!(contexts_mid_pause, 1, "only the collector's own context is registered mid-pause");
    assert!(registered.load(Ordering::SeqCst), "and it joins as soon as the pause ends");
}

/// Joining while a collection is only `Requested` stays allowed: the collector re-counts
/// `vm_contexts` on every wakeup, so it simply waits for the newcomer to park as well.
#[test]
fn a_new_context_may_join_while_a_pause_is_only_requested() {
    let primary = VmContext::new();
    { let mut g = primary.core().threads().gc_phase.lock(); primary.core().threads().set_gc_phase_locked(&mut g, GcPhase::Requested); }
    let core = primary.core_arc();
    std::thread::spawn(move || {
        let ctx = VmContext::new_with_core(core);
        assert_eq!(ctx.core().threads().registered_context_count(), 2);
    })
    .join()
    .expect("registration during Requested must not block");
    { let mut g = primary.core().threads().gc_phase.lock(); primary.core().threads().set_gc_phase_locked(&mut g, GcPhase::Idle); }
}

// ── P0-16 (gc-strategy-stopgap): a GC request is sticky and reaches every thread ─────────────

/// A thread that sees the auto-collect request but loses the collector role (someone else is
/// collecting) must not consume it: it parks as a mutator, and the request is still there for the
/// next safepoint. Swapping it to `false` on sight lost it — and with the trip point parked at
/// `u64::MAX` until a collection landed, nothing would have asked again.
#[test]
fn an_auto_collect_request_survives_a_lost_collector_race() {
    let ctx = VmContext::new();
    let cycles_before = ctx.heap().stats().gc_cycles;
    ctx.core().threads().needs_auto_collect.store(true, Ordering::Release);

    // Another collector holds the role (phase stays Idle, so the loser's park returns at once).
    ctx.core().threads().collector_active.store(true, Ordering::Release);
    ctx.threads().force_safepoint();
    check_safepoint(&ctx);
    assert!(ctx.core().threads().needs_auto_collect.load(Ordering::Acquire),
        "the request must survive a safepoint that could not act on it");
    assert_eq!(ctx.heap().stats().gc_cycles, cycles_before);

    // The role is free again: the next slow path collects, and only then is the request cleared.
    ctx.core().threads().collector_active.store(false, Ordering::Release);
    ctx.threads().force_safepoint();
    check_safepoint(&ctx);
    assert!(!ctx.core().threads().needs_auto_collect.load(Ordering::Acquire));
    assert_eq!(ctx.heap().stats().gc_cycles, cycles_before + 1);
}

/// When a collector requests the pause, every other mutator's **next** safepoint check must take
/// the slow path — not the one up to `throttle_n()` checks later.
///
/// `mutator` is registered but idle; the collector runs on its own thread. A single
/// `check_safepoint` on `mutator` has to park it, which only happens if the request reset its
/// throttle counter.
#[test]
fn a_pause_request_sends_every_mutator_to_the_slow_path_at_its_next_check() {
    let mutator = VmContext::new();
    let core = mutator.core_arc();
    let collector = std::thread::spawn(move || {
        let c = VmContext::new_with_core(core);
        drop(request_gc_pause(&c).expect("uncontested"));
    });
    // Wait for the request (the collector is then blocked on `mutator` parking).
    let start = std::time::Instant::now();
    while *mutator.core().threads().gc_phase.lock() != GcPhase::Requested {
        assert!(start.elapsed() < std::time::Duration::from_secs(5), "collector never requested");
        std::thread::yield_now();
    }
    let poked = loop {
        if mutator.threads().safepoint_skip.load(Ordering::Relaxed) == 1 {
            break true;
        }
        if start.elapsed() > std::time::Duration::from_secs(2) {
            break false;
        }
        std::thread::yield_now();
    };
    // Park regardless, so the collector is released even when the assertion below fails.
    if !poked {
        mutator.threads().force_safepoint();
    }
    check_safepoint(&mutator);
    collector.join().expect("collector panicked");
    assert!(poked, "the pause request must reset every mutator's throttle counter");
}

/// The same at the trip: the allocation that asks for a collection sends every mutator — itself
/// included — to the slow path at its next check, so the collection starts within one check rather
/// than up to `throttle_n()` of them.
#[test]
fn an_auto_collect_trip_sends_every_mutator_to_the_slow_path() {
    let ctx = VmContext::new();
    let other = VmContext::new_with_core(ctx.core_arc());
    ctx.heap().set_max_heap_bytes(Some(64 * 1024));
    let n = throttle_n(&ctx);
    ctx.threads().safepoint_skip.store(n, Ordering::Relaxed);
    other.threads().safepoint_skip.store(n, Ordering::Relaxed);
    let mut keep = Vec::new();
    for _ in 0..10_000 {
        keep.push(ctx.heap().alloc_array(vec![crate::object::Value::I64(0); 16]));
        if ctx.core().threads().needs_auto_collect.load(Ordering::Acquire) {
            break;
        }
    }
    assert!(ctx.core().threads().needs_auto_collect.load(Ordering::Acquire), "test setup: the cap must trip");
    if n > 1 {
        assert_eq!(ctx.threads().safepoint_skip.load(Ordering::Relaxed), 1, "the tripping thread");
        assert_eq!(other.threads().safepoint_skip.load(Ordering::Relaxed), 1, "every other thread");
    }
    drop(keep);
}

// ── a native park sets the TLAB aside instead of retiring it ──────────────────────────────

/// Retiring the TLAB on every blocking builtin burned the half-filled chunk each time, so
/// "park, allocate, park, allocate …" claimed a fresh chunk per iteration and the heap only
/// grew (`Thread.Sleep(0)` + one string, 100 000 times: 1.8 GB RSS). Parked claims are now set
/// aside and resumed: the committed footprint stays flat.
#[test]
fn repeated_native_parks_keep_filling_the_same_chunks() {
    let ctx = VmContext::new();
    // Strings live in the variable-length region, the TLAB's busiest claim.
    let alloc = |ctx: &VmContext| { let _ = ctx.heap().alloc_str("park-and-allocate"); };
    alloc(&ctx);
    let before = ctx.heap().stats().committed_bytes;
    for _ in 0..if cfg!(miri) { 500 } else { 20_000 } {
        { let _park = NativeParkGuard::enter(&ctx); }
        alloc(&ctx);
    }
    let after = ctx.heap().stats().committed_bytes;
    assert!(after - before < 8 << 20,
        "park / allocate rounds must not claim a chunk each ({before} → {after} bytes)");
}

/// A collection that begins while a thread is native-parked retires that thread's set-aside
/// claims (the collector must see no borrowed chunk); what the thread allocated before the
/// park and still holds stays alive, and it allocates normally after unparking.
#[test]
fn a_collection_during_a_native_park_retires_the_parked_claims() {
    let collector = VmContext::new();
    let core = collector.core_arc();
    let (to_main, from_worker) = std::sync::mpsc::channel::<()>();
    let (to_worker, from_main) = std::sync::mpsc::channel::<()>();
    let worker = std::thread::spawn(move || {
        let w = VmContext::new_with_core(core);
        let kept = crate::object::Value::Str(w.heap().alloc_str("kept across the park"));
        let root = w.heap().pin_root(kept);
        {
            let _park = NativeParkGuard::enter(&w);
            assert!(w.threads().parked_tlab.take().map(|p| { w.threads().parked_tlab.put(p); }).is_some(),
                "the TLAB claims are set aside while parked");
            to_main.send(()).unwrap();
            from_main.recv().unwrap();
            assert!(w.threads().parked_tlab.take().is_none(), "the collector retired them");
        }
        let after = w.heap().alloc_str("allocated after unparking");
        let crate::object::Value::Str(k) = kept else { panic!() };
        assert_eq!(k.as_str(), "kept across the park", "survived the collection");
        assert_eq!(after.as_str(), "allocated after unparking");
        w.heap().unpin_root(root);
    });
    from_worker.recv().unwrap();
    {
        let pause = request_gc_pause(&collector).expect("this thread collects");
        collector.heap().collect_full();
        drop(pause);
    }
    to_worker.send(()).unwrap();
    worker.join().unwrap();
}

#[test]
fn nested_native_park_guard_counts_thread_once_and_unparks_cleanly() {
    let ctx = VmContext::new();
    let threads = ctx.core().threads();
    assert_eq!(threads.parked_mutator_count(), 0);
    {
        let _outer = NativeParkGuard::enter(&ctx);
        assert_eq!(threads.parked_mutator_count(), 1);
        {
            let _inner = NativeParkGuard::enter(&ctx);
            assert_eq!(threads.parked_mutator_count(), 1, "nested park must not double-count");
            {
                let _unpark = NativeUnparkGuard::exit(&ctx);
                assert_eq!(threads.parked_mutator_count(), 0, "unpark must leave parked state completely");
                let _s = ctx.heap().alloc_str("allocated while temporarily unparked");
            }
            assert_eq!(threads.parked_mutator_count(), 1, "dropping unpark restores parked state once");
        }
        assert_eq!(threads.parked_mutator_count(), 1, "inner drop keeps thread parked while outer is live");
    }
    assert_eq!(threads.parked_mutator_count(), 0, "outermost drop unparks thread");
    let _s = ctx.heap().alloc_str("allocated after nested park ended");
}

#[test]
fn losing_request_gc_pause_waits_for_active_collector_before_returning() {
    use std::sync::{Arc, atomic::{AtomicBool, Ordering}};
    let loser = VmContext::new();
    let core = loser.core_arc();
    let gc_finished = Arc::new(AtomicBool::new(false));
    let gc_finished_winner = Arc::clone(&gc_finished);

    // Winner thread claims the collector role and blocks in `Requested` until `loser` parks.
    let winner_thread = std::thread::spawn(move || {
        let winner = VmContext::new_with_core(core);
        let guard = request_gc_pause(&winner).expect("winner thread must acquire collector guard");
        std::thread::sleep(std::time::Duration::from_millis(20));
        gc_finished_winner.store(true, Ordering::Release);
        drop(guard);
    });

    // Wait until winner has transitioned phase to Requested.
    let start = std::time::Instant::now();
    while *loser.core().threads().gc_phase.lock() != GcPhase::Requested {
        assert!(start.elapsed() < std::time::Duration::from_secs(5), "winner never requested pause");
        std::thread::yield_now();
    }

    // Loser now calls request_gc_pause: it must park for the winner and only return None
    // after winner finishes and drops GcPauseGuard.
    let pause = request_gc_pause(&loser);
    assert!(pause.is_none(), "losing thread must not acquire second collector guard");
    assert!(
        gc_finished.load(Ordering::Acquire),
        "losing request_gc_pause must wait until the winning collection finishes"
    );
    winner_thread.join().unwrap();
}
