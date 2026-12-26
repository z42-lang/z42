use super::*;

// ── Sidecar API (1.2 / 0.3 split-debug-symbols) ──────────────────────────────

/// Decoded contents of a `.zbc` sidecar (zbc with `ZbcFlags::SymOnly` set).
/// Mirrors C# `ZbcReader.SidecarData`.
#[derive(Debug)]
pub struct ZbcSidecarData {
    pub build_id: [u8; crate::format::build_id::SIZE],
    pub functions: Vec<DebugFuncEntry>,
}

/// Decoded contents of a `.zpkg` sidecar (zpkg with `FlagSymOnly` set).
/// Mirrors C# `ZpkgReader.ZpkgSidecarData`.
#[derive(Debug)]
pub struct ZpkgSidecarData {
    pub build_id: [u8; crate::format::build_id::SIZE],
    /// (namespace, per-function debug). Order matches main zpkg's MODS section.
    pub modules: Vec<(String, Vec<DebugFuncEntry>)>,
}

/// Reads only the BLID section (16-byte build_id) from any zbc or zpkg.
/// Returns None when the file has no BLID section (e.g. non-strip build).
pub fn read_build_id(data: &[u8]) -> Option<[u8; crate::format::build_id::SIZE]> {
    if data.len() < 16 { return None; }
    let sec_count = u16::from_le_bytes([data[10], data[11]]);
    let dir = read_directory(data, sec_count).ok()?;
    let sec = get_section(data, &dir, b"BLID")?;
    if sec.len() < crate::format::build_id::SIZE { return None; }
    let mut out = [0u8; crate::format::build_id::SIZE];
    out.copy_from_slice(&sec[..crate::format::build_id::SIZE]);
    Some(out)
}

/// Parses a `.zbc` sidecar (SymOnly zbc): NSPC + STRS + DBUG + BLID.
/// Returns Err when the file lacks the SymOnly flag, has no BLID, or content
/// is malformed. Caller is responsible for build_id pairing with main zbc.
pub fn parse_zbc_sidecar(data: &[u8]) -> Result<ZbcSidecarData> {
    if data.len() < 16 || &data[0..4] != ZBC_MAGIC {
        bail!("not a zbc sidecar (bad magic)");
    }
    let major = u16::from_le_bytes([data[4], data[5]]);
    let minor = u16::from_le_bytes([data[6], data[7]]);
    if major != ZBC_VERSION_MAJOR || minor != ZBC_VERSION_MINOR {
        bail!(
            "zbc sidecar {major}.{minor} not supported (writer is at \
             {ZBC_VERSION_MAJOR}.{ZBC_VERSION_MINOR}); \
             regen via xtask regen"
        );
    }
    let flags = u16::from_le_bytes([data[8], data[9]]);
    if (flags & 0x04) == 0 {
        bail!("expected SymOnly flag set; this is not a debug-symbol sidecar");
    }
    let sec_count = u16::from_le_bytes([data[10], data[11]]);
    let dir = read_directory(data, sec_count)?;

    let blid = get_section(data, &dir, b"BLID")
        .ok_or_else(|| anyhow::anyhow!("zbc sidecar missing BLID section"))?;
    if blid.len() < crate::format::build_id::SIZE {
        bail!("zbc sidecar BLID section too short");
    }
    let mut build_id = [0u8; crate::format::build_id::SIZE];
    build_id.copy_from_slice(&blid[..crate::format::build_id::SIZE]);

    let pool = get_section(data, &dir, b"STRS")
        .map(|s| read_strs(s))
        .transpose()?
        .unwrap_or_default();

    let mut shared_pool = SharedStrPool::new(pool.len());
    let functions = get_section(data, &dir, b"DBUG")
        .map(|s| read_dbug(s, &pool, &mut shared_pool))
        .transpose()?
        .unwrap_or_default();

    Ok(ZbcSidecarData { build_id, functions })
}

/// Parses a `.zpkg` sidecar (SymOnly zpkg): META + STRS + MDBG + BLID.
pub fn parse_zpkg_sidecar(data: &[u8]) -> Result<ZpkgSidecarData> {
    if data.len() < 16 || &data[0..4] != ZPKG_MAGIC {
        bail!("not a zpkg sidecar (bad magic)");
    }
    let major = u16::from_le_bytes([data[4], data[5]]);
    let minor = u16::from_le_bytes([data[6], data[7]]);
    if major != ZPKG_VERSION_MAJOR || minor != ZPKG_VERSION_MINOR {
        bail!(
            "zpkg sidecar {major}.{minor} not supported (writer is at \
             {ZPKG_VERSION_MAJOR}.{ZPKG_VERSION_MINOR}); \
             regen via xtask build stdlib"
        );
    }
    let flags = u16::from_le_bytes([data[8], data[9]]);
    if (flags & 0x04) == 0 {
        bail!("expected SymOnly flag set; this is not a debug-symbol sidecar");
    }
    let sec_count = u16::from_le_bytes([data[10], data[11]]);
    let dir = read_directory(data, sec_count)?;

    let blid = get_section(data, &dir, b"BLID")
        .ok_or_else(|| anyhow::anyhow!("zpkg sidecar missing BLID section"))?;
    if blid.len() < crate::format::build_id::SIZE {
        bail!("zpkg sidecar BLID section too short");
    }
    let mut build_id = [0u8; crate::format::build_id::SIZE];
    build_id.copy_from_slice(&blid[..crate::format::build_id::SIZE]);

    let pool = get_section(data, &dir, b"STRS")
        .map(|s| read_strs(s))
        .transpose()?
        .unwrap_or_default();

    let mdbg = get_section(data, &dir, b"MDBG")
        .ok_or_else(|| anyhow::anyhow!("zpkg sidecar missing MDBG section"))?;
    let modules = read_mdbg_section(mdbg, &pool)?;

    Ok(ZpkgSidecarData { build_id, modules })
}

pub(super) fn read_mdbg_section(sec: &[u8], pool: &[impl AsRef<str>]) -> Result<Vec<(String, Vec<DebugFuncEntry>)>> {
    let mut c = Cursor::new(sec);
    let mod_count = c.read_u32()? as usize;
    let mut result = Vec::with_capacity(mod_count);
    let mut shared_pool = SharedStrPool::new(pool.len());
    for _ in 0..mod_count {
        let ns_idx   = c.read_u32()?;
        // add-offline-symbolication (zpkg 0.34): per-func frame-name key array
        // precedes the dbug blob. The runtime merges sidecar line tables into the
        // module BY INDEX (names come from the main zpkg), so it only needs to
        // SKIP the frame-name idxs to reach the dbug body. `z42d symbolicate`
        // (offline, z42 side) is the consumer that actually reads the keys.
        let func_count = c.read_u32()? as usize;
        for _ in 0..func_count { let _frame_name_idx = c.read_u32()?; }
        let dbug_len = c.read_u32()? as usize;
        let dbug     = c.read_bytes(dbug_len)?;
        let ns = pool_str_owned(pool, ns_idx)?;
        let entries = if dbug.is_empty() { Vec::new() } else { read_dbug(dbug, pool, &mut shared_pool)? };
        result.push((ns, entries));
    }
    Ok(result)
}

// ── Lazy sidecar handle ──────────────────────────────────────────────────────

#[derive(Debug)]
enum LazySidecarSource {
    Path(std::path::PathBuf),
    Bytes(Box<[u8]>),
}

#[derive(Debug)]
enum LazySidecarKind {
    Zbc { func_count: usize },
    Zpkg { modules: Vec<(String, usize)> },
}

/// Shared lazy debug-symbol sidecar for all functions in one `.zbc` or `.zpkg`.
///
/// The `.zsym` file is neither read from disk nor parsed until a function's
/// `line_table()` or `local_vars()` is queried (stack trace, debugger,
/// reflection, or async suspend lowering).
#[derive(Debug)]
pub struct LazySidecar {
    source: LazySidecarSource,
    kind: LazySidecarKind,
    expected_build_id: [u8; crate::format::build_id::SIZE],
    cache: std::sync::OnceLock<Option<Box<[DebugFuncEntry]>>>,
}

impl LazySidecar {
    pub fn from_zbc_path(
        path: std::path::PathBuf,
        expected_build_id: [u8; crate::format::build_id::SIZE],
        func_count: usize,
    ) -> Self {
        Self {
            source: LazySidecarSource::Path(path),
            kind: LazySidecarKind::Zbc { func_count },
            expected_build_id,
            cache: std::sync::OnceLock::new(),
        }
    }

    pub fn from_zbc_bytes(
        bytes: Box<[u8]>,
        expected_build_id: [u8; crate::format::build_id::SIZE],
        func_count: usize,
    ) -> Self {
        Self {
            source: LazySidecarSource::Bytes(bytes),
            kind: LazySidecarKind::Zbc { func_count },
            expected_build_id,
            cache: std::sync::OnceLock::new(),
        }
    }

    pub fn from_zpkg_path(
        path: std::path::PathBuf,
        expected_build_id: [u8; crate::format::build_id::SIZE],
        modules: Vec<(String, usize)>,
    ) -> Self {
        Self {
            source: LazySidecarSource::Path(path),
            kind: LazySidecarKind::Zpkg { modules },
            expected_build_id,
            cache: std::sync::OnceLock::new(),
        }
    }

    pub fn from_zpkg_bytes(
        bytes: Box<[u8]>,
        expected_build_id: [u8; crate::format::build_id::SIZE],
        modules: Vec<(String, usize)>,
    ) -> Self {
        Self {
            source: LazySidecarSource::Bytes(bytes),
            kind: LazySidecarKind::Zpkg { modules },
            expected_build_id,
            cache: std::sync::OnceLock::new(),
        }
    }

    /// True once the sidecar has been materialized (whether successfully or rejected).
    #[inline]
    pub fn is_loaded(&self) -> bool {
        self.cache.get().is_some()
    }

    #[inline]
    pub fn line_table(&self, slot: usize) -> &[crate::debug::LineEntry] {
        match self.resolve().and_then(|entries| entries.get(slot)) {
            Some(entry) => &entry.line_table,
            None => &[],
        }
    }

    #[inline]
    pub fn local_vars(&self, slot: usize) -> &[crate::debug::LocalVar] {
        match self.resolve().and_then(|entries| entries.get(slot)) {
            Some(entry) => &entry.local_vars,
            None => &[],
        }
    }

    fn resolve(&self) -> Option<&[DebugFuncEntry]> {
        self.cache.get_or_init(|| self.load()).as_deref()
    }

    fn load(&self) -> Option<Box<[DebugFuncEntry]>> {
        let owned: Vec<u8>;
        let raw: &[u8] = match &self.source {
            LazySidecarSource::Path(path) => {
                owned = std::fs::read(path).ok()?;
                &owned
            }
            LazySidecarSource::Bytes(bytes) => bytes,
        };
        match &self.kind {
            LazySidecarKind::Zbc { func_count } => {
                let sidecar = parse_zbc_sidecar(raw).ok()?;
                if sidecar.build_id != self.expected_build_id || sidecar.functions.len() != *func_count {
                    return None;
                }
                Some(sidecar.functions.into_boxed_slice())
            }
            LazySidecarKind::Zpkg { modules } => {
                let sidecar = parse_zpkg_sidecar(raw).ok()?;
                if sidecar.build_id != self.expected_build_id {
                    return None;
                }
                let total: usize = modules.iter().map(|(_, count)| *count).sum();
                let mut flat = Vec::with_capacity(total);
                let mut sym_iter = sidecar.modules.into_iter();
                for (ns, expected_count) in modules {
                    match sym_iter.next() {
                        Some((sym_ns, fns)) if sym_ns == *ns && fns.len() == *expected_count => {
                            flat.extend(fns);
                        }
                        _ => {
                            flat.resize_with(flat.len() + *expected_count, DebugFuncEntry::default);
                        }
                    }
                }
                Some(flat.into_boxed_slice())
            }
        }
    }
}

