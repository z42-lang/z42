//! Shared mutator coordination state for one VM.
use parking_lot::{Condvar, Mutex};
use std::pin::Pin;
use std::sync::{Arc, atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering}};
use crate::vm::VmContext;
use super::safepoint::GcPhase;

pub struct ThreadState {
    pub(super) safepoint_throttle: u32,
    /// Fatal VM errors propagate to all contexts sharing this core.
    /// Unwinding bypasses z42 handlers and cannot become a catchable z42 exception.
    fatal: AtomicBool,
    /// All contexts sharing this VM publish and consume the same first failure.
    fatal_report: Mutex<Option<String>>,
    /// Registered contexts remain alive while a visitor holds this lock.
    vm_contexts: Mutex<Vec<VmContextPtr>>,
    /// Registration and collector transitions follow the same phase-lock protocol.
    pub(super) gc_phase: Mutex<GcPhase>,
    /// Lock-free mirror of `gc_phase` (`GcPhase as u8`), updated under `gc_phase` lock.
    pub(super) gc_phase_fast: AtomicU8,
    pub(super) gc_phase_cv: Condvar,
    /// Parked mutators, excluding the active collector.
    pub(super) parked_count: AtomicUsize,
    /// CAS winner is the only collector until the pause guard releases the claim.
    pub(super) collector_active: AtomicBool,
    /// Heap pressure publishes a sticky request; only a successful collector clears it.
    pub(super) needs_auto_collect: Arc<AtomicBool>,
    /// Observation work run on the mutator's own thread at the end of the safepoint slow
    /// path, with no lock of this module held.
    pub(super) slow_path_poll: fn(&VmContext),
}

impl ThreadState {
    #[inline]
    pub(super) fn set_gc_phase_locked(&self, guard: &mut GcPhase, next: GcPhase) {
        *guard = next;
        self.gc_phase_fast.store(next as u8, Ordering::Release);
    }

    #[inline]
    pub(super) fn gc_phase_is_idle_fast(&self) -> bool {
        self.gc_phase_fast.load(Ordering::Acquire) == GcPhase::Idle as u8
    }

    /// Publish the flag under the report lock so readers wait for the first trace.
    /// Taking the report never reopens this VM for execution.
    pub(crate) fn record_fatal(&self, report: impl FnOnce() -> String) {
        let mut slot = self.fatal_report.lock();
        if !self.fatal.swap(true, std::sync::atomic::Ordering::SeqCst) {
            *slot = Some(report());
        }
    }

    #[inline]
    pub(crate) fn is_fatal(&self) -> bool {
        self.fatal.load(std::sync::atomic::Ordering::Relaxed)
    }

    pub(crate) fn fatal_report(&self) -> Option<String> {
        self.fatal_report.lock().clone()
    }

    pub(crate) fn take_fatal_report(&self) -> Option<String> {
        self.fatal_report.lock().take()
    }

    pub(crate) fn new(safepoint_throttle: u32, slow_path_poll: fn(&VmContext)) -> Self {
        assert!(safepoint_throttle > 0, "safepoint throttle must be positive");
        Self {
            safepoint_throttle,
            fatal: AtomicBool::new(false),
            fatal_report: Mutex::new(None),
            vm_contexts: Mutex::new(Vec::new()),
            gc_phase: Mutex::new(GcPhase::Idle),
            gc_phase_fast: AtomicU8::new(GcPhase::Idle as u8),
            gc_phase_cv: Condvar::new(),
            parked_count: AtomicUsize::new(0),
            collector_active: AtomicBool::new(false),
            needs_auto_collect: Arc::new(AtomicBool::new(false)),
            slow_path_poll,
        }
    }

    pub(crate) fn new_local_state(&self) -> ThreadLocalState {
        ThreadLocalState::new(self.safepoint_throttle)
    }

    #[cfg(test)]
    pub(crate) fn parked_mutator_count(&self) -> usize {
        self.parked_count.load(std::sync::atomic::Ordering::Acquire)
    }

    #[cfg(test)]
    pub(crate) fn collector_is_active(&self) -> bool {
        self.collector_active.load(std::sync::atomic::Ordering::Acquire)
    }

    #[cfg(any(test, feature = "jit-test-support"))]
    pub(crate) fn request_auto_collect_for_test(&self) {
        self.needs_auto_collect.store(true, std::sync::atomic::Ordering::Release);
    }
}

/// Mutator-local pause/allocation state, shared with the collector only while parked.
pub struct ThreadLocalState {
    pub(super) parked_tlab: crate::gc::tlab::ParkedTlabSlot,
    pub(super) safepoint_skip: std::sync::atomic::AtomicU32,
    pub(super) park_depth: std::sync::atomic::AtomicU32,
    #[cfg(feature = "debugger-hooks")]
    debug_id: u64,
}

pub(crate) const SAFEPOINT_SKIP_OFFSET: usize =
    std::mem::offset_of!(ThreadLocalState, safepoint_skip);

impl ThreadLocalState {
    #[cfg(feature = "debugger-hooks")]
    pub(crate) fn debug_id(&self) -> u64 { self.debug_id }

    fn new(safepoint_throttle: u32) -> Self {
        #[cfg(feature = "debugger-hooks")]
        static NEXT_DEBUG_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        Self {
            parked_tlab: Default::default(),
            safepoint_skip: std::sync::atomic::AtomicU32::new(safepoint_throttle),
            park_depth: std::sync::atomic::AtomicU32::new(0),
            #[cfg(feature = "debugger-hooks")]
            debug_id: NEXT_DEBUG_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
        }
    }

    #[cfg(any(test, feature = "jit-test-support"))]
    pub(crate) fn safepoint_counter_for_test(&self) -> u32 {
        self.safepoint_skip.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Force the next safepoint check through its slow path.
    pub fn force_safepoint(&self) {
        self.safepoint_skip.store(1, std::sync::atomic::Ordering::Relaxed);
    }
}

/// Address of a pinned context, valid under the registry lock until removal.
struct VmContextPtr(*const VmContext);

// SAFETY: registration requires a pinned, live context. Deregistration takes
// the registry lock before removing the entry or freeing its storage.
unsafe impl Send for VmContextPtr {}
unsafe impl Sync for VmContextPtr {}

fn registered_contexts(contexts: &[VmContextPtr]) -> impl Iterator<Item = &VmContext> {
    // SAFETY: callers borrow this slice from the locked registry. Each context
    // stays live for the borrow. Access to mutator-local state still follows
    // its own synchronization or park protocol.
    contexts.iter().map(|entry| unsafe { &*entry.0 })
}

impl ThreadState {
    /// Join under phase -> registry lock order. A new mutator cannot enter
    /// during an active scan, and joins the park count in Requested.
    ///
    /// # Safety
    /// The context belongs to this Core, is registered exactly once, and stays
    /// pinned and live until its Drop removes the entry.
    pub(super) unsafe fn register_context(&self, context: Pin<&VmContext>) {
        let mut phase = self.gc_phase.lock();
        while matches!(*phase, GcPhase::Marking) { self.gc_phase_cv.wait(&mut phase); }
        let count = {
            let mut ctxs = self.vm_contexts.lock();
            ctxs.push(VmContextPtr(std::ptr::from_ref(context.get_ref())));
            ctxs.len()
        };
        if count > 1 {
            context.heap().note_multi_mutator();
        }
    }

    /// `retain` runs under the registry lock, so a concurrent walk sees the departing
    /// context's state exactly once: either in the registry or already retained.
    pub(super) fn deregister_context(
        &self,
        context: &VmContext,
        retain: impl FnOnce(&VmContext),
    ) {
        {
            let mut registry = self.vm_contexts.lock();
            retain(context);
            registry.retain(|p| !std::ptr::eq(p.0, context));
        }
        // Avoid missed wakeups when removal lowers the required parked count.
        let _phase = self.gc_phase.lock();
        self.gc_phase_cv.notify_all();
    }

    pub(crate) fn registered_context_count(&self) -> usize {
        self.vm_contexts.lock().len()
    }

    /// Borrow each live context under the registry lock. The visitor must not
    /// reenter the registry. Mutator-local reads still require an owner or pause.
    pub(crate) fn visit_contexts(&self, visit: impl FnMut(&VmContext)) {
        let registry = self.vm_contexts.lock();
        registered_contexts(&registry).for_each(visit);
    }

    /// The nonblocking walk used by the crash reporter. Returns the number of
    /// contexts visited, or None when the lock is held.
    pub(crate) fn try_visit_contexts(
        &self, mut visit: impl FnMut(usize, &VmContext),
    ) -> Option<usize> {
        let registry = self.vm_contexts.try_lock()?;
        for (index, context) in registered_contexts(&registry).enumerate() {
            visit(index, context);
        }
        Some(registry.len())
    }
}

#[cfg(test)]
#[path = "state_tests.rs"]
mod tests;
