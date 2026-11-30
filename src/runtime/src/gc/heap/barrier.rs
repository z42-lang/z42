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
