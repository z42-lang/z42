//! **refactor **: the generational write barrier, split out of
//! `generational.rs` (which had reached the 886-line limit).
//!
//! The barrier's whole job is the **remembered-set invariant**: every old→young reference the
//! mutator creates must leave its owner — an object or an array (object model R6 / R9) — in the
//! remembered set, because the minor mark phase re-roots from it and from nothing else that
//! reaches into the old generation. A young *owner* needs no record — it is found by scanning
//! the young generation — which is exactly the asymmetry that makes changing the definition of
//! "old" a delicate operation (see `Heap::apply_promotion_age`).

use crate::object::Value;

impl crate::gc::Heap {
    /// **add-generational-gc P1 **: cross-gen detection for the write-barrier
    /// override. Remembers the owner when it is old (`gen_age >= promotion age`) AND `new` is
    /// young. Same routine for field and array-element barriers; non-heap / stack owners → no-op.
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
        // The region has no card table: an old owner joins the remembered set (one header
        // `fetch_or`, and a push only the first time; no region lock on this path). See
        // `remembered.rs`. Owners are what [`Self::owner_block`] accepts, the objects and
        // arrays side tables key on; a boxed struct is an object too (reflection `SetValue`
        // writes a ref leaf into its blob).
        let Some(owner_block) = Self::owner_block(owner) else { return };
        if owner_block.gen_age() < self.promotion_age() {
            return;
        }
        self.remember_block(owner_block);
    }

    #[allow(unused_variables)]
    pub fn write_barrier_field(&self, owner: &Value, slot: usize, new: &Value) {
        #[cfg(all(test, z42_test_facade))]
        self.fire_barrier_field(owner, slot, new);

        match self.mode() {
            crate::gc::GcMode::StwMarkSweep => {} // no-op (one generation → no cross-gen edge)
            crate::gc::GcMode::GenerationalMarkSweep => {
                debug_assert!(
                    new.is_heap_ref(),
                    "write_barrier_field caller must filter primitives via Value::is_heap_ref"
                );
                // **add-generational-gc P1 **: cross-gen detection. If the owner is old
                // AND `new` is young, the owner is remembered so the upcoming minor re-roots from
                // it (the young target would otherwise be missed).
                self.maybe_remember_owner(owner, new);
            }
        }
    }

    #[allow(unused_variables)]
    pub fn write_barrier_array_elem(&self, arr: &Value, idx: usize, new: &Value) {
        #[cfg(all(test, z42_test_facade))]
        self.fire_barrier_array_elem(arr, idx, new);

        match self.mode() {
            crate::gc::GcMode::StwMarkSweep => {}
            crate::gc::GcMode::GenerationalMarkSweep => {
                debug_assert!(
                    new.is_heap_ref(),
                    "write_barrier_array_elem caller must filter primitives via Value::is_heap_ref"
                );
                // add-generational-gc P1: same cross-gen check.
                self.maybe_remember_owner(arr, new);
            }
        }
    }
}

mod remembered {
    //! Object model R6 / R9: the **remembered set** — how the minor finds the old generation's
    //! references into the young one.
    //!
    //! The invariant: *every old owner that holds a young reference must be re-rooted by the next
    //! minor*. Every managed value is a block of the variable-length region, which has no card table,
    //! so each owner — an object or an array — answers for itself:
    //!
    //! - an old owner that receives a young reference (write barrier, `barrier.rs`) or becomes old
    //!   while holding one (promotion: minor sweep, major aging) gets `REMEMBERED_BIT` set on its
    //!   block — an atomic or, so it is pushed onto [`Heap::remembered`] exactly once;
    //! - a minor traces every remembered owner through ([`Heap::seed_from_remembered`]), queues
    //!   its young children, and **drops it from the set (clearing the bit) once it reaches nothing
    //!   young**;
    //! - an owner that dies while remembered is dropped when its block is tombstoned
    //!   (`process_flagged_dead` → [`Heap::forget_remembered`]), before its chunk can be
    //!   reclaimed, so the set never holds an address that is no longer a block header.
    //!
    //! The granularity is the owner: a remembered array is traced whole by each minor while it keeps
    //! a young element (the card table it replaced also traced every array of a dirty card whole).
    //!
    //! The mutator path takes no region lock: a relaxed age load, one `fetch_or` on the block
    //! header, and — only when the bit was clear — a push under the set's own mutex.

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
        /// would have made it. Only owners crossing the line are examined, once each.
        pub(in super::super::super) fn remember_newly_old(&self, owners: &[VarGcRef]) {
            for &b in owners {
                if self.refers_to_young(&Self::owner_value(b)) {
                    self.remember_block(b);
                }
            }
        }

        /// Minor roots from the remembered set: trace every remembered owner through, queue its young
        /// children, and keep it only while it still has some. Returns how many owners were looked at
        /// (`phase_timer` note).
        ///
        /// Skipped and dropped: an owner that died since it was remembered (a tombstoned block not yet
        /// drained — its header is intact until the chunk is reclaimed, so `is_live` is a sound test),
        /// and a doomed one while an incremental major sweeps (garbage the cursor has not reached; its
        /// children may be gone).
        pub(in super::super::super) fn seed_from_remembered(&self, queue: &mut Vec<Value>, threshold: u8) -> usize {
            let mut set = std::mem::take(&mut *self.remembered.lock());
            let seen = set.len();
            let doomed = self.doomed_unless_marked();
            set.retain(|&b| {
                if !b.is_live() {
                    return false;
                }
                if doomed.is_some_and(|k| !b.is_marked(k)) {
                    b.clear_remembered();
                    return false;
                }
                if Self::seed_old_owner(Self::owner_value(b), queue, threshold) {
                    true
                } else {
                    b.clear_remembered();
                    false
                }
            });
            // Size against the incoming workload: even if most edges vanish, the next
            // batch of writes can refill the same buffer. Release a spike only if it
            // stayed below a quarter full until this scan, keeping room for growth.
            if seen < set.capacity() / 4 {
                set.shrink_to(2 * seen);
            }
            // Nothing can have been pushed meanwhile (the world is stopped), but merge anyway.
            let mut cur = self.remembered.lock();
            set.append(&mut cur);
            *cur = set;
            seen
        }

        /// Drop the owners at the given block addresses (they just died) from the set.
        pub(in super::super::super) fn forget_remembered(&self, dead: &[usize]) {
            if dead.is_empty() {
                return;
            }
            let mut set = self.remembered.lock();
            #[cfg(all(test, z42_test_facade))]
            let sample = super::super::tests::remembered::begin(dead.len(), set.len());
            if set.is_empty() {
                return;
            }
            // A small sweep slice fits in a single short scan per owner. Bound the
            // linear search so large batches still take O(dead + remembered) on average.
            let linear = dead.len() <= 8;
            #[cfg(all(test, z42_test_facade))]
            let linear = linear && !sample.as_ref().is_some_and(|s| s.hash_only);
            if linear {
                set.retain(|b| !dead.contains(&b.addr()));
                #[cfg(all(test, z42_test_facade))]
                if let Some(sample) = sample { sample.finish(set.len(), 0); }
                return;
            }
            let dead: std::collections::HashSet<usize> = dead.iter().copied().collect();
            set.retain(|b| !dead.contains(&b.addr()));
            #[cfg(all(test, z42_test_facade))]
            if let Some(sample) = sample {
                let capacity = dead.capacity();
                drop(dead);
                sample.finish(set.len(), capacity);
            }
        }

        /// Adaptive promotion lowered the promotion age: owners that were young under the old line may
        /// now be old with young children no barrier recorded. Remember those that refer to something
        /// young. Runs at the end of a major (nothing doomed), before the aging pass.
        ///
        /// Only the **cohort** the new line reclassified needs looking at — owners with an age in
        /// `[new line, old line)`, which are exactly the young-set owners now at or past the line
        /// (`VarRegion::owners_past_lowered_line`). An owner already old under the old line cannot
        /// gain an unrecorded old→young edge from a lower line: a child young under the new line was
        /// young under the old one too, so the barrier (owner already old) or promotion (owner
        /// crossing the old line) remembered the owner, and the remembered set only lets an owner go
        /// once it reaches nothing young. Walking every block instead was a whole-heap pass in the
        /// pause that closes the major — 21.6–23.0 ms of a 25.5–26.9 ms slice on `13_gc_large_heap`
        /// (400 000 live objects), the benchmark's maximum pause.
        pub(in super::super::super) fn remember_lowered_cohort(&self) {
            let t = self.phase_timer("promotion/remember cohort");
            let cohort = self.region_var.lock().owners_past_lowered_line();
            t.count(cohort.len());
            self.remember_newly_old(&cohort);
        }

        /// The remembered set's length (tests / diagnostics).
        #[cfg(all(test, z42_test_facade))]
        pub(crate) fn remembered_len_for_test(&self) -> usize {
            self.remembered.lock().len()
        }
    }
}

mod card_verify {
    //! **fix-missing-write-barriers **: re-derive the generational invariant from scratch.
    //!
    //! The invariant — **every old object or array that holds a young reference is in the remembered
    //! set** (object model R6 / R9) — is what lets a minor root itself from the remembered set and
    //! nothing else in the old generation (see `barrier.rs`). It has exactly two producers: the write
    //! barrier on an old→young store and `remember_newly_old` on promotion. A store that skips the
    //! barrier breaks it silently: nothing fails at the store, the young referent is swept at a later
    //! minor, and the symptom is a use-after-free collections away from the cause.
    //!
    //! This check makes the break loud at the first minor after the store, naming the owner. It walks
    //! every alive old object and array, so it costs O(old heap) — opt-in only:
    //! `Z42_GC_VERIFY_CARDS=1` runs it before every minor; tests call it directly.
    //!
    //! The rest of the region (strings, closures, PRIM arrays) needs neither: strings and PRIM arrays
    //! are leaves, and a closure's reference (`env`) is fixed at construction, so neither can *gain* a
    //! young child after it is old.

    use crate::{
        gc::GcMode,
        object::{ArrRef, ObjRef},
    };
    use crate::object::header::BlockType;
    use crate::object::Value;

    impl crate::gc::Heap {
        /// Check the remembered-set invariant over the whole old generation. `Err` lists the
        /// offending owners (capped), each with the young child it holds. Always `Ok` outside
        /// generational mode.
        ///
        /// Skips the blocks a minor itself skips: doomed ones while an incremental major sweeps
        /// (unmarked = garbage the cursor has not reached; their children may be reclaimed already —
        /// reading them would follow dangling edges, see `doomed_unless_marked`).
        pub fn verify_card_invariant(&self) -> Result<(), String> {
            if self.mode() != GcMode::GenerationalMarkSweep {
                return Ok(());
            }
            let threshold = self.promotion_age();
            let doomed = self.doomed_unless_marked();
            let mut bad: Vec<String> = Vec::new();
            let mut owners: Vec<Value> = Vec::new();
            self.region_var.lock().iterate_alive(|h, header| {
                let bt = header.block_type();
                if bt.may_be_remembered()
                    && header.gen_age() >= threshold
                    && !header.is_remembered()
                    && doomed.is_none_or(|k| header.is_marked(k))
                {
                    owners.push(if bt == BlockType::Object {
                        Value::Object(ObjRef::from_var(h))
                    } else {
                        Value::Array(ArrRef::from_var(h))
                    });
                }
            });
            for owner in owners {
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
