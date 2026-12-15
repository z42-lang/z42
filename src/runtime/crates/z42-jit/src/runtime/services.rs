//! Core service vtable bundle fetched once in `create_vm` via [`ServiceLocator`].

use core::ffi::c_void;
use std::sync::atomic::{AtomicIsize, AtomicPtr, Ordering};

use z42_abi::component::{
    ComponentInterface, ComponentStatus, InterfaceRef, ServiceLocator, VmHandle,
};
use z42_abi::layout::{VmLayout, VM_LAYOUT_VERSION};
use z42_abi::services::{
    ArrayService, CodegenService, DispatchService, FrameService, ObjectService, StructService,
};
use z42_abi::types::ThreadHandle;

use super::state::JitRuntime;

/// Process-constant byte offset inside `VmContext` (`ThreadHandle`) of the cached
/// `AtomicPtr<c_void>` pointing to the VM's active [`JitRuntime`].
static VM_OPTIMIZING_ENGINE_OFFSET: AtomicIsize = AtomicIsize::new(-1);

/// Snapshot of Core's 6 stateless `'static` domain service vtables plus [`VmLayout`],
/// copied by value into each [`JitRuntime`] so engine instances do not borrow
/// the component's `InstanceHandle` after `create_engine` returns.
#[derive(Clone, Copy)]
pub(crate) struct ServiceBundle {
    pub frame: FrameService,
    pub object: ObjectService,
    pub array: ArrayService,
    pub structs: StructService,
    pub dispatch: DispatchService,
    pub layout: VmLayout,
}

unsafe impl Send for ServiceBundle {}
unsafe impl Sync for ServiceBundle {}

unsafe fn fetch_service<T: ComponentInterface>(
    locator: &ServiceLocator,
    vm: VmHandle,
) -> Result<T, ComponentStatus> {
    let mut iref = InterfaceRef::NONE;
    let st = unsafe { (locator.get_service)(vm, T::ID, T::VERSION, &mut iref) };
    if st != ComponentStatus::OK || iref.api.is_null() {
        return Err(if st == ComponentStatus::OK {
            ComponentStatus::UNAVAILABLE
        } else {
            st
        });
    }
    let hdr = unsafe { *iref.api };
    if hdr.version != T::VERSION || hdr.size as usize != core::mem::size_of::<T>() {
        return Err(ComponentStatus::UNAVAILABLE);
    }
    Ok(unsafe { *iref.api.cast::<T>() })
}

impl ServiceBundle {
    /// Query all 6 domain execution service tables and [`VmLayout`] from Core.
    pub(crate) unsafe fn query_from(
        locator: &ServiceLocator,
        vm: VmHandle,
    ) -> Result<Self, ComponentStatus> {
        let codegen = unsafe { fetch_service::<CodegenService>(locator, vm)? };
        let frame = unsafe { fetch_service::<FrameService>(locator, vm)? };
        let object = unsafe { fetch_service::<ObjectService>(locator, vm)? };
        let array = unsafe { fetch_service::<ArrayService>(locator, vm)? };
        let structs = unsafe { fetch_service::<StructService>(locator, vm)? };
        let dispatch = unsafe { fetch_service::<DispatchService>(locator, vm)? };
        let layout_ptr = unsafe { (codegen.vm_layout)() };
        if layout_ptr.is_null() {
            return Err(ComponentStatus::UNAVAILABLE);
        }
        // Read only the ABI prefix until the provider confirms the full layout.
        if unsafe { (*layout_ptr).abi_version } != VM_LAYOUT_VERSION
            || unsafe { (*layout_ptr).struct_size } as usize != core::mem::size_of::<VmLayout>()
        {
            return Err(ComponentStatus::UNAVAILABLE);
        }
        let layout = unsafe { *layout_ptr };
        VM_OPTIMIZING_ENGINE_OFFSET.store(layout.vm_optimizing_engine_offset as isize, Ordering::Release);
        Ok(Self {
            frame,
            object,
            array,
            structs,
            dispatch,
            layout,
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
    let off = VM_OPTIMIZING_ENGINE_OFFSET.load(Ordering::Relaxed);
    debug_assert!(off >= 0, "VM_OPTIMIZING_ENGINE_OFFSET not initialized");
    let slot = unsafe { ctx.cast::<u8>().offset(off).cast::<AtomicPtr<c_void>>() };
    let ptr = unsafe { (*slot).load(Ordering::Acquire) };
    debug_assert!(!ptr.is_null(), "JIT helper called on VM without JitRuntime installed");
    unsafe { &*ptr.cast::<JitRuntime>() }
}
