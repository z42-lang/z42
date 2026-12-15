//! Core service vtable bundle fetched once in `create_vm` via [`ServiceLocator`].

use core::ffi::c_void;
use std::sync::atomic::{AtomicIsize, AtomicPtr, Ordering};

use z42_abi::component::{
    ComponentInterface, ComponentStatus, InterfaceRef, ServiceLocator, VmHandle,
};
use z42_abi::layout::{
    VmLayout, NATIVE_FRAME_HAS_RET_OFFSET, NATIVE_FRAME_REGS_PTR_OFFSET, NATIVE_FRAME_RET_OFFSET,
    VM_LAYOUT_VERSION,
};
use z42_abi::services::{
    ArrayService, CodegenService, DispatchService, FrameService, ObjectService, StructService,
};
use z42_abi::types::{AbiValue, ThreadHandle};

use super::state::JitRuntime;

/// Process-constant byte offset inside `VmContext` (`ThreadHandle`) of the cached
/// `AtomicPtr<c_void>` pointing to the VM's active [`JitRuntime`].
static VM_OPTIMIZING_ENGINE_OFFSET: AtomicIsize = AtomicIsize::new(-1);

fn bind_layout(slot: &AtomicIsize, layout: &VmLayout) -> Result<(), ComponentStatus> {
    let offset = layout.vm_optimizing_engine_offset as isize;
    if offset < 0
        || offset as usize % core::mem::align_of::<AtomicPtr<c_void>>() != 0
        || layout.jit_frame_regs_ptr_offset != NATIVE_FRAME_REGS_PTR_OFFSET as i32
        || layout.jit_frame_ret_offset != NATIVE_FRAME_RET_OFFSET as i32
        || layout.jit_frame_has_ret_offset != NATIVE_FRAME_HAS_RET_OFFSET as i32
        || layout.value_stride != core::mem::size_of::<AbiValue>() as i64
        || layout.value_tag_offset != core::mem::offset_of!(AbiValue, tag) as i32
        || layout.value_payload_offset != core::mem::offset_of!(AbiValue, payload) as i32
    {
        return Err(ComponentStatus::UNAVAILABLE);
    }
    // All live engines use this process-wide offset. A later VM cannot replace it.
    match slot.compare_exchange(-1, offset, Ordering::Release, Ordering::Relaxed) {
        Ok(_) => Ok(()),
        Err(bound) if bound == offset => Ok(()),
        Err(_) => Err(ComponentStatus::UNAVAILABLE),
    }
}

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
        bind_layout(&VM_OPTIMIZING_ENGINE_OFFSET, &layout)?;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_rejection_does_not_poison_other_engines() {
        // Integer and raw pointer fields only. No lookup table is dereferenced here.
        let mut layout: VmLayout = unsafe { core::mem::zeroed() };
        layout.jit_frame_ret_offset = z42_abi::layout::NATIVE_FRAME_RET_OFFSET as i32;
        layout.jit_frame_has_ret_offset = z42_abi::layout::NATIVE_FRAME_HAS_RET_OFFSET as i32;
        layout.value_stride = 16;
        layout.value_payload_offset = 8;
        layout.vm_optimizing_engine_offset = 16;
        let slot = AtomicIsize::new(-1);
        for invalid in [
            VmLayout { jit_frame_regs_ptr_offset: 8, ..layout },
            VmLayout { jit_frame_ret_offset: 0, ..layout },
            VmLayout { jit_frame_has_ret_offset: 0, ..layout },
            VmLayout { value_stride: 8, ..layout },
            VmLayout { value_tag_offset: 1, ..layout },
            VmLayout { value_payload_offset: 0, ..layout },
            VmLayout { vm_optimizing_engine_offset: -8, ..layout },
            VmLayout { vm_optimizing_engine_offset: 1, ..layout },
        ] {
            assert_eq!(bind_layout(&slot, &invalid), Err(ComponentStatus::UNAVAILABLE));
            assert_eq!(slot.load(Ordering::Relaxed), -1);
        }
        bind_layout(&slot, &layout).unwrap();
        bind_layout(&slot, &layout).unwrap();
        layout.vm_optimizing_engine_offset = 32;
        assert_eq!(bind_layout(&slot, &layout), Err(ComponentStatus::UNAVAILABLE));
        assert_eq!(slot.load(Ordering::Relaxed), 16);
    }
}
