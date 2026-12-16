//! `Heap` 观测：barrier observer(test) + 事件分发 + pause 计时 + stats。
//! 从 `heap.rs` 拆出（refactor-arc-heap-modularization）。

#[cfg(all(test, z42_test_facade))]
use super::{BarrierEvent, BarrierObserver};
use std::sync::Arc;
#[cfg(all(test, z42_test_facade))]
use crate::object::ArrRef;
#[cfg(all(test, z42_test_facade))]
use crate::object::Value;
use crate::gc::types::{GcEvent, HeapStats};

impl crate::gc::Heap {
    /// Entry count and reserved element bytes for remembered, mark and SATB
    /// buffers respectively. Never retain a guard while probing another queue.
    pub(crate) fn worklist_usage(&self) -> [Option<(usize, usize)>; 3] {
        fn usage<T>(queue: &parking_lot::Mutex<Vec<T>>) -> Option<(usize, usize)> {
            let items = queue.try_lock()?;
            Some((items.len(), items.capacity() * std::mem::size_of::<T>()))
        }
        [usage(&self.remembered), usage(&self.mark_queue), usage(&self.satb_queue)]
    }

    /// Pause-timing clock. fix-wasm-embed-gc-time: GC pause timing runs on every
    /// collection, and wasm32 has no clock — `pal::time` counts ticks there instead.
    pub(super) fn now_us() -> u64 {
        crate::pal::time::monotonic_us()
    }


    /// 把事件分发到所有 observer。先 snapshot observer 列表再分发，避免
    /// observer 在回调中重入 add_observer/remove_observer 引发 borrow 冲突。
    pub(super) fn fire_event(&self, event: GcEvent) {
        let observers: Vec<_> = self.inner.lock().observers.iter()
            .map(|(_, o)| Arc::clone(o)).collect();
        for o in observers {
            o.on_event(&event);
        }
    }

    /// **add-write-barriers **: install a test-only observer
    /// that records every `write_barrier_field` / `write_barrier_array_elem`
    /// dispatch on this heap instance. Returns the previously-installed
    /// observer (if any) so tests can chain. Replaces (not stacks) — one
    /// observer per heap. `clear_barrier_observer` removes.
    #[cfg(all(test, z42_test_facade))]
    pub fn install_barrier_observer(
        &self,
        obs: std::sync::Arc<BarrierObserver>,
    ) -> Option<std::sync::Arc<BarrierObserver>> {
        std::mem::replace(&mut *self.barrier_observer.lock(), Some(obs))
    }

    /// **add-write-barriers **: uninstall the test observer.
    #[cfg(all(test, z42_test_facade))]
    pub fn clear_barrier_observer(&self) -> Option<std::sync::Arc<BarrierObserver>> {
        self.barrier_observer.lock().take()
    }

    #[cfg(all(test, z42_test_facade))]
    pub(super) fn fire_barrier_field(&self, owner: &Value, slot: usize, new: &Value) {
        if let Some(obs) = self.barrier_observer.lock().as_ref() {
            let owner_addr = match owner {
                Value::Object(rc) => crate::object::ObjRef::as_ptr(rc) as *const () as usize,
                _ => 0,
            };
            obs.push(BarrierEvent::Field {
                owner_addr,
                slot,
                new_is_heap: new.is_heap_ref(),
            });
        }
    }

    #[cfg(all(test, z42_test_facade))]
    pub(super) fn fire_barrier_array_elem(&self, arr: &Value, idx: usize, new: &Value) {
        if let Some(obs) = self.barrier_observer.lock().as_ref() {
            let arr_addr = match arr {
                Value::Array(rc) => ArrRef::as_ptr(rc) as *const () as usize,
                _ => 0,
            };
            obs.push(BarrierEvent::ArrayElem {
                arr_addr,
                idx,
                new_is_heap: new.is_heap_ref(),
            });
        }
    }


    /// Alive objects and arrays that still carry a finalizer (side table) — the same set
    /// `snapshot_live_from_registry` would hand out, counted in place. A block an incremental
    /// sweep has already judged dead is not counted (as `admit_resurrected` would refuse it).
    fn count_alive_with_finalizer(&self) -> u64 {
        self.retire_thread_tlab();
        self.count_object_finalizers()
    }

    pub fn stats(&self) -> HeapStats {
        // finalizers_pending：侧表里的 finalizer 只有一部分属于还活着的块，准确值要扫一遍 region ——
        // 但只数数，不把活对象收进 Vec（那样观测本身就要多付 16–32 B/对象的峰值内存）。
        let pending = self.count_alive_with_finalizer();

        let mut s = self.inner.lock().stats.clone();
        // add-gc-tlab (option B): live counters live on the atomics now, not inner.stats.
        s.used_bytes = self.used_bytes_atomic();
        s.committed_bytes = self.committed_bytes();
        // These counters can change independently while a span is being reclaimed.
        // Clamp the sampled pool to keep the reported breakdown consistent.
        s.pooled_bytes = self.footprint.pooled().min(s.committed_bytes);
        s.occupied_bytes = s.committed_bytes - s.pooled_bytes;
        s.allocations = self.allocations.load(std::sync::atomic::Ordering::Relaxed);
        s.roots_pinned = s.roots_pinned.saturating_add(self.persistent_roots.count());
        s.finalizers_pending = pending;
        s.pause_histogram = self.pause_histogram.lock().clone();
        s
    }
}

#[cfg(any(all(test, z42_test_facade), debug_assertions))]
mod debug {
    //! `Heap` 调试/测试辅助：`#[cfg(all(test, z42_test_facade))]` accessors + `debug_validate_invariants`。
    //! 从 `heap.rs` 拆出（refactor-arc-heap-modularization）。

    use crate::object::header::BlockType;
    use crate::object::header::MarkKind;
    use crate::object::Value;

    impl crate::gc::Heap {
        /// Test-only entry point to `snapshot_roots_into_mark_queue` (whose
        /// production caller is the incremental cycle's opening slice); tests
        /// drive the snapshot directly without setting up a real collect.
        #[cfg(all(test, z42_test_facade))]
        pub(crate) fn snapshot_roots_into_mark_queue_for_test(&self) -> usize {
            self.snapshot_roots_into_mark_queue()
        }

        /// Test-only entry to read the mark queue contents.
        #[cfg(all(test, z42_test_facade))]
        pub(crate) fn mark_queue_for_test(&self) -> Vec<Value> {
            self.mark_queue.lock().clone()
        }

        /// **add-gc-debug-invariants P1 **: test-only mutable
        /// access to the mark queue for injecting corruption (e.g. leaving
        /// stale entries to verify validate panics).
        #[cfg(all(test, z42_test_facade))]
        pub(crate) fn mark_queue_for_test_mut(&self) -> parking_lot::MutexGuard<'_, Vec<Value>> {
            self.mark_queue.lock()
        }

        /// Test-only entry to the `mark_if_unmarked` static helper.
        #[cfg(all(test, z42_test_facade))]
        pub(crate) fn mark_if_unmarked_for_test(&self, v: &Value) -> bool {
            Self::mark_if_unmarked(v, self.major_mark())
        }

        /// add-incremental-major-gc M1: the major kind in force, for tests that inspect marks.
        #[cfg(all(test, z42_test_facade))]
        pub(crate) fn major_mark_for_test(&self) -> crate::object::header::MarkKind {
            self.major_mark()
        }

        /// **add-gc-tlab stage 3**: test-only handle to the variable-length region
        /// (var TLAB chunk-count / pool assertions).
        #[cfg(all(test, z42_test_facade))]
        pub(crate) fn region_var_for_test(&self) -> &parking_lot::Mutex<crate::gc::var_region::VarRegion> {
            &self.region_var
        }

        /// **add-generational-gc P3 **: test-only entry to the
        /// minor escalation threshold (used by tests; production reads via
        /// minor_escalation_threshold() in the dispatch path).
        #[cfg(all(test, z42_test_facade))]
        pub(crate) fn minor_escalation_threshold_for_test(&self) -> f32 {
            self.minor_escalation_threshold()
        }

        /// **add-gc-debug-invariants P1 **: post-collect invariant check. Panics on the
        /// first violation with a descriptive message. Release builds compile the call out (cfg gate
        /// at the call site).
        ///
        /// Invariants checked:
        /// - `mark_queue` is empty post-collect (a major's mark drains it to empty before sweep)
        /// - no alive object / array carries a stale mark (sweep clears minor marks on survivors; an
        ///   orphaned mark = bug)
        #[cfg(debug_assertions)]
        pub fn debug_validate_invariants(&self) {
            // add-incremental-major-gc M2b: between the slices of an open cycle the grey queue holds
            // work in progress, and alive blocks legitimately carry the previous epoch (not yet
            // re-marked) or are doomed (not yet swept).
            if self.major_cycle_active() {
                return;
            }

            // 2. mark_queue must be empty post-collect.
            //
            // diag-mark-queue-stale : on failure, dump each
            // stale entry's kind (+ a detail for heap refs) — without the dump the assertion is
            // opaque.
            let stale: Vec<Value> = self.mark_queue.lock().clone();
            if !stale.is_empty() {
                let summary: Vec<String> = stale.iter().take(8).map(|v| {
                    let kind = match v {
                        Value::Object(_) => "Object",
                        Value::Array(_)  => "Array",
                        Value::Str(_)    => "Str",
                        Value::I64(_)    => "I64",
                        Value::F64(_)    => "F64",
                        Value::Bool(_)   => "Bool",
                        Value::Char(_)   => "Char",
                        Value::Null      => "Null",
                        _                => "Other",
                    };
                    let extra = match v {
                        Value::Object(gc) => format!(" obj_borrow_type={}", gc.type_desc().name),
                        Value::Array(gc)  => format!(" array_len={}", gc.borrow().len()),
                        _                  => String::new(),
                    };
                    format!("    [kind={kind}{extra}]")
                }).collect();
                let extra = if stale.len() > 8 {
                    format!("\n    ... ({} more)", stale.len() - 8)
                } else {
                    String::new()
                };
                panic!(
                    "mark_queue stale post-collect: {} entries remaining\n{}{}",
                    stale.len(), summary.join("\n"), extra
                );
            }

            // 3. No alive entry should carry a mark post-sweep. add-incremental-major-gc M1: that now
            //    reads "minor bit clear, and the major epoch is either the current one or 0" — a
            //    survivor of cycle E keeps E (that is what whitens it for E+1); anything else is a
            //    stale epoch, which would make the next major skip tracing its children.
            let epoch = match self.major_mark() { MarkKind::Major(e) => e, _ => unreachable!() };
            let stale = |minor: bool, e: u8| minor || (e != 0 && e != epoch);
            //    iterate_alive walks heap-registry-equivalent (regions).
            //
            // diag-stale-mark-bit : on failure, dump the entry's
            // type name + slot summary so we can tell whether the marked
            // object is the freshly-allocated `Leaf` from the stress
            // worker loop (race: barrier ran post-sweep) vs an `Owner` /
            // older object (race: something re-marked it during STW).
            // Object model R6 / R9: objects and arrays are var blocks.
            let mut stale_blk: Option<(usize, String, usize)> = None;
            self.region_var.lock().iterate_alive(|h, header| {
                if stale_blk.is_some() || !header.block_type().is_object_or_array() { return; }
                if stale(header.is_marked(MarkKind::Minor), header.major_epoch()) {
                    let what = if header.block_type() == BlockType::Object {
                        crate::object::ObjRef::from_var(h).borrow().type_desc.name.clone()
                    } else {
                        format!("{}[]", crate::object::ArrRef::from_var(h).borrow().element_type())
                    };
                    stale_blk = Some((h.addr(), what, header.size()));
                }
            });
            if let Some((addr, ty, n)) = stale_blk {
                panic!("stale mark bit after sweep: block={addr:#x}, type={ty}, payload={n} B");
            }
        }

        /// **add-mark-sweep-collector P3 **: test-only entry
        /// point that exposes the full mark+sweep cycle for unit tests in
        /// `heap_tests::mark_phase`. Production code goes through
        /// `collect_cycles` → `run_cycle_collection`, which calls the same
        /// two phases.
        #[cfg(all(test, z42_test_facade))]
        pub(in super::super::super) fn collect_cycles_mark_sweep_for_test(&self) -> u64 {
            // add-gc-tlab (stage 2): merge this thread's borrowed chunk before mark.
            self.retire_thread_tlab();
            self.open_major_cycle();
            let _newly_marked = self.mark_phase();
            self.close_major_marking();
            self.sweep_phase()
        }

        /// **add-mark-sweep-collector P3 **: clear all mark bits.
        /// Test-only — production sweep resets marks on survivors inline.
        /// Walks the registry via the existing snapshot upgrade path (so dead
        /// WeakRefs are skipped naturally). Makes mark_phase tests idempotent
        /// across runs.
        #[cfg(all(test, z42_test_facade))]
        pub(in super::super::super) fn reset_marks_for_test(&self) {
            // add-incremental-major-gc M1: whitening the heap is opening a new epoch.
            self.begin_major_mark();
        }
    }
}
