//! Ahead-of-Time execution tier (`AotTier`), AOT+JIT fallback tier (`CompositeTier`),
//! and top-level `ExecMode::Aot` engine (`AotEngine`).

use core::ffi::c_void;
use std::sync::atomic::AtomicU32;
use std::sync::Arc;

use anyhow::{bail, Result};
use z42_abi::component::{
    AbiAotBoundFunc, AotEngineApi, ComponentStatus, Z42AotImageDescriptor,
    Z42_AOT_IMAGE_ABI_VERSION, Z42_AOT_IMAGE_MAGIC,
};
use z42_abi::types::{
    AbiExecOutcome, AbiOpaqueSpan, AbiOsrState, AbiTierTargetKind, AbiTryStatus, AbiValue,
    EngineHandle, InstanceHandle,
};
use z42_rs::engine::layout::VM_LAYOUT_VERSION;

use crate::exec::call::{args::CallArgs, outcome::ExecOutcome};
use crate::metadata::{Function, Module};
use crate::object::Value;
use crate::vm::VmContext;

use super::tier::{OptimizingTier, OsrState, TierBackend, TierTarget};
use super::Engine;

#[inline]
fn reborrow_call_args<'a>(args: &'a CallArgs<'a>) -> CallArgs<'a> {
    match *args {
        CallArgs::Values(v) => CallArgs::Values(v),
        CallArgs::Registers { regs, indices } => CallArgs::Registers { regs, indices },
        CallArgs::Receiver {
            receiver,
            regs,
            indices,
        } => CallArgs::Receiver {
            receiver,
            regs,
            indices,
        },
    }
}

/// Engine-agnostic AOT tier client wrapping a pure C ABI [`AotEngineApi`] instance (`z42-aot`).
pub(crate) struct AotTier {
    api: AotEngineApi,
    handle: EngineHandle,
    module: *const Module,
    /// When `true` (`ExecMode::Aot` / `full-aot`), any function lacking compiled AOT code
    /// fails explicitly instead of falling back to JIT or the baseline interpreter.
    strict: bool,
}

// SAFETY: `AotEngineApi` contract guarantees thread-safe concurrent access on `handle`;
// `EngineRegistry` retains component and sidecar `code_leases` until after `tier` drops.
unsafe impl Send for AotTier {}
unsafe impl Sync for AotTier {}

impl Drop for AotTier {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            unsafe { (self.api.destroy_engine)(self.handle) };
            self.handle = core::ptr::null_mut();
        }
    }
}

impl AotTier {
    pub(crate) fn create(
        api: AotEngineApi,
        instance: InstanceHandle,
        ctx: &VmContext,
        module: &Module,
        strict: bool,
    ) -> Result<Self> {
        let mut handle: EngineHandle = core::ptr::null_mut();
        let st = unsafe {
            (api.create_engine)(
                instance,
                (ctx as *const VmContext).cast::<c_void>(),
                (module as *const Module).cast::<c_void>(),
                &mut handle,
            )
        };
        if st != ComponentStatus::OK || handle.is_null() {
            bail!("AOT engine create_engine failed: status {}", st.0);
        }
        let module_ptr = unsafe { (api.module_of)(handle).cast::<Module>() };
        Ok(Self {
            api,
            handle,
            module: if module_ptr.is_null() {
                module as *const Module
            } else {
                module_ptr
            },
            strict,
        })
    }

    #[inline(always)]
    pub(crate) fn module_ptr(&self) -> *const Module {
        self.module
    }

    #[inline(always)]
    pub(crate) fn is_strict(&self) -> bool {
        self.strict
    }

    fn attach_raw(
        &self,
        ctx: &VmContext,
        expected_hash: &[u8; 16],
        desc: *const Z42AotImageDescriptor,
        bound: &[AbiAotBoundFunc],
    ) -> Result<()> {
        unsafe extern "C" fn collect_err(err_ctx: *mut c_void, ptr: *const u8, len: usize) {
            if !err_ctx.is_null() && len > 0 && !ptr.is_null() {
                let out = unsafe { &mut *err_ctx.cast::<String>() };
                let slice = unsafe { core::slice::from_raw_parts(ptr, len) };
                *out = String::from_utf8_lossy(slice).into_owned();
            }
        }

        let mut err_msg = String::new();
        let st = unsafe {
            (self.api.attach_image)(
                self.handle,
                (ctx as *const VmContext).cast::<c_void>(),
                expected_hash.as_ptr(),
                desc,
                bound.as_ptr(),
                bound.len(),
                collect_err,
                (&mut err_msg as *mut String).cast::<c_void>(),
            )
        };
        if st != ComponentStatus::OK {
            if err_msg.is_empty() {
                bail!("AOT attach_image failed with status {}", st.0);
            }
            bail!("{err_msg}");
        }
        Ok(())
    }

    /// Validate `desc` against `expected_hash`, bind matching package functions `(local_fn_idx, fn_id, &Function)`,
    /// and attach the image to this VM's `AotRuntime`. Any header, hash, or function mismatch fails explicitly.
    pub(crate) unsafe fn attach_package_image<'a>(
        &self,
        ctx: &VmContext,
        pkg_label: &str,
        expected_hash: &[u8; 16],
        desc: *const Z42AotImageDescriptor,
        funcs: impl IntoIterator<Item = (u32, u32, &'a Function)>,
    ) -> Result<()> {
        if desc.is_null() {
            bail!("AOT image descriptor for `{pkg_label}` is null");
        }
        let d = unsafe { &*desc };
        // Guard ABI header and package hash before reading `d.funcs_ptr`; delegate mismatches
        // to `attach_raw` so `z42-aot`'s canonical validator produces the exact diagnostic.
        if d.magic != Z42_AOT_IMAGE_MAGIC
            || d.abi_version != Z42_AOT_IMAGE_ABI_VERSION
            || d.vm_layout_version != VM_LAYOUT_VERSION
            || &d.pkg_hash != expected_hash
            || (d.funcs_len > 0 && d.funcs_ptr.is_null())
        {
            return self
                .attach_raw(ctx, expected_hash, desc, &[])
                .map_err(|e| anyhow::anyhow!("attaching AOT image for `{pkg_label}`: {e}"));
        }

        let entries = if d.funcs_len == 0 {
            &[]
        } else {
            unsafe { core::slice::from_raw_parts(d.funcs_ptr, d.funcs_len) }
        };

        let mut by_local: rustc_hash::FxHashMap<u32, (u32, &z42_abi::component::Z42AotFuncEntry)> =
            rustc_hash::FxHashMap::with_capacity_and_hasher(entries.len(), Default::default());
        for (entry_idx, fe) in entries.iter().enumerate() {
            if by_local.insert(fe.local_fn_idx, (entry_idx as u32, fe)).is_some() {
                bail!(
                    "AOT image for `{pkg_label}` has duplicate local_fn_idx {}",
                    fe.local_fn_idx
                );
            }
        }

        let epoch_ptr = ctx
            .core()
            .runtime()
            .cctors
            .barrier_epoch_ptr()
            .cast::<c_void>();
        let mut bound = Vec::with_capacity(entries.len());
        for (local_idx, fn_id, func) in funcs {
            let Some(&(entry_idx, fe)) = by_local.get(&local_idx) else {
                continue;
            };
            let fe_name: &[u8] = if fe.name_len == 0 {
                &[]
            } else if fe.name_ptr.is_null() {
                bail!(
                    "AOT image for `{pkg_label}` has null function name pointer at entry {entry_idx}"
                );
            } else {
                unsafe { core::slice::from_raw_parts(fe.name_ptr, fe.name_len) }
            };
            if fe_name != func.name.as_bytes() {
                bail!(
                    "AOT image function mismatch in `{pkg_label}` at local_fn_idx {local_idx}: \
                     package has `{}`, AOT image has `{}`",
                    func.name,
                    String::from_utf8_lossy(fe_name)
                );
            }
            bound.push(AbiAotBoundFunc {
                entry_index: entry_idx,
                fn_id,
                func: (func as *const Function).cast::<c_void>(),
                call_init_ready_ptr: (&func.call_init_ready as *const AtomicU32).cast::<c_void>(),
                barrier_epoch_ptr: epoch_ptr,
            });
        }

        self.attach_raw(ctx, expected_hash, desc, &bound)
            .map_err(|e| anyhow::anyhow!("attaching AOT image for `{pkg_label}`: {e}"))
    }

    pub(crate) fn try_invoke_entry(
        &self,
        ctx: &VmContext,
        module: &Module,
        func: &Function,
        args: &[Value],
    ) -> Option<Result<ExecOutcome>> {
        let abi_args = crate::exec::services::encode_call_args(CallArgs::Values(args));
        let mut out = AbiExecOutcome::VOID;
        let status = unsafe {
            (self.api.try_invoke_entry)(
                self.handle,
                (ctx as *const VmContext).cast::<c_void>(),
                (module as *const Module).cast::<c_void>(),
                (func as *const Function).cast::<c_void>(),
                &abi_args,
                &mut out,
            )
        };
        match status {
            AbiTryStatus::Fallthrough => None,
            AbiTryStatus::Handled => Some(crate::exec::services::decode_outcome(ctx, out)),
        }
    }
}

impl TierBackend for AotTier {
    fn osr_threshold(&self) -> u32 {
        0
    }

    fn raw_aot_engine(&self) -> *const c_void {
        self.handle.cast_const()
    }

    fn module_ptr(&self) -> *const Module {
        self.module
    }

    fn invoke_from_native(
        &self,
        ctx: &VmContext,
        site_id: usize,
        args: &CallArgs<'_>,
        method_type_args: &[Arc<str>],
    ) -> Option<Result<ExecOutcome>> {
        let abi_args = crate::exec::services::encode_call_args(reborrow_call_args(args));
        let mta = AbiOpaqueSpan {
            ptr: method_type_args.as_ptr().cast::<c_void>(),
            len: method_type_args.len(),
        };
        let mut out = AbiExecOutcome::VOID;
        let status = unsafe {
            (self.api.try_invoke_tiered)(
                self.handle,
                (ctx as *const VmContext).cast::<c_void>(),
                AbiTierTargetKind::SiteId,
                site_id,
                core::ptr::null(),
                &abi_args,
                mta,
                &mut out,
            )
        };
        match status {
            AbiTryStatus::Fallthrough => {
                if self.strict {
                    Some(Err(anyhow::anyhow!(
                        "full-aot: callee site #{site_id} has no compiled AOT code \
                         (fallback to JIT/interpreter is disabled)"
                    )))
                } else {
                    None
                }
            }
            AbiTryStatus::Handled => Some(crate::exec::services::decode_outcome(ctx, out)),
        }
    }

    fn try_resume_frame(
        &self,
        ctx: &VmContext,
        func: &Function,
        resume_block: u32,
        resume_instr: u32,
        regs: &[AbiValue],
        frame_id: u32,
        mta: AbiOpaqueSpan,
    ) -> Option<Result<ExecOutcome>> {
        let abi_state = AbiOsrState {
            regs_ptr: regs.as_ptr(),
            regs_len: regs.len(),
            method_type_args: mta,
            frame_id,
            has_ref_writebacks: 0,
            _pad: [0; 3],
        };
        let mut out = AbiExecOutcome::VOID;
        let status = unsafe {
            (self.api.try_resume_frame)(
                self.handle,
                (ctx as *const VmContext).cast::<c_void>(),
                (func as *const Function).cast::<c_void>(),
                resume_block,
                resume_instr,
                &abi_state,
                &mut out,
            )
        };
        match status {
            AbiTryStatus::Fallthrough => {
                if self.strict {
                    Some(Err(anyhow::anyhow!(
                        "full-aot: async resume for `{}` has no compiled AOT entry \
                         (fallback to JIT/interpreter is disabled)",
                        func.name
                    )))
                } else {
                    None
                }
            }
            AbiTryStatus::Handled => Some(crate::exec::services::decode_outcome(ctx, out)),
        }
    }

    fn invoke(
        &self,
        ctx: &VmContext,
        target: TierTarget<'_>,
        args: CallArgs<'_>,
        method_type_args: &[Arc<str>],
    ) -> Option<Result<ExecOutcome>> {
        let (target_kind, site_id, func_ptr, target_name) = match target {
            TierTarget::Site(id) => (AbiTierTargetKind::SiteId, id, core::ptr::null(), None),
            TierTarget::Existing(func) => (
                AbiTierTargetKind::ExistingFunc,
                0,
                (func as *const Function).cast::<c_void>(),
                Some(func.name.as_str()),
            ),
        };
        let abi_args = crate::exec::services::encode_call_args(args);
        let mta = AbiOpaqueSpan {
            ptr: method_type_args.as_ptr().cast::<c_void>(),
            len: method_type_args.len(),
        };
        let mut out = AbiExecOutcome::VOID;
        let status = unsafe {
            (self.api.try_invoke_tiered)(
                self.handle,
                (ctx as *const VmContext).cast::<c_void>(),
                target_kind,
                site_id,
                func_ptr,
                &abi_args,
                mta,
                &mut out,
            )
        };
        match status {
            AbiTryStatus::Fallthrough => {
                if self.strict {
                    let what = match target_name {
                        Some(name) => format!("function `{name}`"),
                        None => format!("callee site #{site_id}"),
                    };
                    Some(Err(anyhow::anyhow!(
                        "full-aot: {what} has no compiled AOT code \
                         (fallback to JIT/interpreter is disabled)"
                    )))
                } else {
                    None
                }
            }
            AbiTryStatus::Handled => Some(crate::exec::services::decode_outcome(ctx, out)),
        }
    }

    fn osr(
        &self,
        _ctx: &VmContext,
        _func: &Function,
        _header: usize,
        _state: OsrState<'_>,
    ) -> Option<Result<ExecOutcome>> {
        None
    }
}

/// Composite tier combining primary AOT native execution with online JIT fallback
/// (`--mode aot-jit` / `ExecMode::AotJit`).
pub(crate) struct CompositeTier {
    pub(crate) aot: AotTier,
    pub(crate) jit: OptimizingTier,
}

impl TierBackend for CompositeTier {
    fn osr_threshold(&self) -> u32 {
        self.jit.osr_threshold()
    }

    fn raw_engine(&self) -> *const c_void {
        self.jit.raw_engine()
    }

    fn raw_aot_engine(&self) -> *const c_void {
        self.aot.raw_aot_engine()
    }

    fn module_ptr(&self) -> *const Module {
        self.aot.module_ptr()
    }

    fn invoke_from_native(
        &self,
        ctx: &VmContext,
        site_id: usize,
        args: &CallArgs<'_>,
        method_type_args: &[Arc<str>],
    ) -> Option<Result<ExecOutcome>> {
        self.aot
            .invoke_from_native(ctx, site_id, args, method_type_args)
            .or_else(|| self.jit.invoke_from_native(ctx, site_id, args, method_type_args))
    }

    fn try_resume_frame(
        &self,
        ctx: &VmContext,
        func: &Function,
        resume_block: u32,
        resume_instr: u32,
        regs: &[AbiValue],
        frame_id: u32,
        mta: AbiOpaqueSpan,
    ) -> Option<Result<ExecOutcome>> {
        self.aot
            .try_resume_frame(ctx, func, resume_block, resume_instr, regs, frame_id, mta)
            .or_else(|| {
                self.jit
                    .try_resume_frame(ctx, func, resume_block, resume_instr, regs, frame_id, mta)
            })
    }

    fn invoke(
        &self,
        ctx: &VmContext,
        target: TierTarget<'_>,
        args: CallArgs<'_>,
        method_type_args: &[Arc<str>],
    ) -> Option<Result<ExecOutcome>> {
        if let Some(res) =
            self.aot
                .invoke(ctx, target, reborrow_call_args(&args), method_type_args)
        {
            return Some(res);
        }
        self.jit.invoke(ctx, target, args, method_type_args)
    }

    fn osr(
        &self,
        ctx: &VmContext,
        func: &Function,
        header: usize,
        state: OsrState<'_>,
    ) -> Option<Result<ExecOutcome>> {
        self.jit.osr(ctx, func, header, state)
    }
}

pub(super) static AOT_ENGINE: AotEngine = AotEngine;
pub(super) struct AotEngine;

impl Engine for AotEngine {
    fn invoke(
        &self,
        ctx: &VmContext,
        module: &Module,
        func: &Function,
        args: CallArgs<'_>,
        type_args: &[Arc<str>],
    ) -> Result<ExecOutcome> {
        let CallArgs::Values(values) = args else {
            bail!("AOT mode entry requires value arguments");
        };
        anyhow::ensure!(
            type_args.is_empty(),
            "AOT mode entry does not accept open method type arguments"
        );
        crate::exec::refresh_tier(ctx);
        let tier = ctx
            .core()
            .exec()
            .engines
            .tier()
            .ok_or_else(|| anyhow::anyhow!("AOT tier is not installed on this VM"))?;

        if let Some(aot) = tier.backend::<AotTier>() {
            anyhow::ensure!(
                std::ptr::eq(aot.module_ptr(), module),
                "AOT: this VM already bound AOT execution to module `{}`",
                unsafe { &*aot.module_ptr() }.name
            );
            if let Some(res) = aot.try_invoke_entry(ctx, module, func, values) {
                return res;
            }
            if aot.is_strict() {
                bail!(
                    "full-aot: entry function `{}` has no compiled AOT code \
                     (fallback to JIT/interpreter is disabled)",
                    func.name
                );
            }
            return crate::exec::invoke_args(ctx, module, func, CallArgs::Values(values), &[]);
        }

        if let Some(comp) = tier.backend::<CompositeTier>() {
            anyhow::ensure!(
                std::ptr::eq(comp.aot.module_ptr(), module),
                "AOT: this VM already bound AOT execution to module `{}`",
                unsafe { &*comp.aot.module_ptr() }.name
            );
            if let Some(res) = comp.aot.try_invoke_entry(ctx, module, func, values) {
                return res;
            }
            return comp.jit.invoke_entry(ctx, module, func, values);
        }

        bail!("AOT: unexpected tier backend installed on this VM")
    }
}
