//! Per-VM backend contracts. Compilers, code pages and backend frames stay in engines.
use std::any::Any;
use std::sync::OnceLock;
use anyhow::{bail, Result};
use crate::zpkg::ExecMode;
use crate::object::Value;
use crate::metadata::{Function, Module};
use crate::vm::VmContext;
use super::call::{args::CallArgs, outcome::ExecOutcome};

pub trait Engine: Send + Sync {
    fn invoke(&self, ctx: &VmContext, module: &Module, func: &Function,
        args: CallArgs<'_>, type_args: &[String]) -> Result<ExecOutcome>;
}

#[cfg(feature = "debugger-hooks")]
#[derive(Clone, Copy)]
pub struct DebugThread {
    pub id: DebugThreadId,
    pub depth: usize,
}

/// A stable identity of one VM execution context.
#[cfg(feature = "debugger-hooks")]
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct DebugThreadId(pub(crate) u64);

#[cfg(feature = "debugger-hooks")]
impl DebugThreadId {
    pub fn get(self) -> u64 {
        self.0
    }
}

#[cfg(feature = "debugger-hooks")]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StepMode {
    Into,
    Over,
    Out,
}

#[cfg(feature = "debugger-hooks")]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DebugStopReason {
    Pause,
    PauseAll,
    Breakpoint,
    Step,
}

/// Owned register contents. GC and frame-arena references remain opaque.
#[cfg(feature = "debugger-hooks")]
#[derive(Clone, Debug, PartialEq)]
pub enum DebugRegisterValue {
    Null,
    I64(i64),
    F64(f64),
    Bool(bool),
    Char(char),
    String { text: String, truncated: bool },
    Opaque,
}

/// A bounded snapshot of the current interpreter frame's bytecode registers.
#[cfg(feature = "debugger-hooks")]
pub struct DebugRegisters {
    /// The full register count, including entries omitted from the snapshot.
    pub total: usize,
    /// The captured prefix. The index is the bytecode register number.
    pub values: Vec<DebugRegisterValue>,
}

#[cfg(feature = "debugger-hooks")]
impl DebugRegisters {
    pub(crate) fn capture(registers: &[Value]) -> Self {
        const MAX_REGISTERS: usize = 256;
        const MAX_STRING_BYTES: usize = 256;
        let values = registers.iter().take(MAX_REGISTERS).map(|value| {
            match value {
                Value::Null => DebugRegisterValue::Null,
                Value::I64(value) => DebugRegisterValue::I64(*value),
                Value::F64(value) => DebugRegisterValue::F64(*value),
                Value::Bool(value) => DebugRegisterValue::Bool(*value),
                Value::Char(value) => DebugRegisterValue::Char(*value),
                Value::Str(value) => {
                    let text = value.as_str();
                    let end = text.floor_char_boundary(MAX_STRING_BYTES);
                    DebugRegisterValue::String {
                        text: text[..end].to_owned(),
                        truncated: end < text.len(),
                    }
                }
                _ => DebugRegisterValue::Opaque,
            }
        }).collect();
        Self { total: registers.len(), values }
    }
}

#[cfg(feature = "debugger-hooks")]
pub struct DebugSnapshot {
    pub task_id: Option<u64>,
    pub stack: Vec<super::stack::FrameSnapshot>,
    pub registers: DebugRegisters,
}

#[cfg(feature = "debugger-hooks")]
pub trait DebuggerBackend: Send + Sync {
    fn open_session(&self) -> Option<Box<dyn DebuggerController>>;

    fn is_enabled(&self) -> bool;

    /// Decide whether to stop before executing this bytecode position.
    /// Runs on the mutator and must return without waiting for the tool.
    fn stop_reason(
        &self,
        thread: DebugThread,
        lines: &[crate::zpkg::debug::LineEntry],
        block: u32,
        instruction: u32,
    ) -> Option<DebugStopReason>;

    /// Called with the current mutator parked for GC. May wait for a resume
    /// request. The snapshot contains only owned Rust data.
    fn stopped(&self, thread: DebugThread, reason: DebugStopReason, snapshot: DebugSnapshot);

    fn execution_started(&self, thread: DebugThreadId);
    fn execution_finished(&self, thread: DebugThreadId);
}

#[cfg(feature = "debugger-hooks")]
pub trait DebuggerController: Send + Sync {
    fn set_breakpoints(&self, file: String, lines: Vec<u32>);
    fn request_pause(&self);
    fn request_pause_all(&self);
    fn wait_until_all_paused(&self, timeout: std::time::Duration) -> bool;
    fn resume_all(&self);
    fn threads(&self) -> Vec<DebugThreadId>;
    fn request_thread_pause(&self, thread: DebugThreadId) -> bool;
    fn wait_for_stop(&self, timeout: std::time::Duration) -> Option<Box<dyn DebuggerStop>>;
}

#[cfg(feature = "debugger-hooks")]
pub trait DebuggerStop: Send {
    fn snapshot(&self) -> &DebugSnapshot;
    fn reason(&self) -> DebugStopReason;
    fn thread_id(&self) -> DebugThreadId;
    fn arm_step(&mut self, mode: StepMode);
}

/// A call-site resolve counts toward tier-up; an existing-function divert uses
/// the backend's configured peek policy. Keeping these distinct prevents double counting.
pub enum TierTarget<'a> { Site(usize), Existing(&'a Function) }

pub struct OsrState<'a> {
    pub regs: &'a [Value],
    pub method_type_args: &'a [String],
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
    fn invoke(&self, ctx: &VmContext, target: TierTarget<'_>, args: CallArgs<'_>, method_type_args: &[String])
        -> Option<Result<ExecOutcome>>;
    fn osr(&self, ctx: &VmContext, func: &Function, header: usize, state: OsrState<'_>)
        -> Option<Result<ExecOutcome>>;
}

/// The stable, neutral header cached by contexts. The boxed backend owns its code;
/// the VM keeps this header alive until every context sharing its core has dropped.
pub struct TierApi {
    pub osr_threshold: u32,
    raw_engine: *const core::ffi::c_void,
    backend: Box<dyn TierBackend>,
}

// SAFETY: `raw_engine` is an immutable opaque pointer owned by `backend` (`TierBackend: Send + Sync`).
unsafe impl Send for TierApi {}
unsafe impl Sync for TierApi {}

impl TierApi {
    pub(crate) fn new<T: TierBackend>(backend: T) -> Self {
        Self {
            osr_threshold: backend.osr_threshold(),
            raw_engine: backend.raw_engine(),
            backend: Box::new(backend),
        }
    }
    #[inline]
    pub(crate) fn raw_engine(&self) -> *const core::ffi::c_void {
        self.raw_engine
    }
    #[inline]
    pub fn backend<T: TierBackend>(&self) -> Option<&T> {
        (&*self.backend as &dyn Any).downcast_ref()
    }
    #[inline]
    pub fn invoke(&self, ctx: &VmContext, target: TierTarget<'_>, args: CallArgs<'_>, method_type_args: &[String])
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
        let abi_args = super::services::encode_call_args(CallArgs::Values(args));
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
        super::services::decode_outcome(ctx, out)
    }

    /// Invoke a tiered callee by `FnId` from a JIT-compiled caller (`obj_new` / `vcall`),
    /// without bumping the interpreter-to-JIT `jit_native_from_interp` counter.
    #[inline]
    pub(crate) fn invoke_from_jit(
        &self,
        ctx: &VmContext,
        site_id: usize,
        args: &CallArgs<'_>,
        method_type_args: &[String],
    ) -> Option<Result<ExecOutcome>> {
        let reborrowed = match *args {
            CallArgs::Values(v) => CallArgs::Values(v),
            CallArgs::Registers { regs, indices } => CallArgs::Registers { regs, indices },
            CallArgs::Receiver { receiver, regs, indices } => CallArgs::Receiver { receiver, regs, indices },
        };
        let abi_args = super::services::encode_call_args(reborrowed);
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
            z42_abi::types::AbiTryStatus::Handled => Some(super::services::decode_outcome(ctx, out)),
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

    fn invoke(
        &self,
        ctx: &VmContext,
        target: TierTarget<'_>,
        args: CallArgs<'_>,
        method_type_args: &[String],
    ) -> Option<Result<ExecOutcome>> {
        let (target_kind, site_id, func_ptr) = match target {
            TierTarget::Site(id) => (z42_abi::types::AbiTierTargetKind::SiteId, id, core::ptr::null()),
            TierTarget::Existing(func) => (
                z42_abi::types::AbiTierTargetKind::ExistingFunc,
                0,
                (func as *const Function).cast::<core::ffi::c_void>(),
            ),
        };
        let abi_args = super::services::encode_call_args(args);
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
                Some(super::services::decode_outcome(ctx, out))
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
                Some(super::services::decode_outcome(ctx, out))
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
        let _ = ctx.core().exec().engines.install_tier(TierApi::new(tier));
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
        .and_then(TierApi::backend::<OptimizingTier>)
        .ok_or_else(|| anyhow::anyhow!("JIT: a different tier backend is installed on this VM"))?;
    super::refresh_tier(ctx);
    let bound_module = tier.module_ptr();
    anyhow::ensure!(
        std::ptr::eq(bound_module, module),
        "JIT: this VM already runs the JIT for module `{}`",
        unsafe { &*bound_module }.name
    );
    Ok(tier)
}

static OPTIMIZING_ENGINE: OptimizingEngine = OptimizingEngine;
struct OptimizingEngine;
impl Engine for OptimizingEngine {
    fn invoke(
        &self,
        ctx: &VmContext,
        module: &Module,
        func: &Function,
        args: CallArgs<'_>,
        type_args: &[String],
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

/// A continuation always resumes on the baseline engine, including after JIT suspension.
pub(crate) trait BaselineEngine: Engine {
    #[cfg(feature = "interp")]
    fn resume(
        &self,
        ctx: &VmContext,
        module: &Module,
        current: &crate::object::ObjRef,
        meta: &crate::object::ContinuationMeta,
        incoming: super::async_cont::StepInput,
    ) -> Result<ExecOutcome>;
}

/// Engine-agnostic baseline tier client wrapping a pure C ABI [`BaselineEngineApi`]
/// instance (e.g. `z42-interp`). Core holds no interpreter dispatch loop or frame internals.
pub(crate) struct BaselineTier {
    api: z42_abi::component::BaselineEngineApi,
    handle: z42_abi::types::EngineHandle,
}

// SAFETY: `BaselineEngineApi` contract requires thread-safe concurrent access on `handle`;
// `EngineRegistry` keeps the component's `code_leases` alive until after `baseline` drops.
unsafe impl Send for BaselineTier {}
unsafe impl Sync for BaselineTier {}

impl Drop for BaselineTier {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            unsafe { (self.api.destroy_engine)(self.handle) };
            self.handle = core::ptr::null_mut();
        }
    }
}

impl BaselineTier {
    pub(crate) fn create(
        api: z42_abi::component::BaselineEngineApi,
        instance: z42_abi::types::InstanceHandle,
        config: z42_abi::component::AbiBaselineConfig,
    ) -> Result<Self> {
        let mut handle: z42_abi::types::EngineHandle = core::ptr::null_mut();
        let st = unsafe { (api.create_engine)(instance, &config, &mut handle) };
        if st != z42_abi::component::ComponentStatus::OK || handle.is_null() {
            bail!("baseline engine create_engine failed: status {}", st.0);
        }
        Ok(Self { api, handle })
    }
}

struct ActiveModuleGuard<'a> {
    ctx: &'a VmContext,
    prev: Option<*mut Module>,
}

impl<'a> ActiveModuleGuard<'a> {
    #[inline(always)]
    fn enter(ctx: &'a VmContext, module: &Module) -> Self {
        let prev = if ctx.module().is_none() {
            Some(ctx.exec().swap_active_module_override(module as *const Module))
        } else {
            None
        };
        Self { ctx, prev }
    }
}

impl Drop for ActiveModuleGuard<'_> {
    #[inline(always)]
    fn drop(&mut self) {
        if let Some(prev) = self.prev {
            self.ctx.exec().swap_active_module_override(prev);
        }
    }
}

impl Engine for BaselineTier {
    fn invoke(
        &self,
        ctx: &VmContext,
        module: &Module,
        func: &Function,
        args: CallArgs<'_>,
        type_args: &[String],
    ) -> Result<ExecOutcome> {
        let _mod_guard = ActiveModuleGuard::enter(ctx, module);
        let abi_args = super::services::encode_call_args(args);
        let mta = z42_abi::types::AbiOpaqueSpan {
            ptr: type_args.as_ptr().cast::<core::ffi::c_void>(),
            len: type_args.len(),
        };
        let mut out = z42_abi::types::AbiExecOutcome::VOID;
        let st = unsafe {
            (self.api.invoke)(
                self.handle,
                (ctx as *const VmContext).cast::<core::ffi::c_void>(),
                (module as *const Module).cast::<core::ffi::c_void>(),
                (func as *const Function).cast::<core::ffi::c_void>(),
                &abi_args,
                mta,
                &mut out,
            )
        };
        if st != z42_abi::component::ComponentStatus::OK {
            bail!("baseline engine invoke failed: status {}", st.0);
        }
        super::services::decode_outcome(ctx, out)
    }
}

impl BaselineEngine for BaselineTier {
    #[cfg(feature = "interp")]
    fn resume(
        &self,
        ctx: &VmContext,
        module: &Module,
        cur: &crate::object::ObjRef,
        meta: &crate::object::ContinuationMeta,
        incoming: super::async_cont::StepInput,
    ) -> Result<ExecOutcome> {
        super::indirect_return::with_struct_scratch(ctx, || {
            self.restore_and_resume(ctx, module, cur, meta, incoming)
        })
    }
}

#[cfg(feature = "interp")]
impl BaselineTier {
    fn restore_and_resume(
        &self,
        ctx: &VmContext,
        module: &Module,
        cur: &crate::object::ObjRef,
        meta: &crate::object::ContinuationMeta,
        incoming: super::async_cont::StepInput,
    ) -> Result<ExecOutcome> {
        use super::async_cont::{resolve_continuation_fn, StepInput};
        use crate::object::{continuation_live_values, ObjRef};
        use smallvec::SmallVec;

        let mut pins = ctx.heap().pinned_roots();
        pins.pin(Value::Object(*cur));
        let (StepInput::Value(v) | StepInput::Thrown(v)) = incoming;
        pins.pin(v);

        let mut lazy_holder = None;
        let func = resolve_continuation_fn(ctx, module, meta, &mut lazy_holder)?;
        let mut restored_len = func.max_reg as usize;
        if let Some(&max_live) = meta.live_regs.iter().max() {
            restored_len = restored_len.max(max_live as usize + 1);
        }
        restored_len = restored_len.max(meta.dst_reg as usize + 1);
        let mut regs = vec![z42_abi::types::AbiValue::NULL; restored_len];
        let mut frame_id: u32 = 0;

        let mut unboxed_cache: SmallVec<[(ObjRef, Value); 4]> = SmallVec::new();
        let unbox_for_resume = |val: Value,
                                fid: &mut u32,
                                cache: &mut SmallVec<[(ObjRef, Value); 4]>|
         -> Result<Value> {
            match val {
                Value::BoxedStruct(gc) | Value::Object(gc) => {
                    if let Some(&(_, existing)) =
                        cache.iter().find(|&&(k, _)| ObjRef::ptr_eq(&k, &gc))
                    {
                        return Ok(existing);
                    }
                    if *fid == 0 {
                        *fid = ctx.exec().next_frame_id();
                    }
                    let slot = super::ops::structs::unbox_struct(ctx, *fid, &gc)?;
                    cache.push((gc, slot));
                    Ok(slot)
                }
                Value::StructRef { .. } => Ok(val),
                other => bail!("expected boxed struct in resumed continuation, got {other:?}"),
            }
        };

        let live_vals = continuation_live_values(cur);
        for (i, &reg_u16) in meta.live_regs.iter().enumerate() {
            let val = live_vals.get(i).copied().unwrap_or(Value::Null);
            let is_struct = meta.struct_flags.get(i).copied().unwrap_or(false);
            let placed = if is_struct {
                unbox_for_resume(val, &mut frame_id, &mut unboxed_cache)?
            } else if let Some(Some(view)) = meta.struct_views.get(i) {
                if frame_id == 0 {
                    frame_id = ctx.exec().next_frame_id();
                }
                match view {
                    crate::object::ResumedStructView::Element { index } => {
                        let Value::Array(arr) = val else {
                            bail!("expected backing array for resumed StructRefHeap, got {val:?}");
                        };
                        ctx.exec().alloc_struct_elem(
                            frame_id,
                            crate::object::StructArrayElem { arr, index: *index },
                        )
                    }
                    crate::object::ResumedStructView::Inline { offset, descriptor } => {
                        ctx.exec().alloc_struct_view(
                            frame_id,
                            crate::exec::call::transient_arena::StructView::Inline {
                                owner: val,
                                offset: *offset,
                                descriptor: std::sync::Arc::clone(descriptor),
                            },
                        )
                    }
                }
            } else {
                val
            };
            regs[reg_u16 as usize] = super::services::val_to_abi(placed);
        }

        let (start_block, start_instr, is_throw, thrown_val) = match incoming {
            StepInput::Value(v) => {
                let delivered = if meta.expects_sret {
                    unbox_for_resume(v, &mut frame_id, &mut unboxed_cache)?
                } else {
                    v
                };
                regs[meta.dst_reg as usize] = super::services::val_to_abi(delivered);
                (
                    meta.resume_block,
                    meta.resume_instr,
                    0u8,
                    z42_abi::types::AbiValue::NULL,
                )
            }
            StepInput::Thrown(exc) => (
                meta.resume_block,
                0u32,
                1u8,
                super::services::val_to_abi(exc),
            ),
        };
        drop(pins);

        let mta = z42_abi::types::AbiOpaqueSpan {
            ptr: meta.method_type_args.as_ptr().cast::<core::ffi::c_void>(),
            len: meta.method_type_args.len(),
        };
        let _mod_guard = ActiveModuleGuard::enter(ctx, module);
        let mut out = z42_abi::types::AbiExecOutcome::VOID;
        let st = unsafe {
            (self.api.resume_frame)(
                self.handle,
                (ctx as *const VmContext).cast::<core::ffi::c_void>(),
                (module as *const Module).cast::<core::ffi::c_void>(),
                (func as *const Function).cast::<core::ffi::c_void>(),
                regs.as_ptr(),
                regs.len(),
                frame_id,
                mta,
                start_block,
                start_instr,
                is_throw,
                thrown_val,
                &mut out,
            )
        };
        if st != z42_abi::component::ComponentStatus::OK {
            bail!("baseline engine resume_frame failed: status {}", st.0);
        }
        super::services::decode_outcome(ctx, out)
    }
}

/// Owned per-`EngineRegistry` baseline engine for Core unit tests (`VmContext::new()` without
/// `prepare_program`), backed by `z42_interp::z42_interp_init` over Core services.
/// Each VM gets its own `BaselineEngine` instance (distinct monotonic `engine_id`) so TLS plan
/// caches never alias stack-allocated test modules across separate `VmContext`s.
#[cfg(all(test, feature = "interp"))]
struct TestBaselineHolder {
    // Field order matters: `tier` destroys the engine before `Drop` destroys `instance`.
    tier: Option<BaselineTier>,
    instance: z42_abi::types::InstanceHandle,
    destroy: Option<z42_abi::component::DestroyVm>,
}

#[cfg(all(test, feature = "interp"))]
unsafe impl Send for TestBaselineHolder {}
#[cfg(all(test, feature = "interp"))]
unsafe impl Sync for TestBaselineHolder {}

#[cfg(all(test, feature = "interp"))]
impl Drop for TestBaselineHolder {
    fn drop(&mut self) {
        self.tier.take();
        if let Some(destroy) = self.destroy {
            if !self.instance.is_null() {
                unsafe { destroy(self.instance) };
            }
        }
    }
}

#[cfg(all(test, feature = "interp"))]
impl TestBaselineHolder {
    fn new() -> Self {
        use z42_abi::component::{
            ApiHeader, BaselineEngineApi, ComponentInterface, ComponentStatus, InterfaceId,
            InterfaceRef, ServiceLocator,
        };
        use z42_abi::types::{InstanceHandle, VmHandle};

        unsafe extern "C" fn test_get_service(
            _vm: VmHandle,
            id: InterfaceId,
            version: u32,
            out: *mut InterfaceRef,
        ) -> ComponentStatus {
            if out.is_null() {
                return ComponentStatus::INVALID_ARGUMENT;
            }
            unsafe { *out = InterfaceRef::NONE };
            match super::services::lookup(id, version) {
                Some(api) => {
                    unsafe {
                        *out = InterfaceRef {
                            api,
                            context: core::ptr::null_mut(),
                        };
                    }
                    ComponentStatus::OK
                }
                None => ComponentStatus::UNAVAILABLE,
            }
        }

        unsafe extern "C" fn test_query_component(
            _vm: VmHandle,
            _component: z42_abi::component::ComponentId,
            _id: InterfaceId,
            _version: u32,
            out: *mut InterfaceRef,
        ) -> ComponentStatus {
            if !out.is_null() {
                unsafe { *out = InterfaceRef::NONE };
            }
            ComponentStatus::UNAVAILABLE
        }

        static TEST_LOCATOR: ServiceLocator = ServiceLocator {
            header: ApiHeader::of::<ServiceLocator>(1),
            get_service: test_get_service,
            query_component: test_query_component,
        };

        unsafe {
            let desc = &*z42_interp::z42_interp_init();
            let mut instance: InstanceHandle = core::ptr::null_mut();
            let create = desc.create_vm.expect("z42_interp create_vm");
            assert_eq!(
                create(&TEST_LOCATOR, core::ptr::null_mut(), &mut instance),
                ComponentStatus::OK
            );
            let query = desc.query_interface.expect("z42_interp query_interface");
            let mut iface = InterfaceRef::NONE;
            assert_eq!(
                query(
                    instance,
                    BaselineEngineApi::ID,
                    BaselineEngineApi::VERSION,
                    &mut iface
                ),
                ComponentStatus::OK
            );
            let api = *iface.api.cast::<BaselineEngineApi>();
            let tier = BaselineTier::create(
                api,
                iface.context,
                z42_abi::component::AbiBaselineConfig::default(),
            )
            .expect("test BaselineTier::create");
            Self {
                tier: Some(tier),
                instance,
                destroy: desc.destroy_vm,
            }
        }
    }

    fn tier(&self) -> &BaselineTier {
        self.tier.as_ref().expect("TestBaselineHolder live")
    }
}

#[cfg(all(test, feature = "interp"))]
pub(crate) fn test_baseline_tier(ctx: &VmContext) -> &BaselineTier {
    ctx.core()
        .exec()
        .engines
        .test_baseline
        .get_or_init(TestBaselineHolder::new)
        .tier()
}

#[cfg(all(test, feature = "interp"))]
impl BaselineTier {
    pub(crate) fn resume_raw(
        &self,
        ctx: &VmContext,
        module: &Module,
        func: &Function,
        regs: &[z42_abi::types::AbiValue],
        mta: z42_abi::types::AbiOpaqueSpan,
        start_block: u32,
        start_instr: u32,
        is_throw: u8,
        thrown_val: z42_abi::types::AbiValue,
    ) -> Result<ExecOutcome> {
        let _mod_guard = ActiveModuleGuard::enter(ctx, module);
        let mut out = z42_abi::types::AbiExecOutcome::VOID;
        let st = unsafe {
            (self.api.resume_frame)(
                self.handle,
                (ctx as *const VmContext).cast::<core::ffi::c_void>(),
                (module as *const Module).cast::<core::ffi::c_void>(),
                (func as *const Function).cast::<core::ffi::c_void>(),
                regs.as_ptr(),
                regs.len(),
                0,
                mta,
                start_block,
                start_instr,
                is_throw,
                thrown_val,
                &mut out,
            )
        };
        if st != z42_abi::component::ComponentStatus::OK {
            bail!("baseline engine resume_frame failed: status {}", st.0);
        }
        super::services::decode_outcome(ctx, out)
    }
}

#[derive(Clone, Copy)]
struct OptimizingFactory {
    api: z42_abi::component::OptimizingEngineApi,
    instance: z42_abi::types::InstanceHandle,
}

// SAFETY: `OptimizingEngineApi` and `InstanceHandle` are thread-safe by component contract.
unsafe impl Send for OptimizingFactory {}
unsafe impl Sync for OptimizingFactory {}

pub(crate) struct EngineRegistry {
    baseline: OnceLock<Box<dyn BaselineEngine>>,
    #[cfg(all(test, feature = "interp"))]
    test_baseline_enabled: bool,
    #[cfg(all(test, feature = "interp"))]
    test_baseline: OnceLock<TestBaselineHolder>,
    jit_engine: OnceLock<&'static dyn Engine>,
    jit_config: OnceLock<JitConfig>,
    optimizing_factory: OnceLock<OptimizingFactory>,
    tier: OnceLock<TierApi>,
    // Backend code must survive the trait objects and compiled-code owners above.
    code_leases: parking_lot::Mutex<Vec<std::sync::Arc<dyn Send + Sync>>>,
}

impl EngineRegistry {
    pub fn new() -> Self {
        Self {
            baseline: OnceLock::new(),
            #[cfg(all(test, feature = "interp"))]
            test_baseline_enabled: false,
            #[cfg(all(test, feature = "interp"))]
            test_baseline: OnceLock::new(),
            jit_engine: OnceLock::new(),
            jit_config: OnceLock::new(),
            optimizing_factory: OnceLock::new(),
            tier: OnceLock::new(),
            code_leases: Default::default(),
        }
    }
    #[cfg(all(test, feature = "interp"))]
    pub(crate) fn with_test_baseline() -> Self {
        let mut reg = Self::new();
        reg.test_baseline_enabled = true;
        reg
    }
    pub(crate) fn register_baseline_engine(
        &self,
        api: z42_abi::component::BaselineEngineApi,
        instance: z42_abi::types::InstanceHandle,
        config: z42_abi::component::AbiBaselineConfig,
    ) -> Result<()> {
        let tier = BaselineTier::create(api, instance, config)?;
        self.baseline
            .set(Box::new(tier))
            .map_err(|_| anyhow::anyhow!("interpreter already registered"))
    }
    #[cfg(feature = "jit-test-support")]
    pub(crate) fn register_baseline(&self, engine: Box<dyn BaselineEngine>) -> Result<()> {
        self.baseline
            .set(engine)
            .map_err(|_| anyhow::anyhow!("interpreter already registered"))
    }
    pub(crate) fn register_jit(&self, engine: &'static dyn Engine, config: JitConfig) -> Result<()> {
        self.jit_config.set(config).map_err(|_| anyhow::anyhow!("JIT policy already registered"))?;
        self.jit_engine.set(engine).map_err(|_| anyhow::anyhow!("JIT already registered"))
    }
    pub(crate) fn register_optimizing_engine(
        &self,
        api: z42_abi::component::OptimizingEngineApi,
        instance: z42_abi::types::InstanceHandle,
        config: JitConfig,
    ) -> Result<()> {
        self.optimizing_factory
            .set(OptimizingFactory { api, instance })
            .map_err(|_| anyhow::anyhow!("optimizing engine already registered"))?;
        self.register_jit(&OPTIMIZING_ENGINE, config)
    }
    pub(crate) fn optimizing_factory(
        &self,
    ) -> Result<(z42_abi::component::OptimizingEngineApi, z42_abi::types::InstanceHandle)> {
        self.optimizing_factory
            .get()
            .map(|f| (f.api, f.instance))
            .ok_or_else(|| anyhow::anyhow!("optimizing engine not registered on this VM"))
    }
    pub(crate) fn is_registered(&self, mode: ExecMode) -> bool {
        match mode {
            ExecMode::Interp => self.baseline.get().is_some(),
            ExecMode::Jit => self.jit_engine.get().is_some(),
            ExecMode::Aot => false,
        }
    }
    pub fn jit_config(&self) -> Result<JitConfig> {
        self.jit_config.get().copied().ok_or_else(|| anyhow::anyhow!("JIT policy not registered"))
    }
    pub(crate) fn retain_code(&self, code: std::sync::Arc<dyn Send + Sync>) { self.code_leases.lock().push(code); }
    fn baseline(&self) -> Result<&dyn BaselineEngine> {
        if let Some(engine) = self.baseline.get() {
            return Ok(engine.as_ref());
        }
        #[cfg(all(test, feature = "interp"))]
        if self.test_baseline_enabled {
            return Ok(self.test_baseline.get_or_init(TestBaselineHolder::new).tier());
        }
        bail!("no baseline engine registered on this VM")
    }
    fn invoke_mode(&self, mode: ExecMode, ctx: &VmContext, module: &Module,
        func: &Function, args: &[Value]) -> Result<ExecOutcome> {
        match mode {
            ExecMode::Interp => self.invoke(ctx, module, func, CallArgs::Values(args), &[]),
            ExecMode::Jit => self.jit_engine.get().ok_or_else(|| anyhow::anyhow!("JIT backend unavailable on this VM"))?
                .invoke(ctx, module, func, CallArgs::Values(args), &[]),
            ExecMode::Aot => bail!("AOT mode is not implemented yet"),
        }
    }
    pub fn tier(&self) -> Option<&TierApi> { self.tier.get() }
    pub fn install_tier(&self, tier: TierApi) -> Result<(), TierApi> { self.tier.set(tier) }
    fn invoke(&self, ctx: &VmContext, module: &Module, func: &Function,
        args: CallArgs<'_>, type_args: &[String]) -> Result<ExecOutcome> {
        self.baseline()?
            .invoke(ctx, module, func, args, type_args)
    }
}

#[cfg(feature = "interp")]
pub(super) fn baseline(ctx: &VmContext) -> Result<&dyn BaselineEngine> {
    ctx.core().exec().engines.baseline()
}

/// Run a function on the VM's baseline engine and discard the return value.
pub fn run(ctx: &VmContext, module: &Module, func: &Function, args: &[Value]) -> Result<()> {
    run_returning(ctx, module, func, args).map(drop)
}

/// Run a function on the VM's baseline engine with diagnostic top-level framing.
pub fn run_returning(
    ctx: &VmContext,
    module: &Module,
    func: &Function,
    args: &[Value],
) -> Result<Option<Value>> {
    super::outcome::diagnostic_entry(ctx, module, &func.name, || invoke(ctx, module, func, args))
}

/// Invoke a function in the requested mode using this VM's registered engine.
pub fn invoke_mode(
    ctx: &VmContext, mode: ExecMode, module: &Module, func: &Function, args: &[Value],
) -> Result<ExecOutcome> {
    ctx.core().exec().engines.invoke_mode(mode, ctx, module, func, args)
}

pub fn invoke(ctx: &VmContext, module: &Module, func: &Function, args: &[Value]) -> Result<ExecOutcome> {
    invoke_args(ctx, module, func, CallArgs::Values(args), &[])
}
pub fn invoke_args(ctx: &VmContext, module: &Module, func: &Function,
    args: CallArgs<'_>, type_args: &[String]) -> Result<ExecOutcome> {
    ctx.core().exec().engines.invoke(ctx, module, func, args, type_args)
}


#[cfg(all(test, z42_test_facade))]
#[path = "engine_tests.rs"]
mod engine_tests;


#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct JitConfig {
    pub threshold: u32,
    pub osr_threshold: u32,
    pub interp_tierup: u32,
    pub profile: bool,
    pub debug_promote: bool,
}

#[cfg(feature = "debugger-hooks")]
#[inline]
pub fn debugger_backend(ctx: &VmContext) -> Option<&dyn DebuggerBackend> {
    ctx.core().exec().debugger.get().map(Box::as_ref)
}

#[cfg(feature = "debugger-hooks")]
pub struct DebuggerActivation<'vm> {
    pub backend: &'vm dyn DebuggerBackend,
    pub thread: DebugThread,
}

#[cfg(feature = "debugger-hooks")]
impl Drop for DebuggerActivation<'_> {
    fn drop(&mut self) {
        if self.thread.depth == 1 {
            self.backend.execution_finished(self.thread.id);
        }
    }
}

#[cfg(feature = "debugger-hooks")]
#[inline(always)]
pub fn debugger_activation(ctx: &VmContext) -> Option<DebuggerActivation<'_>> {
    activate_attached(ctx, debugger_backend(ctx)?)
}

#[cfg(feature = "debugger-hooks")]
#[cold]
#[inline(never)]
fn activate_attached<'a>(
    ctx: &VmContext, backend: &'a dyn DebuggerBackend,
) -> Option<DebuggerActivation<'a>> {
    if !backend.is_enabled() {
        return None;
    }
    let thread = DebugThread {
        id: DebugThreadId(ctx.threads().debug_id()),
        depth: ctx.exec().frame_stack_depth(),
    };
    if thread.depth == 1 {
        backend.execution_started(thread.id);
    }
    Some(DebuggerActivation { backend, thread })
}

#[cfg(feature = "debugger-hooks")]
pub fn probe_debugger(
    ctx: &VmContext,
    backend: &dyn DebuggerBackend,
    thread: DebugThread,
    function: &crate::metadata::Function,
    registers: &[crate::object::Value],
    block: u32,
    instruction: u32,
) {
    if let Some(reason) = backend.stop_reason(thread, function.line_table(), block, instruction) {
        ctx.exec()
            .set_top_frame_pc(function.linear_offset(block, instruction));
        let snapshot = DebugSnapshot {
            task_id: std::num::NonZeroU64::new(ctx.exec().current_task_id()).map(|id| id.get()),
            stack: ctx.exec().logical_stack(),
            registers: DebugRegisters::capture(registers),
        };
        let _park = crate::threads::safepoint::NativeParkGuard::enter(ctx);
        backend.stopped(thread, reason, snapshot);
    }
}
