//! VM-only capability access. Provider identities and management stay inside components.
use crate::{components::abi::{ExecutionApi, ExecutionConfig, ComponentStatus}, vm::VmContext, zpkg::ExecMode};
use anyhow::Result;
pub(crate) use super::execution_roles::ExecutionRole;
pub(crate) use super::backends::{BackendOptions, BackendSource};
pub(crate) use super::instance::{ComponentLease, VmComponents};
pub(crate) use super::options::ComponentOptions;
#[cfg(test)]
pub(crate) use super::options::{component_interface, component_ids};
use super::execution_roles::ExecutionBindings;

/// Prepare once before publishing the program; execution uses its bound engines.
pub(crate) fn prepare_program(
    ctx: &VmContext, mode: ExecMode, components: &ComponentOptions,
    backends: &BackendOptions, profiler: &BackendSource, jit_config: &crate::exec::JitConfig,
) -> Result<()> {
    let selected = backends.components(mode, components, ctx.loader().native_loading())?;
    let mut roles = Vec::new();
    if selected.has_root(crate::components::abi::INTERP_COMPONENT) {
        roles.push((ExecutionRole::Baseline, crate::components::abi::INTERP_COMPONENT));
    }
    if mode == ExecMode::Jit {
        roles.push((ExecutionRole::Optimizing, crate::components::abi::JIT_COMPONENT));
    }
    let bindings = ExecutionBindings::new(roles)?;
    ctx.core().profiling().set_source(profiler.clone())?;
    selected.install_bound(ctx, bindings)?;
    attach_execution(ctx, mode, jit_config)?;
    Ok(())
}

/// Pure lookup: no discovery, loading, factory callbacks or instance creation.
pub(crate) fn execution(ctx: &VmContext, role: ExecutionRole) -> Result<Option<ComponentLease<ExecutionApi>>> {
    match ctx.core().components().get() {
        Some(components) => components.execution(role, ctx.core_arc()),
        None => Ok(None),
    }
}

/// Known source presence, not an ABI-validity guarantee. Preparation validates it.
pub(crate) fn execution_available(role: ExecutionRole) -> bool {
    match role {
        ExecutionRole::Baseline => super::backends::interp_available(),
        ExecutionRole::Optimizing => super::backends::jit_available(),
    }
}

/// Whether this execution mode already has a registered engine on the VM.
pub(crate) fn execution_registered(ctx: &VmContext, mode: ExecMode) -> bool {
    ctx.core().exec().engines.is_registered(mode)
}

pub(crate) use super::profiling::{ProfilingState, prepare as prepare_profiler};

pub(super) fn attach_execution(ctx: &VmContext, mode: ExecMode, cfg: &crate::exec::JitConfig) -> Result<()> {
    let components = ctx.core().components().get()
        .ok_or_else(|| anyhow::anyhow!("execution components are not prepared"))?;
    if let Some(interface) = execution(ctx, ExecutionRole::Baseline)? {
        let identity = unsafe { (interface.core_identity)() };
        crate::components::bridge::validate_core(identity, "interpreter")?;
        let code = components.execution_code(ExecutionRole::Baseline)
            .ok_or_else(|| anyhow::anyhow!("interpreter component has no code lease"))?;
        // Acquire code lifetime before installing any backend-owned trait objects.
        ctx.core().exec().engines.retain_code(code);
        let config = ExecutionConfig { threshold: cfg.threshold, osr_threshold: cfg.osr_threshold,
            interp_tierup: cfg.interp_tierup, profile: cfg.profile as u32, debug_promote: cfg.debug_promote as u32 };
        let status = unsafe { (interface.attach)((ctx as *const VmContext).cast(), &config) };
        anyhow::ensure!(status == ComponentStatus::OK, "interpreter registration failed: status {}", status.0);
        anyhow::ensure!(execution_registered(ctx, ExecMode::Interp), "interpreter component did not register its execution engine");
    } else if !execution_registered(ctx, ExecMode::Interp) {
        #[cfg(feature = "interp")]
        {
            ctx.core().exec().engines.register_baseline(&crate::exec::interp::engine::ENGINE)?;
        }
        #[cfg(not(feature = "interp"))]
        {
            anyhow::bail!("interpreter execution is not compiled into this runtime");
        }
    }

    if mode == ExecMode::Jit {
        #[cfg(feature = "jit")]
        {
            let compiler = components.jit_compiler(ctx.core_arc())?
                .ok_or_else(|| anyhow::anyhow!("JIT component does not provide its compiler interface"))?;
            let code = components.execution_code(ExecutionRole::Optimizing)
                .ok_or_else(|| anyhow::anyhow!("JIT component has no code lease"))?;
            ctx.core().exec().engines.retain_code(code);
            ctx.core().exec().engines.register_jit_compiler(*compiler, *cfg)?;
            anyhow::ensure!(execution_registered(ctx, ExecMode::Jit), "JIT component did not register its execution engine");
        }
        #[cfg(not(feature = "jit"))]
        {
            anyhow::bail!("JIT execution is not compiled into this runtime");
        }
    }
    Ok(())
}

pub(crate) fn engine_registry() -> crate::exec::EngineRegistry {
    #[cfg(all(test, feature = "interp"))]
    let baseline = Some(&crate::exec::interp::engine::ENGINE as &'static dyn crate::exec::Engine);
    #[cfg(not(all(test, feature = "interp")))]
    let baseline = None;
    crate::exec::EngineRegistry::new(baseline)
}
/// Resolve an explicitly registered debugger or load the colocated component.
///
/// # Safety
/// The caller must ensure that managed execution and VM workers have not started.
#[cfg(feature = "debugger-hooks")]
pub unsafe fn prepare_debugger(ctx: &VmContext) -> anyhow::Result<super::bridge::DebugSession> {
    use super::abi::{DebuggerApi, DEBUGGER_COMPONENT};
    use super::backends::{select, BackendSource};
    use super::bridge::{debugger_backend, DebugSession};
    anyhow::ensure!(debugger_backend(ctx).is_none(), "debugger backend already installed");
    let policy = ctx.loader().native_loading();
    let components = select(
        super::options::ComponentOptions::default(),
        &BackendSource::Auto,
        DEBUGGER_COMPONENT,
        "debugger",
        policy,
    )?.create(ctx.heap().heap_epoch(), policy)?;
    let interface = components.lease::<DebuggerApi>(DEBUGGER_COMPONENT, ctx.core_arc())?
        .ok_or_else(|| anyhow::anyhow!("debugger component does not provide its debugging interface"))?;
    let code = components.code_lease(DEBUGGER_COMPONENT)
        .ok_or_else(|| anyhow::anyhow!("debugger component has no code lease"))?;
    ctx.core().exec().engines.retain_code(code.clone());
    let controller = super::debugger_cabi::install(ctx, *interface, code.clone())?;
    Ok(DebugSession { controller, code })
}
