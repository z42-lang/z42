//! Minimal component bridge for debugger sessions and test verification hooks.
//!
//! ```compile_fail
//! fn sampler(ctx: &z42::vm::VmContext) {
//!     let _ = &ctx.core().diagnostics().sampler;
//! }
//! ```
pub use crate::vm::VmContext;
#[cfg(feature = "debugger-hooks")]
pub use crate::exec::engine::{
    debugger_activation, debugger_backend, probe_debugger, DebugRegisterValue, DebugRegisters,
    DebugSnapshot, DebugStopReason, DebugThread, DebugThreadId, DebuggerActivation,
    DebuggerBackend, DebuggerController, DebuggerStop, DebugStepMode,
};
#[cfg(feature = "debugger-hooks")]
pub use super::api::prepare_debugger;

/// Borrow the tier installed on this VM, even before this thread's cache is refreshed.
#[cfg(feature = "jit-test-support")]
#[doc(hidden)]
pub fn installed_tier(ctx: &VmContext) -> Option<&crate::exec::ActiveTier> {
    ctx.core().exec().engines.tier()
}

#[cfg(any(feature = "shared-core", feature = "jit-test-support"))]
#[doc(hidden)]
pub fn prepare_profiler(ctx: &VmContext) -> anyhow::Result<()> {
    crate::diagnostics::prepare_profiler(ctx)
}

#[cfg(any(feature = "shared-core", feature = "jit-test-support"))]
#[doc(hidden)]
pub fn profiler_loaded(ctx: &VmContext) -> bool {
    crate::diagnostics::profiler_loaded(ctx)
}

#[cfg(any(feature = "shared-core", feature = "jit-test-support"))]
#[doc(hidden)]
pub fn write_heap_snapshot(ctx: &VmContext, path: &str) -> anyhow::Result<i64> {
    crate::diagnostics::write_heap_snapshot(ctx, path)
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
        type_args: &[std::sync::Arc<str>],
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
        _: &crate::object::ContinuationInfo,
        _: crate::tasks::async_cont::StepInput,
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
    optimizing: Option<(super::abi::ComponentId, super::abi::ComponentInitFn)>,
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
        use z42_abi::component::Z42_COMPONENT_ID_INTERP;
        if let Some(init) = super::static_factories::find(Z42_COMPONENT_ID_INTERP) {
            roles.push((ExecutionRole::Baseline, Z42_COMPONENT_ID_INTERP));
            components = unsafe {
                components.with_linked(
                    Z42_COMPONENT_ID_INTERP,
                    init,
                    super::static_factories::origin(Z42_COMPONENT_ID_INTERP),
                )
            };
        } else {
            #[cfg(test)]
            {
                roles.push((ExecutionRole::Baseline, Z42_COMPONENT_ID_INTERP));
                components = unsafe {
                    components.with_linked(
                        Z42_COMPONENT_ID_INTERP,
                        z42_interp::z42_interp_init,
                        StaticLink,
                    )
                };
            }
        }
    }
    components.install_bound(ctx, ExecutionBindings::new(roles)?)?;
    super::api::attach_execution(
        ctx, mode, &crate::vm::app_state::runtime_config(ctx).jit_config(), false,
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
    init: super::abi::ComponentInitFn,
) -> anyhow::Result<()> {
    use super::{api::ExecutionRole, execution_roles::ExecutionBindings};
    use crate::{loader::NativeOrigin::StaticLink, zpkg::ExecMode};
    use z42_abi::component::Z42_COMPONENT_ID_INTERP;
    if crate::components::api::execution_registered(ctx, ExecMode::Interp) {
        return Ok(());
    }
    static BIND_LOCK: parking_lot::Mutex<()> = parking_lot::Mutex::new(());
    let _guard = BIND_LOCK.lock();
    if crate::components::api::execution_registered(ctx, ExecMode::Interp) {
        return Ok(());
    }
    let components = unsafe {
        super::api::ComponentOptions::default().with_linked(Z42_COMPONENT_ID_INTERP, init, StaticLink)
    };
    components.install_bound(ctx, ExecutionBindings::new(vec![(ExecutionRole::Baseline, Z42_COMPONENT_ID_INTERP)])?)?;
    super::api::attach_execution(
        ctx, ExecMode::Interp, &crate::vm::app_state::runtime_config(ctx).jit_config(), false,
    )
}

#[cfg(feature = "interp")]
#[doc(hidden)]
pub fn test_ensure_builtin_baseline(ctx: &VmContext) -> anyhow::Result<()> {
    if crate::components::api::execution_registered(ctx, crate::zpkg::ExecMode::Interp) {
        return Ok(());
    }
    if let Some(init) = super::static_factories::find(z42_abi::component::Z42_COMPONENT_ID_INTERP) {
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

#[cfg(feature = "debugger-hooks")]
pub use super::debugger_abi::{DebugSession, DebugStop};
