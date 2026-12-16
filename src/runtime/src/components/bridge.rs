//! Minimal component bridge for debugger sessions and test verification hooks.
//!
//! ```
//! use z42::components::bridge::installed_tier;
//! let _: fn(&z42::vm::VmContext) -> Option<&z42::exec::TierApi> = installed_tier;
//! ```
//! ```compile_fail
//! fn sampler(ctx: &z42::vm::VmContext) {
//!     let _ = &ctx.core().diagnostics().sampler;
//! }
//! ```
pub use crate::vm::VmContext;
use crate::exec::TierApi;
#[cfg(feature = "debugger-hooks")]
pub use crate::exec::engine::{
    debugger_activation, debugger_backend, probe_debugger, DebugRegisterValue, DebugRegisters,
    DebugSnapshot, DebugStopReason, DebugThread, DebugThreadId, DebuggerActivation,
    DebuggerBackend, DebuggerController, DebuggerStop, StepMode,
};
#[cfg(feature = "debugger-hooks")]
pub use super::api::prepare_debugger;

/// Borrow the tier installed on this VM, even before this thread's cache is refreshed.
pub fn installed_tier(ctx: &VmContext) -> Option<&TierApi> {
    ctx.core().exec().engines.tier()
}

#[cfg(feature = "jit-test-support")]
#[doc(hidden)]
pub struct TestBaseline(pub &'static dyn crate::exec::Engine);

#[cfg(feature = "jit-test-support")]
impl crate::exec::Engine for TestBaseline {
    fn invoke(
        &self,
        ctx: &VmContext,
        module: &crate::metadata::Module,
        func: &crate::metadata::Function,
        args: crate::exec::args::CallArgs<'_>,
        type_args: &[String],
    ) -> anyhow::Result<crate::exec::outcome::ExecOutcome> {
        self.0.invoke(ctx, module, func, args, type_args)
    }
}

#[cfg(feature = "jit-test-support")]
impl crate::exec::engine::BaselineEngine for TestBaseline {
    #[cfg(feature = "interp")]
    fn resume(
        &self,
        _: &VmContext,
        _: &crate::metadata::Module,
        _: &crate::object::ObjRef,
        _: &crate::object::ContinuationMeta,
        _: crate::exec::async_cont::StepInput,
    ) -> anyhow::Result<crate::exec::outcome::ExecOutcome> {
        anyhow::bail!("test baseline engine does not support async resume")
    }
}

#[cfg(feature = "jit-test-support")]
#[doc(hidden)]
pub fn test_register_baseline_engine(
    ctx: &VmContext,
    engine: &'static TestBaseline,
) -> anyhow::Result<()> {
    ctx.core().exec().engines.register_baseline(Box::new(TestBaseline(engine.0)))
}

#[cfg(feature = "jit-test-support")]
#[doc(hidden)]
pub fn test_engine_registered(ctx: &VmContext, mode: crate::zpkg::ExecMode) -> bool {
    crate::components::api::execution_registered(ctx, mode)
}

/// Inspect a loaded program in the packaged-component and JIT verification harnesses.
#[cfg(any(feature = "shared-core", feature = "jit-test-support"))]
#[doc(hidden)]
pub fn verification_context(program: &crate::vm::LoadedProgram) -> &VmContext {
    program.context()
}

#[cfg(feature = "jit-test-support")]
#[doc(hidden)]
pub use crate::vm::jit_test_context;

#[cfg(feature = "jit-test-support")]
#[doc(hidden)]
pub fn test_safepoint_counter(ctx: &VmContext) -> u32 {
    ctx.threads().safepoint_counter_for_test()
}

#[cfg(feature = "jit-test-support")]
#[doc(hidden)]
pub fn test_request_auto_collect(ctx: &VmContext) {
    ctx.core().threads().request_auto_collect_for_test();
}

#[cfg(feature = "jit-test-support")]
#[doc(hidden)]
pub fn test_loaded_program(ctx: std::pin::Pin<Box<VmContext>>, mode: crate::zpkg::ExecMode, entry: Option<String>) -> anyhow::Result<crate::vm::LoadedProgram> {
    crate::vm::LoadedProgram::new(ctx, mode, entry)
}

/// Bind a test optimizing factory through the same role validation and attach path as a loaded program.
///
/// # Safety
/// Factories must satisfy the static component contract and be linked into the test binary.
#[cfg(any(test, feature = "jit-test-support"))]
#[doc(hidden)]
pub unsafe fn test_bind_execution(
    ctx: &VmContext,
    optimizing: Option<(super::abi::ComponentId, super::abi::ComponentInit)>,
) -> anyhow::Result<()> {
    use super::{api::ExecutionRole, execution_roles::ExecutionBindings};
    use crate::{loader::NativeOrigin::StaticLink, zpkg::ExecMode};

    let mut roles = Vec::new();
    let mut components = super::api::ComponentOptions::default();
    let mode = if let Some((id, init)) = optimizing {
        roles.push((ExecutionRole::Optimizing, id));
        components = unsafe { components.with_linked(id, init, StaticLink) };
        ExecMode::Jit
    } else {
        ExecMode::Interp
    };
    #[cfg(feature = "interp")]
    {
        use z42_abi::component::INTERP_COMPONENT;
        if let Some(init) = super::static_factories::find(INTERP_COMPONENT) {
            roles.push((ExecutionRole::Baseline, INTERP_COMPONENT));
            components = unsafe {
                components.with_linked(
                    INTERP_COMPONENT,
                    init,
                    super::static_factories::origin(INTERP_COMPONENT),
                )
            };
        } else {
            #[cfg(test)]
            {
                roles.push((ExecutionRole::Baseline, INTERP_COMPONENT));
                components = unsafe {
                    components.with_linked(
                        INTERP_COMPONENT,
                        z42_interp::z42_interp_init,
                        StaticLink,
                    )
                };
            }
        }
    }
    components.install_bound(ctx, ExecutionBindings::new(roles)?)?;
    super::api::attach_execution(
        ctx, mode, &crate::vm::app_state::runtime_config(ctx).jit_config(),
    )
}

/// Bind a baseline interpreter factory into a bare `VmContext` for integration tests.
///
/// # Safety
/// `init` must satisfy the static component contract and be linked into the test binary.
#[cfg(feature = "interp")]
#[doc(hidden)]
pub unsafe fn test_bind_baseline(
    ctx: &VmContext,
    init: super::abi::ComponentInit,
) -> anyhow::Result<()> {
    use super::{api::ExecutionRole, execution_roles::ExecutionBindings};
    use crate::{loader::NativeOrigin::StaticLink, zpkg::ExecMode};
    use z42_abi::component::INTERP_COMPONENT;
    if crate::components::api::execution_registered(ctx, ExecMode::Interp) {
        return Ok(());
    }
    static BIND_LOCK: parking_lot::Mutex<()> = parking_lot::Mutex::new(());
    let _guard = BIND_LOCK.lock();
    if crate::components::api::execution_registered(ctx, ExecMode::Interp) {
        return Ok(());
    }
    let components = unsafe {
        super::api::ComponentOptions::default().with_linked(INTERP_COMPONENT, init, StaticLink)
    };
    components.install_bound(ctx, ExecutionBindings::new(vec![(ExecutionRole::Baseline, INTERP_COMPONENT)])?)?;
    super::api::attach_execution(
        ctx, ExecMode::Interp, &crate::vm::app_state::runtime_config(ctx).jit_config(),
    )
}

#[cfg(feature = "interp")]
#[doc(hidden)]
pub fn test_ensure_builtin_baseline(ctx: &VmContext) -> anyhow::Result<()> {
    if crate::components::api::execution_registered(ctx, crate::zpkg::ExecMode::Interp) {
        return Ok(());
    }
    if let Some(init) = super::static_factories::find(z42_abi::component::INTERP_COMPONENT) {
        return unsafe { test_bind_baseline(ctx, init) };
    }
    anyhow::bail!("no static baseline interpreter registered")
}

#[cfg(feature = "interp")]
#[doc(hidden)]
pub fn test_interp_run(
    ctx: &VmContext,
    module: &crate::metadata::Module,
    func: &crate::metadata::Function,
    args: &[crate::object::Value],
) -> anyhow::Result<()> {
    test_ensure_builtin_baseline(ctx)?;
    crate::exec::engine::run(ctx, module, func, args)
}

#[cfg(feature = "interp")]
#[doc(hidden)]
pub fn test_interp_run_returning(
    ctx: &VmContext,
    module: &crate::metadata::Module,
    func: &crate::metadata::Function,
    args: &[crate::object::Value],
) -> anyhow::Result<Option<crate::object::Value>> {
    test_ensure_builtin_baseline(ctx)?;
    crate::exec::engine::run_returning(ctx, module, func, args)
}

#[cfg(feature = "jit-test-support")]
#[doc(hidden)]
pub fn test_embedding_hello() -> Option<(&'static [u8], &'static str)> {
    #[cfg(feature = "z42-test-fixtures")]
    { Some((include_bytes!(concat!(env!("Z42_TEST_FIXTURE_DIR"), "/embedding_hello.zbc")), env!("Z42_EMBEDDING_TEST_LIBS"))) }
    #[cfg(not(feature = "z42-test-fixtures"))]
    { None }
}

#[cfg(feature = "jit-test-support")]
#[doc(hidden)]
pub fn test_host_jit_compiled() -> bool {
    crate::vm::vm_cores_snapshot().iter().any(|core| {
        core.diagnostics().snapshot(core.threads()).jit_methods_compiled > 0
    })
}

/// Rust control connection for an installed debugger. Keep the code alive for
/// the controller's destructor and for any stops retained by the tool.
#[cfg(feature = "debugger-hooks")]
pub struct DebugSession {
    #[cfg(feature = "desktop-debugger")]
    pub(crate) scheduler: std::sync::Weak<crate::exec::task_sched::TaskRuntime>,
    pub(super) controller: Box<dyn DebuggerController>,
    pub(super) code: std::sync::Arc<dyn Send + Sync>,
}

#[cfg(feature = "debugger-hooks")]
impl DebugSession {
    /// Request a stop at the next bytecode boundary reached by an interpreter thread.
    /// Multiple outstanding requests coalesce into one stop.
    pub fn request_pause(&self) {
        self.controller.request_pause();
    }

    /// Ask each active or newly entering interpreter thread to park at a bytecode boundary.
    pub fn request_pause_all(&self) {
        self.controller.request_pause_all();
    }

    /// Wait for all active interpreter threads to park or finish. An armed
    /// pause with no active threads is complete and still holds future entrants.
    pub fn wait_until_all_paused(&self, timeout: std::time::Duration) -> bool {
        self.controller.wait_until_all_paused(timeout)
    }

    /// Release all stopped interpreter threads and cancel outstanding pause requests.
    pub fn resume_all(&self) {
        self.controller.resume_all();
    }

    /// Snapshot of the interpreter threads currently executing or stopped.
    pub fn threads(&self) -> Vec<DebugThreadId> {
        self.controller.threads()
    }

    /// Pause this active thread at its next bytecode boundary. Returns false
    /// for an unknown or finished thread.
    pub fn request_thread_pause(&self, thread: DebugThreadId) -> bool {
        self.controller.request_thread_pause(thread)
    }

    pub fn set_breakpoints(&self, file: String, lines: impl IntoIterator<Item = u32>) {
        self.controller.set_breakpoints(file, lines.into_iter().collect());
    }

    pub fn wait_for_stop(&self, timeout: std::time::Duration) -> Option<DebugStop> {
        Some(DebugStop {
            stop: self.controller.wait_for_stop(timeout)?,
            _code: self.code.clone(),
        })
    }
}

#[cfg(feature = "debugger-hooks")]
pub struct DebugStop {
    stop: Box<dyn DebuggerStop>,
    _code: std::sync::Arc<dyn Send + Sync>,
}

#[cfg(feature = "debugger-hooks")]
impl DebugStop {
    pub fn thread_id(&self) -> DebugThreadId {
        self.stop.thread_id()
    }

    /// Scheduler identity at the stop, absent for ordinary thread execution.
    pub fn task_id(&self) -> Option<u64> {
        self.stop.snapshot().task_id
    }

    pub fn reason(&self) -> DebugStopReason {
        self.stop.reason()
    }

    pub fn stack(&self) -> &[crate::exec::stack::FrameSnapshot] {
        &self.stop.snapshot().stack
    }

    /// The raw bytecode registers of the innermost frame at this stop.
    pub fn registers(&self) -> &DebugRegisters {
        &self.stop.snapshot().registers
    }

    /// Release the stopped mutator. Dropping this handle has the same effect.
    pub fn resume(self) {}

    /// Resume this thread and stop at the next source position selected by the mode.
    pub fn step(mut self, mode: StepMode) {
        self.stop.arm_step(mode);
    }
}
