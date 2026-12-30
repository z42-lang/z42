//! Domain-scoped Core → Component C ABI service tables (`*Service`).
//!
//! Instead of exposing a single monolithic runtime callback table, Core provides
//! small, independently versioned domain service tables queried once during
//! `create_vm` via [`z42_abi::component::ServiceLocator::get_service`]:
//!
//! - [`VmInfoService`] — VM identity (available to all components)
//! - [`FrameService`] — register pool, frame stack, safepoints, exceptions, telemetry, debugger probe
//! - [`ObjectService`] — strings, heap objects, fields, static fields, type checks/casts, closures
//! - [`ArrayService`] — array allocation, element access, length, raw data fast-path pointer
//! - [`StructService`] — value-type struct arena ops, boxing, `ref`/`out`/`in` lvalue ops
//! - [`DispatchService`] — IR lowering, function/vcall resolution, barriers, forwarders, builtins, native FFI, baseline fallback
//! - [`CodegenService`] — [`VmLayout`] descriptor for inline fast paths and native codegen
//!
//! Execution services are stateless `'static` vtables on Core: every call passes
//! the mutator's [`ThreadHandle`] (`*const VmContext`) explicitly, avoiding any
//! per-VM allocation or reference cycle.


mod array;
mod codegen;
mod dispatch;
mod frame;
mod object;
mod structs;

pub use array::{AbiArrayNewLitReq, AbiArrayNewReq, ArrayService};
pub use codegen::CodegenService;
pub use dispatch::{
    AbiCallForwardReq, AbiCallNativeReq, AbiIndirectBoxedReq, AbiJitFuncInfo, AbiLoweredIr,
    AbiVCallReq, DispatchService, PinOpKind,
};
pub use frame::{
    ABI_FRAME_NATIVE_TAG, ABI_FRAME_REGS_TAG, AbiCaptureSuspendReq, AbiFrameStack, AbiRegBuffer,
    AbiVmFrame, FrameService,
};
pub use object::{AbiMkClosureReq, AbiObjNewReq, AbiTypeOpReq, ObjectService, TypeOpKind};
pub use structs::{AbiRefOpReq, RefOpKind, StructService};

use z42_abi::component::{ComponentInterface, ComponentStatus};
pub use z42_abi::component::VmInfoService;
use super::layout::VmLayout;
use z42_abi::types::VmHandle;


/// Snapshot of Core's 6 stateless `'static` execution service vtables plus [`VmLayout`],
/// fetched once during `create_vm` via [`EngineServices::query`].
#[derive(Clone, Copy)]
pub struct EngineServices {
    pub frame: FrameService,
    pub object: ObjectService,
    pub array: ArrayService,
    pub structs: StructService,
    pub dispatch: DispatchService,
    pub layout: VmLayout,
}

unsafe impl Send for EngineServices {}
unsafe impl Sync for EngineServices {}

/// Fetch one version- and size-checked [`ComponentInterface`] service table from Core.
///
/// # Safety
/// `locator` must point to a valid [`z42_abi::component::ServiceLocator`] for `vm`.
pub unsafe fn query_service<T: ComponentInterface>(
    locator: &z42_abi::component::ServiceLocator,
    vm: VmHandle,
) -> Result<T, ComponentStatus> {
    let mut iref = z42_abi::component::AbiInterfaceRef::NONE;
    let st = unsafe { (locator.get_service)(vm, T::ID, T::VERSION, &mut iref) };
    if st != ComponentStatus::OK || iref.api.is_null() {
        return Err(if st == ComponentStatus::OK {
            ComponentStatus::UNAVAILABLE
        } else {
            st
        });
    }
    let hdr = unsafe { *iref.api };
    if hdr.abi_version != T::VERSION || hdr.struct_size as usize != core::mem::size_of::<T>() {
        return Err(ComponentStatus::UNAVAILABLE);
    }
    Ok(unsafe { *iref.api.cast::<T>() })
}

impl EngineServices {
    /// Query all 6 execution service tables and validate [`VmLayout`] version & size.
    ///
    /// # Safety
    /// `locator` must point to a valid [`z42_abi::component::ServiceLocator`] for `vm`.
    pub unsafe fn query(
        locator: &z42_abi::component::ServiceLocator,
        vm: VmHandle,
    ) -> Result<Self, ComponentStatus> {
        let codegen = unsafe { query_service::<CodegenService>(locator, vm)? };
        let frame = unsafe { query_service::<FrameService>(locator, vm)? };
        let object = unsafe { query_service::<ObjectService>(locator, vm)? };
        let array = unsafe { query_service::<ArrayService>(locator, vm)? };
        let structs = unsafe { query_service::<StructService>(locator, vm)? };
        let dispatch = unsafe { query_service::<DispatchService>(locator, vm)? };
        let layout_ptr = unsafe { (codegen.vm_layout)() };
        if layout_ptr.is_null() {
            return Err(ComponentStatus::UNAVAILABLE);
        }
        if unsafe { (*layout_ptr).abi_version } != crate::engine::layout::VM_LAYOUT_VERSION
            || unsafe { (*layout_ptr).struct_size } as usize != core::mem::size_of::<VmLayout>()
        {
            return Err(ComponentStatus::UNAVAILABLE);
        }
        let layout = unsafe { *layout_ptr };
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

#[cfg(test)]
#[path = "services_tests.rs"]
mod services_tests;
