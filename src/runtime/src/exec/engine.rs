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
    fn invoke(&self, ctx: &VmContext, target: TierTarget<'_>, args: CallArgs<'_>, method_type_args: &[String])
        -> Option<Result<ExecOutcome>>;
    fn osr(&self, ctx: &VmContext, func: &Function, header: usize, state: OsrState<'_>)
        -> Option<Result<ExecOutcome>>;
}

/// The stable, neutral header cached by contexts. The boxed backend owns its code;
/// the VM keeps this header alive until every context sharing its core has dropped.
pub struct TierApi {
    pub osr_threshold: u32,
    backend: Box<dyn TierBackend>,
}

impl TierApi {
    pub(crate) fn new<T: TierBackend>(backend: T) -> Self {
        Self { osr_threshold: backend.osr_threshold(), backend: Box::new(backend) }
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

#[cfg(feature = "component-interp")]
pub(crate) struct InterpreterDriver {
    pub api: z42_abi::component::InterpreterApi,
    pub slices: bool,
}

/// The component instance belongs to this VM. Only compiler creation borrows
/// its context. Compiler destruction uses the independent handle and code lease.
#[cfg(feature = "jit")]
#[derive(Clone, Copy)]
pub(crate) struct CompilerBinding {
    pub(crate) api: z42_abi::component::JitCompilerApi,
    pub(crate) context: z42_abi::component::InstanceHandle,
}
// SAFETY: component registration requires concurrent interface leases. Creation
// runs with a live VmContext, so the instance cannot be torn down during use.
#[cfg(feature = "jit")]
unsafe impl Send for CompilerBinding {}
#[cfg(feature = "jit")]
unsafe impl Sync for CompilerBinding {}

/// Adapter for synchronous fallback probes. A suspended frame requires a real baseline.
#[cfg(feature = "jit-test-support")]
pub struct TestBaseline(pub &'static dyn Engine);

#[cfg(feature = "jit-test-support")]
impl Engine for TestBaseline {
    fn invoke(&self, ctx: &VmContext, module: &Module, func: &Function,
        args: CallArgs<'_>, type_args: &[String]) -> Result<ExecOutcome> {
        self.0.invoke(ctx, module, func, args, type_args)
    }
}

#[cfg(feature = "jit-test-support")]
impl BaselineEngine for TestBaseline {
    #[cfg(feature = "interp")]
    fn resume(&self, _: &VmContext, _: &Module, _: &crate::object::ObjRef,
        _: &crate::object::ContinuationMeta, _: super::async_cont::StepInput) -> Result<ExecOutcome> {
        anyhow::bail!("synchronous test baseline cannot resume a continuation")
    }
}

pub(crate) struct EngineRegistry {
    #[cfg(feature = "component-interp")]
    pub(crate) interpreter: OnceLock<InterpreterDriver>,
    baseline: OnceLock<&'static dyn BaselineEngine>,
    jit_engine: OnceLock<&'static dyn Engine>,
    jit_config: OnceLock<JitConfig>,
    #[cfg(feature = "jit")]
    jit_compiler: OnceLock<CompilerBinding>,
    tier: OnceLock<TierApi>,
    // Backend code must survive the trait objects and compiled-code owners above.
    code_leases: parking_lot::Mutex<Vec<std::sync::Arc<dyn Send + Sync>>>,
}

impl EngineRegistry {
    pub fn new(baseline: Option<&'static dyn BaselineEngine>) -> Self {
        let baseline_cell = OnceLock::new();
        if let Some(engine) = baseline { let _ = baseline_cell.set(engine); }
        Self {
            #[cfg(feature = "component-interp")]
            interpreter: OnceLock::new(),
            baseline: baseline_cell,
            jit_engine: OnceLock::new(),
            jit_config: OnceLock::new(),
            #[cfg(feature = "jit")]
            jit_compiler: OnceLock::new(),
            tier: OnceLock::new(),
            code_leases: Default::default(),
        }
    }
    pub(crate) fn register_baseline(&self, engine: &'static dyn BaselineEngine) -> Result<()> {
        self.baseline.set(engine).map_err(|_| anyhow::anyhow!("interpreter already registered"))
    }
    pub(crate) fn register_jit(&self, engine: &'static dyn Engine, config: JitConfig) -> Result<()> {
        self.jit_config.set(config).map_err(|_| anyhow::anyhow!("JIT policy already registered"))?;
        self.jit_engine.set(engine).map_err(|_| anyhow::anyhow!("JIT already registered"))
    }
    #[cfg(feature = "jit")]
    pub(crate) fn register_jit_compiler(
        &self,
        engine: &'static dyn Engine,
        compiler: z42_abi::component::JitCompilerApi,
        context: z42_abi::component::InstanceHandle,
        config: JitConfig,
    ) -> Result<()> {
        self.jit_compiler.set(CompilerBinding { api: compiler, context }).map_err(|_| anyhow::anyhow!("JIT compiler already registered"))?;
        self.register_jit(engine, config)
    }
    #[cfg(feature = "jit")]
    pub(crate) fn jit_compiler(&self) -> Result<CompilerBinding> {
        self.jit_compiler
            .get()
            .copied()
            .ok_or_else(|| anyhow::anyhow!("JIT compiler not registered on this VM"))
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
    fn baseline(&self) -> Result<&'static dyn BaselineEngine> {
        self.baseline.get().copied().ok_or_else(|| anyhow::anyhow!("no baseline engine registered on this VM"))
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
pub(super) fn baseline(ctx: &VmContext) -> Result<&'static dyn BaselineEngine> {
    ctx.core().exec().engines.baseline()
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
            stack: ctx.exec().snapshot_call_stack(),
            registers: DebugRegisters::capture(registers),
        };
        let _park = crate::threads::safepoint::NativeParkGuard::enter(ctx);
        backend.stopped(thread, reason, snapshot);
    }
}
