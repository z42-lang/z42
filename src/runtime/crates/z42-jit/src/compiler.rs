//! Per-VM lazy Cranelift compiler owned by the optimizing engine.

#[cfg(any(
    target_os = "linux",
    target_os = "android",
    target_os = "macos",
    target_os = "windows"
))]
use std::collections::HashMap;
use cranelift_codegen::ir::{types, AbiParam, Signature};
use cranelift_codegen::Context;
use cranelift_frontend::FunctionBuilderContext;
use cranelift_jit::{JITBuilder, JITModule};
#[cfg(any(
    target_os = "linux",
    target_os = "android",
    target_os = "macos",
    target_os = "windows"
))]
use cranelift_module::{FuncOrDataId, ModuleReloc};
use cranelift_module::{Linkage, Module as CraneliftModule};
use z42_codegen::ic::IcArena;
use z42_codegen::imports::{declare_imports, HelperIds};
use z42_codegen::translate;
use z42_rs::engine::ir::{IrCompilerConfig, IrFunction};
use z42_rs::engine::layout::{HelperSymbol, VmLayout};

fn register_symbol_span(jit_builder: &mut JITBuilder, symbols: &[HelperSymbol]) {
    for sym in symbols {
        if let Some(name) = unsafe { sym.name() } {
            jit_builder.symbol(name, sym.addr.cast::<u8>());
        }
    }
}

/// Mutable Cranelift compilation state: compiles `IrFunction` to native code on demand.
pub(crate) struct LazyCompiler {
    jit: std::mem::ManuallyDrop<JITModule>,
    /// Compact W^X code slabs; declared before `ics` so executable mappings
    /// are unmapped before tables referenced by generated code drop.
    #[cfg(any(
        target_os = "linux",
        target_os = "android",
        target_os = "macos",
        target_os = "windows"
    ))]
    code_slab: crate::code_slab::CodeSlabAllocator,
    #[cfg(any(
        target_os = "linux",
        target_os = "android",
        target_os = "macos",
        target_os = "windows"
    ))]
    helper_addrs: HashMap<u32, usize>,
    helper_ids: HelperIds,
    layout: VmLayout,
    codegen_ctx: Context,
    fb_ctx: FunctionBuilderContext,
    profile: bool,
    debug_promote: bool,
    ics: IcArena,
    #[cfg(test)]
    finalized: Vec<tests::Body>,
}

impl Drop for LazyCompiler {
    fn drop(&mut self) {
        // SAFETY: `LazyCompiler` is owned by `JitRuntime` and dropped only during
        // `destroy_engine`, after no VM thread can execute code compiled by this module.
        // `cranelift_jit::JITModule` does not unmap its executable pages on `Drop`;
        // calling `free_memory()` prevents leaking RX mappings across VM lifecycles.
        unsafe {
            let jit = std::mem::ManuallyDrop::take(&mut self.jit);
            jit.free_memory();
        }
    }
}

impl LazyCompiler {
    pub(crate) fn setup(
        layout: VmLayout,
        symbols: &[HelperSymbol],
        config: IrCompilerConfig,
    ) -> Result<Self, String> {
        Self::setup_with_opt_level(layout, symbols, config, "none")
    }

    pub(crate) fn setup_with_opt_level(
        layout: VmLayout,
        symbols: &[HelperSymbol],
        config: IrCompilerConfig,
        opt_level: &str,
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
            .set("opt_level", opt_level)
            .map_err(|e| format!("cranelift setting opt_level: {e}"))?;
        flags
            .set(
                "preserve_frame_pointers",
                if config.profile != 0 { "true" } else { "false" },
            )
            .map_err(|e| format!("cranelift setting preserve_frame_pointers: {e}"))?;
        #[cfg(all(
            target_arch = "x86_64",
            any(
                target_os = "linux",
                target_os = "android",
                target_os = "macos",
                target_os = "windows"
            )
        ))]
        flags
            .set("machine_code_cfg_info", "true")
            .map_err(|e| format!("cranelift setting machine_code_cfg_info: {e}"))?;
        let isa = cranelift_native::builder()
            .map_err(|e| format!("native ISA unavailable: {e}"))?
            .finish(cranelift_codegen::settings::Flags::new(flags))
            .map_err(|e| format!("finish native ISA: {e}"))?;
        #[cfg(any(
            target_os = "linux",
            target_os = "android",
            target_os = "macos",
            target_os = "windows"
        ))]
        let use_bti = isa
            .isa_flags()
            .iter()
            .find(|f| f.name == "use_bti")
            .and_then(|f| f.as_bool())
            .unwrap_or(false);
        let mut jit_builder =
            JITBuilder::with_isa(isa, cranelift_module::default_libcall_names());
        register_symbol_span(&mut jit_builder, symbols);
        let mut jit = JITModule::new(jit_builder);
        let helper_ids = declare_imports(&mut jit)?;
        #[cfg(any(
            target_os = "linux",
            target_os = "android",
            target_os = "macos",
            target_os = "windows"
        ))]
        let helper_addrs = {
            let mut addrs = HashMap::with_capacity(symbols.len());
            for sym in symbols {
                if let Some(name) = unsafe { sym.name() } {
                    if let Some(FuncOrDataId::Func(fid)) = jit.get_name(name) {
                        addrs.insert(fid.as_u32(), sym.addr as usize);
                    }
                }
            }
            addrs
        };
        Ok(Self {
            jit: std::mem::ManuallyDrop::new(jit),
            #[cfg(any(
                target_os = "linux",
                target_os = "android",
                target_os = "macos",
                target_os = "windows"
            ))]
            code_slab: crate::code_slab::CodeSlabAllocator::new(use_bti),
            #[cfg(any(
                target_os = "linux",
                target_os = "android",
                target_os = "macos",
                target_os = "windows"
            ))]
            helper_addrs,
            helper_ids,
            layout,
            codegen_ctx: Context::new(),
            fb_ctx: FunctionBuilderContext::new(),
            profile: config.profile != 0,
            debug_promote: config.debug_promote != 0,
            ics: IcArena::default(),
            #[cfg(test)]
            finalized: Vec::new(),
        })
    }

    fn emit_compiled_fn(
        &mut self,
        sym_name: &str,
        sig: &Signature,
    ) -> Result<(*const u8, usize), String> {
        #[cfg(any(
            target_os = "linux",
            target_os = "android",
            target_os = "macos",
            target_os = "windows"
        ))]
        {
            let mut ctrl_plane = cranelift_codegen::control::ControlPlane::default();
            let isa = self.jit.isa();
            let min_alignment = self
                .codegen_ctx
                .compile(isa, &mut ctrl_plane)
                .map_err(|e| format!("compile {sym_name}: {e:?}"))?
                .buffer
                .min_alignment as u64;
            let compiled = self
                .codegen_ctx
                .compiled_code()
                .ok_or_else(|| format!("compile {sym_name}: missing compiled code"))?;
            let align = min_alignment
                .max(isa.function_alignment().minimum as u64)
                .max(isa.symbol_alignment());
            let bytes = compiled.code_buffer();
            let relocs = compiled.buffer.relocs();
            let body_len = bytes.len();
            if let Some(rx_ptr) = self.code_slab.emit(
                &self.codegen_ctx.func,
                bytes,
                align,
                relocs,
                &compiled.bb_starts,
                &compiled.bb_edges,
                &self.helper_addrs,
            ) {
                return Ok((rx_ptr, body_len));
            }

            // Fallback to `JITModule` if `memfd_create` is blocked or an uncommon relocation appears.
            let bytes_owned = bytes.to_vec();
            let func_id = self
                .jit
                .declare_function(sym_name, Linkage::Local, sig)
                .map_err(|e| format!("declare {sym_name}: {e}"))?;
            let mod_relocs: Vec<ModuleReloc> = relocs
                .iter()
                .map(|r| ModuleReloc::from_mach_reloc(r, &self.codegen_ctx.func, func_id))
                .collect();
            self.jit
                .define_function_bytes(func_id, align, &bytes_owned, &mod_relocs)
                .map_err(|e| format!("define {sym_name}: {e}"))?;
            self.jit
                .finalize_definitions()
                .map_err(|e| format!("finalize {sym_name}: {e}"))?;
            let ptr = self.jit.get_finalized_function(func_id);
            Ok((ptr, body_len))
        }

        #[cfg(not(any(
            target_os = "linux",
            target_os = "android",
            target_os = "macos",
            target_os = "windows"
        )))]
        {
            let func_id = self
                .jit
                .declare_function(sym_name, Linkage::Local, sig)
                .map_err(|e| format!("declare {sym_name}: {e}"))?;
            self.jit
                .define_function(func_id, &mut self.codegen_ctx)
                .map_err(|e| format!("define {sym_name}: {e}"))?;
            let body_len = self
                .codegen_ctx
                .compiled_code()
                .map(|c| c.code_buffer().len())
                .unwrap_or(0);
            self.jit
                .finalize_definitions()
                .map_err(|e| format!("finalize {sym_name}: {e}"))?;
            let ptr = self.jit.get_finalized_function(func_id);
            Ok((ptr, body_len))
        }
    }

    #[cfg(test)]
    pub(crate) fn compile_fn(
        &mut self,
        func: &IrFunction,
        osr_entry: Option<usize>,
    ) -> Result<*const u8, String> {
        self.compile_fn_with_mask(func, osr_entry).map(|(ptr, _)| ptr)
    }

    #[cfg(test)]
    pub(crate) fn test_ic_counts_and_last_body_len(&self) -> (usize, usize, usize) {
        (
            self.ics.append_ics.len(),
            self.ics.direct_call_ics.len(),
            self.finalized.last().map_or(0, |b| b.len),
        )
    }

    pub(crate) fn compile_fn_with_mask(
        &mut self,
        func: &IrFunction,
        osr_entry: Option<usize>,
    ) -> Result<(*const u8, [u64; 2]), String> {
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

        if self.profile {
            match osr_entry {
                None => eprintln!("[JIT PROFILE] lazy-compile {name}"),
                Some(k) => eprintln!("[JIT PROFILE] osr-compile {name} @block{k}"),
            }
        }

        let entry_mode = match osr_entry {
            None => translate::EntryMode::Normal,
            Some(k) => translate::EntryMode::Osr(k),
        };
        let res = translate::translate_function(
            &mut *self.jit,
            &mut self.codegen_ctx,
            &mut self.fb_ctx,
            &self.helper_ids,
            &self.layout,
            &mut self.ics,
            None,
            func,
            entry_mode,
            self.debug_promote,
        );
        let emit_res = res.and_then(|(_, mask)| {
            self.emit_compiled_fn(sym_name, &sig)
                .map(|(code_ptr, body_len)| (code_ptr, body_len, mask))
        });
        if emit_res.as_ref().is_ok_and(|&(_, body_len, _)| body_len > 1536) {
            self.trim_scratch();
        } else {
            self.jit.clear_context(&mut self.codegen_ctx);
        }
        let (code_ptr, body_len, gc_root_mask) = emit_res?;

        #[cfg(test)]
        self.finalized.push(tests::Body {
            osr_entry,
            start: code_ptr as usize,
            len: body_len,
        });
        #[cfg(not(test))]
        let _ = body_len;
        Ok((code_ptr, gc_root_mask))
    }

    /// Release high-water Cranelift `Context` and `FunctionBuilderContext` scratch allocations
    /// so peak egraph/regalloc vectors do not remain pinned across idle periods.
    pub(crate) fn trim_scratch(&mut self) {
        self.codegen_ctx = Context::new();
        self.fb_ctx = FunctionBuilderContext::new();
    }

    pub(crate) fn compile_resume_fn(
        &mut self,
        func: &IrFunction,
    ) -> Result<(*const u8, Box<[(u32, u32)]>), String> {
        let name = unsafe { func.name.as_str() };
        let ptr = self.jit.target_config().pointer_type();
        let mut sig = self.jit.make_signature();
        sig.params.push(AbiParam::new(ptr));
        sig.params.push(AbiParam::new(ptr));
        sig.params.push(AbiParam::new(types::I32));
        sig.returns.push(AbiParam::new(types::I8));

        let sym_name = format!("{name}$resume");

        if self.profile {
            eprintln!("[JIT PROFILE] async-resume-compile {name}");
        }

        let res = translate::translate_function(
            &mut *self.jit,
            &mut self.codegen_ctx,
            &mut self.fb_ctx,
            &self.helper_ids,
            &self.layout,
            &mut self.ics,
            None,
            func,
            translate::EntryMode::AsyncResume,
            self.debug_promote,
        );
        let emit_res = res.and_then(|(sites, _)| {
            self.emit_compiled_fn(&sym_name, &sig)
                .map(|(code_ptr, body_len)| (code_ptr, body_len, sites))
        });
        if emit_res.as_ref().is_ok_and(|&(_, body_len, _)| body_len > 1536) {
            self.trim_scratch();
        } else {
            self.jit.clear_context(&mut self.codegen_ctx);
        }
        let (code_ptr, body_len, sites) = emit_res?;

        #[cfg(test)]
        self.finalized.push(tests::Body {
            osr_entry: None,
            start: code_ptr as usize,
            len: body_len,
        });
        #[cfg(not(test))]
        let _ = body_len;
        Ok((code_ptr, sites.into_boxed_slice()))
    }
}

#[cfg(test)]
#[path = "compiler_tests.rs"]
mod tests;
