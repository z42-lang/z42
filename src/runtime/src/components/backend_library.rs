//! Colocated library names, entry symbols and platform-specific path selection.
use std::path::{Path, PathBuf};
use anyhow::{bail, Result};
use super::abi::{
    ComponentId, Z42_COMPONENT_ID_AOT, Z42_COMPONENT_ID_DEBUGGER, Z42_COMPONENT_ID_PROFILER,
};
use crate::pal::dynlib;

fn library(id: ComponentId) -> (&'static str, &'static str) {
    if id == z42_abi::component::Z42_COMPONENT_ID_INTERP {
        ("z42_interp", "z42_interp_init")
    } else if id == Z42_COMPONENT_ID_AOT {
        ("z42_aot", "z42_aot_init")
    } else if id == Z42_COMPONENT_ID_PROFILER {
        ("z42_profiler", "z42_profiler_init")
    } else if id == Z42_COMPONENT_ID_DEBUGGER {
        ("z42_debugger", "z42_debugger_init")
    } else {
        ("z42_jit", "z42_jit_init")
    }
}

pub(super) fn candidates(id: ComponentId, search_dirs: Vec<PathBuf>) -> Vec<PathBuf> {
    dynlib::candidate_paths(library(id).0, search_dirs)
}

fn loadable(path: &Path) -> bool {
    path.is_file() || dynlib::is_loader_name(path)
}

pub(super) fn resolve(
    id: ComponentId, requested: Option<&Path>, search_dirs: &[PathBuf], name: &str,
) -> Result<(PathBuf, &'static str)> {
    let path = if let Some(path) = requested {
        path.to_owned()
    } else {
        let paths = candidates(id, search_dirs.to_owned());
        paths.iter().find(|p| loadable(p)).cloned().ok_or_else(|| anyhow::anyhow!(
            "{name} backend unavailable: no linked selection and dynamic library was not found; searched {}",
            paths.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join(", ")))?
    };
    if !loadable(&path) {
        bail!("{name} backend unavailable: no linked selection and dynamic library `{}` was not found", path.display());
    }
    Ok((path, library(id).1))
}
