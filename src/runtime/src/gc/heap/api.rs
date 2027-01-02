//! Public operations on the concrete heap.

use std::sync::Arc;
use crate::object::{NativeData, TypeDesc, Value};
use crate::object::OwnedObject;
use crate::object::ClosureData;
use crate::gc::types::{AllocSamplerFn, FinalizerFn, FrameMark, GcHandleKind, GcObserver, ObserverId, RootHandle, WeakRef, WeakRefInner};

use crate::gc::heap::{HandleEntry, Heap, PersistentRootTable, PERSISTENT_ROOT_SHARDS};
use crate::gc::to_vm::{ContextReclaimHook, ExternalRootScanner};

impl Heap {
    /// **fix-wasm-string-ops**: this heap's process-unique, never-reused epoch (assigned at
    /// construction). See [`Heap::heap_epoch`] and [`crate::object::string::str_meta`].
    #[inline]
    pub fn heap_epoch(&self) -> u64 {
        self.epoch
    }

    pub fn var_chunk_stamp(&self, b: crate::object::header::VarGcRef) -> Option<(u32, u32)> {
        let (chunk, epoch) = self.weak_stamp(b);
        (chunk != u32::MAX).then_some((chunk, epoch))
    }

    pub(in crate::gc) fn dedicated_var_chunk_stamp(
        &self,
        b: crate::object::header::VarGcRef,
        payload: usize,
    ) -> Option<(u32, u32)> {
        let (_, size_class) = crate::gc::var_region::class_for_with_limit(payload, self.loh_bytes);
        if size_class == crate::gc::var_region::OVERSIZED_CLASS {
            self.var_chunk_stamp(b)
        } else {
            None
        }
    }

    pub fn var_chunk_unchanged(&self, chunk: u32, epoch: u32) -> bool {
        self.region_var.lock().chunk_epoch(chunk) == Some(epoch)
    }

    // ── 2. Roots / scanner ───────────────────────────────────────────────────

    /// Replace the external root provider used by marking and, when the
    /// provider supplies root categories, by heap diagnostics.
    pub(crate) fn set_external_root_scanner(&self, scanner: ExternalRootScanner) {
        *self.external_root_scanner.lock() = Some(scanner);
    }

    /// **add-lazy-context-unload **: wire the collectible-context
    /// reclaimer. Drives `Unloading` context reclamation on major STW collects.
    pub(crate) fn set_context_reclaimer(&self, hook: ContextReclaimHook) {
        *self.context_reclaimer.lock() = Some(hook);
    }

    /// Wire the flag and wakeup together before publishing the VM.
    pub(crate) fn defer_auto_collect_until_safepoint(
        &self,
        flag: std::sync::Arc<std::sync::atomic::AtomicBool>,
        poke: std::sync::Arc<dyn Fn() + Send + Sync>,
    ) {
        *self.external_needs_collect.lock() = Some(flag);
        *self.safepoint_poke.lock() = Some(poke);
    }

    // ── 1. Allocation ────────────────────────────────────────────────────────

    pub fn alloc_object(
        &self,
        type_desc: Arc<TypeDesc>,
        slots: Vec<Value>,
        native: NativeData,
    ) -> Value {
        // unify-object-byte-layout (PR-2): `slots` is **initial field values by slot index**.
        // Zeroed fields are every field's default, so with no initial values (and no native
        // backing) the object is built straight in its block. Otherwise it is built outside the
        // heap first: encoding a value can allocate (a boxed primitive in an `object` field), and
        // no allocation may happen between taking an object's block and publishing it.
        if slots.is_empty() && matches!(native, NativeData::None) {
            return self.alloc_instance_in_region(type_desc, crate::object::TypeArgs::empty());
        }
        let obj = OwnedObject::with_native(type_desc, native);
        for (i, v) in slots.into_iter().enumerate() {
            obj.set_field_value(i, &v);
        }
        self.alloc_owned_in_region(obj)
    }

    /// Publish the flag before the first private instance can reach another thread.
    pub(crate) fn alloc_private_instance(
        &self, mut obj: OwnedObject, identity: crate::object::ReflectedTypeKey,
    ) -> Value {
        obj.install_instance_identity(identity);
        self.has_private_instances.store(true, std::sync::atomic::Ordering::Release);
        self.alloc_script_object(obj)
    }

    #[inline]
    pub(crate) fn has_private_instances(&self) -> bool {
        self.has_private_instances.load(std::sync::atomic::Ordering::Acquire)
    }

    pub fn alloc_script_object(&self, obj: OwnedObject) -> Value {
        self.alloc_owned_in_region(obj)
    }

    pub fn alloc_instance(&self, type_desc: Arc<TypeDesc>, type_args: crate::object::TypeArgs) -> Value {
        self.alloc_instance_in_region(type_desc, type_args)
    }

    /// Allocate an instance borrowing a `TypeDesc` owned by `VmCore`'s `TypeTable` (zero `Arc`
    /// traffic and zero `retained_type_descs` lookup).
    ///
    /// # Safety
    /// `type_desc` must point to a live `Arc<TypeDesc>` that strictly outlives this `Heap`.
    #[inline]
    pub(crate) unsafe fn alloc_instance_borrowed(
        &self,
        type_desc: &TypeDesc,
        type_args: crate::object::TypeArgs,
    ) -> Value {
        self.alloc_instance_borrowed_in_region(type_desc, type_args)
    }

    #[inline]
    pub(crate) fn plain_object_alloc_meta(&self, type_desc: &TypeDesc) -> Option<(usize, usize, u8)> {
        self.plain_object_alloc_meta_in_region(type_desc)
    }

    #[inline]
    pub(crate) unsafe fn alloc_plain_object_tlab_fast(
        &self,
        type_desc: &TypeDesc,
        payload: usize,
        footprint: usize,
        size_class: u8,
    ) -> Option<crate::object::ObjRef> {
        unsafe {
            self.alloc_plain_object_tlab_fast_in_region(type_desc, payload, footprint, size_class)
        }
    }

    /// unify Phase 2 R3（装箱统一）：装箱一个基元（整数）成堆对象 + 引用身份——载荷装裸标量（LE 字节，
    /// 宽度由调用方按 wrapper 定，见 `corelib/core/convert.rs::box_prim_to_heap`），**不走
    /// `type_desc.inline_regions()`**（基元 wrapper 如 Int32 是零字段 struct，layout size=0，装不下标量）。
    /// 返 `Value::Object`，调用方包成 `Value::BoxedStruct`（与 struct 装箱同款引用身份/GC/反射路径）。
    pub fn alloc_boxed_prim(&self, type_desc: Arc<TypeDesc>, scalar_bytes: &[u8]) -> Value {
        self.alloc_boxed_bytes_in_region(type_desc, scalar_bytes)
    }

    pub(crate) fn alloc_array_with(
        &self,
        desc: &'static crate::object::ArrayDesc,
        len: usize,
        layout: Option<Arc<crate::object::StructTypeLayout>>,
        init: &mut dyn FnMut(&crate::object::ArrayObject),
    ) -> Value {
        self.alloc_array_block(desc, len, layout, init)
    }

    pub(crate) fn alloc_array_with_zero_from(
        &self,
        desc: &'static crate::object::ArrayDesc,
        len: usize,
        layout: Option<Arc<crate::object::StructTypeLayout>>,
        zero_from: usize,
        init: &mut dyn FnMut(&crate::object::ArrayObject),
    ) -> Value {
        self.alloc_array_block_zero_from(desc, len, layout, zero_from, init)
    }

    /// Single-TLAB-lookup fast path for zero-initialized non-struct arrays. Returns `None`
    /// whenever the slow path is required (strict OOM, bounded heap, active sampler, LOH size,
    /// TLAB refill/flush budget, or pending hole refill).
    #[inline]
    pub(crate) fn alloc_array_tlab_fast(
        &self,
        desc: &'static crate::object::ArrayDesc,
        len: usize,
    ) -> Option<crate::object::ArrRef> {
        use std::sync::atomic::Ordering;
        crate::gc::to_vm::debug_assert_not_native_parked();
        if self.strict_oom_atomic.load(Ordering::Relaxed)
            || self.max_bytes_atomic.load(Ordering::Relaxed) != u64::MAX
            || self.sampler_active.load(Ordering::Relaxed)
        {
            return None;
        }
        let payload = desc.payload_bytes(len, None)?;
        let (footprint, size_class) =
            crate::gc::var_region::class_for_with_limit(payload, self.loh_bytes);
        if size_class == crate::gc::var_region::OVERSIZED_CLASS {
            return None;
        }
        let size = (crate::object::header::GcBlockHeader::DATA_OFFSET + payload) as u64;
        let vref = crate::gc::tlab::try_with_armed_tlab(|tlab| {
            if tlab.heap_epoch != self.epoch {
                return None;
            }
            let next_bytes = tlab.pending_bytes + size;
            if next_bytes >= tlab.flush_budget {
                return None;
            }
            let vref = tlab
                .var
                .as_mut()?
                .fill(payload, footprint, size_class, desc.block_type())?;
            tlab.pending_allocs += 1;
            tlab.pending_bytes = next_bytes;
            Some(vref)
        })?;
        let vref = self.shade_var_newborn(vref);
        // SAFETY: fresh unpublished zeroed block sized for `payload` bytes.
        unsafe { crate::object::ArrayObject::install(vref.header_raw(), payload, desc, None) };
        vref.publish();
        Some(crate::object::ArrRef::from_var(vref))
    }

    pub fn alloc_closure(&self, data: ClosureData) -> Value {
        self.alloc_closure_in_region(data)
    }

    pub fn try_alloc_str(&self, s: &str) -> Option<crate::object::Str> {
        self.try_alloc_str_in_region(s)
    }

    pub fn alloc_str(&self, s: &str) -> crate::object::Str {
        self.alloc_str_in_region(s)
    }

    /// Single-TLAB-lookup fast path for allocating a GC string from already-validated UTF-8 bytes
    /// with known ASCII status. Skips payload zeroing before copying and falls back to `None`
    /// whenever the slow path is required.
    ///
    /// # Safety
    /// `bytes` must be valid UTF-8, and `is_ascii` must match `bytes.is_ascii()`.
    #[inline]
    pub(crate) unsafe fn alloc_str_tlab_fast(
        &self,
        bytes: &[u8],
        is_ascii: bool,
    ) -> Option<crate::object::Str> {
        use std::sync::atomic::Ordering;
        crate::gc::to_vm::debug_assert_not_native_parked();
        if self.strict_oom_atomic.load(Ordering::Relaxed)
            || self.max_bytes_atomic.load(Ordering::Relaxed) != u64::MAX
            || self.sampler_active.load(Ordering::Relaxed)
        {
            return None;
        }
        let total = bytes.len();
        if total > u32::MAX as usize {
            return None;
        }
        let (footprint, size_class) =
            crate::gc::var_region::class_for_with_limit(total, self.loh_bytes);
        if size_class == crate::gc::var_region::OVERSIZED_CLASS {
            return None;
        }
        let size = (crate::object::header::GcBlockHeader::DATA_OFFSET + total) as u64;
        let vref = crate::gc::tlab::try_with_armed_tlab(|tlab| {
            if tlab.heap_epoch != self.epoch {
                return None;
            }
            let next_bytes = tlab.pending_bytes + size;
            if next_bytes >= tlab.flush_budget {
                return None;
            }
            let vref = tlab.var.as_mut()?.fill_zero_from(
                total,
                footprint,
                size_class,
                crate::object::header::BlockType::Str,
                total,
            )?;
            tlab.pending_allocs += 1;
            tlab.pending_bytes = next_bytes;
            Some(vref)
        })?;
        let vref = self.shade_var_newborn(vref);
        // SAFETY: fresh unpublished `BlockType::Str` block of `total` bytes; caller guarantees valid UTF-8.
        unsafe {
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), vref.payload_as_ptr::<u8>(), total);
        }
        if is_ascii {
            vref.set_ascii_str();
        }
        vref.publish();
        Some(crate::object::Str::from_var_ref(vref))
    }

    /// Allocate a GC string from `&str`, skipping the `is_ascii()` byte scan when the caller
    /// already knows `s` came from an ASCII-flagged parent string.
    #[inline]
    pub(crate) fn alloc_str_known_ascii(
        &self,
        s: &str,
        known_ascii: bool,
    ) -> crate::object::Str {
        unsafe {
            self.try_alloc_str_with_in_region(
                s.len(),
                known_ascii.then_some(true),
                |dst| dst.copy_from_slice(s.as_bytes()),
            )
        }
        .expect("string payload exceeds u32::MAX block limit")
    }

    /// Allocate a `total`-byte GC string and fill its valid UTF-8 bytes directly in place.
    ///
    /// # Safety
    /// `init` must write valid UTF-8 across the entire `total`-byte slice.
    #[inline]
    pub(crate) unsafe fn try_alloc_str_with(
        &self,
        total: usize,
        known_ascii: Option<bool>,
        init: impl FnOnce(&mut [u8]),
    ) -> Option<crate::object::Str> {
        unsafe { self.try_alloc_str_with_in_region(total, known_ascii, init) }
    }

    pub fn try_alloc_str_concat2(&self, a: &str, b: &str) -> Option<crate::object::Str> {
        self.try_alloc_str_concat2_in_region(a, b)
    }

    pub fn alloc_str_concat2(&self, a: &str, b: &str) -> crate::object::Str {
        self.alloc_str_concat2_in_region(a, b)
    }

    // ── 2. Roots ─────────────────────────────────────────────────────────────

    pub fn pin_root(&self, value: Value) -> RootHandle {
        if self
            .frame_pin_depth
            .load(std::sync::atomic::Ordering::Acquire)
            == 0
        {
            return self.persistent_roots.insert(value);
        }
        let mut i = self.inner.lock();
        let handle = RootHandle(i.next_root_id);
        i.next_root_id += 1;
        i.roots.insert(handle, value);
        i.stats.roots_pinned += 1;
        if let Some(pins) = i.frame_pins.last_mut() {
            pins.push(handle);
        }
        handle
    }

    /// Pin a GC root whose lifetime is independent of C-ABI `enter_frame`/`leave_frame` scopes
    /// (e.g. active `Task` handles and suspended continuations managed by `TaskRuntime`).
    pub fn pin_persistent_root(&self, value: Value) -> RootHandle {
        self.persistent_roots.insert(value)
    }

    /// Read the current `Value` stored under a pinned [`RootHandle`] (updated in place by moving GC).
    pub fn read_root(&self, handle: RootHandle) -> Option<Value> {
        if PersistentRootTable::is_persistent(handle) {
            return self.persistent_roots.get(handle);
        }
        self.inner.lock().roots.get(&handle).copied()
    }

    /// Replace the `Value` stored under an existing [`RootHandle`].
    pub fn replace_root(&self, handle: RootHandle, value: Value) {
        if PersistentRootTable::is_persistent(handle) {
            self.persistent_roots.replace(handle, value);
            return;
        }
        let mut i = self.inner.lock();
        if let Some(slot) = i.roots.get_mut(&handle) {
            *slot = value;
        }
    }

    pub fn unpin_root(&self, handle: RootHandle) {
        if PersistentRootTable::is_persistent(handle) {
            let _ = self.persistent_roots.remove(handle);
            return;
        }
        let mut i = self.inner.lock();
        if i.roots.remove(&handle).is_some() {
            i.stats.roots_pinned = i.stats.roots_pinned.saturating_sub(1);
        }
    }

    /// An empty [`PinnedRoots`] guard on this heap: pin values into it as they appear.
    pub fn pinned_roots(&self) -> PinnedRoots<'_> {
        PinnedRoots::new(self)
    }

    /// Pin every value now, until the returned guard drops.
    pub fn pin_all(&self, values: impl IntoIterator<Item = Value>) -> PinnedRoots<'_> {
        PinnedRoots::all(self, values)
    }

    pub fn enter_frame(&self) -> FrameMark {
        let mut i = self.inner.lock();
        let depth = i.frame_pins.len() as u32;
        i.frame_pins.push(Vec::new());
        self.frame_pin_depth
            .store(i.frame_pins.len() as u32, std::sync::atomic::Ordering::Release);
        FrameMark(depth)
    }

    pub fn leave_frame(&self, mark: FrameMark) {
        let mut i = self.inner.lock();
        while i.frame_pins.len() as u32 > mark.0 {
            if let Some(pins) = i.frame_pins.pop() {
                for h in pins {
                    if i.roots.remove(&h).is_some() {
                        i.stats.roots_pinned = i.stats.roots_pinned.saturating_sub(1);
                    }
                }
            }
        }
        self.frame_pin_depth
            .store(i.frame_pins.len() as u32, std::sync::atomic::Ordering::Release);
    }

    /// Every root the collector marks first: pinned roots and the targets of strong
    /// handles. The caller must hold a VM pause throughout the visit.
    pub fn for_each_root(&self, visitor: &mut dyn FnMut(&Value)) {
        self.inner.lock().visit_roots(&mut *visitor);
        self.persistent_roots.visit_all(visitor);
    }

    // ── 3. Write barriers ────────────────────────────────────────────────────
    //
    // Production STW-mode is no-op; `#[cfg(test)]` always fires the test observer regardless
    // of mode.
    //
    // Under `GenerationalMarkSweep` the override records old→young writes
    // in the remembered set (`barrier.rs`).
    //
    // Caller contract: invoke ONLY when `new.is_heap_ref() == true`
    // (Decision 1 of add-write-barriers). The generational arm
    // `debug_assert!`s the contract.



    /// `write_barrier_field` acts only in generational mode, for an owner at least
    /// `promotion_age` old that is not yet remembered (`barrier.rs`).
    pub fn jit_barrier_bytes(&self) -> Option<(*const std::sync::atomic::AtomicU8, *const std::sync::atomic::AtomicU8)> {
        Some((&self.mode, &self.promotion_age))
    }

    #[cfg(test)]
    pub fn is_remembered_for_test(&self, owner: &Value) -> bool {
        match owner {
            Value::Object(o) | Value::BoxedStruct(o) => o.var_ref().is_remembered(),
            Value::Array(a) => a.var_ref().is_remembered(),
            _ => false,
        }
    }


    // ── 4. Object Model ──────────────────────────────────────────────────────


    pub fn scan_object_refs(&self, value: &Value, visitor: &mut dyn FnMut(&Value)) {
        // unify-gc-heap PR-5: read-only graph enumeration is now the `for_marking = false`
        // mode of the single-source `Value::visit_gc_children` (no mark side effects; a
        // closure's captured refs are descended directly). Snapshot / retention only.
        value.visit_gc_children(None, visitor);
    }

    // ── 5. Collection control ────────────────────────────────────────────────

    /// Current GC mode. Read on
    /// the barrier hot path + `run_cycle_collection` entry. `Relaxed`
    /// ordering — mode changes are observed at the next collect / next
    /// write, not synchronized with anything else.
    pub fn mode(&self) -> crate::gc::GcMode {
        crate::gc::GcMode::from_u8(self.mode.load(std::sync::atomic::Ordering::Relaxed))
    }

    /// Switch GC mode at runtime.
    /// Takes effect at the next collect; in-progress collects complete
    /// with their original mode. Serialize changes with the young-set rebuild.
    pub fn set_mode(&self, mode: crate::gc::GcMode) {
        // fix-young-list-only-when-generational: the regions' young set is minor
        // GC's index, and minor GC runs only in this mode — so the regions'
        // maintenance flag is part of the mode, set here in the same breath as
        // the store. Switching *to* generational rebuilds the set from the
        // live entries, so a heap that has already allocated collects correctly.
        let generational = mode == crate::gc::GcMode::GenerationalMarkSweep;
        // The young set's bitmaps are only allocated while generational.
        {
            let mut region = self.region_var.lock();
            region.set_generational(generational);
            if generational && self.mode() != mode {
                // Only a collector pause can safely inspect the owners' payloads.
                self.rebuild_remembered.store(true, std::sync::atomic::Ordering::Release);
            }
            self.mode.store(mode as u8, std::sync::atomic::Ordering::Relaxed);
        }
        // arm-gc-by-default: the two modes size their growth gate differently (a nursery vs
        // a full allowance), so the cached trip point has to be recomputed.
        self.rearm_auto_collect();
    }






    pub fn pause(&self)  { self.inner.lock().pause_count += 1; }
    pub fn resume(&self) {
        let mut i = self.inner.lock();
        i.pause_count = i.pause_count.saturating_sub(1);
    }

    // ── 6. Heap config ───────────────────────────────────────────────────────

    pub fn set_max_heap_bytes(&self, max: Option<u64>) {
        let mut i = self.inner.lock();
        i.stats.max_bytes      = max;
        i.near_limit_warned    = false; // reset 让新阈值能再次触发 NearHeapLimit
        // add-gc-tlab (stage 2): mirror into the lock-free atomic (u64::MAX = None)
        // so `check_pressure` reads the limit without the inner lock.
        self.max_bytes_atomic.store(
            max.unwrap_or(u64::MAX),
            std::sync::atomic::Ordering::Relaxed,
        );
        drop(i);
        // arm-gc-by-default: the soft cap squeezes the allowance, so the cached trip point is
        // stale as soon as it changes. (`rearm_auto_collect` is lock-free but takes no chances
        // with a guard still alive — hence the explicit `drop` above.)
        self.rearm_auto_collect();
    }

    pub fn used_bytes(&self) -> u64 {
        self.used_bytes_atomic() // add-gc-tlab (option B): lock-free atomic counter
    }

    pub fn set_strict_oom(&self, enabled: bool) {
        self.inner.lock().strict_oom = enabled;
        // add-gc-tlab (stage 2): mirror so the alloc fast path can check strict
        // mode lock-free (D6: strict OOM bypasses the TLAB for precise refund).
        self.strict_oom_atomic.store(enabled, std::sync::atomic::Ordering::Relaxed);
    }




    pub(crate) fn retire_parked_tlab(&self, slot: &crate::gc::tlab::ParkedTlabSlot) {
        if let Some(p) = slot.take() { Heap::retire_claims(self, p) }
    }

    // ── 7. Finalization ──────────────────────────────────────────────────────

    /// Finalizers live in a side table keyed by block address (object model R6 / R9); the sweep
    /// fires them through the flagged-dead list.
    pub fn register_finalizer(&self, value: &Value, fin: FinalizerFn) {
        if let Some(b) = Self::owner_block(value) {
            self.set_block_finalizer(b, fin);
        } // 原子值无 finalizer
    }

    pub fn cancel_finalizer(&self, value: &Value) {
        if let Some(b) = Self::owner_block(value) {
            let _ = self.take_block_finalizer(b);
        }
    }

    // ── 8. Weak references ───────────────────────────────────────────────────

    pub fn make_weak(&self, value: &Value) -> Option<WeakRef> {
        match value {
            Value::Object(gc) => Some(WeakRef {
                inner: WeakRefInner::Object(self.downgrade_object(gc)),
            }),
            Value::Array(gc) => Some(WeakRef {
                inner: WeakRefInner::Array(self.downgrade_array(gc)),
            }),
            _ => None,
        }
    }

    pub fn upgrade_weak(&self, weak: &WeakRef) -> Option<Value> {
        // Shade while marking; refuse a doomed target while sweeping.
        self.weak_value(weak).filter(|v| self.admit_resurrected(v))
    }

    /// Compare identities during a heap pause without resurrecting or marking the target.
    pub(crate) fn weak_target_address(&self, weak: &WeakRef) -> Option<usize> {
        Some(self.weak_value(weak)?.gc_block()?.addr())
    }

    fn weak_value(&self, weak: &WeakRef) -> Option<Value> {
        match &weak.inner {
            WeakRefInner::Object(w) => self.upgrade_weak_object(w).map(Value::Object),
            WeakRefInner::Array (w) => self.upgrade_weak_array(w).map(Value::Array),
        }
    }

    // ── 8.6 Soft references ──────────────────────────────────────────────────




    // ── 8.5 Handle table ────────────────────────────────────────────────────

    pub fn handle_alloc(&self, target: &Value, kind: GcHandleKind) -> u64 {
        let entry = match (target, kind) {
            (Value::Null, _) => return 0,
            (Value::Object(g), GcHandleKind::Strong) => HandleEntry::StrongObject(*g),
            (Value::Array (g), GcHandleKind::Strong) => HandleEntry::StrongArray (*g),
            (Value::Object(g), GcHandleKind::Weak)   => HandleEntry::WeakObject(self.downgrade_object(g)),
            (Value::Array (g), GcHandleKind::Weak)   => HandleEntry::WeakArray (self.downgrade_array(g)),
            // Atomic Strong: just clone the Value into the slot.
            (v, GcHandleKind::Strong) => HandleEntry::StrongAtomic(v.clone()),
            // Atomic Weak: rejected — atomics aren't Rc-backed, can't weak-ref.
            (_, GcHandleKind::Weak) => return 0,
        };
        self.inner.lock().handle_slab.alloc(entry)
    }

    pub fn handle_target(&self, slot: u64) -> Option<Value> {
        // The entry is copied out first: upgrading a weak object reference takes the region lock,
        // which must not nest inside `inner`.
        let entry = self.inner.lock().handle_slab.get(slot).cloned();
        let v = entry.and_then(|e| e.target(self));
        // add-incremental-major-gc M2a/M2b: weak handles — see `Heap::admit_resurrected`.
        v.filter(|v| self.admit_resurrected(v))
    }

    pub fn handle_is_alloc(&self, slot: u64) -> bool {
        self.inner.lock().handle_slab.get(slot).is_some()
    }

    pub fn handle_kind(&self, slot: u64) -> Option<GcHandleKind> {
        self.inner.lock().handle_slab.get(slot).map(|e| e.kind())
    }

    pub fn handle_free(&self, slot: u64) {
        self.inner.lock().handle_slab.free(slot);
    }

    // ── 9. Event observers ───────────────────────────────────────────────────

    pub fn add_observer(&self, observer: Arc<dyn GcObserver>) -> ObserverId {
        let mut i = self.inner.lock();
        let id = ObserverId(i.next_observer_id);
        i.next_observer_id += 1;
        i.observers.push((id, observer));
        i.stats.observers = i.observers.len() as u64;
        id
    }

    pub fn remove_observer(&self, id: ObserverId) {
        let mut i = self.inner.lock();
        i.observers.retain(|(o_id, _)| *o_id != id);
        i.stats.observers = i.observers.len() as u64;
    }

    // ── 10. Profiler ─────────────────────────────────────────────────────────

    pub fn set_alloc_sampler(&self, sampler: Option<AllocSamplerFn>) {
        let active = sampler.is_some();
        self.inner.lock().alloc_sampler = sampler;
        // add-gc-tlab (stage 2): mirror so the fast path skips the sampler
        // inner.lock() unless sampling is actually on.
        self.sampler_active.store(active, std::sync::atomic::Ordering::Relaxed);
    }


    pub fn iterate_live_objects(&self, visitor: &mut dyn FnMut(&Value)) {
        // Every alive object / array block, once each (the region walk visits each block once).
        for v in self.snapshot_live_from_registry() {
            visitor(&v);
        }
    }

    // ── 11. Stats ────────────────────────────────────────────────────────────

}

impl Heap {
    pub fn alloc_array(&self, elems: Vec<Value>) -> Value {
        crate::object::ArrayObject::alloc_untyped(self, elems)
    }
    pub fn alloc_array_typed(&self, element_type: &str, elems: Vec<Value>) -> Value {
        crate::object::ArrayObject::alloc_typed(self, element_type, elems)
    }
    pub fn alloc_bytes(&self, bytes: Vec<u8>) -> Value {
        crate::object::ArrayObject::alloc_bytes(self, &bytes)
    }
}

/// Owns one optional pin independently of C-ABI frame scopes. A missing pin
/// differs from a pin holding `Value::Null`. Never expose or copy the handle.
#[must_use = "the persistent root is released when the guard drops"]
pub(crate) struct PersistentRoot<'a> {
    heap: &'a Heap,
    handle: Option<RootHandle>,
}

impl<'a> PersistentRoot<'a> {
    pub(crate) fn empty(heap: &'a Heap) -> Self {
        Self { heap, handle: None }
    }

    /// Transfer sole responsibility for releasing an existing persistent pin.
    /// The caller must have removed the handle from its previous owner.
    pub(crate) fn adopt(heap: &'a Heap, handle: Option<RootHandle>) -> Self {
        Self { heap, handle }
    }

    pub(crate) fn read(&self) -> Option<Value> {
        self.handle.and_then(|handle| self.heap.read_root(handle))
    }

    pub(crate) fn store(&mut self, value: Value) {
        match self.handle {
            Some(handle) => self.heap.replace_root(handle, value),
            None => self.handle = Some(self.heap.pin_persistent_root(value)),
        }
    }
}

impl Drop for PersistentRoot<'_> {
    fn drop(&mut self) {
        if let Some(handle) = self.handle {
            self.heap.unpin_root(handle);
        }
    }
}

/// Values pinned as GC roots for the span of a scope.
///
/// A value that lives only in Rust between two calls that may collect has to stay reachable
/// for exactly that span. The guard holds the handles; dropping it returns them to the heap on
/// every exit path, so a root is never left pinned past its use, and never released twice.
/// Make one with [`Heap::pinned_roots`] or [`Heap::pin_all`].
#[must_use = "the values stay pinned only while the guard lives"]
pub struct PinnedRoots<'a> {
    heap: &'a Heap,
    shard: usize,
    handles: smallvec::SmallVec<[RootHandle; 8]>,
}

impl<'a> PinnedRoots<'a> {
    fn new(heap: &'a Heap) -> Self {
        Self { heap, shard: usize::MAX, handles: smallvec::SmallVec::new() }
    }

    fn all(heap: &'a Heap, values: impl IntoIterator<Item = Value>) -> Self {
        let mut roots = Self::new(heap);
        roots.extend(values);
        roots
    }

    /// Pin `value` until the guard drops. Non-heap primitives need no GC root.
    #[inline]
    pub fn pin(&mut self, value: Value) {
        if !value.is_heap_ref() {
            return;
        }
        let handle = if self.shard == usize::MAX {
            let h = self.heap.persistent_roots.insert(value);
            self.shard = (h.0 as usize) & (PERSISTENT_ROOT_SHARDS - 1);
            h
        } else {
            self.heap.persistent_roots.insert_in_shard(self.shard, value)
        };
        self.handles.push(handle);
    }

    /// Pin every heap-reference value until the guard drops.
    pub fn extend(&mut self, values: impl IntoIterator<Item = Value>) {
        if self.shard == usize::MAX {
            let mut iter = values.into_iter().filter(Value::is_heap_ref);
            let Some(first) = iter.next() else {
                return;
            };
            let h = self.heap.persistent_roots.insert(first);
            self.shard = (h.0 as usize) & (PERSISTENT_ROOT_SHARDS - 1);
            self.handles.push(h);
            self.heap
                .persistent_roots
                .insert_batch_in_shard(self.shard, iter, &mut self.handles);
        } else {
            self.heap
                .persistent_roots
                .insert_batch_in_shard(self.shard, values, &mut self.handles);
        }
    }
}

impl Drop for PinnedRoots<'_> {
    fn drop(&mut self) {
        if !self.handles.is_empty() {
            self.heap
                .persistent_roots
                .remove_batch_in_shard(self.shard, &self.handles);
        }
    }
}
