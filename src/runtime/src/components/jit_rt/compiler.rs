//! Core-side C ABI client wrapping [`z42_abi::component::JitCompilerApi`].
//!
//! Replaces direct in-process ownership of Cranelift's `JITModule`: Core lowers
//! functions to [`z42_abi::jit_ir::JitFunctionIr`] and calls into the standalone
//! `z42-jit` component through the pure C ABI vtable.

use anyhow::{bail, Result};
use z42_abi::component::{ComponentStatus, JitCompilerApi, JitCompilerHandle};
use z42_abi::jit::JitSymbolSpan;
use z42_abi::jit_ir::JitCompilerConfig;

use crate::metadata::Function;

use super::helpers::helper_symbols;
use super::ir_bridge::lower_function;
use super::lookup::ForwardLookup;
use super::runtime::frame::FnEntry;

/// Owned handle to one per-VM Cranelift JIT compiler instance inside `z42-jit`.
pub(crate) struct CabiCompiler {
    api: JitCompilerApi,
    handle: JitCompilerHandle,
}

// SAFETY: `handle` is only accessed while the owning `Mutex<CabiCompiler>` is held.
unsafe impl Send for CabiCompiler {}

impl Drop for CabiCompiler {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            // SAFETY: `handle` was created by `api.create` and `EngineRegistry` retains
            // the `z42-jit` code lease until after `tier` (which owns `JitRuntime`) drops.
            unsafe { (self.api.destroy)(self.handle) };
            self.handle = core::ptr::null_mut();
        }
    }
}

impl CabiCompiler {
    pub(crate) fn setup(api: JitCompilerApi, config: crate::exec::JitConfig) -> Result<Self> {
        let layout = super::layout::jit_vm_layout();
        debug_assert_eq!(
            layout.jit_frame_regs_ptr_offset as usize,
            super::runtime::frame::JIT_FRAME_REGS_PTR_OFFSET
        );
        debug_assert_eq!(
            layout.jit_frame_ret_offset as usize,
            super::runtime::frame::JIT_FRAME_RET_OFFSET
        );
        debug_assert_eq!(
            layout.jit_frame_has_ret_offset as usize,
            super::runtime::frame::JIT_FRAME_HAS_RET_OFFSET
        );
        let symbols = helper_symbols();
        let cabi_cfg = JitCompilerConfig {
            profile: u8::from(config.profile),
            debug_promote: u8::from(config.debug_promote),
            _reserved: [0; 6],
        };
        let mut handle: JitCompilerHandle = core::ptr::null_mut();
        let status = unsafe {
            (api.create)(
                &layout,
                JitSymbolSpan::from_slice(&symbols),
                cabi_cfg,
                &mut handle,
            )
        };
        if status != ComponentStatus::OK || handle.is_null() {
            bail!("z42-jit compiler create failed: status {}", status.0);
        }
        Ok(Self { api, handle })
    }

    pub(crate) fn compile_fn(
        &mut self,
        func: &Function,
        callees: &dyn ForwardLookup,
    ) -> Result<FnEntry> {
        self.compile_inner(func, None, callees)
    }

    pub(crate) fn compile_fn_osr(
        &mut self,
        func: &Function,
        k: usize,
        callees: &dyn ForwardLookup,
    ) -> Result<FnEntry> {
        self.compile_inner(func, Some(k), callees)
    }

    fn compile_inner(
        &mut self,
        func: &Function,
        osr_entry: Option<usize>,
        callees: &dyn ForwardLookup,
    ) -> Result<FnEntry> {
        let max_r = (func.reg_file_len() as usize).saturating_sub(1);
        let lowered = lower_function(func, max_r, callees)?;
        let ir = lowered.as_ir();
        let osr_arg = match osr_entry {
            None => -1i32,
            Some(k) => i32::try_from(k).map_err(|_| anyhow::anyhow!("OSR block index overflow"))?,
        };
        let mut code_ptr: *const u8 = core::ptr::null();
        let status = unsafe { (self.api.compile_function)(self.handle, &ir, osr_arg, &mut code_ptr) };
        if status != ComponentStatus::OK || code_ptr.is_null() {
            bail!(
                "z42-jit compile_function failed for `{}`: status {}",
                func.name,
                status.0
            );
        }
        Ok(FnEntry {
            ptr: code_ptr,
            max_reg: max_r,
            func: func as *const Function,
            owner_init: std::sync::Arc::clone(&func.owner_init),
            forward: None,
        })
    }
}
