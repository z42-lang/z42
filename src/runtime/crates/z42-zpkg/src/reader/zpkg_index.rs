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

// IMPL carries method records too. Reflection needs only the type-to-trait pairs.
fn read_impl_pairs(impl_sec: &[u8], pool: &[impl AsRef<str>]) -> Result<Vec<(String, String)>> {
    let mut c = Cursor::new(impl_sec);
    let mut pairs = Vec::new();
    let mod_count = c.read_u16()?;
    for _ in 0..mod_count {
        let _ns = c.read_u32()?;
        let impl_count = c.read_u16()?;
        for _ in 0..impl_count {
            let target_idx = c.read_u32()?;
            let trait_idx = c.read_u32()?;
            let tac = c.read_u8()? as usize;
            for _ in 0..tac { c.read_u32()?; }
            let method_count = c.read_u16()?;
            for _ in 0..method_count {
                c.read_u32()?; c.read_u32()?; c.read_u32()?;   // name / ret / visibility
                c.read_u8()?;                                   // flags
                c.read_u16()?;                                  // min_arg
                let pc = c.read_u8()? as usize;                 // param_count
                c.read_u8()?;                                   // params_from
                for _ in 0..pc { c.read_u32()?; c.read_u32()?; }
            }
            pairs.push((
                c.pool_str(pool, target_idx)?.to_owned(),
                c.pool_str(pool, trait_idx)?.to_owned(),
            ));
        }
    }
    Ok(pairs)
}

/// One FILE-section entry of an indexed zpkg (zpkg 0.58): source rel path +
/// content hash of the scattered self-contained `<stem>.zbc` (BLAKE3-128 hex).
/// Namespace is carried by each scattered `.zbc`'s own `NSPC` section rather
/// than pinned to a single string in the outer `FILE` index.
pub struct ZpkgFileEntry {
    pub rel: String,
    pub fn_count: u16,
    pub first_sig: u32,
    pub zbc_hash: String,
}

/// Read the FILE directory of an indexed zpkg main file.
pub fn read_zpkg_file_entries(data: &[u8]) -> Result<Vec<ZpkgFileEntry>> {
    ZpkgReader::new(data)?.file_entries()
}

fn read_file_entries(sec: &[u8], pool: &[impl AsRef<str>]) -> Result<Vec<ZpkgFileEntry>> {
    let mut c = Cursor::new(sec);
    let count = c.read_u32()? as usize;
    let mut entries = Vec::with_capacity(count);
    for _ in 0..count {
        let src_idx   = c.read_u32()?;
        let fn_count  = c.read_u16()?;
        let first_sig = c.read_u32()?;
        let zbc_idx   = c.read_u32()?;
        entries.push(ZpkgFileEntry {
            rel:      pool_str_owned(pool, src_idx)?,
            fn_count,
            first_sig,
            zbc_hash: pool_str_owned(pool, zbc_idx)?,
        });
    }
    Ok(entries)
}
