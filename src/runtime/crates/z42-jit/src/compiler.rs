//! Per-VM lazy Cranelift compiler instance owned across [`z42_abi::component::JitCompilerApi`].

use core::ffi::c_void;
use core::sync::atomic::{AtomicPtr, AtomicU64};
use cranelift_codegen::ir::{types, AbiParam};
use cranelift_codegen::Context;
use cranelift_frontend::FunctionBuilderContext;
use cranelift_jit::{JITBuilder, JITModule};
use cranelift_module::{Linkage, Module as CraneliftModule};
use z42_abi::append::MONO_EMPTY;
use z42_abi::ir::{IrCompilerConfig, IrFunction};
use z42_abi::layout::{HelperSymbol, VmLayout};
use z42_abi::scalar::VCALL_LEAF_PIC_SLOTS;

use crate::imports::{declare_imports, register_symbol_span, HelperIds};
use crate::translate;

/// Owned inline 4-slot `VCall` scalar-leaf PIC allocation pinned for the lifetime of compiled code.
pub(crate) type VCallLeafPicBox = Box<[AtomicU64; VCALL_LEAF_PIC_SLOTS]>;

pub(crate) const CALL_IC_APPEND: u8 = 1;
pub(crate) const CALL_IC_INDEX_GET: u8 = 2;

/// Per-call-site inline monomorphic 2-arg call IC (`GuardedAppend` or `GuardedIndexGet`)
/// pinned for the lifetime of compiled code.
///
/// Published by `jit_call_append` once the callee's barriers are settled: `ready_ptr` and
/// `epoch_ptr` are written before `mono` is published with `Release` ordering so inline code
/// reading `mono` with `Acquire` observes initialized barrier pointers. `kind` is immutable
/// after allocation and distinguishes append vs index-get inline sites.
#[repr(C)]
pub(crate) struct JitAppendIc {
    pub(crate) mono: AtomicU64,
    pub(crate) ready_ptr: AtomicPtr<c_void>,
    pub(crate) epoch_ptr: AtomicPtr<c_void>,
    pub(crate) kind: u8,
}

impl JitAppendIc {
    pub(crate) const READY_PTR_OFFSET: i32 = 8;
    pub(crate) const EPOCH_PTR_OFFSET: i32 = 16;

    const _ASSERT_LAYOUT: () = {
        assert!(core::mem::offset_of!(Self, mono) == 0);
        assert!(core::mem::offset_of!(Self, ready_ptr) == Self::READY_PTR_OFFSET as usize);
        assert!(core::mem::offset_of!(Self, epoch_ptr) == Self::EPOCH_PTR_OFFSET as usize);
    };

    pub(crate) fn new(kind: u8) -> Self {
        Self {
            mono: AtomicU64::new(MONO_EMPTY),
            ready_ptr: AtomicPtr::new(core::ptr::null_mut()),
            epoch_ptr: AtomicPtr::new(core::ptr::null_mut()),
            kind,
        }
    }
}

/// Mutable Cranelift compilation state: compiles `IrFunction` to native code on demand.
pub(crate) struct LazyCompiler {
    jit: std::mem::ManuallyDrop<JITModule>,
    helper_ids: HelperIds,
    layout: VmLayout,
    codegen_ctx: Context,
    fb_ctx: FunctionBuilderContext,
    profile: bool,
    debug_promote: bool,
    /// Heap-pinned PIC tables referenced by compiled machine code; dropped only after
    /// `Drop::drop` releases `jit`'s executable mappings.
    vcall_leaf_pics: Vec<VCallLeafPicBox>,
    /// Heap-pinned guarded-append site ICs referenced by compiled code; dropped only after
    /// `Drop::drop` releases `jit`'s executable mappings.
    append_ics: Vec<Box<JitAppendIc>>,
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
        use cranelift_codegen::settings::Configurable as _;
        let mut flags = cranelift_codegen::settings::builder();
        flags
            .set(
                "enable_verifier",
                if cfg!(debug_assertions) { "true" } else { "false" },
            )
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
            profile: config.profile != 0,
            debug_promote: config.debug_promote != 0,
            vcall_leaf_pics: Vec::new(),
            append_ics: Vec::new(),
            #[cfg(test)]
            finalized: Vec::new(),
        })
    }

    pub(crate) fn compile_fn(
        &mut self,
        func: &IrFunction,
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

        let entry_mode = match osr_entry {
            None => translate::EntryMode::Normal,
            Some(k) => translate::EntryMode::Osr(k),
        };
        #[cfg(test)]
        let mut body_len = 0;
        let res = translate::translate_function(
            &mut self.jit,
            &mut self.codegen_ctx,
            &mut self.fb_ctx,
            &self.helper_ids,
            &self.layout,
            &mut self.vcall_leaf_pics,
            &mut self.append_ics,
            func,
            func_id,
            entry_mode,
            self.debug_promote,
            #[cfg(test)]
            &mut body_len,
        );
        self.jit.clear_context(&mut self.codegen_ctx);
        let _ = res?;
        self.jit
            .finalize_definitions()
            .map_err(|e| format!("finalize {sym_name}: {e}"))?;

        let ptr = self.jit.get_finalized_function(func_id);
        #[cfg(test)]
        self.finalized.push(tests::Body { osr_entry, start: ptr as usize, len: body_len });
        Ok(ptr)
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
        let func_id = self
            .jit
            .declare_function(&sym_name, Linkage::Local, &sig)
            .map_err(|e| format!("declare {sym_name}: {e}"))?;

        if self.profile {
            eprintln!("[JIT PROFILE] async-resume-compile {name}");
        }

        #[cfg(test)]
        let mut body_len = 0;
        let res = translate::translate_function(
            &mut self.jit,
            &mut self.codegen_ctx,
            &mut self.fb_ctx,
            &self.helper_ids,
            &self.layout,
            &mut self.vcall_leaf_pics,
            &mut self.append_ics,
            func,
            func_id,
            translate::EntryMode::AsyncResume,
            self.debug_promote,
            #[cfg(test)]
            &mut body_len,
        );
        self.jit.clear_context(&mut self.codegen_ctx);
        let sites = res?;
        self.jit
            .finalize_definitions()
            .map_err(|e| format!("finalize {sym_name}: {e}"))?;

        let code_ptr = self.jit.get_finalized_function(func_id);
        #[cfg(test)]
        self.finalized.push(tests::Body {
            osr_entry: None,
            start: code_ptr as usize,
            len: body_len,
        });
        Ok((code_ptr, sites.into_boxed_slice()))
    }
}

#[cfg(test)]
#[path = "compiler_tests.rs"]
mod tests;
