//! Per-VM lazy Cranelift compiler owned by the optimizing engine.

use core::ffi::c_void;
use core::sync::atomic::{AtomicPtr, AtomicU32, AtomicU64};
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
use z42_rs::engine::append::MONO_EMPTY;
use z42_rs::engine::ir::{IrCompilerConfig, IrFunction};
use z42_rs::engine::layout::{HelperSymbol, VmLayout};
use z42_rs::engine::scalar::VCALL_LEAF_PIC_SLOTS;

use crate::imports::{declare_imports, register_symbol_span, HelperIds};
use crate::translate;

/// Owned inline 4-slot `VCall` scalar-leaf PIC allocation pinned for the lifetime of compiled code.
pub(crate) type VCallLeafPicBox = Box<[AtomicU64; VCALL_LEAF_PIC_SLOTS]>;

pub(crate) const CALL_IC_APPEND: u8 = 1;
pub(crate) const CALL_IC_INDEX_GET: u8 = 2;
pub(crate) const CALL_IC_GUARDED_FIELD: u8 = 3;
pub(crate) const CALL_IC_GUARDED_KEY: u8 = 4;

/// Per-call-site inline monomorphic call IC (`GuardedAppend`, `GuardedIndexGet`,
/// `GuardedFieldGet`, or `GuardedKeyGet`) pinned for the lifetime of compiled code.
///
/// Published once the callee's barriers are settled: auxiliary fields (`ready_ptr`,
/// `epoch_ptr`, `tag_guard`, `extra`) are written before `mono` is published with
/// `Release` ordering so inline code reading `mono` with `Acquire` observes initialized
/// metadata. `kind` is immutable after allocation.
#[repr(C)]
pub(crate) struct JitAppendIc {
    pub(crate) mono: AtomicU64,
    pub(crate) ready_ptr: AtomicPtr<c_void>,
    pub(crate) epoch_ptr: AtomicPtr<c_void>,
    pub(crate) tag_guard: AtomicU64,
    pub(crate) extra: AtomicU64,
    pub(crate) kind: u8,
}

impl JitAppendIc {
    pub(crate) const READY_PTR_OFFSET: i32 = 8;
    pub(crate) const EPOCH_PTR_OFFSET: i32 = 16;
    pub(crate) const TAG_GUARD_OFFSET: i32 = 24;
    pub(crate) const EXTRA_OFFSET: i32 = 32;

    const _ASSERT_LAYOUT: () = {
        assert!(core::mem::offset_of!(Self, mono) == 0);
        assert!(core::mem::offset_of!(Self, ready_ptr) == Self::READY_PTR_OFFSET as usize);
        assert!(core::mem::offset_of!(Self, epoch_ptr) == Self::EPOCH_PTR_OFFSET as usize);
        assert!(core::mem::offset_of!(Self, tag_guard) == Self::TAG_GUARD_OFFSET as usize);
        assert!(core::mem::offset_of!(Self, extra) == Self::EXTRA_OFFSET as usize);
    };

    pub(crate) fn new(kind: u8) -> Self {
        Self {
            mono: AtomicU64::new(MONO_EMPTY),
            ready_ptr: AtomicPtr::new(core::ptr::null_mut()),
            epoch_ptr: AtomicPtr::new(core::ptr::null_mut()),
            tag_guard: AtomicU64::new(0),
            extra: AtomicU64::new(0),
            kind,
        }
    }
}

pub(crate) const TYPE_CHECK_IC_SLOTS: usize = 16;

/// Immutable heap-pinned entry for erased generic instances (`OBJ_META_BIT != 0`, even interned
/// `TypeArgs` pointer). Published via a `Release` pointer store into
/// [`JitTypeCheckIc::generic_slots`]; JIT readers follow the pointer (hardware address dependency
/// on x86-64 and ARM64) with zero memory fences.
#[repr(C)]
pub(crate) struct JitGenericTypeCheckEntry {
    pub(crate) meta_ptr: u64,
    pub(crate) tid: u32,
    pub(crate) matched: u8,
}

impl JitGenericTypeCheckEntry {
    pub(crate) const META_PTR_OFFSET: i32 = 0;
    pub(crate) const TID_OFFSET: i32 = 8;
    pub(crate) const MATCHED_OFFSET: i32 = 12;

    const _ASSERT_LAYOUT: () = {
        assert!(core::mem::offset_of!(Self, meta_ptr) == Self::META_PTR_OFFSET as usize);
        assert!(core::mem::offset_of!(Self, tid) == Self::TID_OFFSET as usize);
        assert!(core::mem::offset_of!(Self, matched) == Self::MATCHED_OFFSET as usize);
    };
}

/// Per-site 16-slot type-check IC for `IsInstance` / `AsCast`, pinned for the
/// lifetime of compiled code.
///
/// - `plain_slots[tid & 15]`: single-word direct-mapped `AtomicU64` for ordinary objects
///   (`OBJ_META_BIT == 0`), storing `((tid as u64 + 1) << 1) | u64::from(matched)` (`0` = empty).
///   Single aligned 64-bit load/store cannot tear on x86-64 or ARM64.
/// - `generic_slots`: 16-slot open-addressed write-once `AtomicPtr` table (Fibonacci-mixed
///   `meta_ptr` + bounded linear probing) to immutable [`JitGenericTypeCheckEntry`] nodes for
///   erased generic instances (`OBJ_META_BIT != 0` with even interned `TypeArgs` pointer).
///   Freed on `Drop` after executable mappings are released.
#[repr(C, align(64))]
pub(crate) struct JitTypeCheckIc {
    pub(crate) plain_slots: [AtomicU64; TYPE_CHECK_IC_SLOTS],
    pub(crate) generic_slots: [AtomicPtr<JitGenericTypeCheckEntry>; TYPE_CHECK_IC_SLOTS],
}

impl JitTypeCheckIc {
    pub(crate) const PLAIN_SLOTS_OFFSET: i32 = 0;
    pub(crate) const GENERIC_SLOTS_OFFSET: i32 = (TYPE_CHECK_IC_SLOTS * 8) as i32;
    pub(crate) const GENERIC_HASH_MUL: u64 = 0x9E37_79B9_7F4A_7C15;

    const _ASSERT_LAYOUT: () = {
        assert!(core::mem::offset_of!(Self, plain_slots) == Self::PLAIN_SLOTS_OFFSET as usize);
        assert!(core::mem::offset_of!(Self, generic_slots) == Self::GENERIC_SLOTS_OFFSET as usize);
    };

    pub(crate) fn new() -> Self {
        Self {
            plain_slots: core::array::from_fn(|_| AtomicU64::new(0)),
            generic_slots: core::array::from_fn(|_| AtomicPtr::new(core::ptr::null_mut())),
        }
    }

    #[inline]
    pub(crate) fn generic_slot_index(tid: u32, meta_ptr: u64) -> usize {
        let mixed = meta_ptr.wrapping_mul(Self::GENERIC_HASH_MUL) >> 60;
        ((tid as u64 ^ mixed) as usize) & (TYPE_CHECK_IC_SLOTS - 1)
    }

    #[inline]
    pub(crate) fn insert_plain(&self, tid: u32, matched: bool) {
        let idx = (tid as usize) & (TYPE_CHECK_IC_SLOTS - 1);
        let word = (((tid as u64) + 1) << 1) | u64::from(matched);
        self.plain_slots[idx].store(word, core::sync::atomic::Ordering::Relaxed);
    }

    #[inline]
    pub(crate) fn insert_generic(&self, tid: u32, meta_ptr: u64, matched: bool) {
        use core::sync::atomic::Ordering;

        let start = Self::generic_slot_index(tid, meta_ptr);
        let mut pending: *mut JitGenericTypeCheckEntry = core::ptr::null_mut();
        for step in 0..TYPE_CHECK_IC_SLOTS {
            let idx = (start + step) & (TYPE_CHECK_IC_SLOTS - 1);
            let mut cur = self.generic_slots[idx].load(Ordering::Acquire);
            if cur.is_null() {
                if pending.is_null() {
                    pending = Box::into_raw(Box::new(JitGenericTypeCheckEntry {
                        meta_ptr,
                        tid,
                        matched: u8::from(matched),
                    }));
                }
                match self.generic_slots[idx].compare_exchange(
                    core::ptr::null_mut(),
                    pending,
                    Ordering::Release,
                    Ordering::Acquire,
                ) {
                    Ok(_) => return,
                    Err(actual) => cur = actual,
                }
            }
            // SAFETY: every non-null pointer in `generic_slots` points to an immutable
            // `JitGenericTypeCheckEntry` owned by `self` until `Drop`.
            let entry = unsafe { &*cur };
            if entry.meta_ptr == meta_ptr && entry.tid == tid {
                break;
            }
        }
        if !pending.is_null() {
            // SAFETY: `pending` was never published into any slot.
            unsafe { drop(Box::from_raw(pending)) };
        }
    }
}

impl Drop for JitTypeCheckIc {
    fn drop(&mut self) {
        for slot in &mut self.generic_slots {
            let p = *slot.get_mut();
            if !p.is_null() {
                // SAFETY: each non-null slot owns one `Box::into_raw(Box<JitGenericTypeCheckEntry>)`
                // and `LazyCompiler::drop` unmaps all generated code before fields drop.
                unsafe { drop(Box::from_raw(p)) };
            }
        }
    }
}

/// Per-call-site inline direct JIT-to-JIT call IC pinned for the lifetime of compiled code.
///
/// Published by `jit_call_direct` once the callee compiles with matching arity and settled
/// barriers: `func`, `ready_ptr`, `epoch_ptr`, and `frame_len` are written before `code_ptr`
/// is published with `Release` ordering so inline code loading `code_ptr` with `Acquire`
/// observes all initialized metadata.
#[repr(C)]
pub(crate) struct JitDirectCallIc {
    pub(crate) code_ptr: AtomicPtr<u8>,
    pub(crate) func: AtomicPtr<c_void>,
    pub(crate) ready_ptr: AtomicPtr<c_void>,
    pub(crate) epoch_ptr: AtomicPtr<c_void>,
    pub(crate) frame_len: AtomicU32,
    /// Concrete receiver `TypeId` for `VCall` sites; `u32::MAX` while unclaimed or for direct `Call`.
    pub(crate) expected_tid: AtomicU32,
}

impl JitDirectCallIc {
    pub(crate) const FUNC_OFFSET: i32 = 8;
    pub(crate) const READY_PTR_OFFSET: i32 = 16;
    pub(crate) const EPOCH_PTR_OFFSET: i32 = 24;
    pub(crate) const FRAME_LEN_OFFSET: i32 = 32;
    pub(crate) const EXPECTED_TID_OFFSET: i32 = 36;
    pub(crate) const STRIDE: i32 = 40;

    const _ASSERT_LAYOUT: () = {
        assert!(core::mem::size_of::<Self>() == Self::STRIDE as usize);
        assert!(core::mem::offset_of!(Self, code_ptr) == 0);
        assert!(core::mem::offset_of!(Self, func) == Self::FUNC_OFFSET as usize);
        assert!(core::mem::offset_of!(Self, ready_ptr) == Self::READY_PTR_OFFSET as usize);
        assert!(core::mem::offset_of!(Self, epoch_ptr) == Self::EPOCH_PTR_OFFSET as usize);
        assert!(core::mem::offset_of!(Self, frame_len) == Self::FRAME_LEN_OFFSET as usize);
        assert!(core::mem::offset_of!(Self, expected_tid) == Self::EXPECTED_TID_OFFSET as usize);
    };

    pub(crate) fn new() -> Self {
        Self {
            code_ptr: AtomicPtr::new(core::ptr::null_mut()),
            func: AtomicPtr::new(core::ptr::null_mut()),
            ready_ptr: AtomicPtr::new(core::ptr::null_mut()),
            epoch_ptr: AtomicPtr::new(core::ptr::null_mut()),
            frame_len: AtomicU32::new(0),
            expected_tid: AtomicU32::new(u32::MAX),
        }
    }
}

/// Two-slot bimorphic direct JIT-to-JIT call IC for non-leaf `VCall` sites.
#[repr(C)]
pub(crate) struct JitVCallDirectIc {
    pub(crate) slots: [JitDirectCallIc; 2],
}

impl JitVCallDirectIc {
    pub(crate) const SLOT1_OFFSET: i32 = JitDirectCallIc::STRIDE;

    const _ASSERT_LAYOUT: () = {
        assert!(core::mem::offset_of!(Self, slots) == 0);
        assert!(core::mem::size_of::<Self>() == (JitDirectCallIc::STRIDE as usize) * 2);
    };

    pub(crate) fn new() -> Self {
        Self {
            slots: [JitDirectCallIc::new(), JitDirectCallIc::new()],
        }
    }
}

/// One concrete `TypeId` entry in a [`JitVCallFieldExprPic`].
/// `meta` is published with `Release` after `offsets` is written.
#[repr(C)]
pub(crate) struct JitVCallFieldExprSlot {
    pub(crate) meta: AtomicU64,
    pub(crate) offsets: AtomicU64,
}

impl JitVCallFieldExprSlot {
    pub(crate) const OFFSETS_OFFSET: i32 = 8;
    pub(crate) const STRIDE: i32 = 16;

    const _ASSERT_LAYOUT: () = {
        assert!(core::mem::size_of::<Self>() == Self::STRIDE as usize);
        assert!(core::mem::offset_of!(Self, meta) == 0);
        assert!(core::mem::offset_of!(Self, offsets) == Self::OFFSETS_OFFSET as usize);
    };

    pub(crate) fn new() -> Self {
        Self {
            meta: AtomicU64::new(z42_rs::engine::scalar::FIELD_EXPR_PIC_EMPTY),
            offsets: AtomicU64::new(0),
        }
    }
}

/// Two-slot bimorphic inline field-expression PIC for 0-arg and 1-arg integer `VCall` sites.
#[repr(C)]
pub(crate) struct JitVCallFieldExprPic {
    pub(crate) slots: [JitVCallFieldExprSlot; z42_rs::engine::scalar::FIELD_EXPR_PIC_SLOTS],
}

impl JitVCallFieldExprPic {
    pub(crate) fn new() -> Self {
        Self {
            slots: core::array::from_fn(|_| JitVCallFieldExprSlot::new()),
        }
    }
}

/// Unified ownership arena for all heap-pinned JIT IC/PIC tables referenced by
/// compiled machine code. Declared after `jit` and `code_slab` in [`LazyCompiler`]
/// so executable mappings are unmapped before any IC/PIC box is freed.
#[derive(Default)]
pub(crate) struct IcArena {
    pub(crate) vcall_leaf_pics: Vec<VCallLeafPicBox>,
    pub(crate) append_ics: Vec<Box<JitAppendIc>>,
    pub(crate) type_check_ics: Vec<Box<JitTypeCheckIc>>,
    pub(crate) direct_call_ics: Vec<Box<JitDirectCallIc>>,
    pub(crate) vcall_direct_ics: Vec<Box<JitVCallDirectIc>>,
    pub(crate) vcall_field_expr_pics: Vec<Box<JitVCallFieldExprPic>>,
    pub(crate) array_desc_ics: Vec<Box<std::sync::atomic::AtomicPtr<core::ffi::c_void>>>,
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
            &mut self.jit,
            &mut self.codegen_ctx,
            &mut self.fb_ctx,
            &self.helper_ids,
            &self.layout,
            &mut self.ics,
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
            &mut self.jit,
            &mut self.codegen_ctx,
            &mut self.fb_ctx,
            &self.helper_ids,
            &self.layout,
            &mut self.ics,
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
