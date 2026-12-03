use super::*;
use std::borrow::Cow;

// ── zpkg public API ───────────────────────────────────────────────────────────

pub struct ZpkgInfo {
    pub name:         String,
    pub version:      String,
    pub entry:        Option<String>,
    pub namespaces:   Vec<String>,
    pub dependencies: Vec<ZpkgDep>,
    pub is_packed:    bool,
    pub is_exe:       bool,
}

/// Readers of the same package buffer share its section directory and string pool.
pub struct ZpkgReader<'a> {
    data: &'a [u8],
    pub(super) flags: u16,
    dir: HashMap<[u8; 4], (usize, usize)>,
    pool: Option<Vec<Cow<'a, str>>>,
}

impl<'a> ZpkgReader<'a> {
    pub fn new(data: &'a [u8]) -> Result<Self> {
        verify_zpkg_version(data)?;
        Self::from_header(data)
    }

    pub(super) fn from_header(data: &'a [u8]) -> Result<Self> {
        let flags = u16::from_le_bytes([data[8], data[9]]);
        let sec_count = u16::from_le_bytes([data[10], data[11]]);
        let dir = read_directory(data, sec_count)?;
        Ok(Self { data, flags, dir, pool: None })
    }

    pub(super) fn section(&self, tag: &[u8; 4]) -> Option<&'a [u8]> {
        get_section(self.data, &self.dir, tag)
    }

    pub(super) fn pool(&mut self) -> Result<&[Cow<'a, str>]> {
        if self.pool.is_none() {
            let pool = self.section(b"STRS").map(read_strs).transpose()?.unwrap_or_default();
            self.pool = Some(pool);
        }
        Ok(self.pool.as_deref().unwrap_or_default())
    }

    pub fn metadata(&mut self) -> Result<ZpkgInfo> {
        let is_packed = self.flags & 0x01 != 0;
        let is_exe = self.flags & 0x02 != 0;
        let (name, version, entry) = self.section(b"META")
            .map(read_meta_section)
            .transpose()?
            .unwrap_or_else(|| (String::new(), String::new(), None));
        let namespaces = self.section(b"NSPC");
        let dependencies = self.section(b"DEPS");
        let pool = self.pool()?;
        let namespaces = namespaces
            .map(|sec| read_nspc_list(sec, pool))
            .transpose()?
            .unwrap_or_default();
        let dependencies = dependencies
            .map(|sec| read_deps_section(sec, pool))
            .transpose()?
            .unwrap_or_default();

        Ok(ZpkgInfo { name, version, entry, namespaces, dependencies, is_packed, is_exe })
    }

    /// Decode the inner bytecode from a packed package.
    pub fn modules(&mut self) -> Result<Vec<(Module, String)>> {
        if (self.flags & 0x04) != 0 {
            bail!(
                "zpkg has SymOnly flag set: it is a debug-symbol sidecar (.zsym), \
                 not a loadable package"
            );
        }
        let is_packed = self.flags & 0x01 != 0;
        let sigs = self.section(b"SIGS");
        let mods = self.section(b"MODS");
        let pool = self.pool()?;
        if !is_packed {
            bail!(
                "indexed zpkg cannot be loaded from bytes alone (scattered .zbc need \
                 the package directory); load it by path"
            );
        }

        let sigs = sigs
            .map(|sec| read_sigs(sec, pool, true)) // zpkg 0.2+ always has is_static in SIGS
            .transpose()?
            .unwrap_or_default();
        let mods = mods.ok_or_else(|| anyhow::anyhow!("packed zpkg missing MODS section"))?;
        read_mods_section(mods, pool, sigs)
    }
}

pub fn read_zpkg_meta(data: &[u8]) -> Result<ZpkgInfo> {
    ZpkgReader::new(data)?.metadata()
}

/// Decode every inner module from a binary zpkg, returning `(Module, namespace)` pairs.
pub fn read_zpkg_modules(data: &[u8]) -> Result<Vec<(Module, String)>> {
    ZpkgReader::new(data)?.modules()
}

// ── zpkg section decoders ─────────────────────────────────────────────────────

pub(super) fn read_meta_section(sec: &[u8]) -> Result<(String, String, Option<String>)> {
    let mut c = Cursor::new(sec);
    let name    = c.read_utf8_u16len()?;
    let version = c.read_utf8_u16len()?;
    let entry_s = c.read_utf8_u16len()?;
    let entry   = if entry_s.is_empty() { None } else { Some(entry_s) };
    Ok((name, version, entry))
}

pub(super) fn read_nspc_list(sec: &[u8], pool: &[impl AsRef<str>]) -> Result<Vec<String>> {
    let mut c = Cursor::new(sec);
    let count = c.read_u32()? as usize;
    let mut ns = Vec::with_capacity(count);
    for _ in 0..count {
        let idx = c.read_u32()?;
        ns.push(pool_str_owned(pool, idx)?);
    }
    Ok(ns)
}

pub(super) fn read_deps_section(sec: &[u8], pool: &[impl AsRef<str>]) -> Result<Vec<ZpkgDep>> {
    let records = dependency_records(sec)?;
    let mut deps = Vec::with_capacity(records.len());
    for record in records {
        let record = record?;
        deps.push(ZpkgDep {
            file: pool_str_owned(pool, record.file)?,
            namespaces: pool_indices(record.namespaces)
                .map(|index| pool_str_owned(pool, index)).collect::<Result<_>>()?,
            symbols: pool_indices(record.symbols)
                .map(|index| pool_str_owned(pool, index)).collect::<Result<_>>()?,
        });
    }
    Ok(deps)
}

struct DependencyRecord<'a> {
    file: u32,
    namespaces: &'a [u8],
    symbols: &'a [u8],
}

fn dependency_records(sec: &[u8]) -> Result<impl ExactSizeIterator<Item = Result<DependencyRecord<'_>>>> {
    let mut c = Cursor::new(sec);
    let count = c.read_u32()?;
    Ok((0..count).map(move |_| {
        let file = c.read_u32()?;
        let ns_count = u32::from(c.read_u16()?);
        let namespaces = read_index_bytes(&mut c, ns_count)?;
        let sym_count = c.read_u32()?;
        let symbols = read_index_bytes(&mut c, sym_count)?;
        Ok(DependencyRecord {
            file,
            namespaces,
            symbols,
        })
    }))
}

fn read_index_bytes<'a>(cursor: &mut Cursor<'a>, count: u32) -> Result<&'a [u8]> {
    if count as usize > cursor.remaining() / 4 {
        bail!("unexpected end of data");
    }
    cursor.read_bytes(count as usize * 4)
}

fn pool_indices(bytes: &[u8]) -> impl Iterator<Item = u32> + '_ {
    bytes.chunks_exact(4).map(|id| u32::from_le_bytes(id.try_into().unwrap()))
}

struct PackedMember<'a> {
    namespace_index: u32,
    signature_start: usize,
    function_count: usize,
    functions: &'a [u8],
    types: &'a [u8],
    debug: &'a [u8],
    registers: &'a [u8],
}

impl<'a> PackedMember<'a> {
    fn read(cursor: &mut Cursor<'a>) -> Result<Self> {
        let namespace_index = cursor.read_u32()?;
        let _source_index = cursor.read_u32()?;
        let _hash_index = cursor.read_u32()?;
        let function_count = cursor.read_u16()? as usize;
        let signature_start = cursor.read_u32()? as usize;
        let function_len = cursor.read_u32()? as usize;
        let functions = cursor.read_bytes(function_len)?;
        let type_len = cursor.read_u32()? as usize;
        let types = cursor.read_bytes(type_len)?;
        let debug_len = cursor.read_u32()? as usize;
        let debug = cursor.read_bytes(debug_len)?;
        let register_len = cursor.read_u32()? as usize;
        let registers = cursor.read_bytes(register_len)?;
        Ok(Self { namespace_index, signature_start, function_count, functions, types, debug, registers })
    }
}

fn can_move_packed_signatures(mut cursor: Cursor<'_>, module_count: usize) -> bool {
    // Writer-produced member ranges are ordered and disjoint. Keep the shared
    // signature path for other ranges so a later member can still resolve them.
    let mut previous_end = 0;
    for _ in 0..module_count {
        let Ok(member) = PackedMember::read(&mut cursor) else { return false };
        if member.signature_start < previous_end {
            return false;
        }
        let Some(end) = member.signature_start.checked_add(member.function_count) else { return false };
        previous_end = end;
    }
    true
}

/// Decode the MODS section of a packed zpkg into one entry per inner
/// module, returning `(Module, namespace)` pairs.
pub(super) fn read_mods_section(
    sec: &[u8],
    pool: &[impl AsRef<str>],
    mut global_sigs: Vec<FuncSig>,
) -> Result<Vec<(Module, String)>> {
    let mut cursor = Cursor::new(sec);
    let module_count = cursor.read_u32()? as usize;
    let mut result = Vec::with_capacity(module_count);
    let move_signatures = can_move_packed_signatures(cursor.clone(), module_count);

    for _ in 0..module_count {
        let member = PackedMember::read(&mut cursor)?;
        let namespace = pool_str_owned(pool, member.namespace_index)?;
        let signature_start = member.signature_start;
        let signature_count = member.function_count.min(global_sigs.len().saturating_sub(signature_start));
        let signatures = &mut global_sigs[signature_start..signature_start + signature_count];

        let classes = if member.types.is_empty() { Vec::new() } else { read_type(member.types, pool)? };
        let id_map = IdMap::for_v1(
            pool,
            signatures.iter().map(|s| s.name.as_str()).collect(),
            classes.iter().map(|c| c.name.as_str()).collect(),
        );
        let bodies = read_func(member.functions, pool, &id_map)?;
        let debug = if member.debug.is_empty() { Vec::new() } else { read_dbug(member.debug, pool)? };
        let registers = if member.registers.is_empty() { Vec::new() } else { read_regt(member.registers)? };
        let mut debug = debug.into_iter();
        let mut registers = registers.into_iter();
        let mut signatures = signatures.iter_mut();
        let mut functions = bodies.into_iter().enumerate().map(|(index, body)| {
            let signature = signatures.next().map(|signature| {
                if move_signatures { std::mem::take(signature) } else { signature.clone() }
            });
            assemble_function(
                index,
                body,
                signature,
                debug.next().unwrap_or_default(),
                registers.next().unwrap_or_default(),
            )
        }).collect::<Vec<_>>();

        let name = if namespace.is_empty() { "unknown".to_owned() } else { namespace.clone() };
        let string_pool = rebuild_string_pool(pool, &mut functions);
        result.push((Module {
            name,
            string_pool,
            classes,
            functions,
            func_index: rustc_hash::FxHashMap::default(),
        }, namespace));
    }
    Ok(result)
}

// ── Zpkg namespace fast-scan ──────────────────────────────────────────────────

/// Discover a named candidate with the same version and metadata validation
/// as the full reader, materializing STRS entries only for its namespaces.
pub fn read_zpkg_candidate_namespaces(data: &[u8]) -> Result<Vec<String>> {
    let package = ZpkgReader::new(data)?;
    package.section(b"META").map(read_meta_section).transpose()?;
    let mut max_dependency_index = None;
    if let Some(sec) = package.section(b"DEPS") {
        for record in dependency_records(sec)? {
            let record = record?;
            // All dependency references are valid if their largest index fits.
            max_dependency_index = max_dependency_index.into_iter()
                .chain(std::iter::once(record.file))
                .chain(pool_indices(record.namespaces))
                .chain(pool_indices(record.symbols))
                .max();
        }
    }
    read_namespaces(package.section(b"STRS"), package.section(b"NSPC"), max_dependency_index)
}

/// Read only the namespaces from a binary zpkg (fast path for dependency scanning).
pub fn read_zpkg_namespaces(data: &[u8]) -> Result<Vec<String>> {
    if data.len() < 16 { bail!("zpkg file too short") }
    if &data[0..4] != ZPKG_MAGIC { bail!("not a binary zpkg (bad magic)") }

    let sec_count = u16::from_le_bytes([data[10], data[11]]);
    let dir = read_directory(data, sec_count)?;
    read_namespaces(get_section(data, &dir, b"STRS"), get_section(data, &dir, b"NSPC"), None)
}

fn read_namespaces(strs: Option<&[u8]>, nspc: Option<&[u8]>, max_dep: Option<u32>) -> Result<Vec<String>> {
    let indices = match nspc {
        Some(sec) => {
            let mut cursor = Cursor::new(sec);
            let count = cursor.read_u32()?;
            pool_indices(read_index_bytes(&mut cursor, count)?).collect::<Vec<_>>()
        }
        None => Vec::new(),
    };
    if let Some(sec) = strs {
        return read_strs_at(sec, &indices, max_dep);
    }
    if let Some(index) = indices.first().copied().or(max_dep) {
        bail!("string pool index {} out of range", index);
    }
    Ok(Vec::new())
}


pub(super) fn exec_mode_from_byte(b: u8) -> ExecMode {
    match b {
        1 => ExecMode::Jit,
        2 => ExecMode::Aot,
        _ => ExecMode::Interp,
    }
}
