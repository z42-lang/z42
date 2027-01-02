//! Core service vtable bundle binding `vm_optimizing_engine_offset` for `z42-jit`.

use std::sync::atomic::AtomicIsize;

use z42_abi::component::{ComponentStatus, ServiceLocator, VmHandle};
use z42_abi::types::ThreadHandle;
pub(crate) use z42_rs::engine::native::services::ServiceBundle;
use z42_rs::engine::native::services::load_engine_from_thread;

use super::state::JitRuntime;

/// Process-constant byte offset inside `VmContext` (`ThreadHandle`) of the cached
/// `AtomicPtr<c_void>` pointing to the VM's active [`JitRuntime`].
static VM_OPTIMIZING_ENGINE_OFFSET: AtomicIsize = AtomicIsize::new(-1);

/// Query all 6 domain execution service tables and [`z42_rs::engine::layout::VmLayout`] from Core,
/// binding `vm_optimizing_engine_offset`.
pub(crate) unsafe fn query_jit_services(
    locator: &ServiceLocator,
    vm: VmHandle,
) -> Result<ServiceBundle, ComponentStatus> {
    unsafe {
        ServiceBundle::query_with_slot(locator, vm, &VM_OPTIMIZING_ENGINE_OFFSET, |l| {
            l.vm_optimizing_engine_offset
        })
    }
}

/// Load the VM's active [`JitRuntime`] from the running thread's `ThreadHandle` (`VmContext`)
/// in a single `Acquire` pointer load (no locks, no TLS, no FFI call).
///
/// # Safety
/// `ctx` must be a live Core `VmContext` (`ThreadHandle`) on a VM with `z42-jit` installed.
#[inline(always)]
pub(crate) unsafe fn jit_rt<'a>(ctx: ThreadHandle) -> &'a JitRuntime {
    unsafe { load_engine_from_thread::<JitRuntime>(ctx, &VM_OPTIMIZING_ENGINE_OFFSET) }
}
