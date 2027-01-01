//! `VarRegion`'s generational half — the young set and everything that walks it. Split out of
//! `var_region.rs`: the generational logic is a distinct concern from the allocator.
//!
//! The young set is a bitmap per chunk with one bit per 8-byte granule, set at a block's start
//! (see `VarRegion::young_bits`), plus a per-chunk count and a one-bit-per-chunk summary so a
//! walk visits only chunks that hold something young.

use crate::object::header::MarkKind;
use super::chunk::young_words;
use super::*;
use crate::gc::side_bits;

impl VarRegion {
    /// **adaptive-promotion **: re-point the region at a new promotion age (at the end
    /// of a major, right before the aging pass — see `Heap::apply_promotion_age`).
    pub(crate) fn set_promotion_age(&mut self, age: u8) {
        self.promotion_age = age;
    }

    /// A chunk's young-bitmap row: sized for a chunk of `cap` bytes while generational, empty
    /// (no allocation) otherwise.
    pub(super) fn new_young_row(&self, cap: usize) -> Box<[u64]> {
        if self.generational {
            vec![0u64; young_words(cap)].into_boxed_slice()
        } else {
            Box::default()
        }
    }

    /// Flip young-set maintenance, bringing the set in line with the new setting (#524).
    ///
    /// Turning it **on** allocates the bitmaps and rebuilds the set from every live young
    /// block, so a heap switched to `GenerationalMarkSweep` after it has already allocated still
    /// sees a complete young set. Turning it **off** frees the bitmaps.
    ///
    /// No-op when already in the requested state.
    pub(crate) fn set_generational(&mut self, generational: bool) {
        if self.generational == generational {
            return;
        }
        self.generational = generational;
        for ci in 0..self.chunks.len() {
            let cap = self.chunks[ci].cap;
            self.young_bits[ci] = self.new_young_row(cap);
            self.young_per_chunk[ci] = 0;
        }
        self.young_chunks.iter_mut().for_each(|w| *w = 0);
        self.young_len = 0;
        if !generational {
            return;
        }
        let threshold = self.promotion_age;
        for ci in 0..self.chunks.len() {
            self.for_each_block_in_mut(ci, |r, ptr| {
                // SAFETY: a carved header of a chunk this region owns.
                let header = unsafe { ptr.as_ref() };
                if header.is_alive() && header.gen_age() < threshold {
                    r.add_young(ptr, ci);
                }
            });
        }
    }

    /// The young-bitmap bit of the block at `ptr` in chunk `ci`.
    #[inline]
    fn granule(&self, ptr: NonNull<GcBlockHeader>, ci: usize) -> usize {
        (ptr.as_ptr() as usize - self.chunks[ci].base.as_ptr() as usize) >> 3
    }

    /// Put the block at `ptr` (in chunk `ci`) into the young set. No-op outside generational
    /// mode or when it is already in.
    #[inline]
    pub(super) fn add_young(&mut self, ptr: NonNull<GcBlockHeader>, ci: usize) {
        if !self.generational {
            return;
        }
        let g = self.granule(ptr, ci);
        if side_bits::set(&mut self.young_bits[ci], g) {
            self.young_per_chunk[ci] += 1;
            self.young_len += 1;
            side_bits::set(&mut self.young_chunks, ci);
        }
    }

    /// Take the block at `ptr` (in chunk `ci`) out of the young set — `O(1)`; a no-op for a
    /// block that is not in it.
    #[inline]
    pub(super) fn remove_young(&mut self, ptr: NonNull<GcBlockHeader>, ci: usize) {
        if !self.generational {
            return;
        }
        let g = self.granule(ptr, ci);
        if side_bits::clear(&mut self.young_bits[ci], g) {
            self.young_len -= 1;
            self.young_per_chunk[ci] -= 1;
            if self.young_per_chunk[ci] == 0 {
                side_bits::clear(&mut self.young_chunks, ci);
            }
        }
    }

    /// Whether the young-set entry at `ptr` is a block, as opposed to a slot a TLAB has taken into
    /// its hole stash (M12) and not yet published. `take_holes` lists a slot young (and counts it
    /// live) when it is **taken**, so the young set holds those slots from then until the stash
    /// retires — dead (`fill_hole` leaves the block dead until the funnel publishes). They
    /// belong to the stash, exactly as a borrowed chunk's blocks belong to the bump claim, so every
    /// young-set walk leaves them alone: aging, tenuring or tombstoning a slot under its owner's
    /// lock-free fill would corrupt it (an old previous occupant's age would take a slot about to be
    /// refilled out of the young set, leaving a young block the minors never sweep). A collection
    /// only meets them when it runs while another thread still holds a stash — never under the
    /// safepoint protocol (every TLAB retires first), but the TLAB contract promises such a
    /// collection stays sound ("lock + skip"), and it did for bump claims before M12.
    #[inline]
    fn young_entry_is_block(&self, header: &GcBlockHeader, ptr: NonNull<GcBlockHeader>) -> bool {
        if header.is_alive() {
            return true;
        }
        #[cfg(debug_assertions)]
        assert!(
            self.stashed.contains_key(&(ptr.as_ptr() as usize)),
            "a dead young-set entry that no hole stash holds"
        );
        let _ = ptr;
        false
    }

    /// Visit every block of the young set with `&mut self`, chunk by chunk, address order
    /// within a chunk (skipping slots out in a hole stash — see [`Self::young_entry_is_block`]).
    /// The summary and each bitmap word are read once and visited from the copy, so `visit` may
    /// take blocks out of the set (every caller only ever clears the bit of the block it is
    /// visiting, which the copy already covers).
    fn for_each_young(&mut self, mut visit: impl FnMut(&mut Self, NonNull<GcBlockHeader>, usize)) {
        for wi in 0..self.young_chunks.len() {
            let mut cw = self.young_chunks[wi];
            while cw != 0 {
                let ci = wi * 64 + cw.trailing_zeros() as usize;
                cw &= cw - 1;
                let base = self.chunks[ci].base.as_ptr();
                for k in 0..self.young_bits[ci].len() {
                    let mut w = self.young_bits[ci][k];
                    while w != 0 {
                        let g = k * 64 + w.trailing_zeros() as usize;
                        w &= w - 1;
                        // SAFETY: a young bit marks the start of a carved block (or stashed slot)
                        // in chunk `ci`.
                        let ptr = unsafe { NonNull::new_unchecked(base.add(g << 3) as *mut GcBlockHeader) };
                        if self.young_entry_is_block(unsafe { ptr.as_ref() }, ptr) {
                            visit(self, ptr, ci);
                        }
                    }
                }
            }
        }
    }

    /// Visit every block currently in the young set (skipping slots out in a hole stash). Read-only;
    /// chunk order, address order within a chunk.
    pub(crate) fn iterate_young(&self, mut visit: impl FnMut(VarGcRef, &GcBlockHeader)) {
        for (wi, &cw) in self.young_chunks.iter().enumerate() {
            side_bits::for_each(&[cw], |b| {
                let ci = wi * 64 + b;
                let base = self.chunks[ci].base.as_ptr();
                side_bits::for_each(&self.young_bits[ci], |g| {
                    // SAFETY: a young bit marks the start of a carved block (or stashed slot) in
                    // chunk `ci`.
                    let ptr = unsafe { NonNull::new_unchecked(base.add(g << 3) as *mut GcBlockHeader) };
                    let header = unsafe { ptr.as_ref() };
                    if self.young_entry_is_block(header, ptr) {
                        visit(VarGcRef::pack(ptr, header.generation()), header);
                    }
                });
            });
        }
    }

    /// How many entries the young set holds — exact: every alive young block, plus the slots out in
    /// hole stashes, which are counted live and young from the moment they are taken.
    pub(crate) fn young_count(&self) -> usize {
        self.young_len
    }

    /// Minor sweep. Walks only the young set, which is what bounds minor cost at O(young):
    ///
    /// - marked → clear the mark and age it; on reaching the promotion age it leaves the young
    ///   set (promotion is a label change — var blocks never move, see `VarGcRef`'s
    ///   address-as-identity contract);
    /// - unmarked → finalize + tombstone (which takes it out of the set), crediting the bytes
    ///   it was charged at alloc.
    ///
    /// Old blocks are never visited — that is the definition of a minor collection. They are
    /// reachable as minor roots only through the remembered set.
    /// Only what this minor marked survives, whatever epoch a block carries; `promote_black` is
    /// the debug check that whatever leaves the set while a major cycle sweeps carries its epoch.
    #[cfg(test)]
    pub(crate) fn sweep_young(&mut self, promote_black: Option<crate::object::header::MarkKind>) -> (usize, u64) {
        let out = self.sweep_young_with(promote_black, u8::MAX, |_| {});
        (out.reclaimed, out.credited)
    }

    /// [`Self::sweep_young`] with what the heap's generational bookkeeping needs about the
    /// **object and array** blocks among them (object model R6 / R9): `observe(marked)` for every
    /// young one at `observed_age` before it is aged (the adaptive promotion policy's survival
    /// sample), the owners that cross the promotion age in this sweep (they may need
    /// remembering), and the bytes objects and arrays carry into the old generation.
    pub(crate) fn sweep_young_with(
        &mut self,
        promote_black: Option<crate::object::header::MarkKind>,
        observed_age: u8,
        mut observe: impl FnMut(bool),
    ) -> super::VarMinorSweep {
        let threshold = self.promotion_age;
        let mut out = super::VarMinorSweep::default();
        let mut chunk_dead = Vec::new();
        for wi in 0..self.young_chunks.len() {
            let mut cw = self.young_chunks[wi];
            while cw != 0 {
                let ci = wi * 64 + cw.trailing_zeros() as usize;
                cw &= cw - 1;
                let base = self.chunks[ci].base.as_ptr();
                let dedicated = self.chunks[ci].dedicated;
                let reuse_base = self.reuse_gen[ci];
                let mut max_span = self.max_span_per_chunk[ci];
                let mut removed_young = 0u32;
                let mut chunk_reclaimed = 0u32;
                let n_words = self.young_bits[ci].len();
                for k in 0..n_words {
                    let orig = self.young_bits[ci][k];
                    if orig == 0 {
                        continue;
                    }
                    let mut w = orig;
                    let mut clear_mask = 0u64;
                    while w != 0 {
                        let bit = w.trailing_zeros();
                        let g = k * 64 + bit as usize;
                        w &= w - 1;
                        // SAFETY: a young bit marks the start of a carved block (or stashed slot)
                        // in chunk `ci`.
                        let ptr = unsafe {
                            NonNull::new_unchecked(base.add(g << 3) as *mut GcBlockHeader)
                        };
                        let header = unsafe { ptr.as_ref() };
                        let gen = header.generation.load(Ordering::Relaxed);
                        if gen & ALIVE_GEN_BIT == 0 {
                            #[cfg(debug_assertions)]
                            assert!(
                                self.stashed.contains_key(&(ptr.as_ptr() as usize)),
                                "a dead young-set entry that no hole stash holds"
                            );
                            continue;
                        }
                        if header.gen_age() >= threshold {
                            header.clear_minor_mark();
                            clear_mask |= 1u64 << bit;
                            removed_young += 1;
                            continue;
                        }
                        let bt = header.block_type();
                        let unit = bt.is_object_or_array();
                        let marked = header.is_marked(MarkKind::Minor);
                        if unit && header.gen_age() == observed_age {
                            observe(marked);
                        }
                        if marked {
                            header.clear_minor_mark();
                            if header.bump_gen_age() >= threshold {
                                debug_assert!(
                                    promote_black.is_none_or(|mk| header.is_marked(mk)),
                                    "var block promoted while the cycle sweeps, without its epoch"
                                );
                                clear_mask |= 1u64 << bit;
                                removed_young += 1;
                                if unit {
                                    out.promoted_bytes += Self::alloc_charge_bytes(header);
                                }
                                if bt.may_be_remembered() {
                                    out.newly_old.push(VarGcRef::pack(ptr, gen));
                                }
                            }
                        } else {
                            let charge = Self::alloc_charge_bytes(header);
                            let dead = gen.wrapping_add(1);
                            header.generation.store(dead, Ordering::Release);
                            if header.needs_dead_notice() {
                                self.flagged_dead.push(ptr.as_ptr() as usize);
                            }
                            // SAFETY: freshly reclaimed block still points at its initialized payload.
                            unsafe { self.finalize_payload(ptr) };
                            let span = dead.wrapping_sub(reuse_base);
                            if span > max_span {
                                max_span = span;
                            }
                            clear_mask |= 1u64 << bit;
                            removed_young += 1;
                            chunk_reclaimed += 1;
                            out.credited += charge;
                            if !dedicated && self.reusable_gen(ci, dead) {
                                chunk_dead.push(ptr);
                            }
                        }
                    }
                    if clear_mask != 0 {
                        self.young_bits[ci][k] = orig & !clear_mask;
                    }
                }
                if removed_young != 0 {
                    self.young_len -= removed_young as usize;
                    self.young_per_chunk[ci] -= removed_young;
                    if self.young_per_chunk[ci] == 0 {
                        side_bits::clear(&mut self.young_chunks, ci);
                    }
                }
                if chunk_reclaimed != 0 {
                    self.live_count -= chunk_reclaimed as usize;
                    self.live_per_chunk[ci] -= chunk_reclaimed;
                    self.max_span_per_chunk[ci] = max_span;
                    out.reclaimed += chunk_reclaimed as usize;
                }
                self.flush_chunk_holes(ci, &chunk_dead);
                chunk_dead.clear();
            }
        }
        out
    }

    /// **Tenure**: every young block leaves the set at the promotion age, without a mark. While
    /// the open cycle sweeps, a block without its epoch is garbage the sweep has not reached yet
    /// and stays young. Returns how many blocks left, and the allocation charge of the **objects
    /// and arrays** among them (they count towards the heap's promoted-byte budget; strings and
    /// closures never did).
    pub(crate) fn tenure_young(&mut self, doomed_unless: Option<crate::object::header::MarkKind>) -> (usize, u64) {
        let threshold = self.promotion_age;
        let (mut tenured, mut object_bytes) = (0usize, 0u64);
        self.for_each_young(|r, ptr, ci| {
            // SAFETY: see `for_each_young`.
            let header = unsafe { ptr.as_ref() };
            if doomed_unless.is_some_and(|k| !header.is_marked(k)) {
                return;
            }
            header.raise_gen_age_to(threshold);
            r.remove_young(ptr, ci);
            tenured += 1;
            if header.block_type().is_object_or_array() {
                object_bytes += Self::alloc_charge_bytes(header);
            }
        });
        (tenured, object_bytes)
    }

    /// The promotion line was just lowered **between collections** (`Heap::lower_line_after_minor`):
    /// take every young block the new line makes old out of the set, without aging anything.
    /// Returns the objects and arrays among them (the heap remembers those with a young child).
    pub(crate) fn delist_past_line(&mut self) -> Vec<VarGcRef> {
        let threshold = self.promotion_age;
        let mut newly_old = Vec::new();
        self.for_each_young(|r, ptr, ci| {
            // SAFETY: see `for_each_young`.
            let header = unsafe { ptr.as_ref() };
            if header.gen_age() >= threshold {
                r.remove_young(ptr, ci);
                if header.block_type().may_be_remembered() {
                    newly_old.push(VarGcRef::pack(ptr, header.generation()));
                }
            }
        });
        newly_old
    }

    /// **fix-minor-and-major-in-one-pause **: age the young survivors after a
    /// **major**, the way [`Self::sweep_young`] does after a minor.
    ///
    /// A major is a superset collection — it marks from the roots and sweeps every region — so
    /// surviving a major is exactly as much evidence of longevity as surviving a minor, and
    /// aging is what drains the young set. Without this a major leaves every live block young,
    /// and the *next* minor re-marks the entire heap. The blocks were already swept by
    /// [`Self::sweep`] (which took the dead out of the set); this only walks the survivors' ages.
    /// Returns the objects and arrays that crossed the line (the heap may have to remember them).
    pub(crate) fn age_young_survivors(&mut self) -> Vec<VarGcRef> {
        let threshold = self.promotion_age;
        let mut newly_old = Vec::new();
        self.for_each_young(|r, ptr, ci| {
            // SAFETY: see `for_each_young`.
            let header = unsafe { ptr.as_ref() };
            if header.bump_gen_age() >= threshold {
                r.remove_young(ptr, ci);
                if header.block_type().may_be_remembered() {
                    newly_old.push(VarGcRef::pack(ptr, header.generation()));
                }
            }
        });
        newly_old
    }
}
