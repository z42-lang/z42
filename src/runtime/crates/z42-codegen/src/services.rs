//! Core service vtable bundle and `VmLayout` offset binding shared by `z42-jit` and `z42-aot`.

use core::ffi::c_void;
use std::sync::atomic::{AtomicIsize, AtomicPtr, Ordering};

use z42_abi::component::{ComponentStatus, ServiceLocator, VmHandle};
use z42_abi::types::{AbiValue, ThreadHandle};
use z42_rs::engine::layout::{
    VmLayout, NATIVE_FRAME_HAS_RET_OFFSET, NATIVE_FRAME_REGS_PTR_OFFSET, NATIVE_FRAME_RET_OFFSET,
};
use z42_rs::engine::services::{
    AbiFrameStack, AbiRegBuffer, ArrayService, DispatchService, EngineServices, FrameService,
    ObjectService, StructService,
};

use crate::frame::RegSlabAccess;

/// Validate [`VmLayout`] structural invariants and atomically bind `engine_offset`
/// into a process-global `AtomicIsize` slot (`-1` = unbound).
pub fn bind_layout_offset(
    slot: &AtomicIsize,
    layout: &VmLayout,
    engine_offset: i32,
) -> Result<(), ComponentStatus> {
    let offset = engine_offset as isize;
    if offset < 0
        || offset as usize % core::mem::align_of::<AtomicPtr<c_void>>() != 0
        || layout.vm_reg_slab_offset < 0
        || layout.vm_reg_slab_offset as usize % core::mem::align_of::<AbiRegBuffer>() != 0
        || layout.vm_frame_stack_offset < 0
        || layout.vm_frame_stack_offset as usize % core::mem::align_of::<AbiFrameStack>() != 0
        || layout.jit_frame_regs_ptr_offset != NATIVE_FRAME_REGS_PTR_OFFSET as i32
        || layout.jit_frame_ret_offset != NATIVE_FRAME_RET_OFFSET as i32
        || layout.jit_frame_has_ret_offset != NATIVE_FRAME_HAS_RET_OFFSET as i32
        || layout.value_stride != core::mem::size_of::<AbiValue>() as i64
        || layout.value_tag_offset != core::mem::offset_of!(AbiValue, tag) as i32
        || layout.value_payload_offset != core::mem::offset_of!(AbiValue, payload) as i32
    {
        return Err(ComponentStatus::UNAVAILABLE);
    }
    match slot.compare_exchange(-1, offset, Ordering::Release, Ordering::Relaxed) {
        Ok(_) => Ok(()),
        Err(bound) if bound == offset => Ok(()),
        Err(_) => Err(ComponentStatus::UNAVAILABLE),
    }
}

/// Snapshot of Core's 6 stateless `'static` domain service vtables plus [`VmLayout`],
/// copied by value into each engine runtime instance.
#[derive(Clone, Copy)]
pub struct ServiceBundle {
    pub frame: FrameService,
    pub object: ObjectService,
    pub array: ArrayService,
    pub structs: StructService,
    pub dispatch: DispatchService,
    pub layout: VmLayout,
}

unsafe impl Send for ServiceBundle {}
unsafe impl Sync for ServiceBundle {}

impl ServiceBundle {
    /// Query all 6 domain execution service tables and [`VmLayout`] from Core,
    /// binding the caller's chosen `VmLayout` engine-pointer offset into `engine_slot`.
    ///
    /// # Safety
    /// `locator` must point to a valid [`ServiceLocator`] for `vm`.
    pub unsafe fn query_with_slot(
        locator: &ServiceLocator,
        vm: VmHandle,
        engine_slot: &AtomicIsize,
        select_offset: impl FnOnce(&VmLayout) -> i32,
    ) -> Result<Self, ComponentStatus> {
        let svc = unsafe { EngineServices::query(locator, vm)? };
        bind_layout_offset(engine_slot, &svc.layout, select_offset(&svc.layout))?;
        Ok(Self {
            frame: svc.frame,
            object: svc.object,
            array: svc.array,
            structs: svc.structs,
            dispatch: svc.dispatch,
            layout: svc.layout,
        })
    }

    /// Borrow the current thread's contiguous virtual register slab handle.
    ///
    /// # Safety
    /// `thread` must be null or a live Core `VmContext` matching `self.layout`.
    #[inline(always)]
    pub unsafe fn reg_slab(&self, thread: ThreadHandle) -> Option<RegSlabAccess> {
        if thread.is_null() || self.layout.vm_reg_slab_offset < 0 {
            return None;
        }
        Some(RegSlabAccess {
            slab_ptr: unsafe {
                thread
                    .cast::<u8>()
                    .offset(self.layout.vm_reg_slab_offset as isize)
                    .cast::<AbiRegBuffer>()
                    .cast_mut()
            },
            thread,
            push_chunk: self.frame.push_reg_slab_chunk,
            pop_chunk: self.frame.pop_reg_slab_chunk,
        })
    }

    /// Borrow the current thread's call-frame stack header pointer.
    ///
    /// # Safety
    /// `thread` must be null or a live Core `VmContext` matching `self.layout`.
    #[inline(always)]
    pub unsafe fn frame_stack_ptr(&self, thread: ThreadHandle) -> *mut AbiFrameStack {
        if thread.is_null() || self.layout.vm_frame_stack_offset < 0 {
            return core::ptr::null_mut();
        }
        unsafe {
            thread
                .cast::<u8>()
                .offset(self.layout.vm_frame_stack_offset as isize)
                .cast::<AbiFrameStack>()
                .cast_mut()
        }
    }

    /// True iff an online optimizing engine (`z42-jit`) is installed on `thread`
    /// (e.g. `CompositeTier` under `--mode aot` with `aot-fallback = jit`).
    ///
    /// # Safety
    /// `thread` must be null or a live Core `VmContext` matching `self.layout`.
    #[inline(always)]
    pub unsafe fn has_optimizing_engine(&self, thread: ThreadHandle) -> bool {
        if thread.is_null() || self.layout.vm_optimizing_engine_offset < 0 {
            return false;
        }
        let slot = unsafe {
            &*(thread
                .cast::<u8>()
                .offset(self.layout.vm_optimizing_engine_offset as isize)
                .cast::<AtomicPtr<c_void>>())
        };
        !slot.load(Ordering::Relaxed).is_null()
    }
}

/// Load a typed engine runtime reference from `ctx` (`ThreadHandle`) at `offset_slot`.
///
/// # Safety
/// `ctx` must be a live Core `VmContext` on a VM where `R` is installed at `offset_slot`.
#[inline(always)]
pub unsafe fn load_engine_from_thread<'a, R>(ctx: ThreadHandle, offset_slot: &AtomicIsize) -> &'a R {
    let off = offset_slot.load(Ordering::Relaxed);
    debug_assert!(off >= 0, "VM engine offset slot not initialized");
    let slot = unsafe { ctx.cast::<u8>().offset(off).cast::<AtomicPtr<c_void>>() };
    let ptr = unsafe { (*slot).load(Ordering::Acquire) };
    debug_assert!(!ptr.is_null(), "native helper called on VM without engine installed");
    unsafe { &*ptr.cast::<R>() }
}

#[cfg(test)]
#[path = "services_tests.rs"]
mod tests;
