//! Package decoding entry points and optional session image cache.
use std::path::PathBuf;

use crate::loader::{package, DecodedProgram, LazyLoader, ZpkgCandidate};
use crate::metadata::Module;
use crate::pal::fs::Vfs;

/// Decode the Z42 program at `path` on `fs`.
/// The `.zsym` sidecar and an indexed zpkg's scattered zbcs are read from `fs` too.
///
/// Format is determined by file extension (case-insensitive):
/// - `.zbc`  → binary zbc (full mode)
/// - `.zpkg` → binary zpkg (packed mode)
pub fn decode_program_file(fs: &dyn Vfs, path: &str) -> anyhow::Result<DecodedProgram> {
    package::decode_program_file(fs, path)
}

/// Decode Z42 program bytes. The header magic selects the format.
///
/// Used by the embedding API (`z42_host_load_bytes`) where the host hands
/// the runtime raw bytes rather than a filesystem path. Behaviour
/// mirrors [`decode_program_file`] modulo the source of the byte stream;
/// the same registry / verification / index passes run.
pub fn decode_program_bytes(raw: &[u8]) -> anyhow::Result<DecodedProgram> {
    package::decode_program_bytes(raw)
}

/// Decode bytes through the optional session cache. Linked VM state stays private
/// to each returned decoded while successful decodes share their definitions.
pub(crate) fn decode_program_bytes_cached(
    bytes: &[u8],
    cache: Option<&super::ImageCache>,
) -> anyhow::Result<DecodedProgram> {
    match cache {
        Some(cache) => {
            let mut decoded = cache.program_for(&super::content_id(bytes), || {
                package::decode_program_bytes(bytes)
            })?;
            package::build_block_indices(&mut decoded.module);
            Ok(decoded)
        }
        None => package::decode_program_bytes(bytes),
    }
}

/// Cache-backed reads use the file bytes as the identity. With no cache, use
/// the path loader to retain sidecar and indexed package resolution.
pub(super) fn decode_program_file_cached(
    fs: &dyn Vfs,
    path: &str,
    cache: Option<&super::ImageCache>,
) -> anyhow::Result<DecodedProgram> {
    match cache {
        Some(cache) => decode_program_bytes_cached(&fs.read(path)?, Some(cache)),
        None => package::decode_program_file(fs, path),
    }
}

/// Precompute block label → index mapping for all functions in the module.
pub fn build_block_indices(module: &mut Module) {
    package::build_block_indices(module)
}

impl LazyLoader {
    /// Construct a dependency loader using the host runtime configuration.
    pub fn new(
        search_dirs: Vec<PathBuf>,
        main_pool_len: usize,
        declared: Vec<(String, ZpkgCandidate)>,
        initially_loaded: Vec<String>,
    ) -> Self {
        Self::new_inner(search_dirs, main_pool_len, declared, initially_loaded)
    }
}
