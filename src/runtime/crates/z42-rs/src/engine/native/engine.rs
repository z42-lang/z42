//! Engine context abstraction unifying `z42-jit` (`JitRuntime`) and `z42-aot` (`AotRuntime`)
//! across all monomorphized `extern "C"` native runtime helpers.

use z42_abi::types::{FuncHandle, ModuleHandle, ThreadHandle};

use crate::engine::native::frame::FnEntry;
use crate::engine::native::services::ServiceBundle;

/// Per-VM native execution engine state accessed by monomorphized `extern "C"` helpers.
///
/// Implementing this trait lets `z42-jit` and `z42-aot` load their own per-VM state from
/// distinct `VmContext` pointer slots (`vm_optimizing_engine_offset` vs `vm_aot_engine_offset`)
/// so both engines can coexist in the same VM without type confusion or virtual dispatch.
pub trait NativeEngineRuntime: Sync + Sized + 'static {
    /// True when this engine executes precompiled AOT images (so missing callees can
    /// consult Core's active composite tier for JIT fallback before baseline execution).
    const IS_AOT: bool = false;

    /// Load `&Self` from the running mutator thread's `ThreadHandle` (`VmContext`).
    ///
    /// # Safety
    /// `ctx` must be a live Core `VmContext` on a VM where `Self` is installed.
    unsafe fn from_thread<'a>(ctx: ThreadHandle) -> &'a Self;

    /// Core domain execution service tables and [`crate::engine::layout::VmLayout`].
    fn services(&self) -> &ServiceBundle;

    /// Root `ModuleHandle` this engine's `FnId` table is bound to.
    fn module(&self) -> ModuleHandle;

    /// Look up `FuncHandle` by `FnId` in `self.module()`.
    fn fn_of(&self, ctx: ThreadHandle, id: usize) -> Option<FuncHandle>;

    /// Non-compiling fast lookup of an already-installed native `FnEntry` by `FnId`.
    fn peek_fn_by_id(&self, id: usize) -> Option<&FnEntry>;

    /// Resolve a native `FnEntry` immediately (threshold = 0 for JIT; table lookup for AOT).
    fn resolve_fn_by_id(&self, ctx: ThreadHandle, id: usize) -> Option<&FnEntry>;

    /// Resolve a native `FnEntry` subject to tier-up policy (thresholded for JIT; table lookup for AOT).
    fn resolve_fn_by_id_tiered(&self, ctx: ThreadHandle, id: usize) -> Option<&FnEntry>;

    #[inline(always)]
    fn on_call_helper() {}

    #[inline(always)]
    fn on_field_helper() {}

    #[inline(always)]
    fn on_static_helper() {}

    #[inline(always)]
    fn on_type_check_helper() {}

    #[inline(always)]
    fn note_tier2_hotness(&self, _ctx: ThreadHandle, _id: usize, _weight: u32) {}

    /// Optional safepoint top-frame hotness probe for background Tier-2 recompilation.
    ///
    /// # Safety
    /// `ctx` must be a live Core `VmContext` on a VM where `Self` is installed.
    #[inline(always)]
    unsafe fn sample_tier2_at_safepoint(&self, _ctx: ThreadHandle) {}

    /// Enter a Tier 0 baseline-JIT execution scope (used for quiescent-point slab reclamation).
    #[inline(always)]
    fn enter_tier0_exec(&self) {}

    /// Exit a Tier 0 baseline-JIT execution scope and reclaim retired slabs when quiescent.
    #[inline(always)]
    fn exit_tier0_exec(&self) {}
}
