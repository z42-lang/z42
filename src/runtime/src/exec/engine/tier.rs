//! Optimizing tier contracts (`TierBackend`, `ActiveTier`, `OptimizingTier`, `JitConfig`).

use std::any::Any;
use anyhow::{bail, Result};
use crate::metadata::{Function, Module};
use crate::object::Value;
use crate::vm::VmContext;
use crate::exec::call::{args::CallArgs, outcome::ExecOutcome};
use super::Engine;

/// A call-site resolve counts toward tier-up; an existing-function divert uses
/// the backend's configured peek policy. Keeping these distinct prevents double counting.
#[derive(Clone, Copy)]
pub enum TierTarget<'a> { Site(usize), Existing(&'a Function) }

pub struct OsrState<'a> {
    pub regs: &'a [Value],
    pub method_type_args: &'a [std::sync::Arc<str>],
    pub frame_id: u32,
    pub has_ref_writebacks: bool,
}

/// Synchronous, thread-local trace for one test activation. A cache hit or
/// compilation alone is not evidence that native code actually ran.
#[cfg(all(test, feature = "jit"))]
pub(crate) mod osr_trace {
    use std::cell::RefCell;

    #[derive(Debug, PartialEq, Eq)]
    pub(crate) enum Event {
        Request { header: usize, back_edges: u32 },
        Rejected,
        CacheHit,
        Handoff,
        Threw,
    }

    thread_local! {
        static TRACE: RefCell<Option<Vec<Event>>> = const { RefCell::new(None) };
    }

    pub(crate) fn record(event: Event) {
        TRACE.with_borrow_mut(|trace| {
            if let Some(events) = trace { events.push(event); }
        });
    }

    pub(crate) fn capture<T>(run: impl FnOnce() -> T) -> (T, Vec<Event>) {
        struct Reset;
        impl Drop for Reset {
            fn drop(&mut self) { TRACE.set(None); }
        }
        assert!(TRACE.with_borrow(Option::is_none));
        let _reset = Reset;
        TRACE.set(Some(Vec::new()));
        let result = run();
        (result, TRACE.take().unwrap())
    }
}

pub trait TierBackend: Any + Send + Sync {
    fn osr_threshold(&self) -> u32;
    fn raw_engine(&self) -> *const core::ffi::c_void {
        core::ptr::null()
    }
    fn raw_aot_engine(&self) -> *const core::ffi::c_void {
        core::ptr::null()
    }
    fn module_ptr(&self) -> *const Module {
        core::ptr::null()
    }
    fn invoke_from_native(
        &self,
        _ctx: &VmContext,
        _site_id: usize,
        _args: &CallArgs<'_>,
        _method_type_args: &[std::sync::Arc<str>],
    ) -> Option<Result<ExecOutcome>> {
        None
    }
    #[allow(clippy::too_many_arguments)]
    fn try_resume_frame(
        &self,
        _ctx: &VmContext,
        _func: &Function,
        _resume_block: u32,
        _resume_instr: u32,
        _regs: &[z42_abi::types::AbiValue],
        _frame_id: u32,
        _mta: z42_abi::types::AbiOpaqueSpan,
    ) -> Option<Result<ExecOutcome>> {
        None
    }
    fn invoke(&self, ctx: &VmContext, target: TierTarget<'_>, args: CallArgs<'_>, method_type_args: &[std::sync::Arc<str>])
        -> Option<Result<ExecOutcome>>;
    fn osr(&self, ctx: &VmContext, func: &Function, header: usize, state: OsrState<'_>)
        -> Option<Result<ExecOutcome>>;
}

/// The stable, neutral header cached by contexts. The boxed backend owns its code;
/// the VM keeps this header alive until every context sharing its core has dropped.
pub struct ActiveTier {
    pub osr_threshold: u32,
    raw_engine: *const core::ffi::c_void,
    raw_aot_engine: *const core::ffi::c_void,
    backend: Box<dyn TierBackend>,
}

// SAFETY: `raw_engine` and `raw_aot_engine` are immutable opaque pointers owned by `backend` (`TierBackend: Send + Sync`).
unsafe impl Send for ActiveTier {}
unsafe impl Sync for ActiveTier {}

impl ActiveTier {
    pub(crate) fn new<T: TierBackend>(backend: T) -> Self {
        Self {
            osr_threshold: backend.osr_threshold(),
            raw_engine: backend.raw_engine(),
            raw_aot_engine: backend.raw_aot_engine(),
            backend: Box::new(backend),
        }
    }
    #[inline]
    pub(crate) fn raw_engine(&self) -> *const core::ffi::c_void {
        self.raw_engine
    }
    #[inline]
    pub(crate) fn raw_aot_engine(&self) -> *const core::ffi::c_void {
        self.raw_aot_engine
    }
    #[inline]
    pub(crate) fn module_ptr(&self) -> *const Module {
        self.backend.module_ptr()
    }
    #[inline]
    pub(crate) fn invoke_from_native(
        &self,
        ctx: &VmContext,
        site_id: usize,
        args: &CallArgs<'_>,
        method_type_args: &[std::sync::Arc<str>],
    ) -> Option<Result<ExecOutcome>> {
        self.backend.invoke_from_native(ctx, site_id, args, method_type_args)
    }
    #[inline]
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn try_resume_frame(
        &self,
        ctx: &VmContext,
        func: &Function,
        resume_block: u32,
        resume_instr: u32,
        regs: &[z42_abi::types::AbiValue],
        frame_id: u32,
        mta: z42_abi::types::AbiOpaqueSpan,
    ) -> Option<Result<ExecOutcome>> {
        self.backend
            .try_resume_frame(ctx, func, resume_block, resume_instr, regs, frame_id, mta)
    }
    #[inline]
    pub fn backend<T: TierBackend>(&self) -> Option<&T> {
        (&*self.backend as &dyn Any).downcast_ref()
    }
    #[inline]
    pub fn invoke(&self, ctx: &VmContext, target: TierTarget<'_>, args: CallArgs<'_>, method_type_args: &[std::sync::Arc<str>])
        -> Option<Result<ExecOutcome>> { self.backend.invoke(ctx, target, args, method_type_args) }
    pub fn osr(&self, ctx: &VmContext, func: &Function, header: usize, state: OsrState<'_>)
        -> Option<Result<ExecOutcome>> { self.backend.osr(ctx, func, header, state) }
}

/// Engine-agnostic optimizing tier client wrapping a pure C ABI [`OptimizingEngineApi`]
/// instance (e.g. `z42-jit`). Core holds no engine internals or native code pages.
pub(crate) struct OptimizingTier {
    api: z42_abi::component::OptimizingEngineApi,
    handle: z42_abi::types::EngineHandle,
    module: *const Module,
    osr_threshold: u32,
}

// SAFETY: `OptimizingEngineApi` contract requires thread-safe concurrent access on `handle`;
// `EngineRegistry` keeps the component's `code_leases` alive until after `tier` drops.
unsafe impl Send for OptimizingTier {}
unsafe impl Sync for OptimizingTier {}

impl Drop for OptimizingTier {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            unsafe { (self.api.destroy_engine)(self.handle) };
            self.handle = core::ptr::null_mut();
        }
    }
}

impl OptimizingTier {
    pub(crate) fn create(
        api: z42_abi::component::OptimizingEngineApi,
        instance: z42_abi::types::InstanceHandle,
        ctx: &VmContext,
        module: &Module,
        config: JitConfig,
    ) -> Result<Self> {
        let cabi_cfg = z42_abi::types::AbiTierConfig {
            threshold: config.threshold,
            osr_threshold: config.osr_threshold,
            interp_tierup: config.interp_tierup,
            profile: u8::from(config.profile),
            debug_promote: u8::from(config.debug_promote),
            _pad: [0; 2],
        };
        let mut handle: z42_abi::types::EngineHandle = core::ptr::null_mut();
        let st = unsafe {
            (api.create_engine)(
                instance,
                (ctx as *const VmContext).cast::<core::ffi::c_void>(),
                (module as *const Module).cast::<core::ffi::c_void>(),
                cabi_cfg,
                &mut handle,
            )
        };
        if st != z42_abi::component::ComponentStatus::OK || handle.is_null() {
            bail!("optimizing engine create_engine failed: status {}", st.0);
        }
        let osr_threshold = unsafe { (api.osr_threshold)(handle) };
        let module_ptr = unsafe { (api.module_of)(handle).cast::<Module>() };
        Ok(Self {
            api,
            handle,
            module: if module_ptr.is_null() { module as *const Module } else { module_ptr },
            osr_threshold,
        })
    }

    #[inline(always)]
    pub(crate) fn module_ptr(&self) -> *const Module {
        self.module
    }

    pub(crate) fn invoke_entry(
        &self,
        ctx: &VmContext,
        module: &Module,
        func: &Function,
        args: &[Value],
    ) -> Result<ExecOutcome> {
        let abi_args = crate::exec::services::encode_call_args(CallArgs::Values(args));
        let mut out = z42_abi::types::AbiExecOutcome::VOID;
        let st = unsafe {
            (self.api.invoke_entry)(
                self.handle,
                (ctx as *const VmContext).cast::<core::ffi::c_void>(),
                (module as *const Module).cast::<core::ffi::c_void>(),
                (func as *const Function).cast::<core::ffi::c_void>(),
                &abi_args,
                &mut out,
            )
        };
        if st != z42_abi::component::ComponentStatus::OK {
            bail!("optimizing engine invoke_entry failed: status {}", st.0);
        }
        crate::exec::services::decode_outcome(ctx, out)
    }

    /// Invoke a tiered callee by `FnId` from a JIT-compiled caller (`obj_new` / `vcall`),
    /// without bumping the interpreter-to-JIT `jit_native_from_interp` counter.
    #[inline]
    pub(crate) fn invoke_from_jit(
        &self,
        ctx: &VmContext,
        site_id: usize,
        args: &CallArgs<'_>,
        method_type_args: &[std::sync::Arc<str>],
    ) -> Option<Result<ExecOutcome>> {
        let reborrowed = match *args {
            CallArgs::Values(v) => CallArgs::Values(v),
            CallArgs::Registers { regs, indices } => CallArgs::Registers { regs, indices },
            CallArgs::Receiver { receiver, regs, indices } => CallArgs::Receiver { receiver, regs, indices },
        };
        let abi_args = crate::exec::services::encode_call_args(reborrowed);
        let mta = z42_abi::types::AbiOpaqueSpan {
            ptr: method_type_args.as_ptr().cast::<core::ffi::c_void>(),
            len: method_type_args.len(),
        };
        let mut out = z42_abi::types::AbiExecOutcome::VOID;
        let status = unsafe {
            (self.api.try_invoke_tiered)(
                self.handle,
                (ctx as *const VmContext).cast::<core::ffi::c_void>(),
                z42_abi::types::AbiTierTargetKind::SiteId,
                site_id,
                core::ptr::null(),
                &abi_args,
                mta,
                &mut out,
            )
        };
        match status {
            z42_abi::types::AbiTryStatus::Fallthrough => None,
            z42_abi::types::AbiTryStatus::Handled => Some(crate::exec::services::decode_outcome(ctx, out)),
        }
    }

    /// Resume a suspended async frame directly in native JIT code via its `resume_entry` jump table.
    #[inline]
    pub(crate) fn try_resume_frame(
        &self,
        ctx: &VmContext,
        func: &Function,
        resume_block: u32,
        resume_instr: u32,
        regs: &[z42_abi::types::AbiValue],
        frame_id: u32,
        mta: z42_abi::types::AbiOpaqueSpan,
    ) -> Option<Result<ExecOutcome>> {
        let abi_state = z42_abi::types::AbiOsrState {
            regs_ptr: regs.as_ptr(),
            regs_len: regs.len(),
            method_type_args: mta,
            frame_id,
            has_ref_writebacks: 0,
            _pad: [0; 3],
        };
        let mut out = z42_abi::types::AbiExecOutcome::VOID;
        let status = unsafe {
            (self.api.try_resume_frame)(
                self.handle,
                (ctx as *const VmContext).cast::<core::ffi::c_void>(),
                (func as *const Function).cast::<core::ffi::c_void>(),
                resume_block,
                resume_instr,
                &abi_state,
                &mut out,
            )
        };
        match status {
            z42_abi::types::AbiTryStatus::Fallthrough => None,
            z42_abi::types::AbiTryStatus::Handled => {
                Some(crate::exec::services::decode_outcome(ctx, out))
            }
        }
    }
}

impl TierBackend for OptimizingTier {
    fn osr_threshold(&self) -> u32 {
        self.osr_threshold
    }

    fn raw_engine(&self) -> *const core::ffi::c_void {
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
        method_type_args: &[std::sync::Arc<str>],
    ) -> Option<Result<ExecOutcome>> {
        OptimizingTier::invoke_from_jit(self, ctx, site_id, args, method_type_args)
    }

    fn try_resume_frame(
        &self,
        ctx: &VmContext,
        func: &Function,
        resume_block: u32,
        resume_instr: u32,
        regs: &[z42_abi::types::AbiValue],
        frame_id: u32,
        mta: z42_abi::types::AbiOpaqueSpan,
    ) -> Option<Result<ExecOutcome>> {
        OptimizingTier::try_resume_frame(
            self,
            ctx,
            func,
            resume_block,
            resume_instr,
            regs,
            frame_id,
            mta,
        )
    }

    fn invoke(
        &self,
        ctx: &VmContext,
        target: TierTarget<'_>,
        args: CallArgs<'_>,
        method_type_args: &[std::sync::Arc<str>],
    ) -> Option<Result<ExecOutcome>> {
        let (target_kind, site_id, func_ptr) = match target {
            TierTarget::Site(id) => (z42_abi::types::AbiTierTargetKind::SiteId, id, core::ptr::null()),
            TierTarget::Existing(func) => (
                z42_abi::types::AbiTierTargetKind::ExistingFunc,
                0,
                (func as *const Function).cast::<core::ffi::c_void>(),
            ),
        };
        let abi_args = crate::exec::services::encode_call_args(args);
        let mta = z42_abi::types::AbiOpaqueSpan {
            ptr: method_type_args.as_ptr().cast::<core::ffi::c_void>(),
            len: method_type_args.len(),
        };
        let mut out = z42_abi::types::AbiExecOutcome::VOID;
        let status = unsafe {
            (self.api.try_invoke_tiered)(
                self.handle,
                (ctx as *const VmContext).cast::<core::ffi::c_void>(),
                target_kind,
                site_id,
                func_ptr,
                &abi_args,
                mta,
                &mut out,
            )
        };
        match status {
            z42_abi::types::AbiTryStatus::Fallthrough => None,
            z42_abi::types::AbiTryStatus::Handled => {
                if out.kind != z42_abi::types::AbiOutcomeKind::InternalError {
                    ctx.counters()
                        .jit_native_from_interp
                        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                }
                Some(crate::exec::services::decode_outcome(ctx, out))
            }
        }
    }

    #[cold]
    #[inline(never)]
    fn osr(
        &self,
        ctx: &VmContext,
        func: &Function,
        header: usize,
        state: OsrState<'_>,
    ) -> Option<Result<ExecOutcome>> {
        if state.has_ref_writebacks {
            return None;
        }
        let abi_state = z42_abi::types::AbiOsrState {
            regs_ptr: state.regs.as_ptr().cast::<z42_abi::types::AbiValue>(),
            regs_len: state.regs.len(),
            method_type_args: z42_abi::types::AbiOpaqueSpan {
                ptr: state.method_type_args.as_ptr().cast::<core::ffi::c_void>(),
                len: state.method_type_args.len(),
            },
            frame_id: state.frame_id,
            has_ref_writebacks: u8::from(state.has_ref_writebacks),
            _pad: [0; 3],
        };
        #[cfg(all(
            test,
            feature = "jit",
            any(target_arch = "x86_64", target_arch = "aarch64"),
            any(
                target_os = "linux",
                target_os = "macos",
                target_os = "windows",
                target_os = "android",
                all(target_os = "ios", target_abi = "sim")
            )
        ))]
        let osr_hits_before = z42_jit::test_hooks::osr_cache_hits();
        let mut out = z42_abi::types::AbiExecOutcome::VOID;
        let status = unsafe {
            (self.api.try_osr)(
                self.handle,
                (ctx as *const VmContext).cast::<core::ffi::c_void>(),
                (func as *const Function).cast::<core::ffi::c_void>(),
                header,
                &abi_state,
                &mut out,
            )
        };
        match status {
            z42_abi::types::AbiTryStatus::Fallthrough => {
                #[cfg(all(test, feature = "jit"))]
                osr_trace::record(osr_trace::Event::Rejected);
                None
            }
            z42_abi::types::AbiTryStatus::Handled => {
                ctx.counters()
                    .jit_native_from_interp
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                #[cfg(all(test, feature = "jit"))]
                {
                    #[cfg(all(
                        test,
                        any(target_arch = "x86_64", target_arch = "aarch64"),
                        any(
                            target_os = "linux",
                            target_os = "macos",
                            target_os = "windows",
                            target_os = "android",
                            all(target_os = "ios", target_abi = "sim")
                        )
                    ))]
                    {
                        if z42_jit::test_hooks::osr_cache_hits() > osr_hits_before {
                            osr_trace::record(osr_trace::Event::CacheHit);
                        }
                    }
                    osr_trace::record(osr_trace::Event::Handoff);
                    if out.kind == z42_abi::types::AbiOutcomeKind::Thrown {
                        osr_trace::record(osr_trace::Event::Threw);
                    }
                }
                Some(crate::exec::services::decode_outcome(ctx, out))
            }
        }
    }
}

/// Install the registered optimizing engine on `ctx`'s VM for `module` (idempotent).
pub(crate) fn install_optimizing_tier<'a>(
    ctx: &'a VmContext,
    module: &Module,
    config: JitConfig,
) -> Result<&'a OptimizingTier> {
    let first_install = ctx.core().exec().engines.tier().is_none();
    let start = std::time::Instant::now();
    if first_install {
        let (api, instance) = ctx.core().exec().engines.optimizing_factory()?;
        let tier = OptimizingTier::create(api, instance, ctx, module, config)?;
        let _ = ctx.core().exec().engines.install_tier(ActiveTier::new(tier));
        ctx.emit_jit_module_compiled(
            module.name.as_str(),
            module.functions.len() as u32,
            start.elapsed().as_micros() as u64,
        );
    }
    let tier = ctx
        .core()
        .exec()
        .engines
        .tier()
        .and_then(ActiveTier::backend::<OptimizingTier>)
        .ok_or_else(|| anyhow::anyhow!("JIT: a different tier backend is installed on this VM"))?;
    crate::exec::refresh_tier(ctx);
    let bound_module = tier.module_ptr();
    anyhow::ensure!(
        std::ptr::eq(bound_module, module),
        "JIT: this VM already runs the JIT for module `{}`",
        unsafe { &*bound_module }.name
    );
    Ok(tier)
}

pub(super) static OPTIMIZING_ENGINE: OptimizingEngine = OptimizingEngine;
pub(super) struct OptimizingEngine;
impl Engine for OptimizingEngine {
    fn invoke(
        &self,
        ctx: &VmContext,
        module: &Module,
        func: &Function,
        args: CallArgs<'_>,
        type_args: &[std::sync::Arc<str>],
    ) -> Result<ExecOutcome> {
        let CallArgs::Values(values) = args else {
            bail!("JIT mode entry requires value arguments");
        };
        anyhow::ensure!(
            type_args.is_empty(),
            "JIT mode entry does not accept open method type arguments"
        );
        let config = ctx.core().exec().engines.jit_config()?;
        let tier = install_optimizing_tier(ctx, module, config)?;
        tier.invoke_entry(ctx, module, func, values)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct JitConfig {
    pub threshold: u32,
    pub osr_threshold: u32,
    pub interp_tierup: u32,
    pub profile: bool,
    pub debug_promote: bool,
}
