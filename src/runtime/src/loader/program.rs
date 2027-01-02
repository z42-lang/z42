//! Prepare loaded modules for VM assembly.
use anyhow::Result;
use std::{collections::HashSet, path::PathBuf, sync::Arc};

use super::{
    availability::AvailabilityStats,
    dependency_candidates::build_declared_candidates,
    eager::load_eager_dependencies,
    package::{build_block_indices, build_func_index},
    prelude::{load_prelude, PRELUDE_FILE},
    DecodedProgram, ZpkgCandidate,
};
use crate::{metadata::Module, pal::fs::Vfs};

/// Desktop package lookup inputs. Embedding supplies a file resolver instead.
#[derive(Default)]
pub(crate) struct PackageSearch {
    pub(crate) dirs: Vec<PathBuf>,
    pub(crate) missing_sdk_hint: Option<Box<str>>,
}

/// Entry package identity and local path for runtime AOT image attachment.
#[derive(Clone, Debug)]
pub(crate) struct AotEntryPackage {
    pub(crate) source_path: Option<PathBuf>,
    pub(crate) package_name: Option<String>,
    pub(crate) content_hash: [u8; 16],
}

/// Registered dependency package functions for runtime AOT image attachment.
#[derive(Clone, Debug)]
pub(crate) struct AotPackageUnit {
    pub(crate) source_path: Option<PathBuf>,
    pub(crate) package_name: Option<String>,
    pub(crate) content_hash: [u8; 16],
    /// `(local_fn_idx, vm_fn_id, Arc<Function>)` for every function registered by this package.
    pub(crate) bound_funcs: Vec<(u32, u32, Arc<crate::metadata::Function>)>,
}

/// Parse a 32-char hex BLAKE3 `content_id` into its 16-byte binary digest.
pub(crate) fn parse_content_hash_16(hex_str: &str) -> Option<[u8; 16]> {
    if hex_str.len() != 32 {
        return None;
    }
    let bytes = hex_str.as_bytes();
    let mut out = [0u8; 16];
    for i in 0..16 {
        let hi = (bytes[i * 2] as char).to_digit(16)? as u8;
        let lo = (bytes[i * 2 + 1] as char).to_digit(16)? as u8;
        out[i] = (hi << 4) | lo;
    }
    Some(out)
}

/// Package inputs collected before VM construction.
pub(crate) struct StartupPackages {
    pub(super) entry_package: Option<super::contexts::ResidentPackage>,
    pub(super) entry_identity: Option<super::package_identity::PackageIdentity>,
    pub(crate) entry_aot: Option<AotEntryPackage>,
    pub(super) file_resolver: Option<Arc<dyn super::FileResolver>>,
    pub(super) search: PackageSearch,
    pub(crate) declared_candidates: Vec<(String, ZpkgCandidate)>,
    pub(crate) initially_loaded: Vec<String>,
    pub(crate) impl_pairs: Vec<(String, String)>,
    pub(crate) entry_dependencies: Vec<crate::zpkg::format::ZpkgDep>,
    pub(crate) programs: Vec<DecodedProgram>,
    pub(crate) program_paths: Vec<Option<PathBuf>>,
}

/// Fold against declared packages and rebuild execution indices when the module changes.
pub(crate) fn prepare_program_availability(
    fs: &dyn Vfs,
    module: &mut Module,
    packages: &StartupPackages,
) -> Option<AvailabilityStats> {
    let stats = super::availability::fold_availability(
        fs, module, &packages.declared_candidates, &packages.programs,
    );
    if stats.is_noop() {
        return None;
    }

    build_block_indices(module);
    build_func_index(module);
    Some(stats)
}

pub(crate) struct PreparedProgram {
    pub(crate) module: Module,
    pub(crate) packages: StartupPackages,
    pub(crate) entry_hint: Option<String>,
    pub(crate) initial_events: Vec<(String, Option<u64>)>,
}

fn entry_zpkg_idempotency_keys(file: &str) -> Vec<String> {
    let mut keys = Vec::new();
    if let Some(name) = std::path::Path::new(file)
        .file_name()
        .and_then(|n| n.to_str())
    {
        keys.push(name.to_string());
        if let Some(stem) = super::compiled_stem(name) {
            keys.push(format!("__loaded_path__{stem}"));
        }
    }
    keys
}

pub(crate) fn prepare_startup(
    entry_program: DecodedProgram,
    source_path: Option<&str>,
    logical_name: Option<&str>,
    fs: &dyn Vfs,
    search: PackageSearch,
    file_resolver: Option<Arc<dyn super::FileResolver>>,
    eager_dependencies: bool,
    image_cache: Option<&super::ImageCache>,
) -> Result<PreparedProgram> {
    let search = if file_resolver.is_some() { PackageSearch::default() } else { search };
    let search_dirs = &search.dirs;
    // Deps keep their whole decoded (M1 no-eager-merge registers them
    // per-package after construction); the merged path maps them to modules.
    let mut programs: Vec<crate::loader::DecodedProgram> = Vec::new();
    let mut program_paths: Vec<Option<PathBuf>> = Vec::new();
    // Track canonical paths of loaded program files to prevent duplicate loading.
    let mut loaded_paths: HashSet<PathBuf> = HashSet::new();
    // Track zpkg file names loaded eagerly at startup (initially_loaded input
    // for the lazy loader — these are excluded from on-demand candidate set).
    // Seeded with the entry zpkg's two idempotency keys (see `entry_zpkg_idempotency_keys`).
    let mut initially_loaded_zpkgs = logical_name
        .map(entry_zpkg_idempotency_keys)
        .unwrap_or_default();
    // add-runtime-observer: collect (name, byte_size) for every module loaded
    // during boot, replay-emitted as `ModuleLoaded` events after the registry exists.
    let mut loaded_for_replay: Vec<(String, Option<u64>)> = Vec::new();
    // add-crosspkg-impl-reflection: collect (target_fq, trait_fq) impl pairs
    // from every eagerly-loaded decoded; seeded into the lazy loader below.
    let mut eager_impl_pairs: Vec<(String, String)> = Vec::new();

    if let Some(resolver) = file_resolver.as_deref() {
        let resolved = super::eager::load_resolved_dependencies(
            resolver,
            &entry_program,
            image_cache,
            &mut initially_loaded_zpkgs,
        )?;
        for (name, program, byte_size) in resolved {
            program_paths.push(resolver.local_package_path(&name));
            loaded_for_replay.push((name, byte_size));
            eager_impl_pairs.extend(program.impl_pairs.iter().cloned());
            programs.push(program);
        }
    } else if let Some(prelude) = load_prelude(
        fs,
        search_dirs,
        image_cache,
        initially_loaded_zpkgs.iter().any(|name| name == PRELUDE_FILE),
    )? {
        let byte_size = std::fs::metadata(&prelude.path).ok().map(|m| m.len());
        let local_prelude = prelude
            .path
            .to_str()
            .and_then(|p| fs.local_path(p))
            .map(std::path::Path::to_path_buf);
        loaded_for_replay.push((PRELUDE_FILE.to_owned(), byte_size));
        eager_impl_pairs.extend(prelude.decoded.impl_pairs.iter().cloned());
        programs.insert(0, prelude.decoded);
        program_paths.insert(0, local_prelude);
        loaded_paths.insert(prelude.canonical_path);
        initially_loaded_zpkgs.push(PRELUDE_FILE.to_owned());
    }

    if let Some(path) = source_path {
        register_entry_as_loaded(path, &mut loaded_paths, &mut loaded_for_replay);
    }

    // 5.1d — dependency loading strategy: Interp / JIT → pure lazy (declared
    // candidates drive on-demand load); AOT → eager transitive BFS (whole
    // program compiled ahead of time, every callee merged up front).
    if file_resolver.is_none() && eager_dependencies && !search_dirs.is_empty() {
        for (local_path, decoded) in load_eager_dependencies(
            fs,
            search_dirs,
            &entry_program,
            image_cache,
            &mut loaded_paths,
            &mut initially_loaded_zpkgs,
        )? {
            eager_impl_pairs.extend(decoded.impl_pairs.iter().cloned());
            programs.push(decoded);
            program_paths.push(local_path);
        }
    }

    // Collect candidates before moving the entry metadata into the prepared program.
    let declared_candidates = if file_resolver.is_none() {
        build_declared_candidates(fs, &entry_program, search_dirs, &initially_loaded_zpkgs)
    } else {
        Vec::new()
    };

    let entry_aot = entry_program
        .content_id
        .as_deref()
        .and_then(parse_content_hash_16)
        .map(|content_hash| AotEntryPackage {
            source_path: source_path
                .and_then(|p| fs.local_path(p))
                .map(std::path::Path::to_path_buf)
                .or_else(|| file_resolver.as_deref()?.local_package_path(logical_name?)),
            package_name: entry_program.package_name.clone(),
            content_hash,
        });
    let entry_identity = super::package_identity::PackageIdentity::from_program(&entry_program);
    let entry_package = super::contexts::ResidentPackage::from_program(&entry_program);
    eager_impl_pairs.extend(entry_program.impl_pairs);

    // The decoder already prepared the entry. Dependencies are registered separately.
    Ok(PreparedProgram {
        module: entry_program.module,
        packages: StartupPackages {
            entry_identity,
            entry_package,
            entry_aot,
            file_resolver,
            search,
            declared_candidates,
            initially_loaded: initially_loaded_zpkgs,
            impl_pairs: eager_impl_pairs,
            entry_dependencies: entry_program.dependencies,
            programs,
            program_paths,
        },
        entry_hint: entry_program.entry_hint,
        initial_events: loaded_for_replay,
    })
}

/// 入口 decoded 的三重登记（fix-entry-self-reload）：
/// · `loaded_for_replay` —— observer 的 `ModuleLoaded` 事件重放；
/// · `initially_loaded_zpkgs` —— **入口自己的文件名**也进惰性加载器的已载集。缺了它，入口仍是
///   惰性候选（入口目录正是第一个搜索目录），任何一次 provider / fallback 加载都会把**正在运行
///   的入口**从磁盘再读一遍：全部符号二次注册、逐类型记歧义，随后第一个入口类型的实例化当场拒用
///   （自举 driver dist 实测：`Z42.Driver.* is provided by more than one loaded package`）；
/// · `loaded_paths` —— AOT 急切 BFS 的 canonical-path 去重集，防依赖链绕回入口时重复合并。
/// 裸 `.zbc` 的 basename 不会与任何 zpkg 候选撞名，登记无副作用。
fn register_entry_as_loaded(
    file: &str,
    loaded_paths: &mut HashSet<PathBuf>,
    loaded_for_replay: &mut Vec<(String, Option<u64>)>,
) {
    let byte_size = std::fs::metadata(file).ok().map(|m| m.len());
    loaded_for_replay.push((file.to_string(), byte_size));
    // 两个幂等键（zpkg 文件名 + `__loaded_path__<pkg>`）已由 `entry_zpkg_idempotency_keys`
    // 在 vec 初始化处统一登记（#1393）；本函数只补 replay 与 AOT 去重集——#1393 与 #1399
    // 先后落 main 时各登记了一遍，此处去重。
    if let Ok(entry_canonical) = std::path::Path::new(file).canonicalize() {
        loaded_paths.insert(entry_canonical);
    }
}
