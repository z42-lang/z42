//! Backend selection policy and required components for each execution mode.
use super::{backend_library, options::ComponentOptions, static_factories};
use anyhow::{bail, Result};
#[cfg(test)]
use std::path::PathBuf;
use super::abi::{ComponentId, INTERP_COMPONENT, JIT_COMPONENT};
use crate::zpkg::ExecMode;

#[derive(Clone, Debug, Default)]
pub(crate) enum BackendSource {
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
pub(crate) struct BackendOptions {
    pub(crate) interp: BackendSource,
    pub(crate) jit: BackendSource,
}
/// The native backend supports only desktop x64 and arm64 targets.
pub(crate) fn jit_supported() -> bool {
    // Single source: the build script derives `z42_jit_supported` from the
    // target matrix (build.rs); this named wrapper keeps call sites readable.
    cfg!(z42_jit_supported)
}
fn auto_available(id: ComponentId) -> bool {
    if static_factories::backend(id).is_some() { return true; }
    cfg!(feature = "component-loading")
        && backend_library::candidates(id, crate::loader::NativeLoading::default().search_dirs)
            .iter().any(|path| known_source(path))
}
pub(super) fn known_source(path: &std::path::Path) -> bool {
    if path.is_file() { return true; }
    #[cfg(any(feature = "native-interop", feature = "component-loading"))]
    if crate::loader::code::is_loaded(path) { return true; }
    false
}
/// Default sources present in this runtime pack; actual loading still validates ABI and identity.
pub(crate) fn jit_available() -> bool { cfg!(feature = "jit") && jit_supported() && interp_available() && auto_available(JIT_COMPONENT) }
pub(crate) fn interp_available() -> bool { cfg!(feature = "interp") || auto_available(INTERP_COMPONENT) }
pub(super) fn select(options: ComponentOptions, source: &BackendSource, id: ComponentId, name: &str, policy: &crate::loader::NativeLoading) -> Result<ComponentOptions> {
    let init = static_factories::backend(id);
    match source {
        BackendSource::Disabled => bail!("{name} backend is disabled"),
        #[cfg(test)]
        BackendSource::Linked => {
            let init = init.ok_or_else(|| anyhow::anyhow!("{name} backend is not statically linked"))?;
            Ok(unsafe { options.with_linked(id, init, static_factories::origin(id)) })
        }
        BackendSource::Auto if init.is_some() && policy.allows(static_factories::origin(id)) => {
            let init = init.ok_or_else(|| anyhow::anyhow!("{name} backend is not statically linked"))?;
            Ok(unsafe { options.with_linked(id, init, static_factories::origin(id)) })
        }
        _ => {
            policy.check(crate::loader::NativeOrigin::RuntimeLoad)?;
            let requested = match source {
                #[cfg(test)]
                BackendSource::Dynamic(path) => Some(path.as_path()),
                _ => None,
            };
            let (path, symbol) = backend_library::resolve(id, requested, &policy.search_dirs, name)?;
            Ok(unsafe { options.with_dynamic(id, path, symbol) })
        }
    }
}
impl BackendOptions {
    pub(crate) fn components(&self, mode: ExecMode, user: &ComponentOptions, policy: &crate::loader::NativeLoading) -> Result<ComponentOptions> {
        if mode == ExecMode::Aot { bail!("AOT mode is not implemented yet"); }
        if mode == ExecMode::Jit && !jit_supported() { bail!("JIT backend is unsupported on this target"); }
        let extra = if matches!(self.interp, BackendSource::Auto)
            && static_factories::backend(INTERP_COMPONENT).is_none()
            && cfg!(feature = "interp")
        {
            ComponentOptions::default()
        } else {
            select(ComponentOptions::default(), &self.interp, INTERP_COMPONENT, "interpreter", policy)?
        };
        let extra = if mode == ExecMode::Jit { select(extra, &self.jit, JIT_COMPONENT, "JIT", policy)? } else { extra };
        Ok(user.merged(&extra))
    }
}
