//! Per-VM lazy Cranelift compiler instance owned across [`z42_abi::component::JitCompilerApi`].

use cranelift_codegen::ir::{types, AbiParam};
use cranelift_jit::{JITBuilder, JITModule};
use cranelift_module::{Linkage, Module as CraneliftModule};
use z42_abi::jit::{JitSymbol, JitVmLayout};
use z42_abi::jit_ir::{JitCompilerConfig, JitFunctionIr};

use crate::imports::{declare_imports, register_symbol_span, HelperIds};
use crate::translate;

/// Mutable Cranelift compilation state: compiles `JitFunctionIr` to native code on demand.
pub(crate) struct LazyCompiler {
    jit: JITModule,
    helper_ids: HelperIds,
    layout: JitVmLayout,
    profile: bool,
    debug_promote: bool,
    #[cfg(test)]
    finalized: Vec<tests::Body>,
}

impl LazyCompiler {
    pub(crate) fn setup(
        layout: JitVmLayout,
        symbols: &[JitSymbol],
        config: JitCompilerConfig,
    ) -> Result<Self, String> {
        use cranelift_codegen::settings::Configurable as _;
        let mut flags = cranelift_codegen::settings::builder();
        flags
            .set(
                "enable_verifier",
                if cfg!(debug_assertions) { "true" } else { "false" },
            )
            .map_err(|e| format!("cranelift setting enable_verifier: {e}"))?;
        flags
            .set("preserve_frame_pointers", "true")
            .map_err(|e| format!("cranelift setting preserve_frame_pointers: {e}"))?;
        let isa = cranelift_native::builder()
            .map_err(|e| format!("native ISA unavailable: {e}"))?
            .finish(cranelift_codegen::settings::Flags::new(flags))
            .map_err(|e| format!("finish native ISA: {e}"))?;
        let mut jit_builder =
            JITBuilder::with_isa(isa, cranelift_module::default_libcall_names());
        register_symbol_span(&mut jit_builder, symbols);
        let mut jit = JITModule::new(jit_builder);
        let helper_ids = declare_imports(&mut jit)?;
        Ok(Self {
            jit,
            helper_ids,
            layout,
            profile: config.profile != 0,
            debug_promote: config.debug_promote != 0,
            #[cfg(test)]
            finalized: Vec::new(),
        })
    }

    pub(crate) fn compile_fn(
        &mut self,
        func: &JitFunctionIr,
        osr_entry: Option<usize>,
    ) -> Result<*const u8, String> {
        let name = unsafe { func.name.as_str() };
        let ptr = self.jit.target_config().pointer_type();
        let mut sig = self.jit.make_signature();
        sig.params.push(AbiParam::new(ptr));
        sig.params.push(AbiParam::new(ptr));
        sig.returns.push(AbiParam::new(types::I8));

        let linkage_name;
        let sym_name = match osr_entry {
            None => name,
            Some(k) => {
                linkage_name = format!("{name}$osr{k}");
                &linkage_name
            }
        };
        let func_id = self
            .jit
            .declare_function(sym_name, Linkage::Local, &sig)
            .map_err(|e| format!("declare {sym_name}: {e}"))?;

        if self.profile {
            match osr_entry {
                None => eprintln!("[JIT PROFILE] lazy-compile {name}"),
                Some(k) => eprintln!("[JIT PROFILE] osr-compile {name} @block{k}"),
            }
        }

        #[cfg(test)]
        let mut body_len = 0;
        translate::translate_function(
            &mut self.jit,
            &self.helper_ids,
            &self.layout,
            func,
            func_id,
            osr_entry,
            self.debug_promote,
            #[cfg(test)]
            &mut body_len,
        )?;
        self.jit
            .finalize_definitions()
            .map_err(|e| format!("finalize {sym_name}: {e}"))?;

        let ptr = self.jit.get_finalized_function(func_id);
        #[cfg(test)]
        self.finalized.push(tests::Body { osr_entry, start: ptr as usize, len: body_len });
        Ok(ptr)
    }
}

#[cfg(test)]
#[path = "compiler_tests.rs"]
mod tests;
