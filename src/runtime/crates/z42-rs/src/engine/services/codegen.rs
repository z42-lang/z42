//! Core-side VM layout and JIT helper symbol service table.

use z42_abi::component::{ApiHeader, ComponentInterface, ComponentStatus, InterfaceId};
use crate::engine::layout::{HelperSymbolSpan, VmLayout};

/// Core-side VM memory layout and native codegen support service.
/// Both `z42-jit` and `z42-interp` may query `vm_layout` for inline fast paths.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct CodegenService {
    pub header: ApiHeader,
    /// Return Core's process-constant [`VmLayout`] descriptor.
    pub vm_layout: unsafe extern "C" fn() -> *const VmLayout,
    /// Optional extra direct-bind symbols supplied by Core (currently empty — `z42-jit` owns all `jit_*` helpers).
    pub helper_symbols:
        unsafe extern "C" fn(out_span: *mut HelperSymbolSpan) -> ComponentStatus,
}
unsafe impl ComponentInterface for CodegenService {
    const ID: InterfaceId = InterfaceId::from_ascii(b"z42.svc.cgen.v1");
    const VERSION: u32 = 1;
}

