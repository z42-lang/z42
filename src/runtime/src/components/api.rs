//! VM-only capability access. Provider identities and management stay inside components.
use crate::{vm::VmContext, zpkg::ExecMode};
use anyhow::Result;
pub(crate) use super::execution_roles::ExecutionRole;
pub(crate) use super::backends::{BackendOptions, BackendSource};
pub(crate) use super::instance::VmComponents;
pub(crate) use super::options::ComponentOptions;
#[cfg(test)]
pub(crate) use super::instance::ComponentLease;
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
    #[cfg(feature = "component-interp")]
    let selected = {
        use z42_abi::component::INTERP_COMPONENT;
        // Desktop requires a provider. Portable archives keep their built-in
        // fallback and must never probe the filesystem for an optional interpreter.
        if cfg!(feature = "external-interp") || super::static_factories::find(INTERP_COMPONENT).is_some() {
            roles.push((ExecutionRole::Baseline, INTERP_COMPONENT));
            super::backends::select(selected, &BackendSource::Auto, INTERP_COMPONENT, "interpreter", ctx.loader().native_loading())?
        } else {
            selected
        }
    };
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
#[cfg(test)]
pub(crate) fn jit_compiler(ctx: &VmContext) -> Result<Option<ComponentLease<crate::components::abi::JitCompilerApi>>> {
    match ctx.core().components().get() {
        Some(components) => components.jit_compiler(ctx.core_arc()),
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
    if !execution_registered(ctx, ExecMode::Interp) {
        #[cfg(feature = "interp")]
        {
            #[cfg(feature = "component-interp")]
            if let Some(code) = components.execution_code(ExecutionRole::Baseline) {
                use z42_abi::component::{InterpreterApi, InterpreterSlices, INTERP_COMPONENT};
                let api = components.lease::<InterpreterApi>(INTERP_COMPONENT, ctx.core_arc())?
                    .ok_or_else(|| anyhow::anyhow!("missing interpreter interface"))?;
                ctx.core().exec().engines.retain_code(code);
                let slices = components.lease::<InterpreterSlices>(INTERP_COMPONENT, ctx.core_arc())?.is_some();
                let driver = crate::exec::engine::InterpreterDriver { api: *api, slices };
                ctx.core().exec().engines.interpreter.set(driver)
                    .map_err(|_| anyhow::anyhow!("interpreter already attached"))?;
            }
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
            ctx.core().exec().engines.register_jit_compiler(
                &crate::exec::jit_rt::engine::ENGINE, *compiler, compiler.context(), *cfg,
            )?;
            anyhow::ensure!(execution_registered(ctx, ExecMode::Jit), "JIT component did not register its execution engine");
        }
        #[cfg(not(feature = "jit"))]
        {
            let _ = (components, cfg);
            anyhow::bail!("JIT execution is not compiled into this runtime");
        }
    }
    Ok(())
}

pub(crate) fn engine_registry() -> crate::exec::EngineRegistry {
    #[cfg(all(test, feature = "interp"))]
    let baseline = Some(&crate::exec::interp::engine::ENGINE as &'static dyn crate::exec::engine::BaselineEngine);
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
    unsafe { prepare_observed_debugger(ctx, None) }
}

#[cfg(feature = "debugger-hooks")]
pub(crate) type StopObserver = std::sync::Arc<dyn Fn(&str, u32, u32, &str) + Send + Sync>;

/// As for prepare_debugger, install before managed execution starts.
#[cfg(feature = "debugger-hooks")]
pub(crate) unsafe fn prepare_observed_debugger(
    ctx: &VmContext, observer: Option<StopObserver>,
) -> anyhow::Result<super::bridge::DebugSession> {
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
    let controller = super::debugger_cabi::install(ctx, *interface, code.clone(), observer)?;
    Ok(DebugSession { controller, code })
}

/// White-box execution tests use the same service negotiation as a linked provider.
#[cfg(all(test, feature = "jit"))]
pub(crate) fn install_test_compiler(ctx: &VmContext) -> Result<()> {
    use super::abi::JIT_COMPONENT;
    if ctx.core().exec().engines.jit_compiler().is_ok() {
        return Ok(());
    }
    let options = unsafe { ComponentOptions::default().with_static(JIT_COMPONENT, z42_jit::z42_jit_init) };
    let bindings = ExecutionBindings::new([(ExecutionRole::Optimizing, JIT_COMPONENT)])?;
    options.install_bound(ctx, bindings)?;
    let compiler = jit_compiler(ctx)?.ok_or_else(|| anyhow::anyhow!("missing test compiler"))?;
    ctx.core().exec().engines.register_jit_compiler(
        &crate::exec::jit_rt::engine::ENGINE, *compiler, compiler.context(),
        crate::config::runtime_config().jit_config(),
    )
}
