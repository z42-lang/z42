//! Core metadata adapter for the provider-independent compiler client.
//!
//! Replaces direct in-process ownership of Cranelift's `JITModule`: Core lowers
//! functions to [`z42_abi::jit_ir::JitFunctionIr`] and calls into the standalone
//! `z42-jit` component through the pure C ABI vtable.

use anyhow::Result;
use z42_abi::component::JitCompilerApi;
use z42_abi::jit_ir::JitCompilerConfig;

use crate::metadata::Function;

use super::helpers::helper_symbols;
use super::ir_bridge::lower_function;
use super::lookup::ForwardLookup;
use super::runtime::frame::FnEntry;

/// Convert VM metadata to the compiler protocol and restore entry metadata.
pub(crate) struct CabiCompiler(z42_jit::client::Compiler);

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
        // SAFETY: EngineRegistry retains the provider past tier destruction. The
        // VM supplies its own layout and symbols and serializes calls under its mutex.
        unsafe { z42_jit::client::Compiler::create(api, &layout, &symbols, cabi_cfg) }
            .map(Self)
            .map_err(|s| anyhow::anyhow!("z42-jit compiler create failed: status {}", s.0))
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
        // SAFETY: lowered owns the spans and the VM keeps the compiler alive.
        let code_ptr = unsafe { self.0.compile(&ir, osr_entry) }
            .map_err(|s| anyhow::anyhow!("z42-jit compile_function failed for `{}`: status {}", func.name, s.0))?;
        Ok(FnEntry {
            ptr: code_ptr,
            max_reg: max_r,
            func: func as *const Function,
            owner_init: std::sync::Arc::clone(&func.owner_init),
            forward: None,
        })
    }
}
