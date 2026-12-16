//! Core-side VM layout and JIT helper symbol service table.

use crate::component::{ApiHeader, ComponentInterface, ComponentStatus, InterfaceId};
use crate::layout::{HelperSymbolSpan, VmLayout};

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
    // ASCII "z42.svc.codegen1"
    const ID: InterfaceId = InterfaceId::new(0x7a34322e7376632e636f646567656e31);
    const VERSION: u32 = 1;
}

