//! Program decoding, dependency resolution and execution preparation.
//!   `decoded`      — format-dispatch load (`decode_program_file`) + zbc/zpkg loaders
//!   `indices`       — block/func index precompute

use std::path::Path;

use anyhow::{bail, Context, Result};

// Program reads go through the caller's VFS (the VM's `pal::fs::Vfs` handle), so a
// wasm host that mounts test zbcs / stdlib zpkgs into a `MemoryFs` loads them exactly
// as files on disk.
use crate::pal::fs::Vfs;
use super::fusion_inputs::FusionInputSource;

use crate::metadata::Module;
use crate::loader::locate::namespace::extract_import_namespaces_from_module;
use crate::metadata::types::{build_package_type_registry, verify_constraints};
#[cfg(all(test, z42_test_facade))]
use crate::metadata::types::build_type_registry;
use crate::zpkg::format::{ZpkgDep, ZBC_MAGIC, ZPKG_MAGIC};
use crate::zpkg::reader::{
    parse_zbc_sidecar, parse_zpkg_sidecar, read_build_id, read_zbc, read_zpkg_file_entries,
    read_zpkg_meta, read_zpkg_modules,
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
pub use decode::{decode_program_file_with_fusion, decode_program_bytes_with_fusion};
pub use indices::build_block_indices_with_fusion;


/// Build the type registry, validate it, then prepare execution indices.
pub(super) fn prepare_module(
    module: &mut Module,
    fusion_inputs: FusionInputSource,
) -> Result<()> {
    union_layout::validate_fields(&module.classes)?;
    build_package_type_registry(module)?;
    verify_constraints(module)?;
    build_block_indices_with_fusion(module, fusion_inputs);
    build_func_index(module);
    Ok(())
}


#[cfg(all(test, z42_test_facade))]
#[path = "loader_tests.rs"]
mod tests;
