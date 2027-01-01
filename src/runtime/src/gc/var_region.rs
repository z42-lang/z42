//! `VarRegion` —— variable-length GC block allocator (unify-gc-heap PR-1).
//!
//! The heap's only region: every managed value — object, array, string, closure — is one
//! variable-length block (a 16 B header, then the payload), and this is their allocator.
//!
//! # Block model
//!
//! One GC object = a single allocation of a fixed 16-byte [`GcBlockHeader`] immediately
//! followed by its inline variable-length payload:
//!
//! ```text
//!   ┌──────────────────────────────────────────┬────────────────────────────────┐
//!   │ GcBlockHeader (16 B, align 8)            │ inline payload (size bytes)     │
//!   │  GcWord: generation(+alive) / marked /   │  Object: field cells [+ meta]   │
//!   │          type_tag / size                 │  Array: elements (per mode)     │
//!   │  kind word: object → Arc<TypeDesc>,      │  Str: UTF-8 bytes               │
//!   │             array → &ArrayDesc           │  Closure: ClosureData           │
//!   └──────────────────────────────────────────┴────────────────────────────────┘
//!     ↑ payload starts at DATA_OFFSET = 16 (8-aligned)
//! ```
//!
//! Object model R8: the header records the payload length but not the size class (derived from
//! it, `chunk::payload_class`) nor the owning chunk (sweeps know it; `chunk_of` finds it from an
//! address), and the alive flag is the low bit of the generation (`ALIVE_GEN_BIT`) — that
//! is what leaves the kind word free for an object's type descriptor.
//!
//! A [`VarGcRef`] handle is a single 8-byte tagged `NonNull<GcBlockHeader>` (low 48 bits =
//! header address, high 16 bits = narrow generation snapshot) — the same path-A tagged
//! pointer used by `ArrRef` (`refs.rs`), but **type-erased**: variable-length blocks mix
//! payload types, so the block's `type_tag` (not a static `T`) tells the GC how to scan it.
//!
//! # Allocation model
//!
//! - **Size classes**: total block size (header + payload) is rounded up to the next
//!   quarter-octave step — 16/24, 32/40/48/56, 64/80/96/112, … (≥ `MIN_BLOCK` = 16).
//!   Per-chunk `hole_bits` + `hole_chunks[size_class]` recycle tombstoned slots of the same
//!   class, and because each class carries exactly one footprint, any slot in it fits any payload
//!   in it.
//! - **Fast path**: pop a same-size-class tombstoned slot from its chunk's hole bitmap
//!   (generation was bumped at tombstone → stale `VarGcRef` can't resolve it).
//! - **Slow path**: bump-allocate within the current 64 KB chunk; grow a fresh chunk when
//!   full. Blocks whose total exceeds a chunk get a dedicated exactly-sized chunk.
//! - **TLAB** (production allocation, `heap/alloc.rs`): bumps the thread's active contiguous
//!   chunk first ([`chunk::VarChunkClaim`]) for L1/L2 locality; only when no active chunk has
//!   room does it drain chunk-local holes ([`holes`], M12) before borrowing a new chunk.
//!
//! # Sweep model
//!
//! `iterate_alive` walks each chunk's carved prefix `[0, hwm)` header by header (every header
//! names its size class, hence the next block's offset), skipping tombstoned blocks. Mark/sweep
//! is driven by the heap (`Heap`): mark survivors, `sweep` tombstones the unmarked
//! (alive=false + generation bump + push to the size-class free list). The young set is a
//! per-chunk bitmap of block starts (`generation.rs`).
//!
//! # Concurrency
//!
//! `VarRegion` holds raw chunk pointers, so it is `!Send` by default; callers wrap it in
//! `parking_lot::Mutex<VarRegion>`. The `unsafe impl Send` is sound
//! because every access goes through that mutex and the chunk memory is owned solely by the
//! region (freed only in `Drop`).
//!
//! # Module layout
//!
//! - `object::header` — block layout, tagged handles and finalizer callback types.
//! - [`chunk`] — size classes, raw chunks, the TLAB claim, and chunk grow/borrow/reclaim.
//! - [`holes`] — the TLAB's batched reuse of dead slots in partially-live chunks (M12).
//! - this file — the `VarRegion` allocator itself (alloc / resolve / tombstone / sweep).

use crate::object::header::{
    drop_type_bit, payload_ptr_of, BlockType, GcBlockHeader, PayloadDropGlue,
    ALIVE_GEN_BIT, MAX_GEN_AGE,
};
use crate::object::VarGcRef;
use std::alloc::dealloc;
use std::collections::BTreeMap;
use std::ptr::NonNull;
use std::sync::atomic::Ordering;

pub(crate) mod chunk;
mod generation;
mod holes;
mod objects;

pub(crate) use objects::{DetachedBlock, VarMinorSweep};
pub(crate) use chunk::{class_for_with_limit, dedicated_free_count, resolve_loh_bytes, OVERSIZED_CLASS};
#[cfg(test)]
pub(crate) use chunk::class_for;
use chunk::payload_class;
pub(crate) use chunk::VarChunkClaim;
#[cfg(test)]
pub(crate) use chunk::VarChunkReclaim;
pub(crate) use holes::VarHoleStash;
pub(crate) use holes::prefetch_write;

use chunk::{Chunk, NUM_CLASSES};

// The packed `gen_age` in `GcBlockHeader::type_tag` is two bits wide, so the **default**
// promotion age has to fit in it. `Z42_GC_PROMOTION_AGE` is clamped to the same ceiling at
// construction (`gc::GcConfig::promotion_age`); this guards the compile-time default.
const _: () = assert!(
    crate::gc::PROMOTION_THRESHOLD <= MAX_GEN_AGE,
    "PROMOTION_THRESHOLD exceeds the gen_age bits packed into GcBlockHeader::type_tag"
);

/// Variable-length GC block allocator. See the module docs for the block / allocation /
/// sweep model.
pub(crate) struct VarRegion {
    /// Owned chunk memory. Chunks never move, so header addresses stay stable for
    /// [`VarGcRef`] identity until the region drops.
    chunks: Vec<Chunk>,
    /// Chunk base address → index, for every chunk that owns memory — what
    /// [`Self::chunk_of`] searches (object model R8: a block header no longer names its chunk).
    chunk_index: BTreeMap<usize, u32>,
    /// Index of the current bump chunk (into `chunks`), or `None` before the first bump
    /// chunk is created. Dedicated oversized chunks are appended but never become the bump
    /// chunk.
    bump_chunk: Option<usize>,
    /// Byte offset of the next bump allocation within `chunks[bump_chunk]`.
    bump_off: usize,
    /// Per chunk, how many bytes from its base are carved into blocks (the bump high-water
    /// mark; `0` for a pooled, freed or still-borrowed chunk). Blocks are carved back to back
    /// and a reused slot keeps its size class, so `[0, hwm)` is a run of headers each followed
    /// by its class footprint — [`Self::for_each_block_in`] walks it. This is the region's whole
    /// index of its blocks (M8): four bytes per chunk instead of a pointer per block.
    hwm: Vec<u32>,
    /// Per-chunk hole bitmaps: one bit per 8-byte granule (128 `u64` words = 1 KiB per 64 KiB
    /// bump chunk), lazily allocated on a chunk's first reusable tombstone and cleared in O(1)
    /// when the chunk is pooled. Replaces unbounded per-slot `Vec<FreeEntry>` free lists.
    hole_bits: Vec<Box<[u64]>>,
    /// Exact count of set bits in `hole_bits[ci]`.
    hole_count_per_chunk: Vec<u32>,
    /// Inclusive dirty word range `[hole_min_word[ci], hole_max_word[ci]]` in `hole_bits[ci]`.
    hole_min_word: Vec<u8>,
    hole_max_word: Vec<u8>,
    /// Size classes that may currently have a reusable hole in chunk `ci`.
    hole_class_mask: Vec<u128>,
    /// Exact membership mask: chunk `ci` is currently inside `hole_chunks[sc]` iff bit `sc` is
    /// set in `hole_class_queued[ci]`. Keeps `hole_chunks[sc]` strictly duplicate-free even when
    /// a pooled chunk is lazily left in the queue until popped.
    hole_class_queued: Vec<u128>,
    /// Per-size-class queues of chunk indices that may hold reusable holes of that class.
    hole_chunks: Vec<Vec<u32>>,
    /// The young set (M8): one bit per 8-byte granule of a chunk, set at a block's start while
    /// the block is alive and younger than [`Self::promotion_age`] — `young_bits[ci]` covers
    /// chunk `ci` (128 words for a bump chunk, a few for a dedicated one, none while the region
    /// is not generational). Set at alloc / retire, cleared on promotion and on tombstone, so it
    /// is exact at every point. A minor walks only these bits, which is what makes its cost
    /// `O(young)` rather than `O(heap)`.
    young_bits: Vec<Box<[u64]>>,
    /// Per chunk, set bits in `young_bits[ci]` — so taking a chunk's last young block out also
    /// clears its summary bit in `O(1)`.
    young_per_chunk: Vec<u32>,
    /// One bit per chunk: whether it holds any young block. A minor visits only these chunks.
    young_chunks: Vec<u64>,
    /// Set bits across `young_bits` ([`Self::young_count`]).
    young_len: usize,
    /// Whether the young set is maintained. Minor GC is its only consumer and runs only under
    /// `GcMode::GenerationalMarkSweep`, so under any other mode the bitmaps are not allocated
    /// and alloc / tombstone skip them.
    ///
    /// Flipped by [`Self::set_generational`], which `Heap::set_mode` calls.
    generational: bool,
    /// Count of live (alive=true) blocks, for diagnostics + auto-collect heuristics.
    live_count: usize,
    /// Debug builds: how many hole stashes hold each slot address (taken by `take_holes`, not yet
    /// handed back by `retire_holes`) — what the young-set walks check a dead entry against
    /// (`generation::young_entry_is_block`). A count, not a set: a slot filled from one stash can be
    /// reclaimed by a collection that runs outside the safepoint protocol and taken by a second
    /// stash before the first one retires.
    #[cfg(debug_assertions)]
    stashed: std::collections::HashMap<usize, u32>,
    /// Optional payload finalizer run once when a block is reclaimed (tombstone) or when the
    /// region drops with the block still alive. `None` = all payloads POD (PR-1). Consumers
    /// storing non-POD payloads (e.g. closure `ClosureData` with an owned `String`) supply it.
    drop_glue: Option<PayloadDropGlue>,
    /// Which block types `drop_glue` runs for (`drop_type_bit` mask). Checked before the
    /// indirect call, so a reclaimed POD block (a string, a packed array) costs one branch.
    drop_types: u8,
    /// Object model R6: addresses of blocks tombstoned while carrying `SIDE_BIT` /
    /// `REMEMBERED_BIT` — the heap drops its side-table entries for them before any chunk is
    /// pooled or freed (`take_flagged_dead`).
    flagged_dead: Vec<usize>,

    // ── add-gc-tlab stage 3 : per-thread chunk-exclusive var alloc ──
    /// Per-chunk "borrowed by a TLAB" flag (parallel to `chunks`). A borrowed chunk is being
    /// lock-free bump-filled by its owning mutator; its high-water mark stays `0` until retire
    /// publishes it, so `iterate_alive`/`sweep` — which walk `[0, hwm)` — never see its blocks.
    /// The flag only gates [`reclaim_dead_var_chunks`] (skip borrowed) and prevents the pool
    /// from handing out a chunk twice.
    borrowed: Vec<bool>,
    /// Chunk-level free pool (D7): indices of **bump** chunks that became fully dead at a sweep,
    /// available for [`borrow_chunk`] to recycle. Their high-water mark is reset (their blocks
    /// stop existing to every walk); the chunk memory is re-bumped from offset 0 with a bumped
    /// `reuse_gen`.
    var_free_chunk_pool: Vec<usize>,
    /// Per-chunk generation base (odd) for the blocks carved in the chunk's current epoch
    /// (parallel to `chunks`). Fresh chunks start at `FIRST_GEN`. On reclaim, moved **right past
    /// every generation any block in the chunk reached** (`reuse_gen + max_span + 1`, mod 2^16), so
    /// a fresh re-bump can never mint a `(address, generation)` pair that collides with a stale
    /// `VarGcRef` minted in the epoch before — the ABA guard for variable-size chunk reuse
    /// (blocks don't re-align on reuse, so a per-chunk base is used).
    reuse_gen: Vec<u16>,
    /// How many times chunk `ci` has been pooled or freed. Checked by weak object references
    /// (`VarRegion::chunk_epoch`) so a weak handle into a reclaimed chunk reads as dead without
    /// touching its memory.
    pool_epoch: Vec<u32>,
    /// **add-promotion-age-knob **: minor GCs a block must survive before
    /// promotion — the region's cached copy of the heap's `promotion_age`.
    promotion_age: u8,
    /// **fix-loh-never-freed **: indices of `chunks` slots whose memory was
    /// `dealloc`'d (a dead dedicated/oversized chunk). The slot itself must survive — every
    /// other per-chunk table is addressed by index — so it stays as a `cap == 0` tombstone
    /// and lands here for [`Self::push_chunk`] to reuse.
    free_chunk_slots: Vec<usize>,
    /// **add-incremental-chunk-reclaim **: per-chunk census, maintained
    /// incrementally so [`Self::reclaim_dead_var_chunks`] never has to walk the blocks.
    ///
    /// That walk — one binary search per block over 2.7 M blocks — was **45 ms of a 54 ms
    /// minor sweep**: 85% of the sweep and 60% of the whole pause, and `O(heap)` rather than
    /// `O(young)`, so shrinking the nursery could not buy any of it back. With these three
    /// vectors the pass is `O(chunks)`.
    ///
    /// `blocks_per_chunk` counts slots ever carved (a never-used chunk has nothing to
    /// recycle); `live_per_chunk` counts the ones still alive; `max_span_per_chunk` is how far
    /// past `reuse_gen` (mod 2^16) any tombstone in the current epoch took a generation — the
    /// ABA floor a recycled chunk's next `reuse_gen` must clear.
    blocks_per_chunk: Vec<u32>,
    live_per_chunk: Vec<u32>,
    max_span_per_chunk: Vec<u16>,
    /// The owning heap's footprint (`gc::footprint`) and the last side-table reading charged to
    /// it — see `chunk::VarRegion::refresh_side_tables`.
    footprint: std::sync::Arc<crate::gc::footprint::Footprint>,
    side_accounted: u64,
    /// How many chunks at the bottom of `var_free_chunk_pool` have their pages decommitted
    /// (`chunk::VarRegion::decommit_pool`); `borrow_chunk` pops from the top.
    pool_decommitted: usize,
}

// SAFETY: all state is reached only through a `Mutex<VarRegion>` (the heap's), and the raw chunk
// memory is owned solely by this region (freed in Drop), so it is sound to move the region
// across threads.
unsafe impl Send for VarRegion {}

impl Default for VarRegion {
    fn default() -> Self {
        Self {
            chunks: Vec::new(),
            chunk_index: BTreeMap::new(),
            bump_chunk: None,
            bump_off: 0,
            hwm: Vec::new(),
            hole_bits: Vec::new(),
            hole_count_per_chunk: Vec::new(),
            hole_min_word: Vec::new(),
            hole_max_word: Vec::new(),
            hole_class_mask: Vec::new(),
            hole_class_queued: Vec::new(),
            hole_chunks: (0..NUM_CLASSES).map(|_| Vec::new()).collect(),
            young_bits: Vec::new(),
            young_per_chunk: Vec::new(),
            young_chunks: Vec::new(),
            young_len: 0,
            // A bare `VarRegion::new()` (unit tests) maintains the young set; the heap narrows it
            // via `set_generational`.
            generational: true,
            live_count: 0,
            #[cfg(debug_assertions)]
            stashed: std::collections::HashMap::new(),
            drop_glue: None,
            drop_types: 0,
            flagged_dead: Vec::new(),
            borrowed: Vec::new(),
            var_free_chunk_pool: Vec::new(),
            reuse_gen: Vec::new(),
            pool_epoch: Vec::new(),
            promotion_age: crate::gc::PROMOTION_THRESHOLD,
            free_chunk_slots: Vec::new(),
            blocks_per_chunk: Vec::new(),
            live_per_chunk: Vec::new(),
            max_span_per_chunk: Vec::new(),
            footprint: Default::default(),
            side_accounted: 0,
            pool_decommitted: 0,
        }
    }
}

impl VarRegion {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Construct a region whose non-POD payloads are finalized by `glue` on reclaim, with
    /// young-list maintenance set for `generational` (see [`Self::generational`]). Used by
    /// the heap, which knows its mode at construction.
    ///
    /// **perf-skip-pod-drop-glue **: `glue` is optional because an embedding whose
    /// payloads are all POD has nothing for it to do, and a `None` here is what removes the
    /// indirect call from the reclaim path — see [`Self::finalize_payload`].
    pub(crate) fn with_drop_glue_for_mode(
        glue: Option<(PayloadDropGlue, u8)>,
        generational: bool,
        promotion_age: u8,
    ) -> Self {
        let mut r = match glue {
            Some((glue, types)) => Self::with_drop_glue(glue, types),
            None => Self::new(),
        };
        r.generational = generational;
        r.promotion_age = promotion_age;
        r
    }

    /// Construct a region whose non-POD payloads — blocks of the types in the `types` mask
    /// (`drop_type_bit`) — are finalized by `glue` on reclaim.
    pub(crate) fn with_drop_glue(glue: PayloadDropGlue, types: u8) -> Self {
        let mut r = Self::default();
        r.drop_glue = Some(glue);
        r.drop_types = types;
        r
    }

    /// Run the injected payload finalizer on `header`'s payload, if any. Called exactly once
    /// per reclaim (tombstone) or at region teardown for still-alive blocks.
    ///
    /// **perf-skip-pod-drop-glue **: when no payload needs dropping the region is
    /// built with `drop_glue: None` and this is one predictable branch. It used to read the
    /// block's type and size and make an **indirect call** per reclaimed block into a function
    /// that then did nothing — `1.6 ms` of `minor/var sweep` over 2.42 M dead blocks a
    /// `z42c.semantics` build. A fn pointer is opaque to the optimizer, so the emptiness of
    /// the callee could not remove the call; only not installing it can.
    #[inline]
    pub(super) unsafe fn finalize_payload(&self, header: NonNull<GcBlockHeader>) {
        if let Some(glue) = self.drop_glue {
            // SAFETY: `header` is a live/just-reclaimed block; plain heap objects without
            // `OBJ_META_BIT` borrow their `TypeDesc` and are pure POD — skip `size` load
            // and the indirect `glue` call completely.
            let h = unsafe { header.as_ref() };
            let bt = h.block_type();
            if self.drop_types & drop_type_bit(bt) == 0
                || (bt == BlockType::Object && !h.has_obj_meta())
            {
                return;
            }
            let size = h.size();
            let freed = unsafe { glue(bt, header, size) };
            if freed != 0 {
                self.footprint.credit(freed);
            }
        }
    }

    #[cfg(test)]
    fn alloc(&mut self, payload: usize, block_type: BlockType) -> VarGcRef {
        let (footprint, size_class) = class_for(payload);
        self.alloc_classified(payload, block_type, footprint, size_class)
    }

    /// Allocate a block classified by the owning heap. Returns a stable 8-byte
    /// [`VarGcRef`]. The payload is **zero-initialized**; the caller writes into it via
    /// [`VarGcRef::payload_mut`].
    ///
    /// Fast path: reuse a same-size-class tombstoned slot (its generation was bumped at
    /// tombstone, so the returned handle carries the current generation). Slow path: bump.
    #[cfg(test)]
    pub(super) fn alloc_classified(
        &mut self,
        payload: usize,
        block_type: BlockType,
        footprint: usize,
        size_class: u8,
    ) -> VarGcRef {
        let zero_from = if block_type == BlockType::Str { payload } else { 0 };
        self.alloc_classified_zero_from(payload, block_type, footprint, size_class, zero_from)
    }

    pub(super) fn alloc_classified_zero_from(
        &mut self,
        payload: usize,
        block_type: BlockType,
        footprint: usize,
        size_class: u8,
        zero_from: usize,
    ) -> VarGcRef {
        // Fast path: reuse a tombstoned slot of the same class from the chunk-local
        // hole bitmaps (`hole_bits` / `hole_chunks`). Stale chunks are already purged
        // via `clear_chunk_holes` when pooled or freed.
        //
        // M12: not while the flagged-dead list is non-empty — the heap still has side-table
        // entries keyed by those addresses (same rule as `holes::take_holes`).
        if size_class != OVERSIZED_CLASS && self.flagged_dead.is_empty() {
            if let Some((slot, ci)) = self.pop_hole_slot(size_class) {
                return self.reinit_slot(slot, ci, payload, block_type, zero_from);
            }
        }


        // Slow path: bump (or a dedicated chunk for oversized).
        let (header_ptr, chunk_idx) = if size_class == OVERSIZED_CLASS {
            self.alloc_dedicated(footprint)
        } else {
            self.bump(footprint)
        };
        let base_gen = self.reuse_gen[chunk_idx as usize];
        self.write_fresh_header(header_ptr, payload, block_type, base_gen, zero_from);
        self.add_young(header_ptr, chunk_idx as usize);
        self.live_count += 1;
        self.blocks_per_chunk[chunk_idx as usize] += 1;
        self.live_per_chunk[chunk_idx as usize] += 1;
        VarGcRef::pack(header_ptr, base_gen)
    }

    /// Record a dead, reusable slot of size class `sc` in chunk `ci`'s hole bitmap and enqueue
    /// `ci` on `hole_chunks[sc]` if not already present.
    #[inline]
    pub(super) fn record_hole(&mut self, ptr: NonNull<GcBlockHeader>, ci: usize, sc: usize) {
        if self.hole_bits[ci].is_empty() {
            self.hole_bits[ci] = vec![0u64; chunk::CHUNK_WORDS].into_boxed_slice();
        }
        let off = ptr.as_ptr() as usize - self.chunks[ci].base.as_ptr() as usize;
        let g = off >> 3;
        let wi = (g >> 6) as u8;
        let fresh = crate::gc::side_bits::set(&mut self.hole_bits[ci], g);
        debug_assert!(fresh, "a hole bit must not be set twice");
        if wi < self.hole_min_word[ci] {
            self.hole_min_word[ci] = wi;
        }
        if wi > self.hole_max_word[ci] {
            self.hole_max_word[ci] = wi;
        }
        self.hole_count_per_chunk[ci] += 1;
        let bit = 1u128 << sc;
        self.hole_class_mask[ci] |= bit;
        if self.hole_class_queued[ci] & bit == 0 {
            self.hole_class_queued[ci] |= bit;
            self.hole_chunks[sc].push(ci as u32);
        }
    }

    /// Take up to `max` reusable dead slots of `size_class` from chunk-local hole bitmaps,
    /// calling `on_slot(region, ptr, ci)` for each taken slot.
    pub(super) fn take_hole_slots(
        &mut self,
        size_class: u8,
        max: usize,
        mut on_slot: impl FnMut(&mut Self, NonNull<GcBlockHeader>, usize),
    ) -> usize {
        let sc = size_class as usize;
        let bit = 1u128 << sc;
        let mut taken = 0usize;
        while taken < max {
            let Some(ci_u32) = self.hole_chunks[sc].pop() else { break };
            let ci = ci_u32 as usize;
            self.hole_class_queued[ci] &= !bit;
            if self.hwm[ci] == 0
                || self.hole_count_per_chunk[ci] == 0
                || self.hole_class_mask[ci] & bit == 0
                || self.borrowed[ci]
            {
                continue;
            }
            let base = self.chunks[ci].base.as_ptr();
            let mut stopped_early = false;
            let mut wi = self.hole_min_word[ci] as usize;
            let max_w = self.hole_max_word[ci] as usize;
            let mut first_nonzero = u8::MAX;
            let mut last_nonzero = 0u8;
            while wi <= max_w && wi < self.hole_bits[ci].len() {
                let mut w = self.hole_bits[ci][wi];
                while w != 0 {
                    if taken >= max {
                        stopped_early = true;
                        break;
                    }
                    let b = w.trailing_zeros();
                    let mask = 1u64 << b;
                    w &= !mask;
                    let g = (wi << 6) + b as usize;
                    let off = g << 3;
                    // SAFETY: set bits in `hole_bits[ci]` always point to tombstoned headers
                    // inside `[0, hwm[ci])` of a non-pooled bump chunk.
                    let ptr = unsafe { NonNull::new_unchecked(base.add(off) as *mut GcBlockHeader) };
                    let h = unsafe { ptr.as_ref() };
                    debug_assert!(!h.is_alive(), "a hole bit must never point at a live block");
                    if payload_class(h.size()) as usize == sc {
                        self.hole_bits[ci][wi] &= !mask;
                        self.hole_count_per_chunk[ci] -= 1;
                        on_slot(self, ptr, ci);
                        taken += 1;
                    }
                }
                if self.hole_bits[ci][wi] != 0 {
                    if first_nonzero == u8::MAX {
                        first_nonzero = wi as u8;
                    }
                    last_nonzero = wi as u8;
                }
                if stopped_early {
                    break;
                }
                wi += 1;
            }
            if stopped_early {
                if first_nonzero != u8::MAX {
                    self.hole_min_word[ci] = first_nonzero;
                } else {
                    self.hole_min_word[ci] = wi as u8;
                }
                self.hole_class_queued[ci] |= bit;
                self.hole_chunks[sc].push(ci_u32);
            } else {
                self.hole_min_word[ci] = first_nonzero;
                self.hole_max_word[ci] = if first_nonzero == u8::MAX { 0 } else { last_nonzero };
                self.hole_class_mask[ci] &= !bit;
                if self.hole_count_per_chunk[ci] == 0 {
                    self.hole_class_mask[ci] = 0;
                }
            }
        }
        taken
    }

    /// Pop one reusable dead slot of `size_class` for the locked `alloc_classified` path.
    pub(super) fn pop_hole_slot(&mut self, size_class: u8) -> Option<(NonNull<GcBlockHeader>, usize)> {
        let mut out = None;
        self.take_hole_slots(size_class, 1, |_, ptr, ci| out = Some((ptr, ci)));
        out
    }

    /// Clear chunk `ci`'s hole bitmap and class mask in O(1) when the chunk is pooled or freed.
    /// `hole_class_queued[ci]` is deliberately left intact so a pooled chunk sitting lazily in a
    /// queue cannot be enqueued a second time before it is popped and skipped.
    #[inline]
    pub(super) fn clear_chunk_holes(&mut self, ci: usize) {
        if self.hole_count_per_chunk[ci] != 0 {
            let min_w = self.hole_min_word[ci] as usize;
            let max_w = self.hole_max_word[ci] as usize;
            if min_w <= max_w && max_w < self.hole_bits[ci].len() {
                self.hole_bits[ci][min_w..=max_w].fill(0);
            }
            self.hole_count_per_chunk[ci] = 0;
            self.hole_min_word[ci] = u8::MAX;
            self.hole_max_word[ci] = 0;
        }
        self.hole_class_mask[ci] = 0;
    }

    /// Release empty hole-queue buffers and unused hole bitmaps under heap pressure.
    /// Returns whether side-table accounting needs to be refreshed.
    pub(super) fn release_empty_hole_queues(&mut self) -> bool {
        let mut released = false;
        for q in &mut self.hole_chunks {
            if q.is_empty() && q.capacity() != 0 {
                *q = Vec::new();
                released = true;
            }
        }
        for (ci, bits) in self.hole_bits.iter_mut().enumerate() {
            if self.hole_count_per_chunk[ci] == 0 && !bits.is_empty() {
                *bits = Box::new([]);
                released = true;
            }
        }
        released
    }

    /// Re-initialize a recycled slot of chunk `ci` in place: write a fresh header whose
    /// generation is the one right after the tombstone's (odd again — alive), zero the payload.
    /// Returns the fresh handle.
    fn reinit_slot(&mut self, slot: NonNull<GcBlockHeader>, ci: usize, payload: usize, block_type: BlockType, zero_from: usize) -> VarGcRef {
        // SAFETY: `slot` came from this region's free list → it points at a valid, chunk-
        // owned, tombstoned header whose generation was bumped at tombstone time.
        let dead = unsafe { slot.as_ref() }.generation();
        debug_assert_eq!(dead & ALIVE_GEN_BIT, 0, "a free-listed slot is dead");
        let generation = dead.wrapping_add(1);
        // The recycled block is young again (gen_age 0); its tombstone took it out of the
        // young set, so it goes back in exactly once.
        self.write_fresh_header(slot, payload, block_type, generation, zero_from);
        self.add_young(slot, ci);
        self.live_count += 1;
        // A recycled slot never moves, so only the live count changes.
        self.live_per_chunk[ci] += 1;
        VarGcRef::pack(slot, generation)
    }

    /// Write a fresh header at `ptr` (given generation, unmarked, age 0) and zero `[zero_from..payload]`.
    fn write_fresh_header(&self, ptr: NonNull<GcBlockHeader>, payload: usize, block_type: BlockType, generation: u16, zero_from: usize) {
        debug_assert!(zero_from <= payload, "zero_from {zero_from} exceeds payload {payload}");
        // SAFETY: `ptr` addresses freshly-carved (bump) or recycled (free-list) space large
        // enough for the header + `payload` bytes; we own exclusive access (`&mut self`).
        unsafe {
            ptr.as_ptr().write(GcBlockHeader::fresh(generation, payload, block_type));
            // Zero the tail `[zero_from..payload]`; callers passing `zero_from > 0` overwrite
            // `[0..zero_from]` before publication. Derive the payload pointer from the raw `ptr`
            // (whole-allocation provenance), not `as_ref()`.
            if zero_from < payload {
                let data = payload_ptr_of(ptr);
                std::ptr::write_bytes(data.add(zero_from), 0, payload - zero_from);
            }
        }
    }

    /// Resolve a handle to a shared `&GcBlockHeader`, checking the generation guard. Returns
    /// `None` if the handle is stale (its slot was tombstoned + possibly reused).
    ///
    /// # Safety
    /// `handle` must have been produced by *this* region (typestate — enforced by the heap
    /// wrapping exactly one region kind per handle kind).
    #[cfg(test)]
    pub(crate) fn resolve(&self, handle: VarGcRef) -> Option<&GcBlockHeader> {
        // SAFETY: a live handle from this region points at a chunk-owned header whose memory
        // outlives `&self`; the generation check below rejects reused slots.
        let header = unsafe { handle.header_ptr().as_ref() };
        // The snapshot is odd (a live generation), so a match also says "alive".
        (header.generation() == handle.gen16()).then_some(header)
    }

    /// Tombstone the block behind `handle`: alive=false, bump generation, take it out of the
    /// young set, record its slot in the chunk's hole bitmap. No-op (returns `false`) on a
    /// stale/already-dead handle or one outside this region. Finds the block's chunk by address
    /// ([`Self::chunk_of`]); sweeps, which know it, call [`Self::tombstone_in`].
    pub(crate) fn tombstone(&mut self, handle: VarGcRef) -> bool {
        match self.chunk_of(handle.addr()) {
            Some(ci) => self.tombstone_in(handle.header_ptr(), handle.gen16(), ci),
            None => false,
        }
    }

    /// [`Self::tombstone`] for the block at `ptr` in chunk `ci` whose live generation is
    /// `generation`. The generation CAS (odd → even) is both the stale-handle check and the
    /// race-winner test: exactly one caller tombstones a block.
    pub(super) fn tombstone_in(&mut self, ptr: NonNull<GcBlockHeader>, generation: u16, ci: usize) -> bool {
        self.tombstone_in_raw(ptr, generation, ci, true).is_some()
    }

    /// Core tombstone implementation. When `record_hole` is `false` (used by chunk-grouped
    /// sweeps), returns `Some(true)` if the caller should pass `ptr` to [`Self::flush_chunk_holes`]
    /// should the chunk retain live blocks, or `Some(false)` if the slot must not be recycled.
    #[inline]
    pub(super) fn tombstone_in_raw(
        &mut self,
        ptr: NonNull<GcBlockHeader>,
        generation: u16,
        ci: usize,
        record_hole: bool,
    ) -> Option<bool> {
        // SAFETY: a handle / walk of this region → valid chunk-owned header.
        let header = unsafe { ptr.as_ref() };
        if generation & ALIVE_GEN_BIT == 0
            || header.generation.load(Ordering::Relaxed) != generation
        {
            return None;
        }
        let dead = generation.wrapping_add(1);
        // `tombstone_in_raw` holds `&mut VarRegion` exclusively and is the sole alive→dead writer
        // of `header.generation`; a Release store suffices for concurrent weak-ref Acquire readers
        // without paying a `LOCK CMPXCHG` per dead block during STW minor/major sweeps.
        header.generation.store(dead, Ordering::Release);
        // Object model R6: the heap keeps entries keyed by this address (side tables, the
        // remembered set); tell it before the slot can be recycled or its chunk pooled.
        if header.needs_dead_notice() {
            self.flagged_dead.push(ptr.as_ptr() as usize);
        }
        // Run the payload finalizer (e.g. drop an object's type descriptor) exactly once, now
        // that this call won the alive 1→0 race, before the slot can be recycled.
        // SAFETY: the block is freshly reclaimed and still points at its initialized payload.
        unsafe { self.finalize_payload(ptr) };
        self.live_count -= 1;
        // add-incremental-chunk-reclaim: O(1) — the caller names the chunk, so the census stays
        // current without a lookup. The span is tracked here because tombstone is the only thing
        // that ever raises a block's generation past its chunk's epoch base.
        self.live_per_chunk[ci] -= 1;
        let span = dead.wrapping_sub(self.reuse_gen[ci]);
        if span > self.max_span_per_chunk[ci] {
            self.max_span_per_chunk[ci] = span;
        }
        self.remove_young(ptr, ci);
        // M12: a slot whose generation has run a whole 16-bit span past its chunk's epoch floor
        // stays tombstoned until the chunk is pooled (`holes::GEN_REUSE_SPAN`). A dedicated
        // chunk's block is never recycled (its chunk is freed as soon as it is dead).
        let reusable = !self.chunks[ci].dedicated && self.reusable_gen(ci, dead);
        if reusable && record_hole {
            let sc = payload_class(header.size()) as usize;
            self.record_hole(ptr, ci, sc);
        }
        Some(reusable)
    }

    /// Flush a batch of reusable dead slots tombstoned in chunk `ci` into `hole_bits[ci]` in one
    /// tight pass, updating `hole_class_mask` / `hole_class_queued` / word bounds once per chunk.
    /// No-op when the chunk is completely dead (`reclaim_dead_var_chunks` pools it immediately;
    /// a 100%-dead ambient bump chunk is reset in place so unarmed heaps skip hole bitmaps too).
    #[inline]
    pub(super) fn flush_chunk_holes(&mut self, ci: usize, dead: &[NonNull<GcBlockHeader>]) {
        if dead.is_empty() {
            return;
        }
        if self.live_per_chunk[ci] == 0 {
            if Some(ci) == self.bump_chunk && !self.borrowed[ci] {
                self.reset_dead_bump_chunk(ci);
            }
            return;
        }
        if self.hole_bits[ci].is_empty() {
            self.hole_bits[ci] = vec![0u64; chunk::CHUNK_WORDS].into_boxed_slice();
        }
        let base = self.chunks[ci].base.as_ptr() as usize;
        let bits = &mut self.hole_bits[ci];
        let mut min_w = self.hole_min_word[ci];
        let mut max_w = self.hole_max_word[ci];
        let mut class_mask = 0u128;
        let mut added = 0u32;
        for &ptr in dead {
            let off = ptr.as_ptr() as usize - base;
            let g = off >> 3;
            let wi = g >> 6;
            let m = 1u64 << (g & 63);
            debug_assert_eq!(bits[wi] & m, 0, "a hole bit must not be set twice");
            bits[wi] |= m;
            let wu = wi as u8;
            if wu < min_w {
                min_w = wu;
            }
            if wu > max_w {
                max_w = wu;
            }
            let sc = payload_class(unsafe { ptr.as_ref() }.size()) as usize;
            class_mask |= 1u128 << sc;
            added += 1;
        }
        self.hole_min_word[ci] = min_w;
        self.hole_max_word[ci] = max_w;
        self.hole_count_per_chunk[ci] += added;
        self.hole_class_mask[ci] |= class_mask;
        let mut to_queue = class_mask & !self.hole_class_queued[ci];
        if to_queue != 0 {
            self.hole_class_queued[ci] |= to_queue;
            let ci_u32 = ci as u32;
            while to_queue != 0 {
                let sc = to_queue.trailing_zeros() as usize;
                to_queue &= to_queue - 1;
                self.hole_chunks[sc].push(ci_u32);
            }
        }
    }

    /// Reset a 100%-dead ambient bump chunk to offset 0 with the same generation/epoch ABA guard
    /// used when pooling a reclaimed chunk.
    #[inline]
    fn reset_dead_bump_chunk(&mut self, ci: usize) {
        self.clear_chunk_holes(ci);
        self.hwm[ci] = 0;
        self.bump_off = 0;
        self.reuse_gen[ci] = self.reuse_gen[ci]
            .wrapping_add(self.max_span_per_chunk[ci])
            .wrapping_add(1)
            | ALIVE_GEN_BIT;
        self.max_span_per_chunk[ci] = 0;
        self.pool_epoch[ci] = self.pool_epoch[ci].wrapping_add(1);
        self.blocks_per_chunk[ci] = 0;
        debug_assert_eq!(self.live_per_chunk[ci], 0);
        debug_assert_eq!(self.young_per_chunk[ci], 0);
    }

    /// Iterate every currently-alive block, passing its handle + header to `visit`. Skips
    /// tombstoned slots. Order: chunk order, address order within a chunk.
    pub(crate) fn iterate_alive(&self, mut visit: impl FnMut(VarGcRef, &GcBlockHeader)) {
        for ci in 0..self.chunks.len() {
            self.for_each_block_in(ci, |ptr| {
                // SAFETY: `for_each_block_in` yields carved headers of a chunk this region owns.
                let header = unsafe { ptr.as_ref() };
                if header.is_alive() {
                    visit(VarGcRef::pack(ptr, header.generation()), header);
                }
            });
        }
    }

    /// STW sweep: tombstone every unmarked live block, clear the mark on survivors. Returns
    /// `(blocks reclaimed, bytes credited)`. (v1 = STW only; generational minor sweep is a
    /// later PR.)
    ///
    /// **fix-var-sweep-accounting**: the byte figure must mirror exactly what `used_bytes`
    /// was *charged* at alloc, or the auto-collect budget reads a number that drifts from
    /// the heap. See [`Self::alloc_charge_bytes`] for the per-`BlockType` rule.
    pub(crate) fn sweep(&mut self, major: crate::object::header::MarkKind) -> (usize, u64) {
        let (reclaimed, credited, _) = self.sweep_buckets(major, 0, usize::MAX);
        (reclaimed, credited)
    }

    /// **add-incremental-major-gc M2b**: [`Self::sweep`] over at most `max_buckets` chunks
    /// starting at chunk `from`. Returns `(reclaimed, credited bytes, next chunk)`; `next ==
    /// bucket_count()` means done. Resumable across STW slices for the same reason as
    /// the cycle's epoch: blocks allocated between slices carry it.
    pub(crate) fn sweep_buckets(&mut self, major: crate::object::header::MarkKind, from: usize, max_buckets: usize) -> (usize, u64, usize) {
        let mut reclaimed = 0;
        let mut credited: u64 = 0;
        let mut chunk_dead = Vec::new();
        let end = from.saturating_add(max_buckets).min(self.chunks.len());
        for ci in from.min(end)..end {
            chunk_dead.clear();
            // `for_each_block_in_mut` hands `&mut self` to the callback, so the dead are
            // tombstoned where they are judged; hole recording is deferred until we know whether
            // the chunk survived partially live.
            self.for_each_block_in_mut(ci, |r, ptr| {
                // SAFETY: a carved header of a chunk this region owns.
                let header = unsafe { ptr.as_ref() };
                if !header.is_alive() {
                    return;
                }
                if header.is_marked(major) {
                    header.clear_minor_mark();
                    return;
                }
                let charge = Self::alloc_charge_bytes(header);
                if let Some(reusable) = r.tombstone_in_raw(ptr, header.generation(), ci, false) {
                    reclaimed += 1;
                    credited += charge;
                    if reusable {
                        chunk_dead.push(ptr);
                    }
                }
            });
            self.flush_chunk_holes(ci, &chunk_dead);
        }
        (reclaimed, credited, end.max(from.min(self.chunks.len())))
    }

    /// Number of chunks a major sweep walks ([`Self::sweep_buckets`] cursor bound).
    #[inline]
    pub(crate) fn bucket_count(&self) -> usize {
        self.chunks.len()
    }

    /// The number of `used_bytes` a block added when it was allocated — the only figure sweep
    /// may credit back: `DATA_OFFSET + payload` for every kind (each allocator — strings,
    /// closures, objects, arrays — charges exactly its block's header and payload).
    #[inline]
    pub(crate) fn alloc_charge_bytes(header: &GcBlockHeader) -> u64 {
        (GcBlockHeader::DATA_OFFSET + header.size()) as u64
    }

    /// Number of live blocks (diagnostics).
    #[inline]
    pub(crate) fn live_count(&self) -> usize {
        self.live_count
    }

    /// Count of chunks that currently own memory (tests / diagnostics). Slots tombstoned by
    /// `Chunk::free_in_place` are excluded — they are bookkeeping, not footprint.
    #[cfg(test)]
    pub(crate) fn chunk_count(&self) -> usize {
        self.chunks.iter().filter(|c| !c.is_freed()).count()
    }

    #[cfg(test)]
    pub(crate) fn claim_usage_for_test(&self) -> (usize, usize, usize) {
        let mut totals = (0, 0, 0);
        for (chunk, &end) in self.chunks.iter().zip(&self.hwm) {
            if !chunk.is_freed() && !chunk.dedicated {
                totals.0 += 1;
                totals.1 += chunk.cap;
                totals.2 += chunk.cap - end as usize;
            }
        }
        totals
    }

    /// Number of `chunks` slots including freed tombstones (tests: proves slot reuse).
    #[cfg(test)]
    pub(crate) fn chunk_slot_count(&self) -> usize {
        self.chunks.len()
    }

    /// The per-chunk census (tests: reconciled against a full walk of the blocks).
    #[cfg(test)]
    pub(crate) fn live_per_chunk_for_test(&self) -> Vec<u32> {
        self.live_per_chunk.clone()
    }

    /// Every carved block, live or dead (tests: what the region still tracks).
    #[cfg(test)]
    pub(crate) fn tracked_blocks_for_test(&self) -> Vec<NonNull<GcBlockHeader>> {
        let mut out = Vec::new();
        for ci in 0..self.chunks.len() {
            self.for_each_block_in(ci, |p| out.push(p));
        }
        out
    }

    /// Every block of the young set (tests).
    #[cfg(test)]
    pub(crate) fn young_blocks_for_test(&self) -> Vec<NonNull<GcBlockHeader>> {
        let mut out = Vec::new();
        self.iterate_young(|h, _| out.push(h.header_ptr()));
        out
    }

    /// See [`Self::live_per_chunk_for_test`].
    #[cfg(test)]
    pub(crate) fn blocks_per_chunk_for_test(&self) -> Vec<u32> {
        self.blocks_per_chunk.clone()
    }

    /// **add-gc-tlab stage 3**: reclaimed-chunk pool size (tests).
    #[cfg(test)]
    pub(crate) fn free_chunk_pool_len(&self) -> usize {
        self.var_free_chunk_pool.len()
    }
}

impl Drop for VarRegion {
    /// Finalize every still-alive block's payload (if a drop glue was injected), then free
    /// every owned chunk. Reclaimed (tombstoned) blocks were already finalized at tombstone.
    fn drop(&mut self) {
        if self.drop_glue.is_some() {
            for ci in 0..self.chunks.len() {
                self.for_each_block_in(ci, |ptr| {
                    // SAFETY: chunk-owned header valid until the dealloc below.
                    let alive = unsafe { ptr.as_ref() }.is_alive();
                    if alive {
                        // SAFETY: alive block still owns its initialized payload; finalize once.
                        unsafe { self.finalize_payload(ptr) };
                    }
                });
            }
        }
        self.recommit_pool_for_drop();
        for chunk in &self.chunks {
            // fix-loh-never-freed: a tombstoned slot's memory is already back with the
            // allocator (`Chunk::free_in_place`) — freeing it again would be a double free.
            if chunk.is_freed() {
                continue;
            }
            // SAFETY: each chunk was allocated with `chunk.layout()`; freed exactly once here.
            unsafe { dealloc(chunk.base.as_ptr(), chunk.layout()) }
        }
    }
}

#[cfg(test)]
#[path = "var_region_tests.rs"]
mod var_region_tests;
