//! Program decoding, dependency resolution and execution preparation.
//!   `decoded`      — format-dispatch load (`decode_program_file`) + zbc/zpkg loaders
//!   `indices`       — block/func index precompute

use std::path::Path;

use anyhow::{bail, Context, Result};

// Program reads go through the caller's VFS (the VM's `pal::fs::Vfs` handle), so a
// wasm host that mounts test zbcs / stdlib zpkgs into a `MemoryFs` loads them exactly
// as files on disk.
use crate::pal::fs::Vfs;

use crate::metadata::Module;
use crate::loader::locate::namespace::extract_import_namespaces_from_module;
use crate::metadata::types::{build_package_type_registry, verify_constraints};
#[cfg(test)]
use crate::metadata::types::build_type_registry;
use crate::zpkg::format::{ZpkgDep, ZBC_MAGIC, ZPKG_MAGIC};
use crate::zpkg::reader::{
    parse_zbc_sidecar, parse_zpkg_sidecar, read_build_id, read_zbc, ZpkgReader,
};

use crate::loader::package::merge::merge_modules;
pub mod decode;
/// Intra-zpkg assembly: a package's internal compilation units merge into
/// its single module at decode (zpkg-format semantics; the eager cross-package
/// merge is retired — merge-retirement M4).
pub mod merge;
mod indices;
mod union_layout;

pub use decode::DecodedProgram;
pub use indices::build_func_index;
pub use decode::{decode_program_file, decode_program_bytes};
pub use indices::build_block_indices;


/// Link only manifest dependencies present beside a trusted plugin. Never
/// publish a private dependency to the VM-wide package or function tables.
pub(crate) fn decode_private(vfs: &dyn Vfs, path: &str, siblings: bool) -> Result<Module> {
    let entry = decode_program_file(vfs, path)?;
    if !siblings { return Ok(entry.module); }
    let base = Path::new(path).parent().unwrap_or(Path::new(""));
    let mut seen = std::collections::HashSet::from([Path::new(path).to_owned()]);
    let mut modules = vec![entry.module];
    let mut pending = entry.dependencies;
    while let Some(dep) = pending.pop() {
        let file = Path::new(&dep.file);
        if file.file_name() != Some(file.as_os_str()) || file.extension().is_none_or(|ext| ext != "zpkg") {
            continue;
        }
        let next = base.join(file);
        if !seen.insert(next.clone()) { continue; }
        let name = next.to_str().context("invalid plugin dependency path")?;
        if !vfs.exists(name) { continue; }
        let dep = decode_program_file(vfs, name)?;
        pending.extend(dep.dependencies);
        modules.push(dep.module);
    }
    if modules.len() == 1 { return Ok(modules.pop().unwrap()); }
    let mut linked = merge_modules(modules)?;
    prepare_module(&mut linked)?;
    Ok(linked)
}

/// Build the type registry, validate it, then prepare execution indices.
fn prepare_module(module: &mut Module) -> Result<()> {
    union_layout::validate_fields(&module.classes)?;
    build_package_type_registry(module)?;
    verify_constraints(module)?;
    build_block_indices(module);
    build_func_index(module);
    Ok(())
}


#[cfg(test)]
#[path = "loader_tests.rs"]
mod tests;
