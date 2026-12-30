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
    let policy = ctx.loader().native_loading();
    let selected = backends.components(mode, components, policy)?;
    let mut roles = Vec::new();
    #[cfg(feature = "interp")]
    let mut selected = {
        use z42_abi::component::Z42_COMPONENT_ID_INTERP;
        roles.push((ExecutionRole::Baseline, Z42_COMPONENT_ID_INTERP));
        super::backends::select(
            selected,
            &BackendSource::Auto,
            Z42_COMPONENT_ID_INTERP,
            "interpreter",
            policy,
        )?
    };
    #[cfg(not(feature = "interp"))]
    let mut selected = selected;

    let mut aot_uses_jit_fallback = false;
    if mode == ExecMode::Jit {
        roles.push((ExecutionRole::Optimizing, crate::components::abi::Z42_COMPONENT_ID_JIT));
    } else if mode == ExecMode::Aot {
        roles.push((ExecutionRole::Aot, crate::components::abi::Z42_COMPONENT_ID_AOT));
        let rt_cfg = crate::vm::app_state::runtime_config(ctx);
        match rt_cfg.aot_fallback.as_deref().unwrap_or("auto") {
            "interp" => {}
            "jit" => {
                anyhow::ensure!(
                    super::backends::jit_supported(),
                    "aot-fallback=`jit` requested, but JIT is unsupported on this target"
                );
                selected = super::backends::select(
                    selected,
                    &backends.jit,
                    crate::components::abi::Z42_COMPONENT_ID_JIT,
                    "JIT",
                    policy,
                )?;
                roles.push((ExecutionRole::Optimizing, crate::components::abi::Z42_COMPONENT_ID_JIT));
                aot_uses_jit_fallback = true;
            }
            "auto" => {
                if super::backends::jit_supported()
                    && !matches!(backends.jit, BackendSource::Disabled)
                {
                    if let Ok(with_jit) = super::backends::select(
                        selected.clone(),
                        &backends.jit,
                        crate::components::abi::Z42_COMPONENT_ID_JIT,
                        "JIT",
                        policy,
                    ) {
                        selected = with_jit;
                        roles.push((
                            ExecutionRole::Optimizing,
                            crate::components::abi::Z42_COMPONENT_ID_JIT,
                        ));
                        aot_uses_jit_fallback = true;
                    }
                }
            }
            other => anyhow::bail!(
                "invalid `aot-fallback` setting `{other}`; expected `auto`, `jit`, or `interp`"
            ),
        }
    }
    let bindings = ExecutionBindings::new(roles)?;
    ctx.core().profiling().set_source(profiler.clone())?;
    selected.install_bound(ctx, bindings)?;
    attach_execution(ctx, mode, jit_config, aot_uses_jit_fallback)?;
    Ok(())
}

/// Pure lookup: no discovery, loading, factory callbacks or instance creation.
#[cfg(test)]
pub(crate) fn optimizing_engine(
    ctx: &VmContext,
) -> Result<Option<ComponentLease<crate::components::abi::OptimizingEngineApi>>> {
    match ctx.core().components().get() {
        Some(components) => components.optimizing_engine(ctx.core_arc()),
        None => Ok(None),
    }
}

/// Known source presence, not an ABI-validity guarantee. Preparation validates it.
pub(crate) fn execution_available(role: ExecutionRole) -> bool {
    match role {
        ExecutionRole::Baseline => super::backends::interp_available(),
        ExecutionRole::Optimizing => super::backends::jit_available(),
        ExecutionRole::Aot => super::backends::aot_available(),
    }
}

/// Whether this execution mode already has a registered engine on the VM.
pub(crate) fn execution_registered(ctx: &VmContext, mode: ExecMode) -> bool {
    ctx.core().exec().engines.is_registered(mode)
}

pub(crate) use super::profiling::{ProfilingState, prepare as prepare_profiler};

fn resolve_package_aot_descriptor(
    ctx: &VmContext,
    source_path: Option<&std::path::Path>,
    package_name: Option<&str>,
    content_hash: &[u8; 16],
) -> Result<Option<*const crate::components::abi::Z42AotImageDescriptor>> {
    let policy = ctx.loader().native_loading();
    let derived_stem = source_path
        .and_then(|p| p.file_name())
        .and_then(|n| n.to_str())
        .map(super::aot::strip_program_ext);
    let effective_name = package_name.filter(|s| !s.is_empty()).or(derived_stem);
    if let Some(path) = source_path {
        let slug = super::aot::sanitize_symbol_slug(effective_name.unwrap_or("module"));
        if let Some((desc, code_lease)) = super::aot::load_sidecar_aot_image(path, &slug, policy)? {
            ctx.core().exec().engines.retain_code(code_lease);
            return Ok(Some(desc));
        }
    }
    super::aot::find_static_aot_image(effective_name, content_hash, policy)
}

fn attach_aot_images(ctx: &VmContext, aot_tier: &crate::exec::engine::AotTier) -> Result<()> {
    if let (Some(module), Some(entry_pkg)) = (ctx.module(), ctx.loader().aot_entry_package()) {
        if let Some(desc) = resolve_package_aot_descriptor(
            ctx,
            entry_pkg.source_path.as_deref(),
            entry_pkg.package_name.as_deref(),
            &entry_pkg.content_hash,
        )? {
            let label = entry_pkg
                .package_name
                .as_deref()
                .or_else(|| {
                    entry_pkg
                        .source_path
                        .as_deref()
                        .and_then(|p| p.file_name())
                        .and_then(|n| n.to_str())
                })
                .unwrap_or(&module.name);
            let funcs = module
                .functions
                .iter()
                .enumerate()
                .map(|(idx, f)| (idx as u32, idx as u32, f));
            unsafe {
                aot_tier.attach_package_image(ctx, label, &entry_pkg.content_hash, desc, funcs)?;
            }
        }
    }

    for pkg in ctx.loader().drain_aot_packages() {
        if let Some(desc) = resolve_package_aot_descriptor(
            ctx,
            pkg.source_path.as_deref(),
            pkg.package_name.as_deref(),
            &pkg.content_hash,
        )? {
            let label = pkg
                .package_name
                .as_deref()
                .or_else(|| {
                    pkg.source_path
                        .as_deref()
                        .and_then(|p| p.file_name())
                        .and_then(|n| n.to_str())
                })
                .unwrap_or("<dependency>");
            let funcs = pkg
                .bound_funcs
                .iter()
                .map(|(local_idx, fn_id, f)| (*local_idx, *fn_id, f.as_ref()));
            unsafe {
                aot_tier.attach_package_image(ctx, label, &pkg.content_hash, desc, funcs)?;
            }
        }
    }
    Ok(())
}

pub(super) fn attach_execution(
    ctx: &VmContext,
    mode: ExecMode,
    cfg: &crate::exec::JitConfig,
    aot_uses_jit_fallback: bool,
) -> Result<()> {
    let components = ctx.core().components().get()
        .ok_or_else(|| anyhow::anyhow!("execution components are not prepared"))?;
    if !execution_registered(ctx, ExecMode::Interp) {
        #[cfg(feature = "interp")]
        {
            let lease = components.baseline_engine(ctx.core_arc())?
                .ok_or_else(|| anyhow::anyhow!("baseline component does not provide BaselineEngineApi"))?;
            let code = components.execution_code(ExecutionRole::Baseline)
                .ok_or_else(|| anyhow::anyhow!("baseline component has no code lease"))?;
            let cfg = crate::vm::app_state::runtime_config(ctx);
            let baseline_cfg = z42_abi::component::AbiBaselineConfig {
                no_fusion: u8::from(cfg.no_fusion),
                no_typed_fusion: u8::from(cfg.no_typed_fusion),
                fusion_debug: u8::from(cfg.fusion_debug),
                _pad: 0,
            };
            ctx.core().exec().engines.retain_code(code);
            ctx.core().exec().engines.register_baseline_engine(*lease, lease.context(), baseline_cfg)?;
        }
        #[cfg(not(feature = "interp"))]
        {
            anyhow::bail!("interpreter execution is not compiled into this runtime");
        }
    }

    if mode == ExecMode::Jit {
        let lease = components.optimizing_engine(ctx.core_arc())?
            .ok_or_else(|| anyhow::anyhow!("optimizing component does not provide OptimizingEngineApi"))?;
        let code = components.execution_code(ExecutionRole::Optimizing)
            .ok_or_else(|| anyhow::anyhow!("optimizing component has no code lease"))?;
        ctx.core().exec().engines.retain_code(code);
        ctx.core().exec().engines.register_optimizing_engine(*lease, lease.context(), *cfg)?;
        anyhow::ensure!(
            execution_registered(ctx, ExecMode::Jit),
            "optimizing component did not register its execution engine"
        );
    } else if mode == ExecMode::Aot {
        let module = ctx
            .module()
            .ok_or_else(|| anyhow::anyhow!("AOT mode requires an entry module on the VM"))?;
        let aot_lease = components
            .aot_engine(ctx.core_arc())?
            .ok_or_else(|| anyhow::anyhow!("AOT component does not provide AotEngineApi"))?;
        let aot_code = components
            .execution_code(ExecutionRole::Aot)
            .ok_or_else(|| anyhow::anyhow!("AOT component has no code lease"))?;
        ctx.core().exec().engines.retain_code(aot_code);

        let aot_tier =
            crate::exec::engine::AotTier::create(*aot_lease, aot_lease.context(), ctx, &module)?;
        attach_aot_images(ctx, &aot_tier)?;

        let active_tier = if aot_uses_jit_fallback {
            let jit_lease = components.optimizing_engine(ctx.core_arc())?.ok_or_else(|| {
                anyhow::anyhow!("optimizing component does not provide OptimizingEngineApi")
            })?;
            let jit_code = components
                .execution_code(ExecutionRole::Optimizing)
                .ok_or_else(|| anyhow::anyhow!("optimizing component has no code lease"))?;
            ctx.core().exec().engines.retain_code(jit_code);
            ctx.core().exec().engines.register_optimizing_engine(
                *jit_lease,
                jit_lease.context(),
                *cfg,
            )?;
            let jit_tier = crate::exec::engine::OptimizingTier::create(
                *jit_lease,
                jit_lease.context(),
                ctx,
                &module,
                *cfg,
            )?;
            crate::exec::ActiveTier::new(crate::exec::engine::CompositeTier {
                aot: aot_tier,
                jit: jit_tier,
            })
        } else {
            crate::exec::ActiveTier::new(aot_tier)
        };

        ctx.core().exec().engines.register_aot_engine(active_tier)?;
        crate::exec::refresh_tier(ctx);
        anyhow::ensure!(
            execution_registered(ctx, ExecMode::Aot),
            "AOT component did not register its execution engine"
        );
    }
    Ok(())
}

pub(crate) fn engine_registry() -> crate::exec::EngineRegistry {
    #[cfg(all(test, feature = "interp"))]
    {
        crate::exec::EngineRegistry::with_test_baseline()
    }
    #[cfg(not(all(test, feature = "interp")))]
    {
        crate::exec::EngineRegistry::new()
    }
}
#[cfg(feature = "debugger-hooks")]
pub use super::debugger_abi::DebugSession;
#[cfg(all(feature = "cli", feature = "debugger-hooks", not(target_arch = "wasm32")))]
pub(crate) use super::debugger_abi::DebugStop;

/// Resolve an explicitly registered debugger or load the colocated component.
///
/// # Safety
/// The caller must ensure that managed execution and VM workers have not started.
#[cfg(feature = "debugger-hooks")]
pub unsafe fn prepare_debugger(ctx: &VmContext) -> anyhow::Result<DebugSession> {
    unsafe { prepare_observed_debugger(ctx, DebugTarget::Local) }
}

#[cfg(feature = "debugger-hooks")]
pub(crate) type StopObserver = std::sync::Arc<dyn Fn(&str, u32, u32, &str) + Send + Sync>;

#[cfg(feature = "debugger-hooks")]
#[derive(Clone)]
pub(crate) struct RemoteDebug {
    pub port: u16,
    pub timeout_ms: u32,
    pub token: String,
}

#[cfg(feature = "debugger-hooks")]
impl RemoteDebug {
    pub fn new(port: u16, timeout_ms: u32, token: String) -> anyhow::Result<Self> {
        anyhow::ensure!(port != 0 && (3000..=120000).contains(&timeout_ms), "invalid debug port or timeout");
        anyhow::ensure!((32..=128).contains(&token.len()) && token.bytes().all(|c| c.is_ascii_hexdigit()),
            "expected a 32–128 digit hex debug token");
        Ok(Self { port, timeout_ms, token })
    }
}

#[cfg(feature = "debugger-hooks")]
pub(crate) enum DebugTarget {
    Local,
    #[cfg(feature = "static-embedding")]
    Observer(StopObserver),
    Remote(RemoteDebug),
}

/// As for prepare_debugger, install before managed execution starts.
#[cfg(feature = "debugger-hooks")]
pub(crate) unsafe fn prepare_observed_debugger(
    ctx: &VmContext, target: DebugTarget,
) -> anyhow::Result<DebugSession> {
    use super::abi::{DebuggerApi, Z42_COMPONENT_ID_DEBUGGER};
    use super::backends::{select, BackendSource};
    use super::bridge::debugger_backend;
    anyhow::ensure!(debugger_backend(ctx).is_none(), "debugger backend already installed");
    let policy = ctx.loader().native_loading();
    let components = select(
        super::options::ComponentOptions::default(),
        &BackendSource::Auto,
        Z42_COMPONENT_ID_DEBUGGER,
        "debugger",
        policy,
    )?.create(ctx.heap().heap_epoch(), policy)?;
    let interface = components.lease::<DebuggerApi>(Z42_COMPONENT_ID_DEBUGGER, ctx.core_arc())?
        .ok_or_else(|| anyhow::anyhow!("debugger component does not provide its debugging interface"))?;
    let code = components.code_lease(Z42_COMPONENT_ID_DEBUGGER)
        .ok_or_else(|| anyhow::anyhow!("debugger component has no code lease"))?;
    ctx.core().exec().engines.retain_code(code.clone());
    let controller = super::debugger_abi::install(ctx, *interface, code.clone(), target)?;
    Ok(DebugSession {
        controller, code,
        #[cfg(all(feature = "cli", feature = "debugger-hooks", not(target_arch = "wasm32")))]
        scheduler: std::sync::Arc::downgrade(&ctx.core().exec().task_runtime),
    })
}
