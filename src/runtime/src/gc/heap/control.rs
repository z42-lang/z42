//! `Heap` 环回收编排与控制 API：run_cycle_collection(_stw) + collect/force + finalize + soft-ref。
//! mark/sweep 原语见 `collect.rs`（refactor-arc-heap-modularization）。

use crate::object::Value;
use crate::gc::types::{CollectStats, GcEvent, GcKind};
use super::incremental::{GenWork, SliceBudget};

impl crate::gc::Heap {
    /// Cycle collection — mark-sweep.
    ///
    /// 1. **Mark**：BFS from pinned roots + external scanner, setting
    ///    `marked = 1` on every reachable `GcAllocation`.
    /// 2. **Sweep**：snapshot live objects from registry; reset marks on
    ///    survivors, break internal refs of unmarked allocations so that
    ///    when the snapshot `Vec` drops the Arc strong counts can reach
    ///    zero and chain-drop fires finalizers.
    ///
    /// Returns the estimated `freed_bytes` (sum of `object_size_bytes`
    /// for broken cycle nodes).
    ///
    /// **add-mark-sweep-collector P3 **: replaced the
    /// previous trial-deletion (Bacon-Rajan simplified) implementation.
    /// O(N²) → O(reachable). The pure tracing contract: Rust-local
    /// `Value` strong refs are NOT roots — embedders must `pin_root`
    /// anything they want preserved across collect.
    ///
    /// Dispatches on `self.mode()`.
    pub(super) fn run_cycle_collection(&self) -> u64 {
        match self.mode() {
            crate::gc::GcMode::StwMarkSweep => self.run_cycle_collection_stw(),
            crate::gc::GcMode::GenerationalMarkSweep => {
                // add-generational-gc P2: minor GC by default. Major
                // GC requires the VmContext-aware entry
                // (`collect_cycles_with_vm`) for pause coord;
                // direct callers of `collect_cycles` (which go through
                // `force_collect`) get a minor cycle here. Major is
                // P3's expansion (auto-collect young pressure trigger
                // + escalation heuristic).
                self.run_cycle_collection_minor().freed_bytes
            }
        }
    }

    /// One-shot whole-heap path shared by STW and generational major collections.
    ///
    /// Assumes a clean slate at start: a fresh epoch (every slot white) and an
    /// empty `mark_queue`. A pre-marked entry would fail the mark CAS, so its
    /// children would go untraced and could be swept while still referenced.
    pub(super) fn run_cycle_collection_stw(&self) -> u64 {
        // add-gc-tlab (stage 2, D5): retire the collecting thread's own TLAB
        // before marking, so its just-allocated (still-borrowed) chunk is merged
        // into the region and participates in mark/sweep + mark-clearing. Other
        // mutators retired at their safepoint park; in the no-context / force /
        // cargo-direct paths (no safepoint) this is the sole retire that keeps a
        // borrowed chunk from being skipped by sweep. Idempotent when unbound.
        self.retire_thread_tlab();
        // add-incremental-major-gc M2b: a one-shot cycle cannot start inside an open incremental one
        // (both would own the epoch and the SATB registration).
        // A full collection can finish an incremental sweep before its own sweep.
        // The caller accounts for both together at the end of this pause.
        let finish = self.finish_major_cycle("one-shot major requested");
        // add-incremental-major-gc M1: no reset pass — a new epoch whitens every slot, including
        // anything marked outside a cycle (see `MarkKind`).
        self.open_major_cycle();
        self.mark_queue.lock().clear();
        let _newly_marked = {
            let t = self.phase_timer("full mark");
            let n = self.mark_phase();
            t.count(n);
            n
        };
        // add-incremental-major-gc M2a: grey what the SATB barrier recorded; stop recording.
        self.close_major_marking();
        // **add-gc-softref **: revive soft-ref targets that
        // are unmarked but below the pressure threshold.
        self.revive_soft_refs();
        // Freeze unload eligibility now. Only survivors will be inspected after sweep.
        let ctx_snapshot = self.finish_context_marking();
        let freed = {
            let _t = self.phase_timer("sweep");
            self.sweep_phase()
        };
        // Reclaim Unloading contexts with no live references (post-sweep, STW).
        if let Some(snapshot) = ctx_snapshot { self.reclaim_contexts(snapshot); }
        // Prune dead soft-ref entries after sweep.
        if self.has_soft_refs.load(std::sync::atomic::Ordering::Acquire) {
            self.inner.lock().soft_registry.prune_dead();
        }
        finish.freed_bytes + freed
    }

    /// What [`Self::run_cycle_collection`] runs in the current mode: a generational heap's
    /// one-shot entry runs a **minor** (see there), every other mode a whole-heap collection.
    fn one_shot_kind(&self) -> GcKind {
        if self.mode() == crate::gc::GcMode::GenerationalMarkSweep { GcKind::Minor } else { GcKind::Major }
    }

    /// Count one completed pause of `kind` (plus, for a generational `force_collect`, the cycle it
    /// finished on the way).
    fn count_collection(stats: &mut crate::gc::types::HeapStats, kind: GcKind, finished_cycle: bool) {
        stats.gc_cycles += 1;
        match kind {
            GcKind::Minor => stats.minor_collections += 1,
            GcKind::Major => stats.major_collections += 1,
            GcKind::Slice => {}
        }
        if finished_cycle && kind != GcKind::Major {
            stats.major_collections += 1;
        }
    }

    pub fn collect_cycles(&self) {
        if self.inner.lock().pause_count > 0 { return; }
        let start = Self::now_us();
        let used_before = self.used_bytes_atomic(); // add-gc-tlab (option B)
        let kind = self.one_shot_kind();
        self.fire_event(GcEvent::BeforeCollect { kind, used_bytes: used_before });
        let freed_bytes = self.run_cycle_collection();
        {
            let mut i = self.inner.lock();
            Self::count_collection(&mut i.stats, kind, false);
            i.stats.reclaimed_bytes = i.stats.reclaimed_bytes.saturating_add(freed_bytes);
            self.sub_used_bytes(freed_bytes); // add-gc-tlab (option B): atomic used_bytes
        }
        // Phase 3d: 若 used 已降到 90% 阈值以下，重置 near_limit_warned
        self.maybe_reset_near_limit_warned();
        let pause_us = Self::now_us().saturating_sub(start);
        self.pause_histogram.lock().record(pause_us);
        self.fire_event(GcEvent::AfterCollect { kind, freed_bytes, pause_us });
        // **add-gc-debug-invariants P1 **: post-collect
        // invariant check. Release builds compile this out entirely.
        #[cfg(debug_assertions)]
        self.debug_validate_invariants();
    }

    pub fn force_collect(&self) -> CollectStats {
        if self.inner.lock().pause_count > 0 {
            return CollectStats::default();
        }
        let start = Self::now_us();
        let used_before = self.used_bytes_atomic(); // add-gc-tlab (option B)
        // P0-16: report what runs. Under the generational collector that is a minor, plus — when an
        // incremental cycle is open — the rest of that cycle, which completes a major.
        let finishing = self.major_cycle_active();
        let kind = if finishing { GcKind::Major } else { self.one_shot_kind() };
        self.fire_event(GcEvent::BeforeCollect { kind, used_bytes: used_before });
        // add-incremental-major-gc M2b: a forced collection promises everything unreachable is
        // gone when it returns — which an open incremental cycle would otherwise leave for later.
        let finish = self.finish_major_cycle("force_collect");
        let freed_bytes = finish.freed_bytes + self.run_cycle_collection();
        {
            let mut i = self.inner.lock();
            Self::count_collection(&mut i.stats, self.one_shot_kind(), finish.finished);
            i.stats.reclaimed_bytes = i.stats.reclaimed_bytes.saturating_add(freed_bytes);
            self.sub_used_bytes(freed_bytes); // add-gc-tlab (option B): atomic used_bytes
        }
        self.maybe_reset_near_limit_warned();
        let pause_us = Self::now_us().saturating_sub(start);
        self.pause_histogram.lock().record(pause_us);
        self.fire_event(GcEvent::AfterCollect { kind, freed_bytes, pause_us });
        CollectStats { freed_bytes, pause_us, kind: Some(kind) }
    }

    /// A whole-heap collection in every mode: STW → the one-shot mark-sweep; generational → a
    /// one-shot major (which finishes any open incremental cycle first). This is the promise of
    /// `GC.ForceCollect()` and of the retention diagnostics — everything unreachable is gone when
    /// it returns. [`Self::force_collect`] cannot keep it under the generational collector: its
    /// minor never reaches an object that was promoted before it died, and adaptive promotion
    /// makes that common after a long-lived workload (an in-process compile, say).
    pub fn collect_full(&self) -> CollectStats {
        if self.inner.lock().pause_count > 0 {
            return CollectStats::default();
        }
        let start = Self::now_us();
        let used_before = self.used_bytes_atomic();
        let kind = GcKind::Major;
        self.fire_event(GcEvent::BeforeCollect { kind, used_bytes: used_before });
        let freed_bytes = match self.mode() {
            crate::gc::GcMode::StwMarkSweep => self.run_cycle_collection_stw(),
            crate::gc::GcMode::GenerationalMarkSweep => self.run_cycle_collection_major(),
        };
        {
            let mut i = self.inner.lock();
            Self::count_collection(&mut i.stats, kind, false);
            i.stats.reclaimed_bytes = i.stats.reclaimed_bytes.saturating_add(freed_bytes);
            self.sub_used_bytes(freed_bytes);
        }
        self.maybe_reset_near_limit_warned();
        let pause_us = Self::now_us().saturating_sub(start);
        self.pause_histogram.lock().record(pause_us);
        self.fire_event(GcEvent::AfterCollect { kind, freed_bytes, pause_us });
        #[cfg(debug_assertions)]
        self.debug_validate_invariants();
        CollectStats { freed_bytes, pause_us, kind: Some(kind) }
    }

    /// Promote an unsized 4 MiB initial adaptive nursery to 16 MiB as soon as a second
    /// mutator thread attaches so parallel workloads (e.g. `z42c -jN`) don't pay an early
    /// 4 MiB stop-the-world minor #1.
    pub(crate) fn note_multi_mutator(&self) {
        if self.pause_budget.enabled()
            && !self.pause_budget.has_sized()
            && self.nursery_bytes.load(std::sync::atomic::Ordering::Relaxed)
                < super::auto_collect::DEFAULT_NURSERY_BYTES
        {
            self.nursery_bytes.store(
                super::auto_collect::DEFAULT_NURSERY_BYTES,
                std::sync::atomic::Ordering::Relaxed,
            );
        }
    }

    pub(crate) fn collect_cycles_with_vm(&self, vm: &dyn crate::gc::to_vm::GcToVm) {
        // Suspension includes waiting for mutators and precedes the GC pause
        // histogram. A competing collector can satisfy this request instead.
        let suspend = || {
            let _t = self.phase_timer("vm/suspend all");
            vm.suspend_all()
        };
        match self.mode() {
            crate::gc::GcMode::StwMarkSweep => {
                if let Some(_pause) = suspend() {
                    self.take_collect_request();
                    self.collect_cycles();
                }
            }
            crate::gc::GcMode::GenerationalMarkSweep => {
                // add-generational-gc P3 : minor + escalation.
                // fix-minor-and-major-in-one-pause : one cycle runs a minor **or**
                // a major, never both — escalation now asks for the major on the *next* cycle
                // (see the note further down).
                let _pause = match suspend() {
                    Some(p) => p,
                    None => return,
                };
                self.take_collect_request();
                if self.inner.lock().pause_count > 0 { return; }

                let start = Self::now_us();
                let used_before = self.used_bytes_atomic(); // add-gc-tlab (option B)

                // Measure young population pre-minor for escalation calc.
                let young_before = self.region_var.lock().young_count();

                // add-bounded-nursery : the auto-collect policy decides the kind
                // (the deferred safepoint path only knows "collect") and hands it over here.
                // A promoted-byte gate trip means the old generation needs sweeping, which a
                // minor cannot do at all.
                // (Adaptive promotion needs no major of its own: the minor that settles a lower
                // line applies it — `lower_line_after_minor` — or, with a cycle open, the cycle's
                // close does.)
                let want_major = self
                    .pending_major
                    .swap(false, std::sync::atomic::Ordering::AcqRel);

                // **fix-minor-and-major-in-one-pause **: a major marks the whole
                // heap from the roots and sweeps every region — everything a minor reclaims and
                // more. Running the minor *first* and the major on top of it, in one pause, pays
                // for the young set twice and reclaims nothing extra.
                //
                // The only thing the skipped minor would have done that the major does not is
                // **promotion** (`gen_age` bumps, young-list removal). Aging is driven by minors
                // by design, so the survivors simply age on the next one; nothing is promoted
                // merely because a major happened, which is the more defensible rule anyway.
                //
                // Measured on `src/benches/scenarios/09_alloc_ctorless` (a 100%-survival
                // allocation loop, where escalation fires on *every* cycle): each cycle was
                // `minor 156.7 ms + major 188.5 ms` — 370 ms of pause to free 0 bytes.
                // add-incremental-major-gc M2b: a major is a sequence of bounded slices now; the
                // policy's flags (and whether a cycle is open) decide what this one pause does.
                let freed_bytes: u64;
                let (mut did_major, mut did_minor) = (false, false);
                let mut minor_reclaimed = 0usize;
                let work = self.choose_generational_work(want_major);
                // P0-16: the events name the work this pause does, not the entry point.
                let kind = match work {
                    GenWork::Minor | GenWork::Tenure => GcKind::Minor,
                    GenWork::Slice => GcKind::Slice,
                    GenWork::Major | GenWork::Finish => GcKind::Major,
                };
                self.fire_event(GcEvent::BeforeCollect { kind, used_bytes: used_before });
                if work == GenWork::Major {
                    freed_bytes = self.run_cycle_collection_major();
                    did_major = true;
                } else if work == GenWork::Slice || work == GenWork::Finish {
                    let o = if work == GenWork::Slice {
                        self.run_major_slice(&mut SliceBudget::from_config(self.config.slice_ms))
                    } else {
                        self.finish_major_cycle("explicit collection or soft cap")
                    };
                    freed_bytes = o.freed_bytes;
                    did_major = o.finished;
                } else if work == GenWork::Tenure {
                    // M9: promotes, reclaims nothing — counted as the minor it stands in for.
                    did_minor = true;
                    self.run_tenure();
                    freed_bytes = 0;
                } else {
                    did_minor = true;
                    let minor = self.run_cycle_collection_minor();
                    freed_bytes = minor.freed_bytes;
                    minor_reclaimed = minor.reclaimed_entries;

                    // fix-minor-survival-counts-promotion-as-death : survival is
                    // `1 - reclaimed / young_before` — the fraction of the young set the sweep
                    // did **not** tombstone.
                    //
                    // It used to be `young_after / young_before`, reading the young list's size
                    // after the sweep. But a survivor that reaches `PROMOTION_THRESHOLD` leaves
                    // the young list, so that ratio counted **promotion as death**. With the
                    // threshold at 2, most survivors of any given minor are promoted out, so the
                    // ratio sat far below `Z42_GC_MINOR_THRESHOLD` no matter how little was
                    // actually collected — escalation never fired. Measured on
                    // `z42c.semantics --release --no-incremental` at 128M: **18 minors,
                    // 0 majors**, old garbage never collected, peak RSS 1034.6 MB against
                    // 902.9 MB for not collecting at all and 606.6 MB for plain STW.
                    if young_before > 0 {
                        let survival =
                            1.0 - (minor.reclaimed_entries as f32 / young_before as f32);
                        // M9: unless the last major already looked and found nothing.
                        if survival >= self.minor_escalation_threshold()
                            && !self.young_policy.major_was_futile()
                        {
                            // The nursery is not producing garbage, so the garbage — if any —
                            // is in the old generation. Ask for a major on the **next** trip
                            // rather than running one on top of the minor just done (see the
                            // note above); the old generation waits at most one more nursery.
                            self.pending_major
                                .store(true, std::sync::atomic::Ordering::Release);
                        }
                    }
                }

                {
                    let mut i = self.inner.lock();
                    i.stats.gc_cycles += 1;
                    // fix-minor-and-major-in-one-pause: the two are exclusive now — a cycle
                    // that wanted a major skips the minor entirely, so counting both would
                    // report a minor that never ran.
                    if did_major {
                        i.stats.major_collections += 1;
                    } else if did_minor {
                        i.stats.minor_collections += 1;
                    }
                    i.stats.reclaimed_bytes = i.stats.reclaimed_bytes.saturating_add(freed_bytes);
                    self.sub_used_bytes(freed_bytes); // add-gc-tlab (option B): atomic used_bytes
                }
                if did_minor {
                    self.after_minor_in_cycle();
                }
                self.maybe_reset_near_limit_warned();
                let pause_us = Self::now_us().saturating_sub(start);
                // add-pause-budget-nursery: only a **minor** teaches the cost model — a slice is
                // bounded by its own budget, and a one-shot major is not what the nursery sizes.
                if work == GenWork::Tenure {
                    // Not a sample of what a minor costs; only move the model's growth anchor.
                    self.pause_budget.note_tenure(used_before);
                } else if did_minor {
                    let survivors = self.young_count() as u64;
                    // The cost model first: the young policy reads its updated pause budget.
                    self.observe_minor_pause(super::pause_budget::MinorSample {
                        pause_us,
                        scanned: young_before as u64,
                        survivors,
                        used_before,
                        used_after: used_before.saturating_sub(freed_bytes),
                        mutators: vm.mutator_count(),
                    });
                    self.observe_minor_yield(
                        freed_bytes,
                        pause_us,
                        used_before.saturating_sub(freed_bytes),
                        super::young_policy::MinorEntries {
                            scanned: young_before as u64,
                            reclaimed: minor_reclaimed as u64,
                            survivors,
                        },
                    );
                } else {
                    self.observe_major_work(freed_bytes, pause_us, did_major);
                }
                self.pause_histogram.lock().record(pause_us);
                self.fire_event(GcEvent::AfterCollect { kind, freed_bytes, pause_us });
                #[cfg(debug_assertions)]
                self.debug_validate_invariants();
            }
        }
    }

    pub fn finalize_now(&self, value: &Value) -> bool {
        // add-gc-tlab (stage 2): merge this thread's TLAB first so the target is an ordinary
        // (retired) block before it is tombstoned — a just-allocated, still-borrowed block's slot
        // could otherwise enter the free list while its chunk is borrowed (slot double-use). Rare
        // explicit-finalize path, so the retire cost is negligible.
        self.retire_thread_tlab();
        // Object model R6 / R9: the finalizer is a side-table entry; the block is tombstoned in
        // the variable-length region (its drop glue releases what the header owns), unless another
        // thread's TLAB still has its chunk — then the collector reclaims it as usual.
        let Some(vref) = Self::owner_block(value) else { return false };
        let fin = self.take_block_finalizer(vref);
        let fired = fin.is_some();
        if let Some(f) = fin { f(); }
        {
            let mut region = self.region_var.lock();
            if region.chunk_of(vref.addr()).is_some_and(|ci| !region.is_chunk_borrowed(ci as u32)) {
                region.tombstone(vref);
            }
        }
        self.process_flagged_dead();
        fired
    }

    pub fn register_soft_ref(&self, value: &Value) -> u64 {
        use crate::gc::soft_registry::ErasedSoftEntry;
        // Object model R6 / R9: keyed by the block-header address; `SIDE_BIT` makes the block's
        // death drop the entry (`process_flagged_dead`).
        let entry = match value {
            Value::Object(gc) => ErasedSoftEntry::object(*gc),
            Value::Array(gc) => ErasedSoftEntry::array(*gc),
            _ => return 0,
        };
        entry.block().set_side();
        let key = entry.ptr_key() as u64;
        self.has_soft_refs.store(true, std::sync::atomic::Ordering::Release);
        self.inner.lock().soft_registry.insert(entry);
        key
    }

    pub fn soft_ref_get(&self, key: u64) -> Value {
        let v = self.soft_ref_get_unshaded(key);
        // add-incremental-major-gc M2a/M2b: a soft read can revive an object (shade it), and must
        // not revive one an incremental sweep has already judged dead.
        if self.admit_resurrected(&v) { v } else { Value::Null }
    }

    fn soft_ref_get_unshaded(&self, key: u64) -> Value {
        if !self.has_soft_refs.load(std::sync::atomic::Ordering::Acquire) {
            return Value::Null;
        }
        // Snapshot under lock, then work outside.
        let entries = self.inner.lock().soft_registry.snapshot_entries();
        let key_usize = key as usize;
        for e in &entries {
            if e.ptr_key() != key_usize { continue; }
            if !e.is_alive() { return Value::Null; }
            return Self::soft_entry_value(e);
        }
        Value::Null
    }

    /// The value a soft-registry entry refers to (the handle it recorded, generation included).
    /// The caller has checked the entry is alive.
    pub(super) fn soft_entry_value(e: &crate::gc::soft_registry::ErasedSoftEntry) -> Value {
        e.value()
    }

    pub fn unregister_soft_ref(&self, key: u64) {
        // The registry entry is the whole record (blocks keep no soft-ref count).
        self.inner.lock().soft_registry.remove_one(key as usize);
    }
}

mod construct {
    //! Construct a heap from immutable policy inputs supplied by its caller.

    use super::super::*;

    impl Default for Heap {
        fn default() -> Self { Self::new(crate::gc::GcConfig::default()) }
    }

    impl Heap {
        /// Apply the resolved VM budget and tracing before the first mutator joins.
        pub(crate) fn configure_vm_collection(&self, max_bytes: Option<u64>, trace: bool) {
            if let Some(max_bytes) = max_bytes {
                self.set_max_heap_bytes(Some(max_bytes));
            }
            if trace {
                self.add_observer(Arc::new(crate::gc::trace::GcTracer::default()));
            }
        }

        pub(in super::super::super) fn construct(config: crate::gc::GcConfig) -> Self {
            let mode = config.mode;
            let generational = mode == crate::gc::GcMode::GenerationalMarkSweep;
            let promotion_age = config.promotion_age();
            let footprint = std::sync::Arc::new(crate::gc::footprint::Footprint::default());
            let mut region_var = VarRegion::with_drop_glue_for_mode(var_payload_drop_glue(), generational, promotion_age);
            region_var.attach_footprint(footprint.clone());
            Self {
                config,
                loh_bytes: crate::gc::var_region::resolve_loh_bytes(config.loh_bytes),
                inner: Mutex::new(RcHeapInner::default()),
                persistent_roots: crate::gc::heap::PersistentRootTable::new(),
                obj_finalizers: crate::gc::heap::FinalizerTable::new(),
                has_soft_refs: std::sync::atomic::AtomicBool::new(false),
                has_private_instances: std::sync::atomic::AtomicBool::new(false),
                frame_pin_depth: std::sync::atomic::AtomicU32::new(0),
                external_root_scanner: Mutex::new(None),
                context_reclaimer: Mutex::new(None),
                external_needs_collect: Mutex::new(None),
                safepoint_poke: Mutex::new(None),
                mode: std::sync::atomic::AtomicU8::new(mode as u8),
                rebuild_remembered: std::sync::atomic::AtomicBool::new(false),
                // fix-young-list-only-when-generational: the young set is minor GC's private
                // index, so only a generational heap pays to maintain it (`set_mode` keeps it in step).
                region_var:    Mutex::new(region_var),
                retained_type_descs: parking_lot::RwLock::new(rustc_hash::FxHashMap::default()),
                remembered:    Mutex::new(Vec::new()),
                array_cards:   parking_lot::RwLock::new(rustc_hash::FxHashMap::default()),
                last_carded:   std::sync::atomic::AtomicPtr::new(std::ptr::null_mut()),
                promotion_policy: Default::default(),
                mark_queue: Mutex::new(Vec::new()),
                alloc_black: std::sync::atomic::AtomicBool::new(false),
                // 1, not 0: 0 means "never major-marked", and marks placed before the first cycle
                // must not collide with the first cycle's epoch — `begin_major_mark` moves on to 2.
                // See `Heap::major_mark`.
                mark_epoch: std::sync::atomic::AtomicU8::new(1),
                satb_queue: parking_lot::Mutex::new(Vec::new()),
                pause_histogram: Mutex::new(crate::gc::types::PauseHistogram::new(config.pause_window)),
                #[cfg(test)]
                barrier_observer: Mutex::new(None),
                // fix-wasm-string-ops: claim a fresh, never-reused epoch for this heap.
                epoch: NEXT_HEAP_EPOCH.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
                // add-gc-tlab (option B): live counters start at 0 (no allocations yet).
                used_bytes: std::sync::atomic::AtomicU64::new(0),
                footprint,
                allocations: std::sync::atomic::AtomicU64::new(0),
                // add-gc-tlab (stage 2): mirrors of inner config, defaults match
                // `RcHeapInner::default` (strict_oom=false, no limit, no sampler).
                strict_oom_atomic: std::sync::atomic::AtomicBool::new(false),
                max_bytes_atomic: std::sync::atomic::AtomicU64::new(u64::MAX),
                sampler_active: std::sync::atomic::AtomicBool::new(false),
                promoted_bytes_since_major: std::sync::atomic::AtomicU64::new(0),
                pending_major: std::sync::atomic::AtomicBool::new(false),
                promotion_age: std::sync::atomic::AtomicU8::new(promotion_age),
                configured_promotion_age: promotion_age,
                // 0 = "consult the policy on the first allocation", which then arms it properly.
                next_collect_at: std::sync::atomic::AtomicU64::new(0),
                nursery_bytes: std::sync::atomic::AtomicU64::new(
                    config.nursery_bytes
                        .unwrap_or_else(|| {
                            if crate::pal::time::HAS_CLOCK
                                && (config.pause_target_ms * 1000.0) as u64 != 0
                            {
                                super::super::pause_budget::MIN_NURSERY
                            } else {
                                super::super::auto_collect::DEFAULT_NURSERY_BYTES
                            }
                        })
                        .max(1),
                ),
                // add-pause-budget-nursery: the allowance unit is the configured nursery and stays put
                // while `nursery_bytes` adapts to the pause budget (see `auto_collect::allowance_unit`).
                allowance_unit_bytes: std::sync::atomic::AtomicU64::new(
                    config.nursery_bytes
                        .unwrap_or(super::super::auto_collect::DEFAULT_NURSERY_BYTES)
                        .max(1),
                ),
                // The entry cap only applies to the default gates: a configured nursery is taken as is.
                entry_unit: entry_unit::EntryUnit::new(config.nursery_bytes.is_none()),
                incremental: Default::default(),
                // M9: without a clock (wasm32) `now_us` counts ticks, so pauses are not comparable as time.
                young_policy: young_policy::YoungPolicy::new(crate::pal::time::HAS_CLOCK),
                // add-pause-budget-nursery: an explicit nursery is a manual override — it turns the
                // adaptation off rather than seeding it, so "I set the nursery and it did not stick"
                // cannot happen. Without a clock (wasm32; `now_us` counts ticks) the cost model would be
                // meaningless.
                pause_budget: pause_budget::PauseBudget::new(
                    if !crate::pal::time::HAS_CLOCK || config.nursery_bytes.is_some() {
                        0
                    } else {
                        (config.pause_target_ms * 1000.0) as u64
                    },
                ),
            }
        }
    }
}
