//! 根快照、清扫后的上下文存活扫描与锁内基础遍历。

use crate::object::header::BlockType;
use super::RcHeapInner;
use crate::object::Value;

impl RcHeapInner {
    pub(super) fn visit_roots(&self, mut visit: impl FnMut(&Value)) {
        self.roots.values().for_each(&mut visit);
        self.handle_slab.for_each_strong_target(visit);
    }

    pub(super) fn copy_roots(&mut self) -> Vec<Value> {
        let mut roots = std::mem::take(&mut self.root_scratch);
        roots.reserve(self.roots.len() + self.handle_slab.strong_count);
        self.visit_roots(|value| roots.push(*value));
        roots
    }
}

fn same_target(left: &Value, right: &Value) -> bool {
    match (left, right) {
        (Value::Array(a), Value::Array(b)) => crate::object::ArrRef::ptr_eq(a, b),
        (Value::Object(a), Value::Object(b)) => crate::object::ObjRef::ptr_eq(a, b),
        _ => false,
    }
}

impl crate::gc::Heap {
    /// The collector needs reachability, while diagnostics need every slot.
    /// Bound the probe on distinct roots and compact outside the slab lock.
    /// Missed aliases are harmless: marking already handles duplicate roots.
    pub(super) fn snapshot_roots(&self) -> Vec<Value> {
        let mut roots = self.inner.lock().copy_roots();
        self.persistent_roots.copy_all(&mut roots);
        if roots.windows(2).take(8).any(|pair| same_target(&pair[0], &pair[1])) {
            roots.dedup_by(|a, b| same_target(a, b));
        }
        roots
    }

    // Return only empty storage. Never retain a spike in the graph traversal
    // queue or alias the incremental marker's still-live grey set.
    pub(super) fn recycle_roots(&self, mut roots: Vec<Value>) {
        if roots.capacity() <= super::MAX_IDLE_VALUE_SLOTS {
            roots.clear();
            self.inner.lock().root_scratch = roots;
        }
    }

    /// Root snapshot for an incremental major. Walks pinned roots +
    /// external root scanner output, marks each as gray (via
    /// `mark_if_unmarked`), and pushes newly-marked roots into
    /// `mark_queue`; the cycle's mark slices then drain the queue.
    ///
    /// Must be called inside a pause (`GcPhase::Marking`) so the snapshot is
    /// consistent — no mutator can add/remove roots between `pinned_roots`
    /// traversal and external scanner traversal.
    ///
    /// Returns the count of newly-marked root objects (for tests +
    /// diagnostics).
    pub(super) fn snapshot_roots_into_mark_queue(&self) -> usize {
        let mut queue = self.mark_queue.lock();
        queue.clear();
        // add-incremental-major-gc M1: the cycle's epoch, opened by the caller.
        let kind = self.major_mark();
        let mut count = 0usize;
        // Release the heap state lock before processing the root snapshot.
        let roots = self.snapshot_roots();
        for &v in &roots {
            if Self::mark_if_unmarked(&v, kind) {
                queue.push(v);
                count += 1;
            }
        }
        self.recycle_roots(roots);
        // Seed active roots so large graphs can use the normal slice budget.
        if let Some(service) = self.context_reclaimer.lock().as_ref() {
            service.visit_static_roots(false, &mut |v| {
                if Self::mark_if_unmarked(v, kind) {
                    queue.push(*v);
                    count += 1;
                }
            });
        }
        // External root scanner (e.g. VmContext static_fields).
        let scanner_borrow = self.external_root_scanner.lock();
        if let Some(scan) = scanner_borrow.as_ref() {
            // SAFETY: mutators are paused, or this is a standalone heap.
                unsafe { scan.visit_roots(&mut |v| {
                if Self::mark_if_unmarked(v, kind) {
                    queue.push(v.clone());
                    count += 1;
                }
            }) };
        }
        count
    }

    /// Freeze unloading ownership after ordinary marking, including soft
    /// revival. Active statics are unconditional roots. Unloading statics
    /// are ephemeron-like: only reachable objects can activate their owner.
    pub(super) fn finish_context_marking(&self) -> Option<Box<dyn crate::gc::to_vm::ContextReclaimSnapshot>> {
        let mut queue = Vec::new();
        let kind = self.major_mark();
        let mut snapshot = {
            let guard = self.context_reclaimer.lock();
            let service = guard.as_ref()?;
            service.visit_static_roots(false, &mut |v| queue.push(*v));
            service.is_unloading().then(|| service.snapshot(&|v| Self::is_marked_value(v, kind)))
        };
        let mut conditional = snapshot.as_mut().filter(|s| s.has_conditional_roots());
        if let Some(roots) = conditional.as_mut() {
            self.region_var.lock().iterate_alive_of(BlockType::Object, |h, header| {
                if header.is_marked(kind) && roots.has_conditional_roots() {
                    let obj = crate::object::ObjRef::from_var(h);
                    roots.activate_roots(&obj.borrow(), &mut queue);
                }
            });
        }
        // Newly marked objects can activate another owner. Follow that chain
        // to a fixed point without rescanning the heap for each context.
        while let Some(v) = queue.pop() {
            if !Self::mark_if_unmarked(&v, kind) { continue; }
            if let (Some(roots), Value::Object(obj) | Value::BoxedStruct(obj)) = (&mut conditional, v) {
                roots.activate_roots(&obj.borrow(), &mut queue);
            }
            v.trace_children(kind, &mut |child| queue.push(*child));
        }
        if let Some(roots) = conditional { roots.discard_inactive_roots(); }
        snapshot
    }

    /// Membership is frozen at mark completion. Walk survivors under the final pause
    /// so allocations between incremental sweep slices also protect their descriptors.
    pub(super) fn reclaim_contexts(&self, mut snapshot: Box<dyn crate::gc::to_vm::ContextReclaimSnapshot>) {
        if snapshot.is_empty() { return; }
        let mut unused = rustc_hash::FxHashSet::default();
        {
            let pins = self.retained_type_descs.read();
            snapshot.visit_descriptors(&mut |ptr| {
                if pins.contains_key(&ptr) { unused.insert(ptr); }
            });
        }
        // Candidates only disappear. Consecutive instances of one type need
        // one lookup, but each object can have distinct native retention edges.
        let mut previous = std::ptr::null();
        self.region_var.lock().iterate_alive_of(BlockType::Object, |h, _| {
            let obj = crate::object::ObjRef::from_var(h);
            let object = obj.borrow();
            if !unused.is_empty() {
                let ptr = std::ptr::from_ref(&*object.type_desc);
                if previous != ptr {
                    unused.remove(&(ptr as usize));
                    previous = ptr;
                }
            }
            snapshot.observe_live_object(&object);
        });
        // No surviving header borrows these descriptors. Active modules and external
        // users own independent Arcs. A subsequent allocation pins its descriptor anew.
        if !unused.is_empty() {
            let mut pins = self.retained_type_descs.write();
            for ptr in unused { pins.remove(&ptr); }
        }
        snapshot.reclaim();
    }
}

impl crate::gc::Heap {
    /// The caller must hold a VM pause throughout the visit.
    pub(crate) unsafe fn walk_diagnostic_objects(&self, visit: &mut dyn FnMut(&Value)) {
        self.region_var.lock().iterate_alive_of(BlockType::Object, |h, _| {
            let value = Value::Object(crate::object::ObjRef::from_var(h));
            visit(&value);
        });
    }
    /// The caller must hold a VM pause throughout the visit.
    pub(crate) unsafe fn walk_diagnostic_arrays(&self, visit: &mut dyn FnMut(&Value)) {
        self.region_var.lock().iterate_alive(|h, header| {
            let bt = header.block_type();
            if bt != BlockType::Object && bt.is_object_or_array() {
                let value = Value::Array(crate::object::ArrRef::from_var(h));
                visit(&value);
            }
        });
    }
    /// The caller must hold a VM pause throughout the visit, or use a standalone heap.
    pub(crate) unsafe fn walk_diagnostic_roots(&self, visit: &mut dyn FnMut(&Value, crate::gc::walk::RootKind)) {
        self.for_each_root(&mut |value| visit(value, crate::gc::walk::RootKind::Pinned));
        if let Some(scan) = self.external_root_scanner.lock().as_ref() {
            // SAFETY: diagnostic walks hold the VM pause or use a standalone heap.
            unsafe { scan.visit_categorized_roots(visit); }
        }
    }
}

mod side_tables {
    //! Object model R6 / R9: per-block GC state that does not fit in an object's or array's block
    //! header — weak references, finalizers, soft references — and the one path that retires it when
    //! the block dies.
    //!
    //! A block has no finalizer slot or soft-ref counter (12 bytes on every object and array for
    //! capabilities almost none use). Instead:
    //!
    //! - **finalizers** live in `Heap::obj_finalizers` (`FinalizerTable`), keyed by block-header address;
    //! - **soft references** are registry entries keyed the same way (`soft_registry`);
    //! - both flag the block with `SIDE_BIT`, and so does the remembered set with
    //!   `REMEMBERED_BIT`. Tombstoning a flagged block records its address in the region's
    //!   flagged-dead list; [`Heap::process_flagged_dead`] drains it — firing finalizers,
    //!   dropping soft entries, trimming the remembered set — and **must run before any chunk is
    //!   pooled or freed**, while the dead headers are still in place. Sweep never looks anything up
    //!   for an unflagged block.
    //! - **weak references** record the owning chunk's reuse epoch (`WeakObjRef`), so an upgrade
    //!   never reads memory that was re-carved or handed back to the allocator.

    use crate::gc::types::FinalizerFn;
    use crate::object::{ArrRef, ObjRef, Value, VarGcRef, WeakArrRef, WeakObjRef};

    impl crate::gc::Heap {
        /// The block of an object or array `Value` — what side tables and the remembered set key on.
        #[inline]
        pub(in super::super::super) fn owner_block(v: &Value) -> Option<VarGcRef> {
            match v {
                Value::Object(o) | Value::BoxedStruct(o) => Some(o.var_ref()),
                Value::Array(a) => Some(a.var_ref()),
                _ => None,
            }
        }

        /// `(chunk, epoch)` a weak reference to `b` records: its chunk and that chunk's current reuse
        /// epoch. A block outside every chunk (a detached / leaked one) is never reclaimed.
        /// `object::string::str_meta` records the same stamp (`Heap::var_chunk_stamp`).
        pub(in super::super::super) fn weak_stamp(&self, b: VarGcRef) -> (u32, u32) {
            let region = self.region_var.lock();
            match region.chunk_of(b.addr()) {
                Some(ci) => (ci as u32, region.chunk_epoch(ci as u32).unwrap_or(0)),
                None => (u32::MAX, 0),
            }
        }

        /// Whether the block a weak reference recorded as `(chunk, epoch)` is still alive: its chunk
        /// was not pooled / freed since (epoch moved: the address may now be the middle of another
        /// block, or not mapped at all), and the block was not tombstoned or reused (generation
        /// guard). Takes the variable-length region's lock; never call it with `inner` held.
        fn weak_alive(&self, b: VarGcRef, chunk: u32, epoch: u32) -> bool {
            if chunk != u32::MAX {
                let region = self.region_var.lock();
                if region.chunk_epoch(chunk) != Some(epoch) {
                    return false;
                }
                // Under the lock the chunk cannot be pooled or freed, so the header read is sound.
                return b.is_live();
            }
            b.is_live()
        }

        /// A weak reference to `obj`: its handle plus its chunk's current reuse epoch.
        pub(in super::super::super) fn downgrade_object(&self, obj: &ObjRef) -> WeakObjRef {
            let (chunk, epoch) = self.weak_stamp(obj.var_ref());
            WeakObjRef { obj: *obj, chunk, epoch }
        }

        /// Upgrade a weak object reference: `None` once the object died (see [`Self::weak_alive`]).
        pub(crate) fn upgrade_weak_object(&self, w: &WeakObjRef) -> Option<ObjRef> {
            self.weak_alive(w.obj.var_ref(), w.chunk, w.epoch).then_some(w.obj)
        }

        /// A weak reference to `arr` (object model R9 — same rule as objects).
        pub(in super::super::super) fn downgrade_array(&self, arr: &ArrRef) -> WeakArrRef {
            let (chunk, epoch) = self.weak_stamp(arr.var_ref());
            WeakArrRef { arr: *arr, chunk, epoch }
        }

        /// Upgrade a weak array reference: `None` once the array died.
        pub(crate) fn upgrade_weak_array(&self, w: &WeakArrRef) -> Option<ArrRef> {
            self.weak_alive(w.arr.var_ref(), w.chunk, w.epoch).then_some(w.arr)
        }

        /// Register `fin` for the object / array block `b` (replacing any previous one).
        pub(in super::super::super) fn set_block_finalizer(&self, b: VarGcRef, fin: FinalizerFn) {
            b.set_side();
            self.obj_finalizers.insert(b.addr(), fin);
        }

        /// Remove and return `b`'s finalizer.
        pub(in super::super::super) fn take_block_finalizer(&self, b: VarGcRef) -> Option<FinalizerFn> {
            self.obj_finalizers.remove(b.addr())
        }

        /// Drain the region's flagged-dead list: fire the finalizers of the objects and arrays that
        /// died, drop their soft-registry entries, and take them out of the remembered set. Every sweep tail
        /// calls it before reclaiming chunks (`reclaim_dead_chunks_and_measure`), and so do the
        /// incremental sweep slices and `finalize_now` so finalizers fire promptly.
        pub(crate) fn process_flagged_dead(&self) {
            let dead = self.region_var.lock().take_flagged_dead();
            if dead.is_empty() {
                #[cfg(test)]
                super::super::tests::remembered::empty_drain();
                return;
            }
            if self.has_soft_refs.load(std::sync::atomic::Ordering::Acquire) {
                let mut inner = self.inner.lock();
                for &addr in &dead {
                    inner.soft_registry.remove_all(addr);
                }
            }
            let fins: Vec<FinalizerFn> = if self.obj_finalizers.is_empty() {
                Vec::new()
            } else {
                dead.iter().filter_map(|&a| self.obj_finalizers.remove(a)).collect()
            };
            self.forget_remembered(&dead);
            // Fired outside every lock: a finalizer is arbitrary host code.
            for f in fins {
                f();
            }
        }

        /// Objects and arrays with a registered finalizer that are still alive —
        /// `HeapStats::finalizers_pending`. A block an incremental sweep has already judged dead is not
        /// counted (`admit_resurrected` would refuse it).
        pub(in super::super::super) fn count_object_finalizers(&self) -> u64 {
            let keys = self.obj_finalizers.snapshot_keys();
            if keys.is_empty() {
                return 0;
            }
            let doomed = self.doomed_unless_marked();
            let region = self.region_var.lock();
            let mut n = 0u64;
            region.iterate_alive(|h, _| {
                if keys.contains(&h.addr()) && doomed.is_none_or(|k| h.is_marked(k)) {
                    n += 1;
                }
            });
            n
        }
    }
}
