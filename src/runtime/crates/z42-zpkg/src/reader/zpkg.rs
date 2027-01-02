use super::*;
use std::borrow::Cow;
use std::sync::Arc;

type LazyMember = (Module, String, Arc<LazyMemberBodies>);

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
    dir: SectionDirectory,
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

        let mods = mods.ok_or_else(|| anyhow::anyhow!("packed zpkg missing MODS section"))?;
        read_mods_section(mods, pool, sigs)
    }

    /// Decode inner module metadata from a packed package while deferring
    /// per-function bytecode body decoding to [`LazyMemberBodies`].
    /// Returns `(members, shared_string_pool)` where every lazily decoded
    /// `ConstStr` indexes directly into `shared_string_pool`. Read other sections
    /// first to reuse STRS. This step transfers its owned strings to the caller
    /// and a subsequent lookup will rebuild the cache from the original bytes.
    pub fn modules_lazy(
        &mut self,
    ) -> Result<(Vec<LazyMember>, Vec<String>)> {
        let (members, _) = self.modules_lazy_shared()?;
        let shared_strings = self.pool.take().unwrap_or_default().into_iter().map(Cow::into_owned).collect();
        Ok((members, shared_strings))
    }

    /// Keep only the immutable STRS pool shared by deferred bodies. Return it
    /// explicitly even for packages without functions or with empty members.
    pub fn modules_lazy_shared(&mut self) -> Result<(Vec<LazyMember>, Arc<LazyStrings>)> {
        if (self.flags & 0x04) != 0 {
            bail!(
                "zpkg has SymOnly flag set: it is a debug-symbol sidecar (.zsym), \
                 not a loadable package"
            );
        }
        let is_packed = self.flags & 0x01 != 0;
        if !is_packed {
            bail!(
                "indexed zpkg cannot be loaded from bytes alone (scattered .zbc need \
                 the package directory); load it by path"
            );
        }
        let sigs = self.section(b"SIGS");
        let mods = self.section(b"MODS")
            .ok_or_else(|| anyhow::anyhow!("packed zpkg missing MODS section"))?;
        let pool = self.pool()?;
        read_mods_section_lazy(mods, pool, sigs)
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
            symbols: pool_indices(record.symbols)
                .map(|index| pool_str_owned(pool, index)).collect::<Result<_>>()?,
        });
    }
    Ok(deps)
}

struct DependencyRecord<'a> {
    file: u32,
    symbols: &'a [u8],
}

fn dependency_records(sec: &[u8]) -> Result<impl ExactSizeIterator<Item = Result<DependencyRecord<'_>>>> {
    let mut c = Cursor::new(sec);
    let count = c.read_u32()?;
    Ok((0..count).map(move |_| {
        let file = c.read_u32()?;
        let sym_count = c.read_u32()?;
        let symbols = read_index_bytes(&mut c, sym_count)?;
        Ok(DependencyRecord {
            file,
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
    function_count: usize,
    functions: &'a [u8],
    types: &'a [u8],
    debug: &'a [u8],
    registers: &'a [u8],
}

impl<'a> PackedMember<'a> {
    fn read(cursor: &mut Cursor<'a>) -> Result<Self> {
        let namespace_index = cursor.read_u32()?;
        let function_count = cursor.read_u16()? as usize;
        let function_len = cursor.read_u32()? as usize;
        let functions = cursor.read_bytes(function_len)?;
        let type_len = cursor.read_u32()? as usize;
        let types = cursor.read_bytes(type_len)?;
        let debug_len = cursor.read_u32()? as usize;
        let debug = cursor.read_bytes(debug_len)?;
        let register_len = cursor.read_u32()? as usize;
        let registers = cursor.read_bytes(register_len)?;
        Ok(Self { namespace_index, function_count, functions, types, debug, registers })
    }
}

/// Decode the MODS section of a packed zpkg into one entry per inner
/// module, returning `(Module, namespace)` pairs.
pub(super) fn read_mods_section(
    sec: &[u8],
    pool: &[impl AsRef<str>],
    signature_section: Option<&[u8]>,
) -> Result<Vec<(Module, String)>> {
    let mut cursor = Cursor::new(sec);
    let module_count = cursor.read_u32()? as usize;
    let mut result = Vec::with_capacity(module_count);
    let mut sigs = PackedSignatures::new(signature_section)?;
    let mut signatures = Vec::new();
    let mut shared_pool = SharedStrPool::new(pool.len());

    for _ in 0..module_count {
        let member = PackedMember::read(&mut cursor)?;
        let namespace = pool_str_owned(pool, member.namespace_index)?;
        sigs.read_member(pool, &mut shared_pool, member.function_count, &mut signatures)?;

        let classes = if member.types.is_empty() { Vec::new() } else { read_type(member.types, pool)? };
        let mut id_map = IdMap::for_v1(pool, &signatures, &classes);
        let mut local_strings = LocalStringPool::default();
        let bodies = read_func(member.functions, &mut shared_pool, &mut id_map, &mut local_strings)?;
        let debug = if member.debug.is_empty() { Vec::new() } else { read_dbug(member.debug, pool, &mut shared_pool)? };
        let registers = if member.registers.is_empty() { Vec::new() } else { read_regt(member.registers)? };
        let mut debug = debug.into_iter();
        let mut registers = registers.into_iter();
        let mut member_signatures = signatures.drain(..);
        let functions = bodies.into_iter().enumerate().map(|(index, body)| {
            assemble_function(
                index,
                body,
                member_signatures.next(),
                debug.next().unwrap_or_default(),
                registers.next().unwrap_or_default(),
            )
        }).collect::<Vec<_>>();

        let name = if namespace.is_empty() { "unknown".to_owned() } else { namespace.clone() };
        result.push((Module {
            name,
            string_pool: local_strings.into_vec(),
            classes,
            functions,
            func_index: rustc_hash::FxHashMap::default(),
        }, namespace));
    }
    sigs.finish()?;
    Ok(result)
}

fn read_mods_section_lazy(
    sec: &[u8],
    pool: &[impl AsRef<str>],
    signature_section: Option<&[u8]>,
) -> Result<(Vec<LazyMember>, Arc<LazyStrings>)> {
    let mut cursor = Cursor::new(sec);
    let module_count = cursor.read_u32()? as usize;
    let mut result = Vec::with_capacity(module_count);
    let mut sigs = PackedSignatures::new(signature_section)?;
    let mut signatures = Vec::new();
    let mut shared_pool = SharedStrPool::new(pool.len());
    let lazy_strings = Arc::new(LazyStrings::new(pool));

    for _ in 0..module_count {
        let member = PackedMember::read(&mut cursor)?;
        let namespace = pool_str_owned(pool, member.namespace_index)?;
        sigs.read_member(pool, &mut shared_pool, member.function_count, &mut signatures)?;

        let classes = if member.types.is_empty() { Vec::new() } else { read_type(member.types, pool)? };
        let lazy_bodies = Arc::new(LazyMemberBodies::from_member(
            Arc::clone(&lazy_strings),
            member.functions,
            &signatures,
            &classes,
        )?);
        let debug = if member.debug.is_empty() { Vec::new() } else { read_dbug(member.debug, pool, &mut shared_pool)? };
        let registers = if member.registers.is_empty() { Vec::new() } else { read_regt(member.registers)? };
        let mut debug = debug.into_iter();
        let mut registers = registers.into_iter();
        let mut member_signatures = signatures.drain(..);
        let func_count = lazy_bodies.len();
        let functions = (0..func_count).map(|index| {
            assemble_function(
                index,
                FuncBody {
                    blocks: Vec::new(),
                    branch_targets: Vec::new(),
                    exception_table: Vec::new(),
                    max_written_reg: 0,
                },
                member_signatures.next(),
                debug.next().unwrap_or_default(),
                registers.next().unwrap_or_default(),
            )
        }).collect::<Vec<_>>();

        let name = if namespace.is_empty() { "unknown".to_owned() } else { namespace.clone() };
        result.push((Module {
            name,
            string_pool: Vec::new(),
            classes,
            functions,
            func_index: rustc_hash::FxHashMap::default(),
        }, namespace, lazy_bodies));
    }
    sigs.finish()?;
    Ok((result, lazy_strings))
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
        3 => ExecMode::AotJit,
        4 => ExecMode::AotInterp,
        _ => ExecMode::Interp,
    }
}
