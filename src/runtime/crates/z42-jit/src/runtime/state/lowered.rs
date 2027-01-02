//! Borrow cached Core IR or own a transient lowering for one synchronous compilation.

use super::{
    AbiLoweredIr, ComponentStatus, FuncHandle, IrFunction, ModuleHandle, ServiceBundle,
    ThreadHandle,
};

pub(super) struct Lowered<'a> {
    services: &'a ServiceBundle,
    snapshot: AbiLoweredIr,
}

impl<'a> Lowered<'a> {
    pub(super) fn new(
        services: &'a ServiceBundle,
        module: ModuleHandle,
        ctx: ThreadHandle,
        func: FuncHandle,
    ) -> Result<Self, ComponentStatus> {
        let mut input = Self {
            services,
            snapshot: AbiLoweredIr {
                handle: core::ptr::null_mut(),
                ir: IrFunction::EMPTY,
            },
        };
        // SAFETY: the caller is resolving this live function on its owning VM.
        let status =
            unsafe { (services.dispatch.lower_for_jit)(ctx, module, func, &mut input.snapshot) };
        if status != ComponentStatus::OK {
            return Err(status);
        }
        Ok(input)
    }

    pub(super) fn ir(&self) -> &IrFunction {
        &self.snapshot.ir
    }
}

impl Drop for Lowered<'_> {
    fn drop(&mut self) {
        // SAFETY: only a non-null Core-owned handle needs releasing. The guard
        // cannot be copied and never transfers the handle to a background job.
        if !self.snapshot.handle.is_null() {
            unsafe { (self.services.dispatch.drop_lowered_ir)(self.snapshot.handle) };
        }
    }
}
