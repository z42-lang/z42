//! Connect mutator lifetime, heap pressure and GC pause services.
use std::sync::Arc;

use super::safepoint::{poke_safepoints, request_gc_pause, GcPauseGuard};
use crate::gc::to_vm::{GcPause, GcToVm};
use crate::vm::{VmContext, VmCore};

/// Defer heap pressure to a mutator poll using a weak Core reference.
pub(crate) fn wire_gc_pressure(core: &Arc<VmCore>) {
    let weak = Arc::downgrade(core);
    core.heap().defer_auto_collect_until_safepoint(
        Arc::clone(&core.threads().needs_auto_collect),
        Arc::new(move || {
            if let Some(core) = weak.upgrade() {
                poke_safepoints(&core);
            }
        }),
    );
}

/// Register a pinned context with its Core and arm its mutator TLAB + SATB state.
///
/// # Safety
/// `ctx` must belong to `ctx.core()` and remain pinned until [`detach_context`] runs.
pub(crate) unsafe fn attach_context(ctx: std::pin::Pin<&VmContext>) {
    unsafe { ctx.core().threads().register_context(ctx) };
    crate::gc::tlab::arm();
    crate::gc::satb::bind_thread(ctx.heap().heap_epoch());
}

/// Retire a leaving context's mutator resources and deregister it from its Core.
pub(crate) fn detach_context(ctx: &VmContext, on_leave: impl FnOnce(&VmContext)) {
    // Return borrowed allocations and the SATB buffer before unbinding and deregistering.
    ctx.heap().retire_thread_tlab();
    ctx.heap().retire_parked_tlab(&ctx.threads().parked_tlab);
    crate::gc::tlab::disarm();
    crate::gc::satb::unbind_thread(ctx.heap().heap_epoch());
    ctx.core().threads().deregister_context(ctx, on_leave);
}

impl GcPause for GcPauseGuard<'_> {}
// SAFETY: the existing pause guard coordinates every registered mutator.
unsafe impl GcToVm for VmContext {
    fn suspend_all(&self) -> Option<Box<dyn GcPause + '_>> {
        request_gc_pause(self).map(|guard| Box::new(guard) as Box<dyn GcPause + '_>)
    }

    fn mutator_count(&self) -> usize {
        self.core().threads().registered_context_count()
    }
}

impl VmContext {
    /// Run one coordinated GC cycle using this context's pause/root adapter (benches).
    #[doc(hidden)]
    pub fn collect_gc(&self) {
        self.heap().collect_cycles_with_vm(self);
    }
}
