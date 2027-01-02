//! Minimal `JITModule`-backed test harness for `translate/*_tests.rs`.

use cranelift_codegen::ir::{types, AbiParam};
use cranelift_codegen::Context;
use cranelift_frontend::FunctionBuilderContext;
use cranelift_jit::{JITBuilder, JITModule};
use cranelift_module::{Linkage, Module as CraneliftModule};
use z42_rs::engine::ir::{IrCompilerConfig, IrFunction};
use z42_rs::engine::layout::{HelperSymbol, VmLayout};

use z42_abi::types::{FuncHandle, ModuleHandle, ThreadHandle};
use crate::engine::NativeEngineRuntime;
use z42_rs::engine::native::frame::FnEntry;
use crate::ic::IcArena;
use crate::imports::{declare_imports, HelperIds};
use crate::services::ServiceBundle;
use crate::translate::{self, EntryMode};

fn register_symbol_span(jit_builder: &mut JITBuilder, symbols: &[HelperSymbol]) {
    for sym in symbols {
        if let Some(name) = unsafe { sym.name() } {
            jit_builder.symbol(name, sym.addr.cast::<u8>());
        }
    }
}

pub(crate) struct DummyRuntime;

impl NativeEngineRuntime for DummyRuntime {
    unsafe fn from_thread<'a>(_ctx: ThreadHandle) -> &'a Self {
        unreachable!("DummyRuntime::from_thread called in pure codegen unit test")
    }
    fn services(&self) -> &ServiceBundle {
        unreachable!()
    }
    fn module(&self) -> ModuleHandle {
        core::ptr::null()
    }
    fn fn_of(&self, _ctx: ThreadHandle, _id: usize) -> Option<FuncHandle> {
        None
    }
    fn peek_fn_by_id(&self, _id: usize) -> Option<&FnEntry> {
        None
    }
    fn resolve_fn_by_id(&self, _ctx: ThreadHandle, _id: usize) -> Option<&FnEntry> {
        None
    }
    fn resolve_fn_by_id_tiered(&self, _ctx: ThreadHandle, _id: usize) -> Option<&FnEntry> {
        None
    }
}

pub(crate) struct TestCompiler {
    jit: std::mem::ManuallyDrop<JITModule>,
    helper_ids: HelperIds,
    layout: VmLayout,
    codegen_ctx: Context,
    fb_ctx: FunctionBuilderContext,
    debug_promote: bool,
    ics: IcArena,
    last_compiled_body_len: usize,
}

impl Drop for TestCompiler {
    fn drop(&mut self) {
        unsafe {
            let jit = std::mem::ManuallyDrop::take(&mut self.jit);
            jit.free_memory();
        }
    }
}

impl TestCompiler {
    pub(crate) fn test_ic_counts_and_last_body_len(&self) -> (usize, usize, usize) {
        (
            self.ics.append_ics.len(),
            self.ics.direct_call_ics.len(),
            self.last_compiled_body_len,
        )
    }

    pub(crate) fn setup(
        layout: VmLayout,
        symbols: &[HelperSymbol],
        config: IrCompilerConfig,
    ) -> Result<Self, String> {
        use cranelift_codegen::settings::Configurable as _;
        let mut flags = cranelift_codegen::settings::builder();
        flags
            .set("enable_verifier", "true")
            .map_err(|e| format!("cranelift setting enable_verifier: {e}"))?;
        flags
            .set("opt_level", "none")
            .map_err(|e| format!("cranelift setting opt_level: {e}"))?;
        flags
            .set(
                "preserve_frame_pointers",
                if config.profile != 0 { "true" } else { "false" },
            )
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
            jit: std::mem::ManuallyDrop::new(jit),
            helper_ids,
            layout,
            codegen_ctx: Context::new(),
            fb_ctx: FunctionBuilderContext::new(),
            debug_promote: config.debug_promote != 0,
            ics: IcArena::default(),
            last_compiled_body_len: 0,
        })
    }

    pub(crate) fn compile_fn(
        &mut self,
        func: &IrFunction,
        osr_entry: Option<usize>,
    ) -> Result<*const u8, String> {
        self.compile_fn_with_mask(func, osr_entry).map(|(ptr, _)| ptr)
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
        let entry_mode = match osr_entry {
            None => EntryMode::Normal,
            Some(k) => EntryMode::Osr(k),
        };
        let (_, mask) = translate::translate_function(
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
        )?;
        let func_id = self
            .jit
            .declare_function(sym_name, Linkage::Local, &sig)
            .map_err(|e| format!("declare {sym_name}: {e}"))?;
        self.jit
            .define_function(func_id, &mut self.codegen_ctx)
            .map_err(|e| format!("define {sym_name}: {e}"))?;
        self.last_compiled_body_len = self
            .codegen_ctx
            .compiled_code()
            .map(|c| c.code_buffer().len())
            .unwrap_or(0);
        self.jit.clear_context(&mut self.codegen_ctx);
        self.jit
            .finalize_definitions()
            .map_err(|e| format!("finalize {sym_name}: {e}"))?;
        Ok((self.jit.get_finalized_function(func_id), mask))
    }

    #[allow(dead_code)]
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
        let (sites, _) = translate::translate_function(
            &mut *self.jit,
            &mut self.codegen_ctx,
            &mut self.fb_ctx,
            &self.helper_ids,
            &self.layout,
            &mut self.ics,
            None,
            func,
            EntryMode::AsyncResume,
            self.debug_promote,
        )?;
        let func_id = self
            .jit
            .declare_function(&sym_name, Linkage::Local, &sig)
            .map_err(|e| format!("declare {sym_name}: {e}"))?;
        self.jit
            .define_function(func_id, &mut self.codegen_ctx)
            .map_err(|e| format!("define {sym_name}: {e}"))?;
        self.jit.clear_context(&mut self.codegen_ctx);
        self.jit
            .finalize_definitions()
            .map_err(|e| format!("finalize {sym_name}: {e}"))?;
        Ok((
            self.jit.get_finalized_function(func_id),
            sites.into_boxed_slice(),
        ))
    }
}
