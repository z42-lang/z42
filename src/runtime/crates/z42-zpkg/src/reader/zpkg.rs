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
        read_mods_section(mods, pool, &sigs)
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

/// Decode the MODS section of a packed zpkg into one entry per inner
/// module, returning `(Module, namespace)` pairs.
pub(super) fn read_mods_section(
    sec: &[u8],
    pool: &[impl AsRef<str>],
    global_sigs: &[FuncSig],
) -> Result<Vec<(Module, String)>> {
    let mut c = Cursor::new(sec);
    let mod_count = c.read_u32()? as usize;
    let mut result = Vec::with_capacity(mod_count);

    let mut sig_offset = 0usize;
    for _ in 0..mod_count {
        let ns_idx      = c.read_u32()?;
        let _src_idx    = c.read_u32()?;
        let _hash_idx   = c.read_u32()?;
        let func_count  = c.read_u16()? as usize;
        let first_sig   = c.read_u32()? as usize;
        let func_len    = c.read_u32()? as usize;
        let func_data   = c.read_bytes(func_len)?;
        let type_len    = c.read_u32()? as usize;
        let type_data   = c.read_bytes(type_len)?;
        // 1.2 split-debug-symbols: per-member DBUG body. 0 bytes = no debug.
        let dbug_len    = c.read_u32()? as usize;
        let dbug_data   = c.read_bytes(dbug_len)?;
        // jit-type-specialization C2 P0 (zpkg 0.9 / zbc 1.8):
        // per-member REGT body. 0 bytes = no typed regs (legacy zbc / mod
        // with no IrType-tagged functions).
        let regt_len    = c.read_u32()? as usize;
        let regt_data   = c.read_bytes(regt_len)?;

        let namespace = pool_str_owned(pool, ns_idx)?;
        let sigs_slice = &global_sigs[first_sig..first_sig + func_count.min(global_sigs.len() - first_sig.min(global_sigs.len()))];

        let classes = if type_len > 0 { read_type(type_data, pool)? } else { vec![] };
        // Phase 3 S3c: zpkg 0.2+ inner modules are v1.0; IdMap always v1.0.
        let id_map = IdMap::for_v1(
            pool,
            sigs_slice.iter().map(|s| s.name.as_str()).collect(),
            classes.iter().map(|c| c.name.as_str()).collect(),
        );
        let func_bodies = read_func(func_data, pool, &id_map)?;
        let mut dbug_entries = if dbug_len > 0 {
            read_dbug(dbug_data, pool)?
        } else {
            Vec::new()
        };
        let mut regt_entries = if regt_len > 0 {
            read_regt(regt_data)?
        } else {
            Vec::new()
        };

        let mut functions: Vec<Function> = func_bodies.into_iter().enumerate().map(|(i, body)| {
            let sig = sigs_slice.get(i);
            let dbug = if i < dbug_entries.len() {
                std::mem::take(&mut dbug_entries[i])
            } else {
                DbugFuncEntry::default()
            };
            let reg_types = if i < regt_entries.len() {
                std::mem::take(&mut regt_entries[i])
            } else {
                Box::new([])
            };
            let cold_inner = crate::ir::FunctionCold {
                param_types:            sig.map(|s| s.param_types.clone()).unwrap_or_default().into_boxed_slice(),
                exception_table:        body.exception_table.into_boxed_slice(),
                line_table:             dbug.line_table.into_boxed_slice(),
                local_vars:             dbug.local_vars.into_boxed_slice(),
                type_params:            sig.map(|s| s.type_params.clone()).unwrap_or_default().into_boxed_slice(),
                type_param_constraints: sig.map(|s| s.type_param_constraints.clone()).unwrap_or_default().into_boxed_slice(),
                custom_attributes:      sig.map(|s| s.custom_attributes.clone()).unwrap_or_default().into_boxed_slice(),
                param_attributes:       sig.map(|s| s.param_attributes.clone()).unwrap_or_default().into_boxed_slice(),
                param_names:            sig.map(|s| s.param_names.clone()).unwrap_or_default().into_boxed_slice(),
                param_defaults:         sig.map(|s| s.param_defaults.clone()).unwrap_or_default().into_boxed_slice(),
            };
            let cold = if cold_inner.param_types.is_empty()
                && cold_inner.exception_table.is_empty()
                && cold_inner.line_table.is_empty()
                && cold_inner.local_vars.is_empty()
                && cold_inner.type_params.is_empty()
                && cold_inner.type_param_constraints.is_empty()
                && cold_inner.custom_attributes.is_empty()
                && cold_inner.param_attributes.iter().all(|p| p.is_empty())
                && cold_inner.param_names.is_empty()
                && cold_inner.param_defaults.is_empty()
            {
                None
            } else {
                Some(Box::new(cold_inner))
            };
            Function {
                name: sig
                    .map(|s| s.name.clone())
                    .unwrap_or_else(|| format!("func#{i}")),
                param_count: sig.map(|s| s.param_count).unwrap_or(0),
                ret_type: sig
                    .map(|s| s.ret_type.clone())
                    .unwrap_or_else(|| "void".to_owned()),
                exec_mode: sig.map(|s| s.exec_mode).unwrap_or(ExecMode::Interp),
                blocks: body.blocks,
                is_static: sig.map(|s| s.is_static).unwrap_or(false),
                visibility: sig.map(|s| s.visibility).unwrap_or(0),
                method_flags: sig.map(|s| s.method_flags).unwrap_or(0),
                min_arg: sig.map(|s| s.min_arg).unwrap_or(0),
                params_from: sig.map(|s| s.params_from).unwrap_or(0xFF),
                max_reg: 0,
                cold,
                reg_types,
                block_index: std::collections::HashMap::new(),
                branch_targets: Vec::new(),
                frame_meta: None,
            }
        }).collect();

        let name = if namespace.is_empty() { "unknown".to_owned() } else { namespace.clone() };
        let string_pool = rebuild_string_pool(pool, &mut functions);
        result.push((Module {
name: name,
string_pool: string_pool,
classes: classes,
functions: functions,
func_index: rustc_hash::FxHashMap::default(),
}, namespace));

        sig_offset += func_count;
        let _ = sig_offset; // used for validation if needed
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
