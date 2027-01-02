//! [`NativeEngineRuntime`] implementation for [`JitRuntime`].

use z42_abi::types::{FuncHandle, ModuleHandle, ThreadHandle};
use z42_rs::engine::native::engine::NativeEngineRuntime;
use z42_rs::engine::native::frame::FnEntry;
use z42_rs::engine::native::services::ServiceBundle;

use super::state::JitRuntime;

impl NativeEngineRuntime for JitRuntime {
    #[inline(always)]
    unsafe fn from_thread<'a>(ctx: ThreadHandle) -> &'a Self {
        unsafe { super::services::jit_rt(ctx) }
    }

    #[inline(always)]
    fn services(&self) -> &ServiceBundle {
        &self.services
    }

    #[inline(always)]
    fn module(&self) -> ModuleHandle {
        self.module
    }

    #[inline]
    fn fn_of(&self, ctx: ThreadHandle, id: usize) -> Option<FuncHandle> {
        JitRuntime::fn_of(self, ctx, id)
    }

    #[inline]
    fn peek_fn_by_id(&self, id: usize) -> Option<&FnEntry> {
        JitRuntime::peek_fn_by_id(self, id)
    }

    #[inline]
    fn resolve_fn_by_id(&self, ctx: ThreadHandle, id: usize) -> Option<&FnEntry> {
        JitRuntime::resolve_fn_by_id(self, ctx, id)
    }

    #[inline]
    fn resolve_fn_by_id_tiered(&self, ctx: ThreadHandle, id: usize) -> Option<&FnEntry> {
        JitRuntime::resolve_fn_by_id_tiered(self, ctx, id)
    }

    #[inline(always)]
    fn on_call_helper() {
        #[cfg(feature = "test-hooks")]
        crate::test_hooks::bump_call_helper();
    }

    #[inline(always)]
    fn on_field_helper() {
        #[cfg(feature = "test-hooks")]
        crate::test_hooks::bump_field_helper();
    }

    #[inline(always)]
    fn on_static_helper() {
        #[cfg(feature = "test-hooks")]
        crate::test_hooks::bump_static_helper();
    }

    #[inline(always)]
    fn on_type_check_helper() {
        #[cfg(feature = "test-hooks")]
        crate::test_hooks::bump_type_check_helper();
    }

    #[inline]
    fn note_tier2_hotness(&self, ctx: ThreadHandle, id: usize, weight: u32) {
        JitRuntime::note_tier2_hotness(self, ctx, id, weight);
    }

    #[inline]
    unsafe fn sample_tier2_at_safepoint(&self, ctx: ThreadHandle) {
        unsafe { JitRuntime::sample_tier2_at_safepoint(self, ctx) };
    }

    #[inline(always)]
    fn enter_tier0_exec(&self) {
        self.tier0_pool.enter_exec_raw();
    }

    #[inline(always)]
    fn exit_tier0_exec(&self) {
        self.tier0_pool.exit_exec_raw();
    }
}
