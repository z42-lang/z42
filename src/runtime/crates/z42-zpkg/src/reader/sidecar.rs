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

type LineTableSlice = Box<[Box<[crate::debug::LineEntry]>]>;
type LocalVarsSlice = Box<[Box<[crate::debug::LocalVar]>]>;

#[derive(Debug)]
struct LazyModuleSlot {
    namespace: String,
    start_slot: usize,
    func_count: usize,
    lines: std::sync::OnceLock<Option<LineTableSlice>>,
    locals: std::sync::OnceLock<Option<LocalVarsSlice>>,
}

#[derive(Debug)]
enum LazySidecarKind {
    Zbc {
        func_count: usize,
        lines: std::sync::OnceLock<Option<LineTableSlice>>,
        locals: std::sync::OnceLock<Option<LocalVarsSlice>>,
    },
    Zpkg {
        modules: Box<[LazyModuleSlot]>,
    },
}

/// Shared lazy debug-symbol sidecar for all functions in one `.zbc` or `.zpkg`.
///
/// The `.zsym` file is neither read from disk nor parsed until a function's
/// `line_table()` or `local_vars()` is queried. For `.zpkg` sidecars, decoding
/// is scoped to the queried module and separates `line_table` (stack traces)
/// from `local_vars` (debugger), so a stack trace never decodes unrelated
/// modules or allocates local-variable tables.
#[derive(Debug)]
pub struct LazySidecar {
    source: LazySidecarSource,
    kind: LazySidecarKind,
    expected_build_id: [u8; crate::format::build_id::SIZE],
}

impl LazySidecar {
    pub fn from_zbc_path(
        path: std::path::PathBuf,
        expected_build_id: [u8; crate::format::build_id::SIZE],
        func_count: usize,
    ) -> Self {
        Self {
            source: LazySidecarSource::Path(path),
            kind: LazySidecarKind::Zbc {
                func_count,
                lines: std::sync::OnceLock::new(),
                locals: std::sync::OnceLock::new(),
            },
            expected_build_id,
        }
    }

    pub fn from_zbc_bytes(
        bytes: Box<[u8]>,
        expected_build_id: [u8; crate::format::build_id::SIZE],
        func_count: usize,
    ) -> Self {
        Self {
            source: LazySidecarSource::Bytes(bytes),
            kind: LazySidecarKind::Zbc {
                func_count,
                lines: std::sync::OnceLock::new(),
                locals: std::sync::OnceLock::new(),
            },
            expected_build_id,
        }
    }

    pub fn from_zpkg_path(
        path: std::path::PathBuf,
        expected_build_id: [u8; crate::format::build_id::SIZE],
        modules: Vec<(String, usize)>,
    ) -> Self {
        Self {
            source: LazySidecarSource::Path(path),
            kind: LazySidecarKind::Zpkg {
                modules: build_module_slots(modules),
            },
            expected_build_id,
        }
    }

    pub fn from_zpkg_bytes(
        bytes: Box<[u8]>,
        expected_build_id: [u8; crate::format::build_id::SIZE],
        modules: Vec<(String, usize)>,
    ) -> Self {
        Self {
            source: LazySidecarSource::Bytes(bytes),
            kind: LazySidecarKind::Zpkg {
                modules: build_module_slots(modules),
            },
            expected_build_id,
        }
    }

    /// True once any module's line table or local-variable table has been materialized.
    #[inline]
    pub fn is_loaded(&self) -> bool {
        match &self.kind {
            LazySidecarKind::Zbc { lines, locals, .. } => {
                lines.get().is_some() || locals.get().is_some()
            }
            LazySidecarKind::Zpkg { modules } => modules
                .iter()
                .any(|m| m.lines.get().is_some() || m.locals.get().is_some()),
        }
    }

    /// True if module `module_idx` has materialized its line table (`.zpkg` sidecars).
    #[cfg(test)]
    pub(crate) fn is_module_lines_loaded(&self, module_idx: usize) -> bool {
        match &self.kind {
            LazySidecarKind::Zpkg { modules } => {
                modules.get(module_idx).is_some_and(|m| m.lines.get().is_some())
            }
            LazySidecarKind::Zbc { lines, .. } => module_idx == 0 && lines.get().is_some(),
        }
    }

    /// True if module `module_idx` has materialized its local-variable table.
    #[cfg(test)]
    pub(crate) fn is_module_locals_loaded(&self, module_idx: usize) -> bool {
        match &self.kind {
            LazySidecarKind::Zpkg { modules } => {
                modules.get(module_idx).is_some_and(|m| m.locals.get().is_some())
            }
            LazySidecarKind::Zbc { locals, .. } => module_idx == 0 && locals.get().is_some(),
        }
    }

    #[inline]
    pub fn line_table(&self, slot: usize) -> &[crate::debug::LineEntry] {
        match &self.kind {
            LazySidecarKind::Zbc { func_count, lines, .. } => {
                let table = lines.get_or_init(|| self.load_zbc_lines(*func_count));
                table
                    .as_deref()
                    .and_then(|fns| fns.get(slot))
                    .map(|b| &**b)
                    .unwrap_or(&[])
            }
            LazySidecarKind::Zpkg { modules } => {
                let Some((mi, local)) = find_module_slot(modules, slot) else {
                    return &[];
                };
                let m = &modules[mi];
                let table = m.lines.get_or_init(|| {
                    self.load_zpkg_module_lines(mi, &m.namespace, m.func_count)
                });
                table
                    .as_deref()
                    .and_then(|fns| fns.get(local))
                    .map(|b| &**b)
                    .unwrap_or(&[])
            }
        }
    }

    #[inline]
    pub fn local_vars(&self, slot: usize) -> &[crate::debug::LocalVar] {
        match &self.kind {
            LazySidecarKind::Zbc { func_count, locals, .. } => {
                let table = locals.get_or_init(|| self.load_zbc_locals(*func_count));
                table
                    .as_deref()
                    .and_then(|fns| fns.get(slot))
                    .map(|b| &**b)
                    .unwrap_or(&[])
            }
            LazySidecarKind::Zpkg { modules } => {
                let Some((mi, local)) = find_module_slot(modules, slot) else {
                    return &[];
                };
                let m = &modules[mi];
                let table = m.locals.get_or_init(|| {
                    self.load_zpkg_module_locals(mi, &m.namespace, m.func_count)
                });
                table
                    .as_deref()
                    .and_then(|fns| fns.get(local))
                    .map(|b| &**b)
                    .unwrap_or(&[])
            }
        }
    }

    fn with_raw<T>(&self, f: impl FnOnce(&[u8]) -> Option<T>) -> Option<T> {
        match &self.source {
            LazySidecarSource::Path(path) => {
                let owned = std::fs::read(path).ok()?;
                f(&owned)
            }
            LazySidecarSource::Bytes(bytes) => f(bytes),
        }
    }

    fn load_zbc_lines(&self, func_count: usize) -> Option<LineTableSlice> {
        self.with_raw(|raw| {
            let (pool, dbug) = validate_zbc_sidecar_sections(raw, self.expected_build_id)?;
            let mut shared_pool = SharedStrPool::new(pool.len());
            let entries = read_dbug_lines_only(dbug, &pool, &mut shared_pool).ok()?;
            (entries.len() == func_count).then_some(entries)
        })
    }

    fn load_zbc_locals(&self, func_count: usize) -> Option<LocalVarsSlice> {
        self.with_raw(|raw| {
            let (pool, dbug) = validate_zbc_sidecar_sections(raw, self.expected_build_id)?;
            let mut shared_pool = SharedStrPool::new(pool.len());
            let entries = read_dbug_locals_only(dbug, &pool, &mut shared_pool).ok()?;
            (entries.len() == func_count).then_some(entries)
        })
    }

    fn load_zpkg_module_lines(
        &self,
        target_idx: usize,
        expected_ns: &str,
        expected_count: usize,
    ) -> Option<LineTableSlice> {
        self.with_raw(|raw| {
            let (pool, dbug) =
                validate_zpkg_sidecar_module(raw, self.expected_build_id, target_idx, expected_ns)?;
            if dbug.is_empty() {
                return Some(vec![Box::from(&[][..]); expected_count].into_boxed_slice());
            }
            let mut shared_pool = SharedStrPool::new(pool.len());
            let entries = read_dbug_lines_only(dbug, &pool, &mut shared_pool).ok()?;
            (entries.len() == expected_count).then_some(entries)
        })
    }

    fn load_zpkg_module_locals(
        &self,
        target_idx: usize,
        expected_ns: &str,
        expected_count: usize,
    ) -> Option<LocalVarsSlice> {
        self.with_raw(|raw| {
            let (pool, dbug) =
                validate_zpkg_sidecar_module(raw, self.expected_build_id, target_idx, expected_ns)?;
            if dbug.is_empty() {
                return Some(vec![Box::from(&[][..]); expected_count].into_boxed_slice());
            }
            let mut shared_pool = SharedStrPool::new(pool.len());
            let entries = read_dbug_locals_only(dbug, &pool, &mut shared_pool).ok()?;
            (entries.len() == expected_count).then_some(entries)
        })
    }
}

fn build_module_slots(modules: Vec<(String, usize)>) -> Box<[LazyModuleSlot]> {
    let mut start = 0usize;
    modules
        .into_iter()
        .map(|(namespace, func_count)| {
            let slot = LazyModuleSlot {
                namespace,
                start_slot: start,
                func_count,
                lines: std::sync::OnceLock::new(),
                locals: std::sync::OnceLock::new(),
            };
            start += func_count;
            slot
        })
        .collect::<Vec<_>>()
        .into_boxed_slice()
}

fn find_module_slot(modules: &[LazyModuleSlot], slot: usize) -> Option<(usize, usize)> {
    let idx = modules.partition_point(|m| m.start_slot + m.func_count <= slot);
    let m = modules.get(idx)?;
    if slot >= m.start_slot && slot < m.start_slot + m.func_count {
        Some((idx, slot - m.start_slot))
    } else {
        None
    }
}

fn validate_zbc_sidecar_sections<'a>(
    data: &'a [u8],
    expected_build_id: [u8; crate::format::build_id::SIZE],
) -> Option<(Vec<std::borrow::Cow<'a, str>>, &'a [u8])> {
    if data.len() < 16 || &data[0..4] != ZBC_MAGIC {
        return None;
    }
    let major = u16::from_le_bytes([data[4], data[5]]);
    let minor = u16::from_le_bytes([data[6], data[7]]);
    if major != ZBC_VERSION_MAJOR || minor != ZBC_VERSION_MINOR {
        return None;
    }
    let flags = u16::from_le_bytes([data[8], data[9]]);
    if (flags & 0x04) == 0 {
        return None;
    }
    let sec_count = u16::from_le_bytes([data[10], data[11]]);
    let dir = read_directory(data, sec_count).ok()?;
    let blid = get_section(data, &dir, b"BLID")?;
    if blid.len() < crate::format::build_id::SIZE || blid[..crate::format::build_id::SIZE] != expected_build_id {
        return None;
    }
    let pool = get_section(data, &dir, b"STRS")
        .map(|s| read_strs(s))
        .transpose()
        .ok()?
        .unwrap_or_default();
    let dbug = get_section(data, &dir, b"DBUG").unwrap_or(&[]);
    Some((pool, dbug))
}

fn validate_zpkg_sidecar_module<'a>(
    data: &'a [u8],
    expected_build_id: [u8; crate::format::build_id::SIZE],
    target_idx: usize,
    expected_ns: &str,
) -> Option<(Vec<std::borrow::Cow<'a, str>>, &'a [u8])> {
    if data.len() < 16 || &data[0..4] != ZPKG_MAGIC {
        return None;
    }
    let major = u16::from_le_bytes([data[4], data[5]]);
    let minor = u16::from_le_bytes([data[6], data[7]]);
    if major != ZPKG_VERSION_MAJOR || minor != ZPKG_VERSION_MINOR {
        return None;
    }
    let flags = u16::from_le_bytes([data[8], data[9]]);
    if (flags & 0x04) == 0 {
        return None;
    }
    let sec_count = u16::from_le_bytes([data[10], data[11]]);
    let dir = read_directory(data, sec_count).ok()?;
    let blid = get_section(data, &dir, b"BLID")?;
    if blid.len() < crate::format::build_id::SIZE || blid[..crate::format::build_id::SIZE] != expected_build_id {
        return None;
    }
    let pool = get_section(data, &dir, b"STRS")
        .map(|s| read_strs(s))
        .transpose()
        .ok()?
        .unwrap_or_default();
    let mdbg = get_section(data, &dir, b"MDBG")?;
    let mut c = Cursor::new(mdbg);
    let mod_count = c.read_u32().ok()? as usize;
    if target_idx >= mod_count {
        return None;
    }
    for mi in 0..mod_count {
        let ns_idx = c.read_u32().ok()?;
        let func_count = c.read_u32().ok()? as usize;
        let skip_keys = func_count.checked_mul(4)?;
        let _ = c.read_bytes(skip_keys).ok()?;
        let dbug_len = c.read_u32().ok()? as usize;
        let dbug = c.read_bytes(dbug_len).ok()?;
        if mi == target_idx {
            let ns = pool.get(ns_idx as usize)?;
            if ns != expected_ns {
                return None;
            }
            return Some((pool, dbug));
        }
    }
    None
}


