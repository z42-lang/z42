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
    LazySidecar, read_build_id, read_zbc, ZpkgReader,
};

use crate::loader::package::merge::{merge_modules, merge_modules_with_pool};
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


use crate::metadata::private_imports::{PrivateImports, SharedTarget};
pub(crate) enum DependencySource {
    Path(String),
    Shared(SharedTarget, crate::object::Value),
}

/// A private load binds each manifest file name once, within this link only.
/// A local miss belongs to the requester. Only a verified package binds
/// its name for all other requesters in the graph.
pub(crate) fn decode_private(
    vfs: &dyn Vfs, path: &str, siblings: bool,
    mut resolve: impl FnMut(&str, &str) -> Result<Option<DependencySource>>,
) -> Result<(Module, PrivateImports)> {
    let entry = decode_program_file(vfs, path)?;
    let mut imports = PrivateImports::default();
    imports.package = entry.package_name.clone();
    imports.version = entry.package_version;
    imports.contents.extend(entry.content_id);
    imports.declarations = entry.module.classes.iter().filter(|c| c.visibility == 0)
        .map(|c| c.name.clone()).collect();
    let mut bound = std::collections::HashSet::new();
    // A renamed entry owns its manifest identity, not its file name.
    if let Some(name) = &entry.package_name {
        bound.insert(format!("{name}.zpkg"));
        bound.insert(format!("{name}.zbin"));
    } else if let Some(name) = Path::new(path).file_name().and_then(|n| n.to_str()) {
        bound.insert(name.to_owned());
    }
    let mut sources = vec![(path.to_owned(), std::collections::HashSet::new())];
    // A miss is local to the requester, but a subsequent shared binding
    // satisfies every earlier request, including repeated manifest rows.
    let mut unresolved = std::collections::HashMap::<String, Vec<String>>::new();
    let mut modules = vec![entry.module];
    let mut pending: Vec<_> = if siblings {
        entry.dependencies.into_iter().map(|dep| (0usize, dep)).collect()
    } else { Vec::new() };
    while let Some((parent, dep)) = pending.pop() {
        let file = dep.file;
        if imports.contains(&file) {
            imports.bind_symbols(&file, dep.symbols)?;
            continue;
        }
        let Some(package) = super::compiled_stem(&file) else { continue };
        if package.is_empty() || file.contains(['/', '\\', ':', '\0']) || bound.contains(&file) {
            continue;
        }
        let (requester, misses) = &mut sources[parent];
        if misses.contains(&file) {
            unresolved.entry(file).or_default().extend(dep.symbols);
            continue;
        }
        let selected = resolve(requester, &file)?;
        let name = match selected {
            Some(DependencySource::Path(name)) => name,
            Some(DependencySource::Shared(target, handle)) => {
                let actual = target.module.private.as_ref().and_then(|p| p.imports.package.as_deref());
                if actual != Some(package) {
                    bail!("expected dependency {package} from {requester}, found {actual:?}");
                }
                imports.bind(file.clone(), target, handle);
                if let Some(symbols) = unresolved.remove(&file) {
                    imports.bind_symbols(&file, symbols)?;
                }
                imports.bind_symbols(&file, dep.symbols)?;
                continue;
            }
            None => {
                let next = Path::new(requester).with_file_name(&file);
                let name = next.to_str().context("invalid plugin dependency path")?;
                if !vfs.exists(name) {
                    unresolved.entry(file.clone()).or_default().extend(dep.symbols);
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
        unresolved.remove(&file);
        imports.contents.extend(decoded.content_id);
        bound.insert(file);
        let index = sources.len();
        sources.push((name, std::collections::HashSet::new()));
        pending.extend(decoded.dependencies.into_iter().map(|dep| (index, dep)));
        modules.push(decoded.module);
    }
    let mut linked = if modules.len() == 1 {
        modules.pop().unwrap()
    } else {
        let mut linked = merge_modules(modules)?;
        prepare_module(&mut linked)?;
        linked
    };
    crate::metadata::private_dispatch::link_yield(&mut linked, &imports);
    imports.link(&linked)?;
    crate::metadata::types::link_private_bases(&mut linked, &imports)?;
    Ok((linked, imports))
}

/// Build the type registry, validate it, then prepare execution indices.
fn prepare_module(module: &mut Module) -> Result<()> {
    prepare_definitions(module)?;
    build_block_indices(module);
    build_func_index(module);
    Ok(())
}

fn prepare_definitions(module: &mut Module) -> Result<()> {
    union_layout::validate_fields(&module.classes)?;
    build_package_type_registry(module)?;
    verify_constraints(module)
}


#[cfg(test)]
#[path = "loader_tests.rs"]
mod tests;
