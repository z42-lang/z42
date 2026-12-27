//! **refactor **: the generational write barrier, split out of
//! `generational.rs` (which had reached the 886-line limit).
//!
//! The barrier's whole job is the **remembered-set invariant**: every old→young reference the
//! mutator creates must leave its owner — an object or an array (object model R6 / R9) — in the
//! remembered set, because the minor mark phase re-roots from it and from nothing else that
//! reaches into the old generation. A young *owner* needs no record — it is found by scanning
//! the young generation — which is exactly the asymmetry that makes changing the definition of
//! "old" a delicate operation (see `Heap::apply_promotion_age`).

use std::sync::atomic::{AtomicU64, Ordering};
use crate::object::{ArrRef, Value};

/// Per-array 512 B segmented dirty-card bitset for large old-generation arrays (`> 2 KiB`).
///
/// Each bit covers `elems_per_card` consecutive elements (64 for `Ref`, 32 for `Mixed`,
/// `(512 / stride).max(1)` for `Struct` — zero cross-card element straddling). Mutators
/// set card bits atomically under a shared read lock; minor GC walks only set bits (`tzcnt`)
/// and clears cards that no longer hold any young reference.
pub(in crate::gc) struct ArrayCards {
    pub(super) owner_addr: usize,
    pub(super) elems_per_card: usize,
    pub(super) shift: u8,
    pub(super) words: Box<[AtomicU64]>,
}

impl ArrayCards {
    pub(super) fn new(owner_addr: usize, elems_per_card: usize, card_count: usize) -> Self {
        let epc = elems_per_card.max(1);
        let shift = if epc.is_power_of_two() { epc.trailing_zeros() as u8 } else { 0 };
        let word_count = card_count.div_ceil(64).max(1);
        let words: Vec<AtomicU64> = (0..word_count).map(|_| AtomicU64::new(0)).collect();
        Self {
            owner_addr,
            elems_per_card: epc,
            shift,
            words: words.into_boxed_slice(),
        }
    }

    #[inline(always)]
    fn card_of(&self, idx: usize) -> usize {
        if self.shift != 0 {
            idx >> self.shift
        } else {
            idx / self.elems_per_card
        }
    }

    #[inline]
    pub(super) fn mark_elem(&self, idx: usize) {
        let card = self.card_of(idx);
        let wi = card >> 6;
        if let Some(w) = self.words.get(wi) {
            let bit = 1u64 << (card & 63);
            if w.load(Ordering::Relaxed) & bit == 0 {
                w.fetch_or(bit, Ordering::Relaxed);
            }
        }
    }

    #[inline]
    pub(super) fn is_elem_dirty(&self, idx: usize) -> bool {
        let card = self.card_of(idx);
        self.words
            .get(card >> 6)
            .is_some_and(|w| (w.load(Ordering::Relaxed) & (1u64 << (card & 63))) != 0)
    }
}

impl crate::gc::Heap {
    /// **add-generational-gc P1 **: cross-gen detection for the write-barrier
    /// override. Remembers the owner when it is old (`gen_age >= promotion age`) AND `new` is
    /// young. Non-heap / stack owners → no-op.
    ///
    /// The stored value goes through [`Value::gc_block`], so the age read is the one the minor
    /// mark phase reads ([`super::Heap::gen_age_of`]): a closure's own block's, never its `env`'s
    /// (allocated first, so it never looks younger), and a string block's. Reading any other
    /// age here let a young closure or string stored into an old owner skip the card and get
    /// swept while still referenced. The owner is whatever [`Self::owner_block`] accepts.
    pub(super) fn maybe_remember_owner(&self, owner: &Value, new: &Value) {
        let Some(new_block) = new.gc_block() else { return };
        // Only old→young is recorded. Young→young is in-young scan already; old→old won't reach
        // young.
        if new_block.gen_age() >= self.promotion_age() {
            return;
        }
        let Some(owner_block) = Self::owner_block(owner) else { return };
        if owner_block.gen_age() < self.promotion_age() {
            return;
        }
        self.remember_block(owner_block);
    }

    /// Array-element variant of [`Self::maybe_remember_owner`]: small arrays (`<= 2 KiB`) use
    /// the whole-owner remembered set, while large arrays (`> 2 KiB`) dirty only the 512 B card
    /// covering `idx` in `Heap::array_cards`.
    pub(super) fn maybe_remember_array_elem(&self, arr: &Value, idx: usize, new: &Value) {
        let Some(new_block) = new.gc_block() else { return };
        let promo = self.promotion_age();
        if new_block.gen_age() >= promo {
            return;
        }
        let Some(owner_block) = Self::owner_block(arr) else { return };
        if owner_block.gen_age() < promo {
            return;
        }
        if owner_block.block_type().is_cardable_array() {
            let addr = owner_block.addr();
            if owner_block.is_array_carded() {
                let cached = self.last_carded.load(Ordering::Acquire);
                if !cached.is_null() {
                    // SAFETY: `Box<ArrayCards>` has a stable heap address for its lifetime in
                    // `self.array_cards`, and entries are only removed during STW GC after
                    // clearing `self.last_carded`.
                    let entry = unsafe { &*cached };
                    if entry.owner_addr == addr {
                        entry.mark_elem(idx);
                        return;
                    }
                }
                let cards = self.array_cards.read();
                if let Some(entry) = cards.get(&addr) {
                    let ptr: *const ArrayCards = &**entry;
                    entry.mark_elem(idx);
                    self.last_carded.store(ptr.cast_mut(), Ordering::Release);
                    return;
                }
            }
            let geometry = ArrRef::from_var(owner_block).borrow().card_geometry();
            if let Some((elems_per_card, card_count)) = geometry {
                {
                    let mut cards = self.array_cards.write();
                    let entry = cards
                        .entry(addr)
                        .or_insert_with(|| Box::new(ArrayCards::new(addr, elems_per_card, card_count)));
                    let ptr: *const ArrayCards = &**entry;
                    entry.mark_elem(idx);
                    owner_block.set_array_carded();
                    self.last_carded.store(ptr.cast_mut(), Ordering::Release);
                }
                self.remember_block(owner_block);
                return;
            }
        }
        self.remember_block(owner_block);
    }

    #[allow(unused_variables)]
    pub fn write_barrier_field(&self, owner: &Value, slot: usize, new: &Value) {
        #[cfg(test)]
        self.fire_barrier_field(owner, slot, new);

        match self.mode() {
            crate::gc::GcMode::StwMarkSweep => {} // no-op (one generation → no cross-gen edge)
            crate::gc::GcMode::GenerationalMarkSweep => {
                debug_assert!(
                    new.is_heap_ref(),
                    "write_barrier_field caller must filter primitives via Value::is_heap_ref"
                );
                self.maybe_remember_owner(owner, new);
            }
        }
    }

    #[allow(unused_variables)]
    pub fn write_barrier_array_elem(&self, arr: &Value, idx: usize, new: &Value) {
        #[cfg(test)]
        self.fire_barrier_array_elem(arr, idx, new);

        match self.mode() {
            crate::gc::GcMode::StwMarkSweep => {}
            crate::gc::GcMode::GenerationalMarkSweep => {
                debug_assert!(
                    new.is_heap_ref(),
                    "write_barrier_array_elem caller must filter primitives via Value::is_heap_ref"
                );
                self.maybe_remember_array_elem(arr, idx, new);
            }
        }
    }
}

mod remembered {
    //! Object model R6 / R9: the **remembered set** + **512 B segmented large-array card table** —
    //! how the minor finds the old generation's references into the young one.
    //!
    //! The invariant: *every old owner that holds a young reference must be re-rooted by the next
    //! minor*:
    //! - ordinary objects and small arrays (`<= 2 KiB`) are tracked at owner granularity via
    //!   `REMEMBERED_BIT` + `Heap::remembered`;
    //! - large arrays (`> 2 KiB`) additionally set `ARRAY_CARDED_BIT` (bit 6) and record dirty
    //!   512 B card bits in `Heap::array_cards`, so minor GC scans only dirty cards (`tzcnt`)
    //!   instead of rescanning megabyte arrays on every single-element mutation;
    //! - an owner (and its card table) is dropped as soon as it reaches nothing young, or when
    //!   tombstoned (`forget_remembered`).

    use super::ArrayCards;
    use crate::object::header::BlockType;
    use crate::object::{ArrRef, ObjRef, Value, VarGcRef};

    impl crate::gc::Heap {
        /// The barrier's half: the owner block `b` (already known to be old) just received a young
        /// reference.
        #[inline]
        pub(in super::super::super) fn remember_block(&self, b: VarGcRef) {
            if b.try_set_remembered() {
                self.remembered.lock().push(b);
            }
        }

        /// The `Value` of a remembered owner block (an object or an array — nothing else is ever
        /// remembered).
        #[inline]
        fn owner_value(b: VarGcRef) -> Value {
            if b.block_type() == BlockType::Object {
                Value::Object(ObjRef::from_var(b))
            } else {
                Value::Array(ArrRef::from_var(b))
            }
        }

        /// Promotion's half (`fix-promotion-creates-uncarded-old-to-young`): an object or array that
        /// just became old and still refers to something young is remembered, exactly as a write
        /// would have made it. Large arrays (`> 2 KiB`) seed only the 512 B cards that actually
        /// hold young elements.
        pub(in super::super::super) fn remember_newly_old(&self, owners: &[VarGcRef]) {
            let threshold = self.promotion_age();
            for &b in owners {
                if b.block_type().is_cardable_array() {
                    let arr = ArrRef::from_var(b);
                    let a = arr.borrow();
                    if let Some((elems_per_card, card_count)) = a.card_geometry() {
                        let mut cards: Option<ArrayCards> = None;
                        a.visit_elem_refs(0, a.len(), |idx, child| {
                            if Self::gen_age_of(child) < threshold {
                                cards
                                    .get_or_insert_with(|| ArrayCards::new(b.addr(), elems_per_card, card_count))
                                    .mark_elem(idx);
                            }
                        });
                        if let Some(entry) = cards {
                            self.array_cards.write().insert(b.addr(), Box::new(entry));
                            b.set_array_carded();
                            self.remember_block(b);
                        }
                        continue;
                    }
                }
                if self.refers_to_young(&Self::owner_value(b)) {
                    self.remember_block(b);
                }
            }
        }

        /// Minor roots from the remembered set: trace every remembered owner (or, for carded large
        /// arrays, only its dirty 512 B cards), queue its young children, and keep it only while it
        /// still has some. Returns how many owners were looked at (`phase_timer` note).
        pub(in super::super::super) fn seed_from_remembered(&self, queue: &mut Vec<Value>, threshold: u8) -> usize {
            let mut set = std::mem::take(&mut *self.remembered.lock());
            let seen = set.len();
            let doomed = self.doomed_unless_marked();
            self.last_carded
                .store(std::ptr::null_mut(), std::sync::atomic::Ordering::Relaxed);
            let mut array_cards = self.array_cards.write();
            set.retain(|&b| {
                if !b.is_live() {
                    if b.is_array_carded() {
                        array_cards.remove(&b.addr());
                        b.clear_array_carded();
                    }
                    return false;
                }
                if doomed.is_some_and(|k| !b.is_marked(k)) {
                    if b.is_array_carded() {
                        array_cards.remove(&b.addr());
                        b.clear_array_carded();
                    }
                    b.clear_remembered();
                    return false;
                }
                if b.block_type().is_cardable_array() && b.is_array_carded() {
                    if b.gen_age() < threshold {
                        // Young owner (e.g. after a test/tenure): root whole array and let BFS scan it.
                        queue.push(Value::Array(ArrRef::from_var(b)));
                        return true;
                    }
                    if let Some(cards) = array_cards.get_mut(&b.addr()) {
                        let arr = ArrRef::from_var(b);
                        let a = arr.borrow();
                        let len = a.len();
                        let epc = cards.elems_per_card;
                        let mut any_dirty = false;
                        for (wi, word) in cards.words.iter_mut().enumerate() {
                            let mut bits = *word.get_mut();
                            if bits == 0 {
                                continue;
                            }
                            let mut kept = 0u64;
                            while bits != 0 {
                                let tz = bits.trailing_zeros() as usize;
                                bits &= bits - 1;
                                let card_idx = (wi << 6) | tz;
                                let start = card_idx.saturating_mul(epc);
                                if start < len {
                                    let count = (len - start).min(epc);
                                    let mut card_has_young = false;
                                    a.visit_elem_refs(start, count, |_, child| {
                                        if Self::gen_age_of(child) < threshold {
                                            queue.push(*child);
                                            card_has_young = true;
                                        }
                                    });
                                    if card_has_young {
                                        kept |= 1u64 << tz;
                                    }
                                }
                            }
                            *word.get_mut() = kept;
                            any_dirty |= kept != 0;
                        }
                        if any_dirty {
                            return true;
                        }
                        array_cards.remove(&b.addr());
                        b.clear_array_carded();
                        b.clear_remembered();
                        return false;
                    }
                    // Defensive fallback: bit was set without a map entry.
                    b.clear_array_carded();
                }
                if Self::seed_old_owner(Self::owner_value(b), queue, threshold) {
                    true
                } else {
                    b.clear_remembered();
                    false
                }
            });
            drop(array_cards);
            if seen < set.capacity() / 4 {
                set.shrink_to(2 * seen);
            }
            let mut cur = self.remembered.lock();
            set.append(&mut cur);
            *cur = set;
            seen
        }

        /// Drop the owners at the given block addresses (they just died) from the set and
        /// remove any associated large-array card bitsets.
        pub(in super::super::super) fn forget_remembered(&self, dead: &[usize]) {
            if dead.is_empty() {
                return;
            }
            if !self.array_cards.read().is_empty() {
                self.last_carded
                    .store(std::ptr::null_mut(), std::sync::atomic::Ordering::Relaxed);
                let mut cards = self.array_cards.write();
                for addr in dead {
                    cards.remove(addr);
                }
            }
            let mut set = self.remembered.lock();
            #[cfg(test)]
            let sample = super::super::tests::remembered::begin(dead.len(), set.len());
            if set.is_empty() {
                return;
            }
            let linear = dead.len() <= 8;
            #[cfg(test)]
            let linear = linear && !sample.as_ref().is_some_and(|s| s.hash_only);
            if linear {
                set.retain(|b| !dead.contains(&b.addr()));
                #[cfg(test)]
                if let Some(sample) = sample { sample.finish(set.len(), 0); }
                return;
            }
            let dead: rustc_hash::FxHashSet<usize> = dead.iter().copied().collect();
            set.retain(|b| !dead.contains(&b.addr()));
            #[cfg(test)]
            if let Some(sample) = sample {
                let capacity = dead.capacity();
                drop(dead);
                sample.finish(set.len(), capacity);
            }
        }

        /// During STW mode even an already carded array may acquire edges on clean cards.
        /// Rescan at the first minor pause, after TLAB retirement, and invalidate the
        /// cached card pointer before the promotion barrier replaces any card tables.
        #[cold]
        pub(in super::super::super) fn remember_after_mode_switch(&self) {
            // Consume the request before scanning. A later switch can request another scan.
            if !self.rebuild_remembered.swap(false, std::sync::atomic::Ordering::AcqRel) {
                return;
            }
            let threshold = self.promotion_age();
            let doomed = self.doomed_unless_marked();
            let mut owners = Vec::new();
            self.region_var.lock().iterate_alive(|block, header| {
                if header.block_type().may_be_remembered()
                    && header.gen_age() >= threshold
                    && doomed.is_none_or(|kind| header.is_marked(kind))
                {
                    owners.push(block);
                }
            });
            self.last_carded.store(std::ptr::null_mut(), std::sync::atomic::Ordering::Relaxed);
            self.remember_newly_old(&owners);
        }

        /// Adaptive promotion lowered the promotion age: owners that were young under the old line may
        /// now be old with young children no barrier recorded. Remember those that refer to something
        /// young. Runs at the end of a major (nothing doomed), before the aging pass.
        pub(in super::super::super) fn remember_lowered_cohort(&self) {
            let t = self.phase_timer("promotion/remember cohort");
            let cohort = self.region_var.lock().owners_past_lowered_line();
            t.count(cohort.len());
            self.remember_newly_old(&cohort);
        }

        /// The remembered set's length (tests / diagnostics).
        #[cfg(test)]
        pub(crate) fn remembered_len_for_test(&self) -> usize {
            self.remembered.lock().len()
        }

        /// Number of large arrays currently tracked by the 512 B card table (tests).
        #[cfg(test)]
        pub(crate) fn array_cards_len_for_test(&self) -> usize {
            self.array_cards.read().len()
        }

        /// Number of dirty cards recorded for `arr` in the card table (tests).
        #[cfg(test)]
        pub(crate) fn dirty_cards_for_test(&self, arr: &ArrRef) -> usize {
            let cards = self.array_cards.read();
            let Some(entry) = cards.get(&arr.var_ref().addr()) else {
                return 0;
            };
            entry
                .words
                .iter()
                .map(|w| w.load(std::sync::atomic::Ordering::Relaxed).count_ones() as usize)
                .sum()
        }
    }
}

mod card_verify {
    //! **fix-missing-write-barriers **: re-derive the generational invariant from scratch,
    //! including exact 512 B card-level verification for carded large arrays.

    use crate::{
        gc::GcMode,
        object::{ArrRef, ObjRef},
    };
    use crate::object::header::BlockType;
    use crate::object::Value;

    impl crate::gc::Heap {
        /// Check the remembered-set and large-array card-table invariant over the whole old
        /// generation. `Err` lists the offending owners (capped), each with the young child it
        /// holds. Always `Ok` outside generational mode.
        pub fn verify_card_invariant(&self) -> Result<(), String> {
            if self.mode() != GcMode::GenerationalMarkSweep {
                return Ok(());
            }
            let threshold = self.promotion_age();
            let doomed = self.doomed_unless_marked();
            let mut bad: Vec<String> = Vec::new();
            let mut unremembered: Vec<Value> = Vec::new();
            let mut carded_arrays: Vec<ArrRef> = Vec::new();
            self.region_var.lock().iterate_alive(|h, header| {
                let bt = header.block_type();
                if bt.may_be_remembered()
                    && header.gen_age() >= threshold
                    && doomed.is_none_or(|k| header.is_marked(k))
                {
                    if !header.is_remembered() {
                        unremembered.push(if bt == BlockType::Object {
                            Value::Object(ObjRef::from_var(h))
                        } else {
                            Value::Array(ArrRef::from_var(h))
                        });
                    } else if bt.is_cardable_array() && header.is_array_carded() {
                        carded_arrays.push(ArrRef::from_var(h));
                    }
                }
            });
            for owner in unremembered {
                if let Some(child) = Self::first_young_child(&owner, threshold) {
                    match owner {
                        Value::Object(o) => {
                            let name = o.borrow().type_desc.name.to_string();
                            bad.push(format!("old object `{name}` holds young {child} but is not remembered"));
                        }
                        Value::Array(a) => {
                            let (et, len) = { let a = a.borrow(); (a.element_type(), a.len()) };
                            bad.push(format!("old array `{et}[{len}]` holds young {child} but is not remembered"));
                        }
                        _ => {}
                    }
                }
            }
            if !carded_arrays.is_empty() {
                let cards_map = self.array_cards.read();
                for arr in carded_arrays {
                    let a = arr.borrow();
                    let Some(cards) = cards_map.get(&arr.var_ref().addr()) else {
                        bad.push(format!(
                            "old carded array `{}[{}]` has ARRAY_CARDED_BIT set without a card table",
                            a.element_type(),
                            a.len(),
                        ));
                        continue;
                    };
                    let mut missing: Option<(usize, String)> = None;
                    a.visit_elem_refs(0, a.len(), |idx, child| {
                        if missing.is_none()
                            && Self::gen_age_of(child) < threshold
                            && !cards.is_elem_dirty(idx)
                        {
                            missing = Some((
                                idx,
                                format!(
                                    "{} (age {})",
                                    crate::object::value_kind_name(child),
                                    Self::gen_age_of(child),
                                ),
                            ));
                        }
                    });
                    if let Some((idx, child)) = missing {
                        bad.push(format!(
                            "old carded array `{}[{}]` holds young {child} at index {idx} (card {}) with clean card bit",
                            a.element_type(),
                            a.len(),
                            idx / cards.elems_per_card,
                        ));
                    }
                }
            }
            if bad.is_empty() {
                return Ok(());
            }
            const SHOWN: usize = 8;
            let more = bad.len().saturating_sub(SHOWN);
            bad.truncate(SHOWN);
            Err(format!(
                "remembered-set invariant broken — a reference store skipped the write barrier \
                 (route it through objops / `write_barrier_*`):\n  {}{}",
                bad.join("\n  "),
                if more > 0 { format!("\n  … and {more} more") } else { String::new() },
            ))
        }

        /// The first young heap child of `owner`, described for the report.
        fn first_young_child(owner: &Value, threshold: u8) -> Option<String> {
            let mut found: Option<String> = None;
            owner.visit_gc_children(None, &mut |child| {
                if found.is_none() && child.is_heap_ref() && Self::gen_age_of(child) < threshold {
                    found = Some(format!(
                        "{} (age {})",
                        crate::object::value_kind_name(child),
                        Self::gen_age_of(child),
                    ));
                }
            });
            found
        }

        /// `Z42_GC_VERIFY_CARDS`: the minor's entry check. A broken invariant is a VM bug about to
        /// become a use-after-free, so it panics right here rather than letting the minor sweep.
        #[inline]
        pub(in super::super::super) fn maybe_verify_cards_before_minor(&self) {
            if !self.config.verify_cards {
                return;
            }
            if let Err(msg) = self.verify_card_invariant() {
                panic!("Z42_GC_VERIFY_CARDS: {msg}");
            }
        }
    }
}
