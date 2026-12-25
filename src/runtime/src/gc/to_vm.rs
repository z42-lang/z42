//! Services supplied by the VM. GC knows roots and pause lifetimes, not VM state.

use crate::gc::walk::RootKind;
use crate::object::{ScriptObject, Value};

/// Root access is only valid while all owners are suspended, or on a standalone heap.
/// Visitors borrow roots for the call and must not mutate roots or re-enter the heap.
pub(crate) trait GcRoots {
    /// # Safety
    /// Every mutator that owns these roots must be suspended throughout the visit.
    unsafe fn visit_roots(&self, visit: &mut dyn FnMut(&Value));

    /// Visit roots whose categories are supplied by the VM. Standalone
    /// scanners without categories contribute only to marking.
    ///
    /// # Safety
    /// Every mutator that owns these roots must be suspended throughout the visit.
    unsafe fn visit_categorized_roots(&self, _visit: &mut dyn FnMut(&Value, RootKind)) {}
}

impl<F: Fn(&mut dyn FnMut(&Value))> GcRoots for F {
    unsafe fn visit_roots(&self, visit: &mut dyn FnMut(&Value)) {
        self(visit);
    }
}

pub(crate) type ExternalRootScanner = Box<dyn GcRoots + Send + Sync>;

/// Dropping the token resumes mutators. The token cannot outlive its VM adapter.
pub(crate) trait GcPause {}

/// The collecting mutator supplies the pause service for this collection only.
/// # Safety
/// A successful pause suspends all other mutators until the token is dropped.
pub(crate) unsafe trait GcToVm: GcRoots {
    /// None means another collector owns the pause; no collection may run.
    fn suspend_all(&self) -> Option<Box<dyn GcPause + '_>>;

    /// Number of registered mutator threads sharing this heap.
    fn mutator_count(&self) -> usize {
        1
    }
}

/// VM-owned association snapshot, retained across incremental sweep slices.
pub(crate) trait ContextReclaimSnapshot: Send {
    fn is_empty(&self) -> bool;
    fn observe_live_object(&mut self, object: &ScriptObject);
    /// Conditional roots become strong only when their owner is reachable.
    fn has_conditional_roots(&self) -> bool { false }
    fn activate_roots(&mut self, _object: &ScriptObject, _queue: &mut Vec<Value>) {}
    fn discard_inactive_roots(&mut self) {}
    /// Descriptor addresses owned by contexts eligible for this sweep.
    fn visit_descriptors(&self, _visit: &mut dyn FnMut(usize)) {}
    /// Called only after sweep finishes, while the world is still suspended.
    fn reclaim(self: Box<Self>);
}

pub(crate) trait ContextReclaim: Send + Sync {
    fn is_unloading(&self) -> bool;
    /// Minor collections keep all slots. Major collections start with active owners.
    fn visit_static_roots(&self, _minor: bool, _visit: &mut dyn FnMut(&Value)) {}
    fn snapshot(&self, marked: &dyn Fn(&Value) -> bool) -> Box<dyn ContextReclaimSnapshot>;
}

pub(crate) type ContextReclaimHook = Box<dyn ContextReclaim>;

thread_local! {
    /// Allocation permission follows the VM native-park protocol on this thread.
    static ALLOCATION_SUSPENSION_DEPTH: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

#[inline]
pub(crate) fn suspend_allocations() {
    suspend_allocations_by(1);
}

#[inline]
pub(crate) fn resume_allocations() {
    resume_allocations_by(1);
}

#[inline]
pub(crate) fn suspend_allocations_by(delta: u32) {
    ALLOCATION_SUSPENSION_DEPTH.with(|d| d.set(d.get().saturating_add(delta)));
}

#[inline]
pub(crate) fn resume_allocations_by(delta: u32) {
    ALLOCATION_SUSPENSION_DEPTH.with(|d| d.set(d.get().saturating_sub(delta)));
}

#[cfg(debug_assertions)]
pub(crate) fn allocation_suspension_depth() -> u32 {
    ALLOCATION_SUSPENSION_DEPTH.with(|d| d.get())
}

/// A stopped mutator cannot publish new roots; reject allocation in debug builds.
#[inline]
pub(crate) fn debug_assert_not_native_parked() {
    #[cfg(debug_assertions)]
    ALLOCATION_SUSPENSION_DEPTH.with(|d| {
        assert!(
            d.get() == 0,
            "GC allocation inside a NativeParkGuard region: a parked thread's new objects are \
             not GC roots, so a concurrent collection frees them. End the park (drop the \
             guard) before allocating — see threads/safepoint.rs"
        );
    });
}

#[cfg(test)]
#[path = "to_vm_tests.rs"]
mod to_vm_tests;
