use super::*;

/// Read the type-to-trait pairs used by runtime reflection.
/// Missing IMPL and non-package input return an empty list.
pub fn read_zpkg_impl_pairs(data: &[u8]) -> Result<Vec<(String, String)>> {
    if data.len() < 16 || &data[0..4] != ZPKG_MAGIC {
        return Ok(Vec::new());
    }
    ZpkgReader::from_header(data)?.impl_pairs()
}

impl ZpkgReader<'_> {
    pub fn impl_pairs(&mut self) -> Result<Vec<(String, String)>> {
        let Some(section) = self.section(b"IMPL").filter(|sec| !sec.is_empty()) else {
            return Ok(Vec::new());
        };
        read_impl_pairs(section, self.pool()?)
    }

    /// Read the scattered bytecode index of an indexed package.
    pub fn file_entries(&mut self) -> Result<Vec<ZpkgFileEntry>> {
        if (self.flags & 0x04) != 0 {
            bail!("zpkg has SymOnly flag set: it is a debug-symbol sidecar (.zsym)");
        }
        if (self.flags & 0x01) != 0 {
            bail!("packed zpkg has no FILE directory (indexed-only section)");
        }
        let sec = self.section(b"FILE");
        let pool = self.pool()?;
        let sec = sec.ok_or_else(|| anyhow::anyhow!("indexed zpkg missing FILE section"))?;
        read_file_entries(sec, pool)
    }
}

// Reflection needs only the type-to-trait pairs, so it skips local SIGS ordinals.
fn read_impl_pairs(impl_sec: &[u8], pool: &[impl AsRef<str>]) -> Result<Vec<(String, String)>> {
    let mut c = Cursor::new(impl_sec);
    let mut pairs = Vec::new();
    let mod_count = c.read_u32()?;
    let mut previous_module = None;
    for _ in 0..mod_count {
        let module = c.read_varint()?;
        let impl_count = c.read_varint()?;
        if previous_module.is_some_and(|previous| module <= previous) || impl_count == 0 {
            bail!("invalid IMPL group");
        }
        previous_module = Some(module);
        for _ in 0..impl_count {
            let target_idx = c.read_u32()?;
            let trait_idx = c.read_u32()?;
            let type_arg_count = c.read_varint()?;
            for _ in 0..type_arg_count { c.read_u32()?; }
            let method_count = c.read_varint()?;
            for _ in 0..method_count {
                c.read_varint()?; // source method name
                if c.read_varint()? == 0 {
                    let length = c.read_varint()? as usize;
                    c.read_bytes(length)?;
                }
            }
            pairs.push((pool_str_owned(pool, target_idx)?, pool_str_owned(pool, trait_idx)?));
        }
    }
    Ok(pairs)
}

/// A loose .zbc path relative to the indexed zpkg and its BLAKE3-128 digest.
pub struct ZpkgFileEntry {
    pub rel: String,
    pub zbc_hash: [u8; 16],
}

/// Read the FILE directory of an indexed zpkg main file.
pub fn read_zpkg_file_entries(data: &[u8]) -> Result<Vec<ZpkgFileEntry>> {
    ZpkgReader::new(data)?.file_entries()
}

fn read_file_entries(sec: &[u8], pool: &[impl AsRef<str>]) -> Result<Vec<ZpkgFileEntry>> {
    let mut c = Cursor::new(sec);
    let count = c.read_u32()? as usize;
    if c.remaining() % 20 != 0 || count != c.remaining() / 20 {
        bail!("invalid indexed FILE directory size");
    }
    let mut entries = Vec::with_capacity(count);
    for _ in 0..count {
        let path_index = c.read_u32()?;
        let zbc_hash = c.read_bytes(16)?.try_into().unwrap();
        entries.push(ZpkgFileEntry { rel: pool_str_owned(pool, path_index)?, zbc_hash });
    }
    Ok(entries)
}
