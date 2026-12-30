//! GC safepoint protocol (add-gc-safepoint).
//!
//! Cooperative polling safepoint for the interp dispatch loop. Mutators
//! call [`check_safepoint`] at strategic points (function entry, backward
//! branches, Call return). The GC driver calls [`request_gc_pause`] which
//! blocks until every other `VmContext` has parked, runs mark+sweep while
//! holding the returned [`GcPauseGuard`], then drops the guard to release
//! everyone.
//!
//! State machine:
//!
//! ```text
//! Idle ──(request_gc_pause)──▶ Requested ──(all parked)──▶ Marking
//!   ▲                                                          │
//!   └────────────(GcPauseGuard::drop)────────────────────────  │
//! ```
//!
//! Mutators sleep on `gc_phase_cv` until phase returns to `Idle`. The
//! collector also sleeps on the same Condvar while waiting for `parked_count`
//! to reach `vm_contexts.len() - 1` (collector itself is excluded). The
//! collector re-reads `vm_contexts.len()` on each wakeup so a new VmContext
//! registered mid-pause doesn't strand the collector.
//!
//! v0 scope: interp only. JIT-compiled code lacks the Rust-level instrumentation
//! point — covered by follow-up `add-gc-safepoint-jit` (see Decision 5 in
//! `变更 add-gc-safepoint/design.md`).

use crate::gc::walk::PausedHeap;
use crate::vm::{VmContext, VmCore};
use std::sync::atomic::Ordering;

/// How long a collector waits for stragglers before poking every unparked mutator again
/// (see [`poke_safepoints`]).
const REPOKE_INTERVAL: std::time::Duration = std::time::Duration::from_millis(1);

/// **P0-16 (gc-strategy-stopgap)**: send every registered mutator's **next** `check_safepoint`
/// down the slow path, by resetting its throttle counter to 1 — the cross-thread twin of
/// [`super::ThreadLocalState::force_safepoint`].
///
/// Called when a collection is requested (the auto-collect trip raises `needs_auto_collect`) and
/// when a collector asks for the pause. Without it each mutator only looks at either after its
/// throttle counter runs out — up to `Z42_SAFEPOINT_THROTTLE` checks later, per thread, on top of
/// each other.
///
/// A poke can be overwritten if a mutator already loaded the counter for the
/// plain load/store decrement in [`check_safepoint`]. That is why the collector re-pokes while it waits ([`REPOKE_INTERVAL`]); a lost poke
/// at the trip costs at most the throttle, as before, because the request itself is sticky.
pub(super) fn poke_safepoints(core: &VmCore) {
    core.threads().visit_contexts(|ctx| ctx.threads().force_safepoint());
}

/// Resolved throttle shared by a VM and its workers.
pub(crate) fn throttle_n(ctx: &VmContext) -> u32 {
    ctx.core().threads().safepoint_throttle
}

/// Current GC phase observed by mutators at safepoint checks.
///
/// Every pause — a STW collect, a minor, one slice of an incremental major —
/// has the same shape:
///
/// ```text
///   Idle ─►Requested─►Marking─►Idle
///                       ▲
///                       │ (mutators parked throughout Marking)
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub(super) enum GcPhase {
    /// No GC in progress; mutators run normally.
    Idle = 0,
    /// Collector has requested a pause; mutators must park at the next safepoint.
    Requested = 1,
    /// The collector holds the pause and does its work; mutators parked.
    Marking = 2,
}

/// Fast-path safepoint check called from interp hot path.
///
/// **add-gc-safepoint-counter-throttling **: the Mutex-lock +
/// phase-check + auto-collect-drain logic only runs every [`throttle_n`] th
/// call (default 1024). Worker liveness under a GC request is bounded by N
/// iterations × per-iter cost — at typical z42 hot-loop iter (~50ns) this caps
/// GC pause latency at ~50us, far below actual collect time.
///
/// **inline-jit-safepoint-check **: the fast path is a plain
/// `load + store` decrement (NOT `fetch_sub`). `safepoint_skip` is
/// updated by the owning mutator on the fast path. A cross-thread poke uses
/// [`super::ThreadLocalState::force_safepoint`] to request an earlier slow-path
/// check. The sticky request and collector re-pokes tolerate a lost poke, so
/// the fast path needs no atomic read-modify-write. This lets the JIT inline the
/// path as two bare `mov`s (see `jit::translate::emit_safepoint_check`) instead
/// of a helper call — the RMW form couldn't inline (`atomic_rmw` panicked on
/// x86_64) and cost a `LOCK`-prefixed instruction per hot-loop back-edge.
/// A missed cross-thread `force_safepoint` poke is bounded by throttle N, the
/// same latency ceiling the throttle already imposes.
#[inline]
pub fn check_safepoint(ctx: &VmContext) {
    // Fast path: plain (non-RMW) relaxed decrement. If the counter was > 1
    // before, we still have work to do before probing the real state.
    let prev = ctx.threads().safepoint_skip.load(Ordering::Relaxed);
    ctx.threads().safepoint_skip.store(prev.wrapping_sub(1), Ordering::Relaxed);
    if prev > 1 {
        return;
    }
    check_safepoint_slow(ctx);
}

/// Reset the countdown after a poll reaches the slow path, then coordinate a
/// pause or drain pending work. Interpreter and native code converge here.
///
/// **add-gc-safepoint-auto-threshold **: when phase is Idle
/// but the heap's pressure-trip path has set `needs_auto_collect = true`,
/// the calling thread runs a stop-the-world collect under [`request_gc_pause`].
/// If multiple threads see the flag, the collector-role CAS in
/// `request_gc_pause` picks one; the rest park as mutators. The flag stays set
/// until the winner holds the pause (P0-16: sticky — see `take_collect_request`).
#[inline(never)]
pub(crate) fn check_safepoint_slow(ctx: &VmContext) {
    ctx.threads().safepoint_skip.store(throttle_n(ctx), Ordering::Relaxed);
    if !ctx.core().threads().gc_phase_is_idle_fast() {
        park_until_idle(ctx);
        return;
    }
    // Idle phase — serve a pending auto-collect request if any. **Sticky** (P0-16): it is only
    // *read* here; the collector clears it once it holds the pause (`take_collect_request`), so a
    // thread that loses the collector role below leaves it set for the next safepoint instead of
    // consuming it.
    if ctx.core().threads().needs_auto_collect.load(Ordering::Acquire) {
        // collect_cycles_with_vm takes the pause (`request_gc_pause`)
        // and lets the heap pick the work for its mode.
        ctx.heap().collect_cycles_with_vm(ctx);
    }

    // Observation polls on the throttled slow path, after the collection phase lock is released.
    (ctx.core().threads().slow_path_poll)(ctx);
}

/// Slow path — the mutator parks on the Condvar until the collector
/// releases the world (phase back to `Idle`).
fn park_until_idle(ctx: &VmContext) {
    // add-gc-tlab (stage 2, D5): retire this thread's TLAB BEFORE signalling
    // parked — the collector proceeds to mark/sweep once parked_count reaches
    // its target, and must see a fully-merged region with no chunk still
    // borrowed (mid-fill) by this thread. Retire takes the region locks briefly;
    // the collector is only waiting on parked_count here (holds no region lock),
    // so no deadlock. Idempotent when the TLAB is already unbound.
    ctx.heap().retire_thread_tlab();
    let phase = ctx.core().threads().gc_phase.lock();
    park_until_idle_locked(ctx, phase);
}

/// Completes parking once the caller has already retired its TLAB and acquired
/// `gc_phase`. Holding `gc_phase` before `notify_all` prevents lost wakeups with
/// `parking_lot::Condvar`, and decrementing `parked_count` before dropping the
/// lock serializes resume against the next collector's check.
fn park_until_idle_locked(
    ctx: &VmContext,
    mut phase: parking_lot::MutexGuard<'_, GcPhase>,
) {
    // add-concurrency-probes (script-profiling P1b): time how long
    // this mutator stays parked (STW stall as seen by the stopped thread).
    // On wasm32, `std::time::Instant::now()` panics unconditionally.
    #[cfg(not(target_arch = "wasm32"))]
    let park_start = std::time::Instant::now();
    ctx.core().threads().parked_count.fetch_add(1, Ordering::AcqRel);
    ctx.core().threads().gc_phase_cv.notify_all();
    while matches!(*phase, GcPhase::Requested | GcPhase::Marking) {
        ctx.core().threads().gc_phase_cv.wait(&mut phase);
    }
    ctx.core().threads().parked_count.fetch_sub(1, Ordering::AcqRel);
    drop(phase);
    // Record park duration AFTER releasing the phase lock (park_histogram is a
    // distinct lock; recording here can't deadlock the collector). Saturating
    // µs cast is fine — a single park never approaches u64 µs.
    #[cfg(not(target_arch = "wasm32"))]
    ctx.core().diagnostics()
        .park_histogram
        .lock()
        .record(park_start.elapsed().as_micros() as u64);
}

// ── add-repl-prewarm : GC-safe park around a blocking native call ──
//
// A mutator that blocks in a native call (REPL rustyline `readline`) never
// reaches a bytecode safepoint, so a background collector on another thread
// would wait forever for it to park. These helpers let such a thread count as
// "parked" for the whole blocking span — its z42 roots are frozen while it sits
// in native code, so the collector can scan them safely (the classic
// JVM `_thread_in_native` / Go `entersyscall` transition). Same `parked_count`
// + `gc_phase_cv` machinery as `park_until_idle`; no new synchronization.

/// Debug-build tripwire for the other half of that rule: a parked thread's frame stack is
/// read by the collector without synchronization (`FrameStack::scan_parked`), so the thread
/// must not push or pop frames until the park ends. Called by `FrameStack::push` / `pop`.
#[inline]
pub(crate) fn debug_assert_frame_change_not_parked() {
    #[cfg(debug_assertions)]
    {
        let depth = crate::gc::to_vm::allocation_suspension_depth();
        assert!(
            depth == 0,
            "z42 frame pushed / popped inside a NativeParkGuard region: a collector may be \
             scanning this thread's frame stack. End the park (or use NativeUnparkGuard) \
             before running z42 code — see threads/safepoint.rs"
        );
    }
}

/// Publish the 0 -> >0 native-park transition: set aside TLAB claims, bump
/// `parked_count` exactly once for this thread, and wake any waiting collector.
fn publish_native_park(ctx: &VmContext) {
    #[cfg(feature = "interp")]
    ctx.core().exec().task_runtime.on_mutator_park_enter(ctx.exec());
    // Set TLAB claims aside rather than retiring on every blocking call; a collector
    // starting while we are parked retires them on our behalf (`request_gc_pause`).
    ctx.heap().park_thread_tlab(&ctx.threads().parked_tlab);
    // Dekker pair with `request_gc_pause`: `parked_count.fetch_add(SeqCst)` followed by
    // `gc_phase_fast.load(SeqCst)` guarantees either the collector observes our increment
    // or we observe non-Idle and wake it under `gc_phase`. When Idle, avoid taking the
    // global `gc_phase` mutex and broadcasting `gc_phase_cv.notify_all()`.
    ctx.core().threads().parked_count.fetch_add(1, Ordering::SeqCst);
    if ctx.core().threads().gc_phase_fast.load(Ordering::SeqCst) != GcPhase::Idle as u8 {
        let _phase = ctx.core().threads().gc_phase.lock();
        ctx.core().threads().gc_phase_cv.notify_all();
    }
}

/// Publish the >0 -> 0 native-unpark transition: wait out any active GC pause
/// before resuming mutation, reclaim any unretired TLAB claims, and decrement
/// `parked_count` under the phase lock.
fn publish_native_unpark(ctx: &VmContext) {
    let mut phase = ctx.core().threads().gc_phase.lock();
    while matches!(*phase, GcPhase::Requested | GcPhase::Marking) {
        ctx.core().threads().gc_phase_cv.wait(&mut phase);
    }
    // Still counted parked and holding the phase lock: no collector can be retiring our
    // set-aside claims now, nor start to before we are unparked.
    ctx.heap().unpark_thread_tlab(&ctx.threads().parked_tlab);
    ctx.core().threads().parked_count.fetch_sub(1, Ordering::AcqRel);
    drop(phase);
}

/// Enter the parked state: tracks per-thread nesting depth so nested guards count
/// this mutator at most once in `parked_count`. Caller must NOT mutate z42 roots
/// or allocate until the matching [`native_park_decr`] — enforced in debug builds
/// by [`crate::gc::to_vm::debug_assert_not_native_parked`].
fn native_park_incr(ctx: &VmContext) {
    let prev = ctx.threads().park_depth.fetch_add(1, Ordering::Relaxed);
    crate::gc::to_vm::suspend_allocations();
    if prev == 0 {
        publish_native_park(ctx);
    }
}

/// Leave one nesting level of the parked state. Only the outermost `1 -> 0`
/// transition waits out any in-flight STW window and decrements `parked_count`.
fn native_park_decr(ctx: &VmContext) {
    let prev = ctx.threads().park_depth.load(Ordering::Relaxed);
    debug_assert!(prev > 0, "unbalanced native_park_decr");
    if prev == 0 {
        return;
    }
    ctx.threads().park_depth.store(prev - 1, Ordering::Relaxed);
    if prev == 1 {
        publish_native_unpark(ctx);
        #[cfg(feature = "interp")]
        ctx.core().exec().task_runtime.on_mutator_park_exit(ctx.exec());
    }
    crate::gc::to_vm::resume_allocations();
}

/// RAII: marks the calling `VmContext` GC-safe for the duration of a blocking
/// native call. Nested guards are safe and contribute at most 1 to `parked_count`.
pub(crate) struct NativeParkGuard<'a> {
    ctx: &'a VmContext,
}

impl<'a> NativeParkGuard<'a> {
    pub(crate) fn enter(ctx: &'a VmContext) -> Self {
        native_park_incr(ctx);
        NativeParkGuard { ctx }
    }
}

impl Drop for NativeParkGuard<'_> {
    fn drop(&mut self) {
        native_park_decr(self.ctx);
    }
}

/// RAII inverse of [`NativeParkGuard`]: temporarily leaves the parked state so a
/// ctx already inside one or more `NativeParkGuard` regions can re-enter the VM.
/// Drop restores the full prior nesting depth and re-parks once.
pub(crate) struct NativeUnparkGuard<'a> {
    ctx: &'a VmContext,
    saved_depth: u32,
}

impl<'a> NativeUnparkGuard<'a> {
    pub(crate) fn exit(ctx: &'a VmContext) -> Self {
        let saved_depth = ctx.threads().park_depth.swap(0, Ordering::Relaxed);
        if saved_depth > 0 {
            publish_native_unpark(ctx);
            #[cfg(feature = "interp")]
            ctx.core().exec().task_runtime.on_mutator_park_exit(ctx.exec());
            crate::gc::to_vm::resume_allocations_by(saved_depth);
        }
        NativeUnparkGuard { ctx, saved_depth }
    }
}

impl Drop for NativeUnparkGuard<'_> {
    fn drop(&mut self) {
        if self.saved_depth > 0 {
            self.ctx.threads().park_depth.store(self.saved_depth, Ordering::Relaxed);
            crate::gc::to_vm::suspend_allocations_by(self.saved_depth);
            publish_native_park(self.ctx);
        }
    }
}

/// RAII guard returned by [`request_gc_pause`]. While held, the collector
/// is in the `Marking` phase and all *other* VmContexts are parked. Drop
/// releases everyone.
pub struct GcPauseGuard<'a> {
    ctx: &'a VmContext,
}

impl GcPauseGuard<'_> {
    /// Snapshot labels while all register files are stable.
    pub(crate) fn retaining_frames(&self, addr: usize, limit: usize) -> Vec<String> {
        let mut result = Vec::new();
        self.ctx.core().threads().visit_contexts(|ctx| {
            // SAFETY: this pause owns the calling thread and parks all other mutators.
            unsafe { ctx.exec().describe_parked_roots(addr, limit, &mut result); }
        });
        result
    }

    pub(crate) fn inspect_heap(&self) -> crate::gc::walk::PausedHeap<'_> {
        // Collection observers may have allocated in the collector's TLAB.
        self.ctx.heap().retire_thread_tlab();
        // SAFETY: this guard stops this heap's mutators and outlives the inspection.
        unsafe { PausedHeap::new(self.ctx.heap()) }
    }
}

/// Collector-side entry. Transitions `Idle → Requested`, waits for every
/// other live VmContext to park, then transitions `Requested → Marking`
/// and returns the guard. Caller does mark+sweep, then drops the guard to
/// transition `Marking → Idle` and notify all parked mutators.
///
/// Returns `Option<GcPauseGuard>`: `Some(guard)` for the winning collector,
/// `None` for a racing caller after it has parked through the active cycle.
pub fn request_gc_pause(ctx: &VmContext) -> Option<GcPauseGuard<'_>> {
    // Retire this thread's own borrowed TLAB before taking `gc_phase`: needed
    // whether we win (so our mid-fill chunk is visible to sweep) or lose and
    // park as a mutator.
    ctx.heap().retire_thread_tlab();

    // Acquire `gc_phase` before claiming `collector_active` so `collector_active`
    // and `*phase != GcPhase::Idle` transition atomically with respect to racing
    // callers and unparking mutators.
    let mut phase = ctx.core().threads().gc_phase.lock();
    if *phase != GcPhase::Idle
        || ctx.core().threads().collector_active
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Relaxed)
            .is_err()
    {
        // Another collector is active. Park-as-mutator under the same phase lock
        // so the active collector's `parked_count` target is reached and we do
        // not return until that collection finishes.
        park_until_idle_locked(ctx, phase);
        return None;
    }

    ctx.core().threads().set_gc_phase_locked(&mut phase, GcPhase::Requested);

    // Wait for everyone-but-self to park. Re-read vm_contexts.len() on
    // each wakeup so a freshly-registered VmContext doesn't strand us.
    loop {
        let total = ctx.core().threads().registered_context_count();
        let need  = total.saturating_sub(1);
        if ctx.core().threads().parked_count.load(Ordering::SeqCst) >= need {
            break;
        }
        poke_safepoints(ctx.core());
        ctx.core().threads().gc_phase_cv.wait_for(&mut phase, REPOKE_INTERVAL);
    }
    ctx.core().threads().set_gc_phase_locked(&mut phase, GcPhase::Marking);
    drop(phase);

    // Native-parked threads set their TLAB claims aside instead of retiring them
    // (`native_park_incr`): retire those now, before marking, as their owners would have
    // at a safepoint park.
    ctx.core().threads().visit_contexts(|other| {
        ctx.heap().retire_parked_tlab(&other.threads().parked_tlab);
    });

    Some(GcPauseGuard { ctx })
}

impl Drop for GcPauseGuard<'_> {
    fn drop(&mut self) {
        let mut phase = self.ctx.core().threads().gc_phase.lock();
        self.ctx.core().threads().set_gc_phase_locked(&mut phase, GcPhase::Idle);
        // Clear `collector_active` under `gc_phase` BEFORE notifying waiters so
        // `park_until_idle` / `publish_native_unpark` observe both `Idle` and
        // `!collector_active` on wakeup.
        self.ctx.core().threads().collector_active.store(false, Ordering::Release);
        self.ctx.core().threads().gc_phase_cv.notify_all();
        drop(phase);
    }
}

#[cfg(test)]
#[path = "safepoint_tests.rs"]
mod safepoint_tests;
