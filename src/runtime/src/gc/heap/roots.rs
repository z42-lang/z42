//! 根快照、marked-context 扫描与锁内基础遍历。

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

    /// Observe the same marked objects before sweep; association and identities belong to VM.
    pub(super) fn observe_marked_objects(&self, snapshot: &mut dyn crate::gc::to_vm::ContextReclaimSnapshot) {
        if snapshot.is_empty() { return; }
        let major = self.major_mark();
        let region = self.region_var.lock();
        region.iterate_alive_of(BlockType::Object, |h, header| {
            if header.is_marked(major) {
                let obj = crate::object::ObjRef::from_var(h);
                snapshot.observe_live_object(&obj.borrow());
            }
        });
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
