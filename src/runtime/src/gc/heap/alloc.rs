//! `Heap` 分配尾部：region 分配 + OOM 兜底 + 压力检查 + size 估算/查询。
//! 从 `heap.rs` 拆出（refactor-arc-heap-modularization）。

use crate::object::Value;
use crate::object::ClosureData;
use crate::object::header::{BlockType, GcBlockHeader};
use crate::gc::types::{AllocKind, AllocSample, GcEvent};

impl crate::gc::Heap {
    /// alloc 通用通路：bump stats + 检查压力 + 触发 sampler。
    ///
    /// **add-custom-allocator P1 **: previously pushed a
    /// WeakRef to `heap_registry`; that field is gone now — the region
    /// itself is the authoritative liveness store, iterated directly
    /// by sweep / iterate_live_objects / snapshot helpers.
    /// `kind_fn` is a closure so the `AllocKind` — in particular
    /// `AllocKind::Object`'s **class-name `String` clone** — is materialized
    /// only when an alloc sampler is actually installed (the rare profiling
    /// case). On the hot allocation path with no sampler it is never called,
    /// saving a heap alloc + memcpy per object `new` (measured ~10% on
    /// allocation-heavy JIT loops).
    pub(super) fn record_alloc(&self, _value: &Value, kind_fn: impl FnOnce() -> AllocKind, size: usize) {
        use std::sync::atomic::Ordering;
        crate::gc::to_vm::debug_assert_not_native_parked();
        // 1. 更新 stats —— **add-gc-tlab (option B)**: lock-free atomic counters (no inner lock).
        //    `Relaxed` is sufficient: these are monotone heuristic counters, not synchronization.
        self.allocations.fetch_add(1, Ordering::Relaxed);
        self.used_bytes.fetch_add(size as u64, Ordering::Relaxed);
        // 2. 压力检查（可能触发 GcEvent）—— reads the atomic used_bytes.
        self.check_pressure(size as u64);
        // 3. Sampler 调度（仅采样时构造 AllocKind → 省掉热路径的类名 String clone）
        let sampler = self.inner.lock().alloc_sampler.clone();
        if let Some(s) = sampler {
            s(&AllocSample {
                kind: kind_fn(),
                size_bytes: size,
                timestamp_us: Self::now_us(),
            });
        }
    }

    /// Flush any thread-local buffered TLAB allocation counts into this heap's atomic counters.
    #[inline]
    pub(super) fn flush_thread_tlab_counters(&self) {
        use std::sync::atomic::Ordering;
        let (allocs, bytes) = crate::gc::tlab::with_current_tlab(|tlab| {
            if tlab.heap_epoch == self.epoch && (tlab.pending_allocs != 0 || tlab.pending_bytes != 0) {
                tlab.take_pending_counters()
            } else {
                (0, 0)
            }
        });
        if allocs != 0 {
            self.allocations.fetch_add(allocs, Ordering::Relaxed);
        }
        if bytes != 0 {
            self.used_bytes.fetch_add(bytes, Ordering::Relaxed);
        }
    }

    /// **add-gc-tlab (option B)**: read the lock-free live `used_bytes` counter.
    #[inline]
    pub(super) fn used_bytes_atomic(&self) -> u64 {
        self.flush_thread_tlab_counters();
        self.used_bytes.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// **add-gc-tlab (option B)**: saturating subtract on the atomic `used_bytes`, used by the
    /// collect paths to account reclaimed bytes. A CAS loop keeps the saturation correct even
    /// though collect runs under STW (no concurrent alloc) — cheap and future-proof.
    pub(super) fn sub_used_bytes(&self, n: u64) {
        use std::sync::atomic::Ordering;
        let mut cur = self.used_bytes.load(Ordering::Relaxed);
        loop {
            let new = cur.saturating_sub(n);
            match self.used_bytes.compare_exchange_weak(cur, new, Ordering::Relaxed, Ordering::Relaxed) {
                Ok(_) => break,
                Err(actual) => cur = actual,
            }
        }
        // **arm-gc-by-default **: this is the one point every collect path passes
        // through once its cycle is accounted for, so it is where the next trip point is
        // recomputed. It must stay **lock-free**: three of the four call sites hold
        // `inner.lock()` (they credit the bytes inside the same stats block), and
        // `parking_lot::Mutex` is not reentrant.
        self.rearm_auto_collect();
    }

    /// **add-gc-tlab (stage 2/3)**: the lock-free counterpart of [`record_alloc`]
    /// for the TLAB fast path. Buffers allocation count and bytes in thread-local
    /// storage and flushes to the shared atomic counters in batches to eliminate
    /// cross-core cache-line bouncing on every allocation.
    ///
    /// MUST be called **outside** the TLAB borrow (`with_current_tlab`).
    pub(super) fn record_alloc_fast(&self, kind_fn: impl FnOnce() -> AllocKind, size: usize) {
        use std::sync::atomic::Ordering;
        crate::gc::to_vm::debug_assert_not_native_parked();
        let size_u64 = size as u64;
        let bounded = self.max_bytes_atomic.load(Ordering::Relaxed) != u64::MAX;
        let sampled = self.sampler_active.load(Ordering::Relaxed);

        if !bounded && !sampled {
            // Fast path: accumulate into TLS and flush only when `flush_budget` is reached.
            let flushed = crate::gc::tlab::with_current_tlab(|tlab| {
                if tlab.heap_epoch != self.epoch {
                    return Some((1u64, size_u64));
                }
                tlab.pending_allocs += 1;
                tlab.pending_bytes += size_u64;
                if tlab.pending_bytes < tlab.flush_budget {
                    return None;
                }
                Some(tlab.take_pending_counters())
            });
            let Some((allocs, bytes)) = flushed else {
                return;
            };
            self.allocations.fetch_add(allocs, Ordering::Relaxed);
            let new_used = self.used_bytes.fetch_add(bytes, Ordering::Relaxed) + bytes;
            let next_at = self.next_collect_at.load(Ordering::Relaxed);
            let next_budget = next_at
                .saturating_sub(new_used)
                .clamp(1, crate::gc::tlab::TLAB_COUNTER_FLUSH_BYTES);
            crate::gc::tlab::with_current_tlab(|tlab| {
                if tlab.heap_epoch == self.epoch {
                    tlab.flush_budget = next_budget;
                }
            });
            if new_used >= next_at {
                self.maybe_auto_collect();
            }
            return;
        }

        // Bounded heap or active sampler: flush pending counts immediately for exact tracking.
        let (pending_a, pending_b) = crate::gc::tlab::with_current_tlab(|tlab| {
            if tlab.heap_epoch == self.epoch {
                tlab.flush_budget = 0;
                tlab.take_pending_counters()
            } else {
                (0, 0)
            }
        });
        self.allocations.fetch_add(pending_a + 1, Ordering::Relaxed);
        let new_used = self.used_bytes.fetch_add(pending_b + size_u64, Ordering::Relaxed)
            + pending_b
            + size_u64;
        if sampled {
            let sampler = self.inner.lock().alloc_sampler.clone();
            if let Some(s) = sampler {
                s(&AllocSample {
                    kind: kind_fn(),
                    size_bytes: size,
                    timestamp_us: Self::now_us(),
                });
            }
        }
        if bounded {
            self.check_pressure(size_u64);
        }
        if new_used >= self.next_collect_at.load(Ordering::Relaxed) {
            self.maybe_auto_collect();
        }
    }

    /// **add-gc-tlab (stage 3)**: variable-length region fast path (strings /
    /// closures / var blocks). Bump-fills the calling thread's TLAB var claim
    /// lock-free; borrows a fresh chunk (retiring the full one) when needed.
    /// Called for a block whose size class fits a bump chunk. Returns `None` when
    /// unarmed or when this thread's TLAB holds foreign-heap claims.
    #[inline]
    fn tlab_alloc_var(
        &self,
        payload: usize,
        block_type: BlockType,
        footprint: usize,
        size_class: u8,
        zero_from: usize,
    ) -> Option<crate::object::header::VarGcRef> {
        crate::gc::tlab::try_with_armed_tlab(|tlab| {
            if tlab.heap_epoch != self.epoch {
                if tlab.is_unbound() {
                    tlab.heap_epoch = self.epoch;
                    tlab.flush_budget = 0;
                    tlab.holes.forget_dry();
                } else {
                    return None;
                }
            }
            // Bump-first within the thread's already-borrowed contiguous chunk for L1/L2 locality.
            // Only fall back to partially-live chunk holes when no active chunk can fit this block
            // (so holes are drained before borrowing a brand-new OS chunk).
            if let Some(claim) = tlab.var.as_mut() {
                if let Some(vref) = claim.fill_zero_from(payload, footprint, size_class, block_type, zero_from) {
                    return Some(vref);
                }
            }
            let stash = &mut tlab.holes;
            if stash.has(size_class)
                || (!stash.is_dry(size_class) && self.region_var.lock().take_holes(size_class, stash))
            {
                // SAFETY: owner thread; a slot of this class is ready; the stash's slots were taken
                // from this heap's region (the epoch check above binds the TLAB to it).
                return Some(unsafe { stash.fill_zero_from(size_class, payload, block_type, zero_from) });
            }
            // Publish the previous full claim (if any) and borrow its replacement under one
            // region lock. The owner initializes the new block after unlocking.
            let mut previous = tlab.var.take();
            let mut region = self.region_var.lock();
            if let Some(full) = previous.as_mut() {
                region.retire_chunk(full);
            }
            tlab.var = Some(region.borrow_chunk());
            // A fresh chunk (cap == CHUNK_BYTES) fits any non-oversized footprint.
            tlab.var.as_mut().and_then(|c| c.fill_zero_from(payload, footprint, size_class, block_type, zero_from))
        })
    }

    /// **add-gc-tlab (stage 3)**: acquire a fresh var block of `payload` bytes —
    /// via the lock-free TLAB fast path when armed + non-strict + non-oversized,
    /// else the locked `VarRegion::alloc_classified`. Returns the block handle plus whether
    /// the fast path was taken (so the caller records via the lock-free
    /// `record_alloc_fast` vs the locked `record_alloc` + `maybe_auto_collect`).
    /// The caller writes the payload into the returned (zeroed) block, then **publishes** it
    /// (`VarGcRef::publish`): a block filled into a reused slot is not alive until then (M12).
    #[inline]
    pub(super) fn acquire_var_block(
        &self,
        payload: usize,
        block_type: BlockType,
    ) -> (crate::object::header::VarGcRef, bool) {
        let zero_from = if block_type == BlockType::Str { payload } else { 0 };
        self.acquire_var_block_zero_from(payload, block_type, zero_from)
    }

    /// Acquire a var block whose tail `[zero_from..payload]` is zeroed; the caller must
    /// overwrite `[0..zero_from]` before calling [`VarGcRef::publish`].
    #[inline]
    pub(super) fn acquire_var_block_zero_from(
        &self,
        payload: usize,
        block_type: BlockType,
        zero_from: usize,
    ) -> (crate::object::header::VarGcRef, bool) {
        let (footprint, size_class) = crate::gc::var_region::class_for_with_limit(payload, self.loh_bytes);
        if size_class != crate::gc::var_region::OVERSIZED_CLASS
            && !self.strict_oom_atomic.load(std::sync::atomic::Ordering::Relaxed)
        {
            if let Some(vref) = self.tlab_alloc_var(payload, block_type, footprint, size_class, zero_from) {
                return (self.shade_var_newborn(vref), true); // 3.2 allocate-black
            }
        }
        (
            self.shade_var_newborn(
                self.region_var
                    .lock()
                    .alloc_classified_zero_from(payload, block_type, footprint, size_class, zero_from),
            ),
            false,
        )
    }

    // SATB records can exist without a live TLAB. Both native parking and
    // retirement must publish them before checking ownership of the claims.
    fn flush_thread_satb(&self) {
        let recorded = crate::gc::satb::take_thread_buffer(self.epoch);
        if recorded.is_empty() { return; }
        let mut queue = self.satb_queue.lock();
        if queue.is_empty() {
            *queue = recorded;
        } else {
            queue.extend(recorded);
        }
    }

    /// **add-gc-tlab (stage 2/3)**: retire the calling thread's TLAB — merge all
    /// borrowed chunks' filled contents back into their regions and drop the
    /// claims, leaving the TLAB unbound. Idempotent (no-op when already
    /// unbound). Called at safepoint park, before a collector marks, and at
    /// `VmContext::drop`. See the `Heap::retire_thread_tlab` contract.
    pub fn retire_thread_tlab(&self) {
        // add-incremental-major-gc M2a: hand this thread's SATB records to its heap (see gc::satb).
        self.flush_thread_satb();
        let (pending_a, pending_b) = crate::gc::tlab::with_current_tlab(|tlab| {
            if tlab.heap_epoch != self.epoch {
                // Not bound to this heap (or already unbound) → nothing of ours.
                return (0, 0);
            }
            let flushed = tlab.take_pending_counters();
            tlab.flush_budget = 0;
            let claim = tlab.var.take();
            let holes = Some(&mut tlab.holes).filter(|h| !h.is_empty());
            if claim.is_some() || holes.is_some() {
                let mut region = self.region_var.lock();
                if let Some(mut claim) = claim {
                    region.retire_chunk(&mut claim);
                }
                // M12: unused stashed slots go back on the free list before anything sweeps.
                if let Some(holes) = holes {
                    region.retire_holes(holes);
                }
            }
            tlab.heap_epoch = 0; // unbound
            flushed
        });
        if pending_a != 0 {
            self.allocations.fetch_add(pending_a, std::sync::atomic::Ordering::Relaxed);
        }
        if pending_b != 0 {
            self.used_bytes.fetch_add(pending_b, std::sync::atomic::Ordering::Relaxed);
        }
    }

    /// Set the calling thread's TLAB aside in `slot` (native park; see
    /// `Heap::park_thread_tlab`): both chunk claims and the M12 hole stash move out of the
    /// thread-local cell, which is left unbound. The SATB buffer is handed over as on retire.
    pub(crate) fn park_thread_tlab(&self, slot: &crate::gc::tlab::ParkedTlabSlot) {
        self.flush_thread_satb();
        let (parked, pending_a, pending_b) = crate::gc::tlab::with_current_tlab(|tlab| {
            if tlab.heap_epoch != self.epoch {
                return (None, 0, 0);
            }
            let (pa, pb) = tlab.take_pending_counters();
            tlab.flush_budget = 0;
            if tlab.var.is_none() && tlab.holes.is_empty() {
                tlab.heap_epoch = 0;
                return (None, pa, pb);
            }
            let p = crate::gc::tlab::ParkedTlab {
                var: tlab.var.take(),
                holes: std::mem::take(&mut tlab.holes),
                heap_epoch: tlab.heap_epoch,
            };
            tlab.heap_epoch = 0; // unbound while parked
            (Some(p), pa, pb)
        });
        if pending_a != 0 {
            self.allocations.fetch_add(pending_a, std::sync::atomic::Ordering::Relaxed);
        }
        if pending_b != 0 {
            self.used_bytes.fetch_add(pending_b, std::sync::atomic::Ordering::Relaxed);
        }
        if let Some(p) = parked {
            // A slot still holding a parked TLAB cannot happen (parks do not nest past the
            // outermost); retire defensively rather than lose it.
            if let Some(stale) = slot.put(p) { self.retire_claims(stale) }
        }
    }

    /// Take the set-aside TLAB back (unpark): claims and hole stash, dry marks included — no
    /// collection ran in between (one would have retired the slot), so the free lists did not
    /// grow and the marks still hold. If the TLAB got bound meanwhile, retire instead.
    pub(crate) fn unpark_thread_tlab(&self, slot: &crate::gc::tlab::ParkedTlabSlot) {
        let Some(p) = slot.take() else { return };
        if p.heap_epoch != self.epoch { return self.retire_claims(p); }
        let back = crate::gc::tlab::with_current_tlab(|tlab| {
            if !tlab.is_unbound() || !tlab.holes.is_empty() { return Some(p); }
            tlab.var = p.var;
            tlab.holes = p.holes;
            tlab.heap_epoch = p.heap_epoch;
            None
        });
        if let Some(p) = back { self.retire_claims(p) }
    }

    /// Merge a set-aside TLAB into the regions — the retire half of `retire_thread_tlab`:
    /// claims merged, unused stashed slots back on the free list (`retire_holes`), all under
    /// the same region-lock order as there.
    pub(super) fn retire_claims(&self, mut p: crate::gc::tlab::ParkedTlab) {
        let claim = p.var.take();
        if claim.is_some() || !p.holes.is_empty() {
            let mut region = self.region_var.lock();
            if let Some(mut claim) = claim {
                region.retire_chunk(&mut claim);
            }
            if !p.holes.is_empty() {
                region.retire_holes(&mut p.holes);
            }
        }
    }

    /// **Phase 3-OOM**: 检查在当前 used_bytes 基础上再分配 `size` 字节是否会
    /// 越过 max_heap_bytes 上限。仅在 strict_oom 模式下使用。
    pub(super) fn would_oom_after_alloc(&self, size: u64) -> (bool, u64) {
        let (strict, max) = { let i = self.inner.lock(); (i.strict_oom, i.stats.max_bytes) };
        if !strict { return (false, 0); }
        let Some(limit) = max else { return (false, 0); };
        // The cap is judged by the true footprint (`gc::footprint`); `size` is this object's
        // estimate, on top of whatever chunk growth its allocation has already charged.
        let after = self.occupied_bytes().saturating_add(size);
        (after > limit, limit)
    }

    /// **Phase 3d**: 内存压力下自动触发 collect_cycles。
    ///
    /// 条件：
    /// - max_bytes 已设
    /// - used >= 90% limit
    /// - 距上次 auto-collect 增长 >= 10% limit（throttle，避免每次 alloc 都 collect）
    /// - pause_count == 0
    ///
    /// **Phase 3d**: collect 完成后，若 used 已降到 near-limit 阈值以下，
    /// reset `near_limit_warned` 让下次跨阈值能再发 NearHeapLimit 事件。
    /// 阈值比率来自 `Z42_GC_NEAR_LIMIT_RATIO`（默认 0.90），与 [`Self::check_pressure`]
    /// 触发 NearHeapLimit 的同一比率——保证「发一次事件」与「重置事件闩」用同一阈值。
    pub(super) fn maybe_reset_near_limit_warned(&self) {
        let near_ratio = self.config.near_limit_ratio;
        let used = self.occupied_bytes(); // the cap's unit: true footprint
        let mut i = self.inner.lock();
        let Some(limit) = i.stats.max_bytes else { return };
        let near_threshold = (limit as f64 * near_ratio) as u64;
        if used < near_threshold {
            i.near_limit_warned = false;
        }
    }

    pub(super) fn check_pressure(&self, requested: u64) {
        // Judged by the true footprint (`gc::footprint`), the unit the cap is configured in;
        // the events' `used_bytes` carry that reading.
        let used = self.occupied_bytes();
        let (max, near_warned) = {
            let i = self.inner.lock();
            (i.stats.max_bytes, i.near_limit_warned)
        };
        let Some(limit) = max else { return };
        let cfg = &self.config;
        let near_threshold     = (limit as f64 * cfg.near_limit_ratio) as u64;
        let pressure_threshold = (limit as f64 * cfg.pressure_ratio) as u64;

        if !near_warned && used >= near_threshold {
            self.inner.lock().near_limit_warned = true;
            self.fire_event(GcEvent::NearHeapLimit {
                used_bytes: used, limit_bytes: limit,
            });
        } else if used >= pressure_threshold && used < near_threshold {
            self.fire_event(GcEvent::AllocationPressure {
                used_bytes: used, limit_bytes: limit,
            });
        }

        if used > limit {
            self.fire_event(GcEvent::OutOfMemory {
                requested_bytes: requested, limit_bytes: limit,
            });
        }
    }

    /// unify-gc-heap PR-2: allocate a capturing closure's [`ClosureData`] into the
    /// variable-length GC region (`region_var`) and return a `Value::Closure` handle. The
    /// block is a POD leaf (env `ArrRef` + target `FnId`). Mirrors `alloc_object_block`'s
    /// record + auto-collect tail (no strict-OOM refund path — closure blocks are tiny and the
    /// env array's own alloc already went through the OOM gate). Exposed via the `Heap` trait
    /// (`alloc_closure`) so `ctx.heap()` callers reach it through `&Heap`.
    pub(super) fn alloc_closure_in_region(&self, data: ClosureData) -> Value {
        // add-gc-tlab (stage 3): lock-free var TLAB when armed; else locked path.
        let payload_len = std::mem::size_of::<ClosureData>();
        let (vref, fast) =
            self.acquire_var_block_zero_from(payload_len, BlockType::Closure, payload_len);
        // SAFETY: fresh block sized exactly for `ClosureData`; write before any typed read.
        unsafe { vref.payload_as_ptr::<ClosureData>().write(data) };
        vref.publish();
        let value = Value::Closure(vref);
        let size = GcBlockHeader::DATA_OFFSET + std::mem::size_of::<ClosureData>();
        if fast {
            self.record_alloc_fast(|| AllocKind::Object { class: "<closure>".to_string() }, size);
        } else {
            self.record_alloc(&value, || AllocKind::Object { class: "<closure>".to_string() }, size);
            self.maybe_auto_collect();
        }
        value
    }

    /// Region-allocate a `BlockType::Str` block of `total` bytes and initialize its UTF-8 payload
    /// in place before publication.
    ///
    /// When `known_ascii` is `Some(true)` / `Some(false)`, the ASCII header bit is set or left
    /// clear without rescanning; when `None`, the initialized bytes are scanned with `is_ascii()`.
    ///
    /// # Safety
    /// `init` must leave valid UTF-8 across the entire `total`-byte slice (the payload starts
    /// zeroed before `init` runs).
    pub(super) unsafe fn try_alloc_str_with_in_region(
        &self,
        total: usize,
        known_ascii: Option<bool>,
        init: impl FnOnce(&mut [u8]),
    ) -> Option<crate::object::Str> {
        if total > u32::MAX as usize {
            return None;
        }
        let (vref, fast) = self.acquire_var_block(total, BlockType::Str);
        let is_ascii = unsafe {
            let dst = std::slice::from_raw_parts_mut(vref.payload_as_ptr::<u8>(), total);
            init(dst);
            known_ascii.unwrap_or_else(|| dst.is_ascii())
        };
        if is_ascii {
            vref.set_ascii_str();
        }
        vref.publish();
        let size = GcBlockHeader::DATA_OFFSET + total;
        if fast {
            self.record_alloc_fast(|| AllocKind::Object { class: "<string>".to_string() }, size);
        } else {
            self.record_alloc(&Value::Null, || AllocKind::Object { class: "<string>".to_string() }, size);
            self.maybe_auto_collect();
        }
        Some(crate::object::Str::from_var_ref(vref))
    }

    pub(super) fn try_alloc_str_in_region(&self, s: &str) -> Option<crate::object::Str> {
        unsafe {
            self.try_alloc_str_with_in_region(s.len(), None, |dst| {
                dst.copy_from_slice(s.as_bytes());
            })
        }
    }

    pub(super) fn alloc_str_in_region(&self, s: &str) -> crate::object::Str {
        self.try_alloc_str_in_region(s)
            .expect("string payload exceeds u32::MAX block limit")
    }

    /// Region-alloc a `BlockType::Str` block sized `a.len() + b.len()` and copy both
    /// segments back-to-back without an intermediate `String`. Returns `None` if the
    /// combined byte length exceeds `u32::MAX`.
    pub(super) fn try_alloc_str_concat2_in_region(&self, a: &str, b: &str) -> Option<crate::object::Str> {
        let total = a.len().checked_add(b.len())?;
        unsafe {
            self.try_alloc_str_with_in_region(total, None, |dst| {
                dst[..a.len()].copy_from_slice(a.as_bytes());
                dst[a.len()..].copy_from_slice(b.as_bytes());
            })
        }
    }

    pub(super) fn alloc_str_concat2_in_region(&self, a: &str, b: &str) -> crate::object::Str {
        self.try_alloc_str_concat2_in_region(a, b)
            .expect("concatenated string payload exceeds u32::MAX block limit")
    }

    /// The array allocation funnel (object model R9 — `Heap::alloc_array_with`): one block of
    /// `desc.payload_bytes(len, layout)` bytes through the TLAB / locked paths every block takes
    /// (`acquire_var_block`), the descriptor (and a value-struct array's layout word) installed in
    /// the zeroed block, `init` run on the **unpublished** array, then published and recorded —
    /// the object funnel's shape (`alloc_object_block`). `init` may allocate (a box for an element
    /// that does not fit its cell); the array is unreachable until it returns, and nothing but an
    /// unwired unit-test heap collects inside an allocation. `Value::Null` when a strict-OOM heap
    /// refuses, or the payload is past the block size limit (`u32` bytes).
    pub(super) fn alloc_array_block(
        &self,
        desc: &'static crate::object::ArrayDesc,
        len: usize,
        layout: Option<std::sync::Arc<crate::object::StructTypeLayout>>,
        init: &mut dyn FnMut(&crate::object::ArrayObject),
    ) -> Value {
        self.alloc_array_block_zero_from(desc, len, layout, 0, init)
    }

    pub(super) fn alloc_array_block_zero_from(
        &self,
        desc: &'static crate::object::ArrayDesc,
        len: usize,
        layout: Option<std::sync::Arc<crate::object::StructTypeLayout>>,
        zero_from: usize,
        init: &mut dyn FnMut(&crate::object::ArrayObject),
    ) -> Value {
        let Some(payload) = desc.payload_bytes(len, layout.as_deref()) else {
            let requested = (len as u64).saturating_mul(desc.width() as u64);
            self.fire_event(GcEvent::OutOfMemory { requested_bytes: requested, limit_bytes: u32::MAX as u64 });
            return Value::Null;
        };
        let safe_zero_from = if desc.mode.is_prim() { zero_from.min(payload) } else { 0 };
        let (vref, fast) = self.acquire_var_block_zero_from(payload, desc.block_type(), safe_zero_from);
        // SAFETY: a fresh block of `payload` bytes nothing else can reach; `[safe_zero_from..payload]`
        // is already zeroed and `init` overwrites `[0..safe_zero_from]` before `vref.publish()`.
        let arr = unsafe { crate::object::ArrayObject::install(vref.header_raw(), payload, desc, layout) };
        init(arr);
        // Built: from here a heap walk may see it (M12 — a reused slot is born not alive).
        vref.publish();
        let value = Value::Array(crate::object::ArrRef::from_var(vref));
        let size = GcBlockHeader::DATA_OFFSET + payload;
        let kind = || AllocKind::Array { elem_count: len };
        if fast {
            self.record_alloc_fast(kind, size);
            return value;
        }
        // Phase 3-OOM: a strict heap refunds an allocation that would cross its limit.
        let (would_oom, limit) = self.would_oom_after_alloc(size as u64);
        if would_oom {
            // No finalizer / side entry can exist yet; tombstoning runs the drop glue (layout).
            self.region_var.lock().tombstone(vref);
            self.fire_event(GcEvent::OutOfMemory { requested_bytes: size as u64, limit_bytes: limit });
            return Value::Null;
        }
        self.record_alloc(&value, kind, size);
        self.maybe_auto_collect();
        value
    }

    pub fn object_size_bytes(&self, value: &Value) -> usize {
        use std::mem::size_of;
        match value {
            Value::Null | Value::Bool(_) | Value::Char(_)
            | Value::I64(_) | Value::F64(_) => size_of::<Value>(),
            Value::Str(s) => size_of::<Value>() + s.len(),
            // Object model R6 / R8 / R9: an object's or array's whole block — header and payload —
            // the figure its allocation charged and its sweep credits (`alloc_charge_bytes`).
            Value::Array(rc) => GcBlockHeader::DATA_OFFSET + rc.var_ref().payload_size(),
            Value::InterfaceRef(view) => GcBlockHeader::DATA_OFFSET + view.backing().var_ref().payload_size(),
            Value::Object(rc) | Value::BoxedStruct(rc) => {
                GcBlockHeader::DATA_OFFSET + rc.var_ref().payload_size()
            }
            // impl-lambda-l2 / P1-2 PR 8: FuncRef holds a `FnId` — no heap allocation.
            Value::FuncRef(_) => size_of::<Value>(),
            // The closure's own block (its env array is a block of its own).
            Value::Closure(c) => GcBlockHeader::DATA_OFFSET + c.payload_size(),
            // make-value-copy: `Ref` / `StructRefHeap` are now
            // transient-arena handles (payload owned by the per-context arena, freed by
            // frame-exit truncation, not the GC heap) — the handle in a Value is just an
            // (idx, frame_id) pair, exactly like the stack / struct-arena handles below.
            //
            // add-escape-analysis-stack-alloc: stack objects/arrays live in the
            // per-context arena, not the GC heap — object_size_bytes is a heap-alloc
            // accounting hook and is never called on them; the arm exists only for
            // exhaustiveness. The handle itself is just a (idx, frame_id) pair.
            // add-struct-value-semantics: struct blob lives in the per-context struct arena.
            Value::StackObject { .. } | Value::StackArray { .. }
            | Value::StructRef { .. }
            | Value::Ref { .. }
            | Value::PinnedView { .. } | Value::StructRefHeap { .. } => size_of::<Value>(),
        }
    }
}

mod alloc_black {
    //! Marking-period **allocate-black**.
    //!
    //! ## Why
    //!
    //! An incremental major (`incremental.rs`) snapshots the roots once, when the cycle opens, and
    //! lets mutators run between its slices. An object allocated *during* the cycle and reachable
    //! only from a frame reg is shaded by nothing:
    //!
    //! - the SATB barrier (`gc::satb`) only records the **old** value of an overwritten heap slot;
    //! - `snapshot_roots_into_mark_queue` walks frame regs, but only at the cycle's opening — the
    //!   roots are never re-scanned before the sweep.
    //!
    //! So sweep would tombstone it while the mutator still holds a live handle. Birthing such
    //! objects with the cycle's mark makes them conservatively survive the cycle they were born in;
    //! the next cycle's epoch whitens them again, so retention is one cycle, not forever.
    //!
    //! The window is one flag, opened when the cycle opens (`open_incremental_cycle`) and closed at
    //! its wrap-up, after the last sweep slice. A one-shot STW major never opens it: mutators are
    //! parked for the whole cycle, so nothing can be born inside it.
    //!
    //! ## Cost
    //!
    //! One `Relaxed` load per allocation, at the one allocation chokepoint every block passes —
    //! `acquire_var_block` (objects, arrays, strings, closures), on both its TLAB and its locked path.
    //! The flag is `false` whenever no incremental cycle is open.
    //!
    //! ## Why shading a block the region already lists is sound
    //!
    //! The locked path carves the block (visible to region walks) and only then shades it.
    //! Sweep runs only with this thread parked, and a thread that is running has by
    //! definition not parked, so the collector cannot be sweeping in that gap. On the
    //! TLAB paths the question does not arise at all: a TLAB block is invisible to the
    //! collector until the owning thread retires its chunk, which happens at park.

    impl crate::gc::Heap {
        /// Open the window. Called when an incremental major cycle opens.
        pub(crate) fn begin_alloc_black(&self) {
            self.alloc_black.store(true, std::sync::atomic::Ordering::Release);
        }

        /// Close the window. Only valid after the cycle's sweep has finished and
        /// while mutators are still parked, so nothing can allocate in between.
        pub(crate) fn end_alloc_black(&self) {
            self.alloc_black.store(false, std::sync::atomic::Ordering::Release);
        }

        #[inline]
        pub(in super::super::super) fn allocating_black(&self) -> bool {
            self.alloc_black.load(std::sync::atomic::Ordering::Relaxed)
        }

        /// Shade a freshly allocated block (object / array / string / closure) if the window is
        /// open: it is born with the cycle's mark (one-cycle retention).
        #[inline]
        pub(in super::super::super) fn shade_var_newborn(
            &self,
            vref: crate::object::header::VarGcRef,
        ) -> crate::object::header::VarGcRef {
            if self.allocating_black() {
                vref.mark(self.major_mark());
            }
            vref
        }
    }
}

mod alloc_object {
    //! Object allocation (object model R6 / R8): an object is one `BlockType::Object` block of the
    //! variable-length region — one 16 B header (GC word + type word), field cells, maybe a meta word
    //! — so it rides the same TLAB / locked paths as strings and closures (`acquire_var_block`).
    //!
    //! Construction happens **in the block, before the object is published**: the type word is
    //! written into the zeroed block, the instance's generic step runs on the unpublished object (`&mut`
    //! is sound — the handle has not left this function), and only then is the allocation recorded
    //! (which may run a collection) and the handle returned. A published object never changes its
    //! header (object model R4). Nothing here allocates between taking the block and recording it,
    //! so no collection can see a half-built object.

    use std::ptr::NonNull;
    use std::sync::Arc;

    use crate::gc::types::{AllocKind, GcEvent};
    use crate::object::header::{BlockType, GcBlockHeader, KIND_WORD_OFFSET};
    use crate::object::{ObjHeader, ObjRef, OwnedObject, ScriptObject, TypeArgs, TypeDesc, Value};

    /// Bytes of the meta word a generic / native-backed object carries at the end of its payload.
    const META_BYTES: usize = std::mem::size_of::<*const ()>();

    impl crate::gc::Heap {
        /// The allocation funnel for objects. `payload` is the field area plus, when `meta`, the meta
        /// word; `write` must install the type word (`ObjHeader::install`) into the fresh block at the
        /// header it is given and may then initialize the object through the (fat, whole-block
        /// provenance) object pointer — the payload is zeroed already. Returns `Value::Object`, or
        /// `Value::Null` when a strict-OOM heap refuses the allocation.
        pub(in super::super::super) fn alloc_object_block(
            &self,
            payload: usize,
            meta: bool,
            write: impl FnOnce(NonNull<u8>, *mut ScriptObject),
        ) -> Value {
            // TLAB fast path when armed and not strict-OOM (D6), else the locked region path; both
            // shade the block when an incremental cycle is marking (allocate-black).
            let (vref, fast) = self.acquire_var_block(payload, BlockType::Object);
            if meta {
                vref.set_obj_meta();
            }
            // SAFETY: a fresh, zeroed block of `payload` bytes that nothing else can reach yet;
            // `write` installs the type word before the object is read.
            let obj: &ScriptObject = unsafe {
                let p = ScriptObject::from_block(vref.header_raw(), payload);
                write(vref.header_raw(), p);
                &*p
            };
            // Built: from here a heap walk may see it (M12 — a reused slot is born not alive).
            vref.publish();
            if meta {
                let extras = obj.extras_bytes();
                if extras != 0 {
                    // The extras box lives outside the block; the drop glue credits it back.
                    self.footprint.charge(extras);
                }
            }
            let handle = ObjRef::from_var(vref);
            let value = Value::Object(handle);
            let size = GcBlockHeader::DATA_OFFSET + payload;
            let kind = || AllocKind::Object { class: handle.type_desc().name.clone() };
            if fast {
                self.record_alloc_fast(kind, size);
                return value;
            }
            // Phase 3-OOM: a strict heap refunds an allocation that would cross its limit.
            let (would_oom, limit) = self.would_oom_after_alloc(size as u64);
            if would_oom {
                // No finalizer / side entry can exist yet; tombstoning runs the drop glue (header).
                self.region_var.lock().tombstone(vref);
                self.fire_event(GcEvent::OutOfMemory { requested_bytes: size as u64, limit_bytes: limit });
                return Value::Null;
            }
            self.record_alloc(&value, kind, size);
            self.maybe_auto_collect();
            value
        }

        /// Pin a `TypeDesc` on this heap for callers that cannot guarantee `VmCore::TypeTable`
        /// outlives `self` (standalone tests, fallback descriptors, corelib singletons).
        #[inline]
        fn retain_type_desc(&self, type_desc: Arc<TypeDesc>) -> *const TypeDesc {
            let ptr = Arc::as_ptr(&type_desc);
            let key = ptr as usize;
            if self.retained_type_descs.read().contains_key(&key) {
                return ptr;
            }
            self.retained_type_descs.write().entry(key).or_insert(type_desc);
            ptr
        }

        /// Precompute `(payload, footprint, size_class)` for a plain non-generic `TypeDesc`
        /// eligible for single-TLS TLAB fast allocation (`None` if oversized or has generic/zero meta).
        #[inline]
        pub(in super::super::super) fn plain_object_alloc_meta_in_region(
            &self,
            type_desc: &TypeDesc,
        ) -> Option<(usize, usize, u8)> {
            if !type_desc.type_args_handle().is_empty()
                || type_desc.inherited_generic_zeros().is_some()
            {
                return None;
            }
            let payload = type_desc.object_bytes_len();
            let (footprint, size_class) =
                crate::gc::var_region::class_for_with_limit(payload, self.loh_bytes);
            if size_class == crate::gc::var_region::OVERSIZED_CLASS {
                return None;
            }
            Some((payload, footprint, size_class))
        }

        /// Single-TLS TLAB fast path for a plain, non-generic `TypeDesc` with precomputed
        /// `(payload, footprint, size_class)`. Returns `None` whenever the slow path is required
        /// (strict OOM, bounded heap, active sampler, TLAB refill/flush budget, or pending hole refill).
        #[inline]
        pub(in super::super::super) unsafe fn alloc_plain_object_tlab_fast_in_region(
            &self,
            type_desc: &TypeDesc,
            payload: usize,
            footprint: usize,
            size_class: u8,
        ) -> Option<ObjRef> {
            use std::sync::atomic::Ordering;
            crate::gc::to_vm::debug_assert_not_native_parked();
            if self.strict_oom_atomic.load(Ordering::Relaxed)
                || self.max_bytes_atomic.load(Ordering::Relaxed) != u64::MAX
                || self.sampler_active.load(Ordering::Relaxed)
            {
                return None;
            }
            let size = (GcBlockHeader::DATA_OFFSET + payload) as u64;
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
                    .fill(payload, footprint, size_class, BlockType::Object)?;
                tlab.pending_allocs += 1;
                tlab.pending_bytes = next_bytes;
                Some(vref)
            })?;
            let vref = self.shade_var_newborn(vref);
            // SAFETY: fresh unpublished zeroed block; `type_desc` outlives `self`.
            unsafe { ObjHeader::install_borrowed(vref.header_raw(), type_desc) };
            vref.publish();
            Some(ObjRef::from_var(vref))
        }

        /// Zero-`Arc` fast path for `ObjNew` / boxing when `type_desc` is owned by `VmCore`'s
        /// `TypeTable` (which strictly outlives this `Heap`).
        #[inline]
        pub(in super::super::super) fn alloc_instance_borrowed_in_region(
            &self,
            type_desc: &TypeDesc,
            type_args: TypeArgs,
        ) -> Value {
            let meta = !type_args.is_empty();
            if !meta && type_desc.inherited_generic_zeros().is_none() {
                let payload = type_desc.object_bytes_len();
                let (footprint, size_class) =
                    crate::gc::var_region::class_for_with_limit(payload, self.loh_bytes);
                if size_class != crate::gc::var_region::OVERSIZED_CLASS {
                    if let Some(handle) = unsafe {
                        self.alloc_plain_object_tlab_fast_in_region(
                            type_desc,
                            payload,
                            footprint,
                            size_class,
                        )
                    } {
                        return Value::Object(handle);
                    }
                }
            }
            let payload = type_desc.object_bytes_len() + if meta { META_BYTES } else { 0 };
            self.alloc_object_block(payload, meta, |hdr, p| {
                // SAFETY: `hdr` / `p` are the unpublished block; `type_desc` outlives `self`.
                unsafe {
                    ObjHeader::install_borrowed(hdr, type_desc);
                    // Must run even when `type_args` is empty so non-generic subclasses of
                    // constructed generic bases initialize `inherited_generic_zeros`.
                    (*p).install_type_args_unpublished(type_args);
                }
            })
        }

        /// Zero-`Arc` fast path for primitive boxing when `type_desc` is owned by `TypeTable`.
        #[inline]
        pub(in super::super::super) fn alloc_boxed_bytes_borrowed_in_region(
            &self,
            type_desc: &TypeDesc,
            bytes: &[u8],
        ) -> Value {
            self.alloc_object_block(bytes.len(), false, |hdr, p| {
                // SAFETY: as above; `type_desc` outlives `self`.
                unsafe {
                    ObjHeader::install_borrowed(hdr, type_desc);
                    (*p).cells().copy_in(0, bytes);
                }
            })
        }

        /// `ObjNew`'s heap branch: a fresh instance of `type_desc` (zeroed fields) plus the generic
        /// step ([`ScriptObject::install_type_args`]), built in its block. A generic instance gets the
        /// meta word its type-arguments live in.
        pub(in super::super::super) fn alloc_instance_in_region(&self, type_desc: Arc<TypeDesc>, type_args: TypeArgs) -> Value {
            let td_ptr = self.retain_type_desc(type_desc);
            // SAFETY: `td_ptr` is pinned until a completed sweep finds no borrowing objects.
            self.alloc_instance_borrowed_in_region(unsafe { &*td_ptr }, type_args)
        }

        /// A boxed primitive / boxed struct blob: the field area is exactly `bytes`.
        pub(in super::super::super) fn alloc_boxed_bytes_in_region(&self, type_desc: Arc<TypeDesc>, bytes: &[u8]) -> Value {
            let td_ptr = self.retain_type_desc(type_desc);
            // SAFETY: `td_ptr` is pinned until a completed sweep finds no borrowing objects.
            self.alloc_boxed_bytes_borrowed_in_region(unsafe { &*td_ptr }, bytes)
        }

        /// Direct TLAB/region allocation for an object carrying native metadata and pre-encoded
        /// heap-reference slot values (never triggers primitive boxing during field writes).
        pub(crate) fn alloc_native_object_with_slots(
            &self,
            type_desc: Arc<TypeDesc>,
            slots: &[Value],
            native: crate::object::NativeData,
        ) -> Value {
            let meta = !matches!(native, crate::object::NativeData::None);
            let payload = type_desc.object_bytes_len() + if meta { META_BYTES } else { 0 };
            let td_ptr = self.retain_type_desc(type_desc);
            self.alloc_object_block(payload, meta, |hdr, p| {
                // SAFETY: `hdr` / `p` are the unpublished block; `td_ptr` is pinned by `self`.
                unsafe {
                    ObjHeader::install_borrowed(hdr, &*td_ptr);
                    let obj = &mut *p;
                    if meta {
                        obj.set_native(native);
                    }
                    for (i, v) in slots.iter().enumerate() {
                        obj.set_field_value(i, v);
                    }
                }
            })
        }

        /// Move an object built outside the heap into a fresh block: its owned `Arc<TypeDesc>` is
        /// transferred to `retained_type_descs` (heap block borrows it), and the payload (fields
        /// and meta word, with its extras) is copied bitwise before the detached block frees.
        pub(in super::super::super) fn alloc_owned_in_region(&self, obj: OwnedObject) -> Value {
            let (payload, meta) = (obj.payload_len() + if obj.has_meta() { META_BYTES } else { 0 }, obj.has_meta());
            let block = obj.into_detached();
            debug_assert_eq!(block.payload_size(), payload);
            // SAFETY: `block` came from `OwnedObject::into_detached`, whose kind word owns one
            // `Arc<TypeDesc>` installed via `ObjHeader::install`. Reclaiming it here prevents
            // leaking the refcount now that GC heap objects borrow their descriptor.
            let owned_td = unsafe {
                let raw = block
                    .header_ptr()
                    .cast::<u8>()
                    .as_ptr()
                    .add(KIND_WORD_OFFSET)
                    .cast::<crate::object::TypeDescRef>()
                    .read();
                raw.into_owned_arc()
            };
            let td_ptr = self.retain_type_desc(owned_td);
            self.alloc_object_block(payload, meta, |hdr, _| {
                // SAFETY: `block` is exclusively owned and holds `payload` initialized bytes;
                // `td_ptr` is retained by `self`.
                unsafe {
                    ObjHeader::install_borrowed(hdr, &*td_ptr);
                    std::ptr::copy_nonoverlapping(block.payload_ptr(), hdr.as_ptr().add(GcBlockHeader::DATA_OFFSET), payload);
                }
            })
            // `block` drops here: memory only.
        }
    }
}
