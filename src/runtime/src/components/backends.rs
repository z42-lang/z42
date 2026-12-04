//! Backend source selection and registration before any managed execution.
use super::options::ComponentOptions;
use anyhow::{bail, Result};
use std::path::PathBuf;
use crate::components::abi::*;
use crate::{zpkg::ExecMode, exec::EngineRegistry};

#[derive(Clone, Debug, Default)]
pub enum BackendSource {
    /// Prefer an explicitly linked implementation, then a colocated component.
    #[default]
    Auto,
    #[cfg(test)]
    Linked,
    #[cfg(test)]
    Dynamic(PathBuf),
    Disabled,
}
#[derive(Clone, Debug, Default)]
pub struct BackendOptions {
    pub interp: BackendSource,
    pub jit: BackendSource,
}
/// The native backend supports only desktop x64 and arm64 targets.
pub fn jit_supported() -> bool {
    // Single source: the build script derives `z42_jit_supported` from the
    // target matrix (build.rs); this named wrapper keeps call sites readable.
    cfg!(z42_jit_supported)
}
pub(super) fn linked(id: ComponentId) -> Option<ComponentInit> {
    if let Some(init) = super::linked::find(id) { return Some(init); }
    if id == INTERP_COMPONENT {
        #[cfg(test)]
        { return Some(crate::interp::component::z42_interp_init); }
    }
    #[cfg(test)]
    if id == PROFILER_COMPONENT { return Some(crate::profiler::component::z42_profiler_init); }
    None
}

fn backend_library(id: ComponentId) -> (&'static str, &'static str) {
    if id == INTERP_COMPONENT {
        ("z42_interp", "z42_interp_init")
    } else if id == PROFILER_COMPONENT {
        ("z42_profiler", "z42_profiler_init")
    } else if id == DEBUGGER_COMPONENT {
        ("z42_debugger", "z42_debugger_init")
    } else {
        ("z42_jit", "z42_jit_init")
    }
}
fn dynamic_paths(id: ComponentId, policy: &crate::loader::NativeLoading) -> Vec<PathBuf> {
    let (stem, _) = backend_library(id);
    crate::pal::dynlib::candidate_paths(stem, policy.search_dirs.clone())
}
fn auto_available(id: ComponentId) -> bool {
    if linked(id).is_some() { return true; }
    cfg!(feature = "component-loading") && dynamic_paths(id, &Default::default()).iter().any(|path| known_source(path))
}
pub(super) fn known_source(path: &std::path::Path) -> bool {
    if path.is_file() { return true; }
    #[cfg(any(feature = "native-interop", feature = "component-loading"))]
    if crate::loader::code::is_loaded(path) { return true; }
    false
}
/// Default sources present in this runtime pack; actual loading still validates ABI and identity.
pub fn jit_available() -> bool { cfg!(feature = "jit") && jit_supported() && auto_available(INTERP_COMPONENT) && auto_available(JIT_COMPONENT) }
pub fn interp_available() -> bool { auto_available(INTERP_COMPONENT) }
pub(super) fn select(options: ComponentOptions, source: &BackendSource, id: ComponentId, name: &str, policy: &crate::loader::NativeLoading) -> Result<ComponentOptions> {
    let init = linked(id);
    match source {
        BackendSource::Disabled => bail!("{name} backend is disabled"),
        #[cfg(test)]
        BackendSource::Linked => {
            let init = init.ok_or_else(|| anyhow::anyhow!("{name} backend is not statically linked"))?;
            Ok(unsafe { options.with_linked(id, init, super::linked::origin(id)) })
        }
        BackendSource::Auto if init.is_some() && policy.allows(super::linked::origin(id)) => {
            let init = init.ok_or_else(|| anyhow::anyhow!("{name} backend is not statically linked"))?;
            Ok(unsafe { options.with_linked(id, init, super::linked::origin(id)) })
        }
        _ => {
            policy.check(crate::loader::NativeOrigin::RuntimeLoad)?;
            let path = match source {
                #[cfg(test)]
                BackendSource::Dynamic(path) => path.clone(),
                _ => {
                    let paths = dynamic_paths(id, policy);
                    paths.iter().find(|p| p.is_file() || crate::pal::dynlib::is_loader_name(p)).cloned().ok_or_else(|| anyhow::anyhow!(
                        "{name} backend unavailable: no linked selection and dynamic library was not found; searched {}",
                        paths.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join(", ")))?
                },
            };
            if !path.is_file() && !crate::pal::dynlib::is_loader_name(&path) {
                bail!("{name} backend unavailable: no linked selection and dynamic library `{}` was not found", path.display());
            }
            let (_, symbol) = backend_library(id);
            Ok(unsafe { options.with_dynamic(id, path, symbol) })
        }
    }
}
impl BackendOptions {
    pub(crate) fn components(&self, mode: ExecMode, user: &ComponentOptions, policy: &crate::loader::NativeLoading) -> Result<ComponentOptions> {
        if mode == ExecMode::Aot { bail!("AOT mode is not implemented yet"); }
        if mode == ExecMode::Jit && !jit_supported() { bail!("JIT backend is unsupported on this target"); }
        let extra = select(ComponentOptions::default(), &self.interp, INTERP_COMPONENT, "interpreter", policy)?;
        let extra = if mode == ExecMode::Jit { select(extra, &self.jit, JIT_COMPONENT, "JIT", policy)? } else { extra };
        Ok(user.merged(&extra))
    }
}

pub(crate) fn registry() -> EngineRegistry {
    #[cfg(test)]
    let baseline = Some(&crate::interp::engine::ENGINE as &'static dyn crate::exec::Engine);
    #[cfg(not(test))]
    let baseline = None;
    let registry = EngineRegistry::new(baseline);
    registry
}
