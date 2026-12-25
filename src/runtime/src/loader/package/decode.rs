use super::*;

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

pub fn decode_program_file(fs: &dyn Vfs, path: &str) -> Result<DecodedProgram> {
    match Path::new(path).extension().and_then(|e| e.to_str()) {
        Some("zbc")  => load_zbc(fs, path),
        Some("zpkg") => load_zpkg(fs, path),
        ext => bail!(
            "unrecognised program extension {:?} in `{}`; expected .zbc or .zpkg",
            ext, path
        ),
    }
}

pub fn decode_program_bytes(raw: &[u8]) -> Result<DecodedProgram> {
    if raw.len() < 4 {
        bail!("program byte buffer is too short ({} bytes); expected at least 4 magic bytes", raw.len());
    }
    let magic = &raw[0..4];
    if magic == ZBC_MAGIC {
        load_zbc_bytes(raw)
    } else if magic == ZPKG_MAGIC {
        load_zpkg_bytes(raw)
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

    // 1.2 split-debug-symbols: probe `<basename>.zsym` adjacent to the main file
    // and merge debug info when build_id matches.
    let sidecar_path = Path::new(path).with_extension("zsym");
    if let Some(sp) = sidecar_path.to_str() {
        if let Ok(sym_raw) = fs.read(sp) {
            apply_zbc_sidecar(&mut decoded.module, &raw, &sym_raw, &sidecar_path);
            build_block_indices(&mut decoded.module);
        }
    }

    Ok(decoded)
}

fn apply_zbc_sidecar(
    module: &mut Module,
    main: &[u8],
    sym: &[u8],
    sym_path: &Path,
) {
    let main_blid = match read_build_id(main) {
        Some(b) => b,
        None => {
            crate::tracing::warn!(
                "found {} but main zbc has no BLID section; ignoring sidecar",
                sym_path.display()
            );
            return;
        }
    };
    let sidecar = match parse_zbc_sidecar(sym) {
        Ok(s) => s,
        Err(e) => {
            crate::tracing::warn!("ignoring corrupt zbc sidecar {}: {e}", sym_path.display());
            return;
        }
    };
    if sidecar.build_id != main_blid {
        crate::tracing::warn!(
            "{} build_id mismatch: main={} sidecar={}; ignored",
            sym_path.display(),
            crate::zpkg::format::short_hex(&main_blid),
            crate::zpkg::format::short_hex(&sidecar.build_id),
        );
        return;
    }
    if sidecar.functions.len() != module.functions.len() {
        crate::tracing::warn!(
            "{} function count mismatch: main has {} sidecar has {}; ignored",
            sym_path.display(),
            module.functions.len(),
            sidecar.functions.len(),
        );
        return;
    }
    for (i, fb) in sidecar.functions.into_iter().enumerate() {
        if !fb.line_table.is_empty() {
            module.functions[i].cold_mut().line_table = fb.line_table.into_boxed_slice();
        }
        if !fb.local_vars.is_empty() {
            module.functions[i].cold_mut().local_vars = fb.local_vars.into_boxed_slice();
        }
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
        content_id: None,
    })
}

fn load_zpkg(fs: &dyn Vfs, path: &str) -> Result<DecodedProgram> {
    let raw = fs.read(path).with_context(|| format!("cannot read `{path}`"))?;

    // add-indexed-zpkg-min-patch (zpkg 0.24): indexed main file (flags bit0
    // clear, not a SymOnly sidecar) → load scattered self-contained zbc via
    // the FILE directory. Path-aware only (needs the package directory).
    if raw.len() >= 10 {
        let flags = u16::from_le_bytes([raw[8], raw[9]]);
        if (flags & 0x01) == 0 && (flags & 0x04) == 0 {
            return load_zpkg_indexed(fs, path, &raw)
                .with_context(|| format!("cannot load indexed zpkg `{path}`"));
        }
    }

    // 1.5b split-debug-symbols: probe `<basename>.zsym` adjacent to the main
    // .zpkg and merge per-module debug info into the loaded modules when
    // build_id matches. We do this before merge_modules so that line tables
    // land in the right place (before namespace flattening).
    let sidecar_path = Path::new(path).with_extension("zsym");
    let sidecar_raw = sidecar_path.to_str().and_then(|sp| fs.read(sp).ok());

    load_zpkg_bytes_with_sidecar(&raw, sidecar_raw.as_deref(), Some(&sidecar_path))
        .with_context(|| format!("cannot parse zpkg `{path}`"))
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
    assemble_zpkg_program(meta.entry, meta.dependencies, module_pairs,
        impl_pairs,
        Some(meta.name)).map(|mut decoded| {
        decoded.package_version = Some(meta.version);
        decoded.content_id = Some(crate::loader::content_id(raw));
        decoded
    })
}

fn hex_lower(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

fn load_zpkg_bytes_with_sidecar(
    raw: &[u8],
    sym_raw: Option<&[u8]>,
    sym_path: Option<&Path>,
) -> Result<DecodedProgram> {
    if raw.len() < 4 || &raw[0..4] != ZPKG_MAGIC {
        bail!("not a binary zpkg payload: expected ZPKG magic bytes");
    }

    let mut package = ZpkgReader::new(raw).context("cannot read zpkg metadata")?;
    let meta = package.metadata().context("cannot read zpkg metadata")?;
    let (lazy_members, shared_strings) = package
        .modules_lazy()
        .context("cannot load modules from zpkg")?;
    let mut module_pairs = lazy_members
        .into_iter()
        .map(|(m, ns, bodies)| {
            let mut module = Module::from_ir(m);
            for (slot, func) in module.functions.iter_mut().enumerate() {
                func.set_lazy_body(std::sync::Arc::clone(&bodies), slot as u32);
            }
            (module, ns)
        })
        .collect::<Vec<_>>();

    // Apply sidecar (if present + valid + build_id matches) to per-module
    // function debug fields before flattening.
    if let Some(sym) = sym_raw {
        apply_zpkg_sidecar(&mut module_pairs, raw, sym, sym_path);
    }

    let impl_pairs = package.impl_pairs().context("cannot read zpkg IMPL section")?;
    drop(package);
    assemble_zpkg_program_with_pool(
        meta.entry,
        meta.dependencies,
        module_pairs,
        impl_pairs,
        Some(meta.name),
        Some(shared_strings),
    )
    .map(|mut decoded| {
        decoded.package_version = Some(meta.version);
        decoded.content_id = Some(crate::loader::content_id(raw));
        decoded
    })
}

/// Shared tail of every zpkg load path (packed by path / packed by bytes /
/// indexed): merge → registries/indices. Extracted by add-indexed-zpkg-min-patch
/// so indexed reuses the exact packed pipeline (zero divergence after module_pairs).
fn assemble_zpkg_program(
    entry_hint: Option<String>,
    dependencies: Vec<ZpkgDep>,
    module_pairs: Vec<(Module, String)>,
    impl_pairs: Vec<(String, String)>,
    package_name: Option<String>,
) -> Result<DecodedProgram> {
    assemble_zpkg_program_with_pool(entry_hint, dependencies, module_pairs, impl_pairs, package_name, None)
}

fn assemble_zpkg_program_with_pool(
    entry_hint: Option<String>,
    dependencies: Vec<ZpkgDep>,
    module_pairs: Vec<(Module, String)>,
    impl_pairs: Vec<(String, String)>,
    package_name: Option<String>,
    shared_string_pool: Option<Vec<String>>,
) -> Result<DecodedProgram> {
    let modules: Vec<Module> = module_pairs.into_iter().map(|(m, _)| m).collect();
    let mut module = merge_modules_with_pool(modules, shared_string_pool).context("merging zpkg modules")?;

    prepare_module(&mut module)
        .with_context(|| format!("constraint verification failed for module `{}`", module.name))?;

    Ok(DecodedProgram {
        module,
        entry_hint,
        dependencies,
        import_namespaces: vec![],
        impl_pairs,
        package_name,
        package_version: None,
        content_id: None,
    })
}

fn apply_zpkg_sidecar(
    module_pairs: &mut Vec<(Module, String)>,
    main: &[u8],
    sym: &[u8],
    sym_path: Option<&Path>,
) {
    let display_path = sym_path.map(|p| p.display().to_string()).unwrap_or_else(|| "<sidecar>".to_owned());
    let main_blid = match read_build_id(main) {
        Some(b) => b,
        None => {
            crate::tracing::warn!(
                "found {display_path} but main zpkg has no BLID section; ignoring sidecar"
            );
            return;
        }
    };
    let sidecar = match parse_zpkg_sidecar(sym) {
        Ok(s) => s,
        Err(e) => {
            crate::tracing::warn!("ignoring corrupt zpkg sidecar {display_path}: {e}");
            return;
        }
    };
    if sidecar.build_id != main_blid {
        crate::tracing::warn!(
            "{display_path} build_id mismatch: main={} sidecar={}; ignored",
            crate::zpkg::format::short_hex(&main_blid),
            crate::zpkg::format::short_hex(&sidecar.build_id),
        );
        return;
    }

    // Match by namespace: sidecar order matches main MODS order, but we
    // double-check ns equality to be defensive against future MDBG layout
    // changes.
    for ((module, ns), (sym_ns, fns)) in module_pairs.iter_mut().zip(sidecar.modules.into_iter()) {
        if ns != &sym_ns {
            crate::tracing::warn!(
                "{display_path}: sidecar module ns mismatch (main={ns}, sidecar={sym_ns}); skipped this module"
            );
            continue;
        }
        if fns.len() != module.functions.len() {
            crate::tracing::warn!(
                "{display_path}: function count mismatch in module '{ns}' (main={}, sidecar={}); skipped",
                module.functions.len(),
                fns.len(),
            );
            continue;
        }
        for (i, fb) in fns.into_iter().enumerate() {
            if !fb.line_table.is_empty() || !fb.local_vars.is_empty() {
                module.functions[i].set_debug_info(fb.line_table, fb.local_vars);
            }
        }
    }
}

fn load_zpkg_bytes(raw: &[u8]) -> Result<DecodedProgram> {
    load_zpkg_bytes_with_sidecar(raw, None, None)
}
