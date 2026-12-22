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


/// A private load binds each manifest file name once, within this link only.
/// A local miss belongs to the requester. Only a verified package binds
/// its name for all other requesters in the graph.
pub(crate) fn decode_private(
    vfs: &dyn Vfs, path: &str, siblings: bool,
    mut resolve: impl FnMut(&str, &str) -> Result<Option<String>>,
) -> Result<Module> {
    let entry = decode_program_file(vfs, path)?;
    if !siblings { return Ok(entry.module); }
    let mut bound = std::collections::HashSet::new();
    // A renamed entry owns its manifest identity, not its file name.
    if let Some(name) = &entry.package_name {
        bound.insert(format!("{name}.zpkg"));
    } else if let Some(name) = Path::new(path).file_name().and_then(|n| n.to_str()) {
        bound.insert(name.to_owned());
    }
    let mut sources = vec![(path.to_owned(), std::collections::HashSet::new())];
    let mut modules = vec![entry.module];
    let mut pending: Vec<_> = entry.dependencies.into_iter().map(|dep| (0usize, dep.file)).collect();
    while let Some((parent, file)) = pending.pop() {
        let Some(package) = file.strip_suffix(".zpkg") else { continue };
        if package.is_empty() || file.contains(['/', '\\', ':', '\0']) || bound.contains(&file) {
            continue;
        }
        let (requester, misses) = &mut sources[parent];
        if misses.contains(&file) { continue; }
        let selected = resolve(requester, &file)?;
        let name = match selected {
            Some(name) => name,
            None => {
                let next = Path::new(requester).with_file_name(&file);
                let name = next.to_str().context("invalid plugin dependency path")?;
                if !vfs.exists(name) {
                    misses.insert(file);
                    continue;
                }
                name.to_owned()
            }
        };
        let decoded = decode_program_file(vfs, &name)
            .with_context(|| format!("resolving {file} from {requester} at {name}"))?;
        if decoded.package_name.as_deref() != Some(package) {
            bail!("expected dependency {package} from {requester}, found {:?} at {name}", decoded.package_name);
        }
        bound.insert(file);
        let index = sources.len();
        sources.push((name, std::collections::HashSet::new()));
        pending.extend(decoded.dependencies.into_iter().map(|dep| (index, dep.file)));
        modules.push(decoded.module);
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
