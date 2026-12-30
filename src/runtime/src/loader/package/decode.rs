use super::*;
use super::merge::MemberPool;
use crate::zpkg::reader::{LazyStrings, ZpkgInfo};
use std::path::PathBuf;
use std::sync::Arc;

/// Result of decoding Z42 program bytes.
pub struct DecodedProgram {
    /// The merged, flat IR module ready for the VM.
    pub module: Module,
    /// Entry-point function name from the decoded's metadata, if present.
    pub entry_hint: Option<String>,
    /// Resolved dependency list from the zpkg manifest (empty for .zbc).
    pub dependencies: Vec<ZpkgDep>,
    /// Namespace prefixes extracted from the import table (populated by load_zbc).
    /// Used by main.rs to load the corresponding zpkgs.
    pub import_namespaces: Vec<String>,
    /// add-crosspkg-impl-reflection (unify P1-e): `(target_fq, trait_fq)`
    /// pairs from the zpkg IMPL section (`impl Trait for Type` declared in
    /// this package). Empty for .zbc. Merged into the lazy loader's impls
    /// registry so `Type.GetInterfaces()` sees cross-package traits.
    pub impl_pairs: Vec<(String, String)>,
    /// zpkg package name (`ZpkgFile.name`, e.g. `"repl_r1"`); `None` for a bare
    /// `.zbc`. On load the lazy loader marks `<package_name>.zpkg` as resident so a
    /// later-loaded dependent's dep-resolution loop recognises an already-loaded
    /// package instead of probing disk. Fixes the spurious "cannot read dep zpkg
    /// meta `repl_rN.zpkg`" WARN for REPL rounds compiled to bytes in memory and
    /// never written to disk. (fix-repl-inmemory-dep-warn)
    pub package_name: Option<String>,
    pub package_version: Option<String>,
    pub content_id: Option<String>,
}

/// Only a direct handoff to the loader may bypass the editable module pool
/// and the local function index. A startup dependency may still be probed
/// for method availability before registration.
enum Target {
    Program,
    Registration,
}

pub(in crate::loader) struct Registration {
    pub program: DecodedProgram,
    /// When present, this is the sole literal pool. The module has no local
    /// function index and must go directly to the VM registries.
    pub packed: Option<Arc<LazyStrings>>,
    pub source_path: Option<PathBuf>,
}

impl From<DecodedProgram> for Registration {
    fn from(program: DecodedProgram) -> Self {
        Self { program, packed: None, source_path: None }
    }
}

impl Registration {
    pub fn from_file(fs: &dyn Vfs, path: &str) -> Result<Self> {
        decode_file(fs, path, Target::Registration)
    }

    pub fn from_bytes(raw: &[u8]) -> Result<Self> {
        decode_bytes(raw, Target::Registration)
    }
}

pub fn decode_program_file(fs: &dyn Vfs, path: &str) -> Result<DecodedProgram> {
    Ok(decode_file(fs, path, Target::Program)?.program)
}

fn decode_file(fs: &dyn Vfs, path: &str, target: Target) -> Result<Registration> {
    let mut reg = match Path::new(path).extension().and_then(|e| e.to_str()) {
        Some("zbc")  => load_zbc(fs, path).map(Into::into),
        Some("zpkg") => load_zpkg(fs, path, target),
        ext => bail!(
            "unrecognised program extension {:?} in `{}`; expected .zbc or .zpkg",
            ext, path
        ),
    }?;
    reg.source_path = fs.local_path(path).map(Path::to_path_buf);
    Ok(reg)
}

pub fn decode_program_bytes(raw: &[u8]) -> Result<DecodedProgram> {
    Ok(decode_bytes(raw, Target::Program)?.program)
}

fn decode_bytes(raw: &[u8], target: Target) -> Result<Registration> {
    if raw.len() < 4 {
        bail!("program byte buffer is too short ({} bytes); expected at least 4 magic bytes", raw.len());
    }
    let magic = &raw[0..4];
    if magic == ZBC_MAGIC {
        load_zbc_bytes(raw).map(Into::into)
    } else if magic == ZPKG_MAGIC {
        load_zpkg_bytes_with_sidecar(std::borrow::Cow::Borrowed(raw), None, target, true)
    } else {
        bail!(
            "unrecognised program magic {:02x?}; expected ZBC ({:02x?}) or ZPKG ({:02x?})",
            magic,
            ZBC_MAGIC,
            ZPKG_MAGIC
        );
    }
}

// ── Format-specific loaders ───────────────────────────────────────────────────

fn load_zbc(fs: &dyn Vfs, path: &str) -> Result<DecodedProgram> {
    let raw = fs.read(path).with_context(|| format!("cannot read `{path}`"))?;
    let mut decoded = load_zbc_bytes(&raw).with_context(|| format!("cannot parse binary zbc `{path}`"))?;

    // Defer parsing until a debug query. A VFS without a local path must
    // supply the sidecar bytes here.
    let sidecar_path = Path::new(path).with_extension("zsym");
    if let Some(sp) = sidecar_path.to_str() {
        attach_zbc_sidecar(fs, &mut decoded.module, &raw, sp);
    }

    Ok(decoded)
}

fn attach_zbc_sidecar(fs: &dyn Vfs, module: &mut Module, main: &[u8], sym_path: &str) {
    if !crate::config::runtime_config().debug_symbols_enabled() {
        return;
    }
    let sidecar = if let Some(local) = fs.local_path(sym_path) {
        if !fs.exists(sym_path) {
            return;
        }
        let Some(main_blid) = read_build_id(main) else {
            return;
        };
        std::sync::Arc::new(LazySidecar::from_zbc_path(
            local.to_path_buf(),
            main_blid,
            module.functions.len(),
        ))
    } else {
        let Ok(sym_raw) = fs.read(sym_path) else {
            return;
        };
        let Some(main_blid) = read_build_id(main) else {
            return;
        };
        std::sync::Arc::new(LazySidecar::from_zbc_bytes(
            sym_raw.into_boxed_slice(),
            main_blid,
            module.functions.len(),
        ))
    };
    for (i, func) in module.functions.iter_mut().enumerate() {
        func.set_lazy_debug(std::sync::Arc::clone(&sidecar), i as u32);
    }
}

fn load_zbc_bytes(raw: &[u8]) -> Result<DecodedProgram> {
    if raw.len() < 4 || &raw[0..4] != ZBC_MAGIC {
        bail!("not a binary zbc payload: expected ZBC magic bytes");
    }

    let mut module = Module::from_ir(read_zbc(raw).context("cannot parse binary zbc")?);

    prepare_module(&mut module)
        .with_context(|| format!("constraint verification failed for module `{}`", module.name))?;

    let import_namespaces = extract_import_namespaces_from_module(&module);

    Ok(DecodedProgram {
        module,
        entry_hint: None,
        dependencies: vec![],
        import_namespaces,
        impl_pairs: vec![],
        package_name: None, // bare .zbc carries no zpkg package name
        package_version: None,
        content_id: Some(crate::loader::content_id(raw)),
    })
}

fn load_zpkg(fs: &dyn Vfs, path: &str, target: Target) -> Result<Registration> {
    let raw = fs.read(path).with_context(|| format!("cannot read `{path}`"))?;

    // add-indexed-zpkg-min-patch (zpkg 0.24): indexed main file (flags bit0
    // clear, not a SymOnly sidecar) → load scattered self-contained zbc via
    // the FILE directory. Path-aware only (needs the package directory).
    if raw.len() >= 10 {
        let flags = u16::from_le_bytes([raw[8], raw[9]]);
        if (flags & 0x01) == 0 && (flags & 0x04) == 0 {
            return load_zpkg_indexed(fs, path, &raw)
                .map(Into::into)
                .with_context(|| format!("cannot load indexed zpkg `{path}`"));
        }
    }

    // When enabled, keep local paths for deferred reads and buffer bytes
    // from other VFS sources for deferred parsing.
    let sidecar = if crate::config::runtime_config().debug_symbols_enabled() {
        let sidecar_path = Path::new(path).with_extension("zsym");
        sidecar_path.to_str().and_then(|sp| {
            if let Some(local) = fs.local_path(sp) {
                fs.exists(sp).then(|| PendingSidecar::Path(local.to_path_buf()))
            } else {
                fs.read(sp).ok().map(|b| PendingSidecar::Bytes(b.into_boxed_slice()))
            }
        })
    } else {
        None
    };

    #[cfg(not(target_arch = "wasm32"))]
    let local_path = fs.local_path(path).map(Path::to_path_buf);
    #[cfg(target_arch = "wasm32")]
    let local_path: Option<std::path::PathBuf> = None;

    let mut decoded = load_zpkg_bytes_with_sidecar(
        std::borrow::Cow::Owned(raw),
        sidecar,
        target,
        local_path.is_none(),
    )
    .with_context(|| format!("cannot parse zpkg `{path}`"))?;
    #[cfg(not(target_arch = "wasm32"))]
    if let Some(local) = local_path.as_deref() {
        if let Ok(Some(mapped)) = crate::zpkg::reader::MmapZpkgMeta::from_path(local) {
            decoded.program.module.mmap_meta = Some(mapped);
        }
    }
    Ok(decoded)
}

enum PendingSidecar {
    Path(std::path::PathBuf),
    Bytes(Box<[u8]>),
}

/// Indexed zpkg load (add-indexed-zpkg-min-patch): read the FILE directory,
/// load each scattered `<stem>.zbc` (self-contained fullMode) relative to the
/// main file's directory, verify its BLAKE3-128 content hash against the
/// index, then run the same aggregation pipeline as packed. No `.zsym`
/// pairing — indexed is dev-mode (DBUG inline in each scattered zbc).
fn load_zpkg_indexed(fs: &dyn Vfs, path: &str, raw: &[u8]) -> Result<DecodedProgram> {
    let mut package = ZpkgReader::new(raw).context("cannot read zpkg metadata")?;
    let meta = package.metadata().context("cannot read zpkg metadata")?;
    let entries = package.file_entries().context("cannot read indexed FILE directory")?;
    let base = Path::new(path)
        .parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| std::path::PathBuf::from("."));
    let mut module_pairs = Vec::with_capacity(entries.len());
    for e in &entries {
        let zbc_path = base.join(&e.rel);
        let zbc_path_str = zbc_path.to_str().with_context(|| {
            format!("indexed zpkg: non-UTF8 scattered zbc path `{}`", zbc_path.display())
        })?;
        let bytes = fs.read(zbc_path_str).with_context(|| {
            format!("indexed zpkg: cannot read scattered zbc `{}`", zbc_path.display())
        })?;
        // plain BLAKE3-128（区别于 BLID：那个是"尾 16B 清零"后的写入端标签、runtime
        // 只比相等不重算；散装 zbc 是内容原样哈希，这里**真的重算校验** ⇒ 它才是跨
        // 语言契约，算法不可单方面改）。
        let hashed = blake3::hash(&bytes);
        let digest = &hashed.as_bytes()[..16];
        if digest != e.zbc_hash {
            bail!(
                "indexed zpkg: `{}` content hash mismatch (index has {}, file is {}) — \
                 scattered zbc out of sync with the main index; rebuild the package",
                zbc_path.display(), hex_lower(&e.zbc_hash), hex_lower(digest)
            );
        }
        let module = read_zbc(&bytes)
            .with_context(|| format!("decoding scattered zbc `{}`", zbc_path.display()))?;
        let ns = module.name.clone();
        module_pairs.push((Module::from_ir(module), ns));
    }
    let impl_pairs = package.impl_pairs().context("cannot read zpkg IMPL section")?;
    drop(package);
    let content_id = crate::loader::content_id(raw);
    assemble_zpkg_program(content_id, meta, module_pairs, impl_pairs, MemberPool::Local)
}

fn hex_lower(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

fn load_zpkg_bytes_with_sidecar(
    raw: std::borrow::Cow<'_, [u8]>,
    pending_sidecar: Option<PendingSidecar>,
    target: Target,
    load_mmap_from_bytes: bool,
) -> Result<Registration> {
    if raw.len() < 4 || &raw[0..4] != ZPKG_MAGIC {
        bail!("not a binary zpkg payload: expected ZPKG magic bytes");
    }

    let mut package = ZpkgReader::new(&raw).context("cannot read zpkg metadata")?;
    let meta = package.metadata().context("cannot read zpkg metadata")?;
    // modules_lazy takes the decoded strings. Read IMPL while the pool is cached,
    // but report any module error first as before.
    let impl_pairs = package.impl_pairs();
    let (lazy_members, member_pool, packed) = match target {
        Target::Program => {
            let (members, pool) = package.modules_lazy().context("cannot load modules from zpkg")?;
            (members, MemberPool::Shared(pool), None)
        }
        Target::Registration => {
            let (members, pool) = package.modules_lazy_shared().context("cannot load modules from zpkg")?;
            (members, MemberPool::External, Some(pool))
        }
    };
    let mut module_pairs = lazy_members
        .into_iter()
        .map(|(m, ns, bodies)| {
            let mut module = Module::from_ir(m);
            for (slot, func) in module.functions.iter_mut().enumerate() {
                func.set_lazy_body(Arc::clone(&bodies), slot as u32);
            }
            (module, ns)
        })
        .collect::<Vec<_>>();

    if let Some(pending) = pending_sidecar {
        attach_zpkg_sidecar(&mut module_pairs, &raw, pending);
    }

    let impl_pairs = impl_pairs.context("cannot read zpkg IMPL section")?;
    drop(package);
    let content_id = crate::loader::content_id(&raw);
    let mmap_meta = if load_mmap_from_bytes {
        crate::zpkg::reader::MmapZpkgMeta::from_zpkg_bytes(&raw).ok().flatten()
    } else {
        None
    };
    // Release the raw `.zpkg` file buffer before merging/registry construction
    // so the file bytes do not overlap with the peak metadata allocation.
    drop(raw);
    let mut program = assemble_zpkg_program(content_id, meta, module_pairs, impl_pairs, member_pool)?;
    if let Some(mapped) = mmap_meta {
        program.module.mmap_meta = Some(mapped);
    }
    Ok(Registration { program, packed, source_path: None })
}

/// Packed indices are already package-relative even when the pool stays
/// with the decoder. Only indexed members need their literals rebased.
fn assemble_zpkg_program(
    content_id: String,
    meta: ZpkgInfo,
    module_pairs: Vec<(Module, String)>,
    impl_pairs: Vec<(String, String)>,
    pool: MemberPool,
) -> Result<DecodedProgram> {
    let modules: Vec<Module> = module_pairs.into_iter().map(|(m, _)| m).collect();
    let direct = matches!(pool, MemberPool::External);
    let mut module = merge_modules_with_pool(modules, pool).context("merging zpkg modules")?;

    if direct {
        prepare_definitions(&mut module)
    } else {
        prepare_module(&mut module)
    }.with_context(|| format!("constraint verification failed for module `{}`", module.name))?;

    Ok(DecodedProgram {
        module,
        entry_hint: meta.entry,
        dependencies: meta.dependencies,
        import_namespaces: vec![],
        impl_pairs,
        package_name: Some(meta.name),
        package_version: Some(meta.version),
        content_id: Some(content_id),
    })
}

fn attach_zpkg_sidecar(
    module_pairs: &mut [(Module, String)],
    main: &[u8],
    pending: PendingSidecar,
) {
    let Some(main_blid) = read_build_id(main) else {
        return;
    };
    let module_specs: Vec<(String, usize)> = module_pairs
        .iter()
        .map(|(m, ns)| (ns.clone(), m.functions.len()))
        .collect();
    let sidecar = std::sync::Arc::new(match pending {
        PendingSidecar::Path(path) => LazySidecar::from_zpkg_path(path, main_blid, module_specs),
        PendingSidecar::Bytes(bytes) => LazySidecar::from_zpkg_bytes(bytes, main_blid, module_specs),
    });
    let mut slot = 0u32;
    for (module, _) in module_pairs.iter_mut() {
        for func in &mut module.functions {
            func.set_lazy_debug(std::sync::Arc::clone(&sidecar), slot);
            slot += 1;
        }
    }
}
