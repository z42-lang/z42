//! Zero-copy, 8-byte-aligned `PROT_READ` `mmap` reflection metadata tables (`RMET`).
//!
//! Layout matches `src/compiler/z42.package/src/Zpkg/Writing/ZpkgMetaWriter.z42`:
//!   Header (48B) + TDEF (40B × N) + FDEF (32B × M) + MDEF (32B × K) + MSTR (UTF-8 blob).

use std::sync::Arc;
use anyhow::{bail, ensure, Result};
use rustc_hash::FxHashMap;
use super::{read_directory, get_section};

pub const RMET_MAGIC: [u8; 4] = *b"RMET";
pub const RMET_VERSION: u16 = 1;
pub const RMET_KIND_TYPE: u32 = 1;
pub const RMET_KIND_FIELD: u32 = 2;
pub const RMET_KIND_METHOD: u32 = 3;
pub const RMET_KIND_CTOR: u32 = 4;

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ZpkgMetaHeader {
    pub magic: [u8; 4],
    pub version: u16,
    pub flags: u16,
    pub type_count: u32,
    pub field_count: u32,
    pub method_count: u32,
    pub str_bytes_len: u32,
    pub types_off: u32,
    pub fields_off: u32,
    pub methods_off: u32,
    pub strings_off: u32,
    pub _reserved: [u32; 2],
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ZpkgMemberHeader {
    pub kind_and_flags: u32,
    pub name_off: u32,
    pub name_len: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ZpkgTypeDef {
    pub header: ZpkgMemberHeader,
    pub full_name_off: u32,
    pub full_name_len: u32,
    pub field_start: u32,
    pub field_count: u16,
    pub static_field_count: u16,
    pub method_start: u32,
    pub method_count: u16,
    pub type_param_count: u16,
    pub class_flags2: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ZpkgFieldDef {
    pub header: ZpkgMemberHeader,
    pub type_name_off: u32,
    pub type_name_len: u32,
    pub declaring_type_idx: u32,
    pub slot_index: u32,
    pub byte_offset: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ZpkgMethodDef {
    pub header: ZpkgMemberHeader,
    pub ret_type_off: u32,
    pub ret_type_len: u32,
    pub declaring_type_idx: u32,
    pub func_row: u32,
    pub param_count: u16,
    pub min_arg: u16,
}

const _: () = {
    assert!(std::mem::size_of::<ZpkgMetaHeader>() == 48);
    assert!(std::mem::size_of::<ZpkgMemberHeader>() == 12);
    assert!(std::mem::size_of::<ZpkgTypeDef>() == 40);
    assert!(std::mem::size_of::<ZpkgFieldDef>() == 32);
    assert!(std::mem::size_of::<ZpkgMethodDef>() == 32);
};

enum MetaBacking {
    #[cfg(not(target_arch = "wasm32"))]
    Mmap { _mmap: memmap2::Mmap, ptr: *const u8, len: usize },
    Aligned { _buf: Box<[u64]>, len: usize },
}

// SAFETY: `MetaBacking` owns immutable read-only memory (`Mmap` or `Box<[u64]>`).
unsafe impl Send for MetaBacking {}
unsafe impl Sync for MetaBacking {}

impl MetaBacking {
    #[inline]
    fn as_slice(&self) -> &[u8] {
        match self {
            #[cfg(not(target_arch = "wasm32"))]
            Self::Mmap { ptr, len, .. } => unsafe { std::slice::from_raw_parts(*ptr, *len) },
            Self::Aligned { _buf, len } => unsafe {
                std::slice::from_raw_parts(_buf.as_ptr().cast::<u8>(), *len)
            },
        }
    }

    fn from_aligned_copy(src: &[u8]) -> Self {
        let words = src.len().div_ceil(8);
        let mut buf = vec![0u64; words].into_boxed_slice();
        unsafe {
            std::ptr::copy_nonoverlapping(src.as_ptr(), buf.as_mut_ptr().cast::<u8>(), src.len());
        }
        Self::Aligned { _buf: buf, len: src.len() }
    }
}

/// Pinned, read-only reflection metadata table view backed by OS `mmap` (for file-based `.zpkg`)
/// or an 8-byte-aligned owned buffer (for in-memory `.zpkg` bytes / WASM).
///
/// Dropping `Arc<MmapZpkgMeta>` (e.g. on Collectible ALC unload) automatically `munmap`s the file.
pub struct MmapZpkgMeta {
    backing: MetaBacking,
    header: ZpkgMetaHeader,
    type_by_name: std::sync::OnceLock<FxHashMap<Box<str>, u32>>,
    method_by_name: std::sync::OnceLock<FxHashMap<Box<str>, u32>>,
}

impl std::fmt::Debug for MmapZpkgMeta {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MmapZpkgMeta")
            .field("types", &self.header.type_count)
            .field("fields", &self.header.field_count)
            .field("methods", &self.header.method_count)
            .field("mmap", &self.is_mmap_backed())
            .finish()
    }
}

impl MmapZpkgMeta {
    /// Zero-copy `PROT_READ` mmap of the `RMET` section from a `.zpkg` file on disk.
    /// Returns `Ok(None)` if the `.zpkg` does not carry an `RMET` section.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn from_path(path: &std::path::Path) -> Result<Option<Arc<Self>>> {
        let file = std::fs::File::open(path)?;
        // SAFETY: `.zpkg` packages are immutable build artifacts once written; we only read
        // validated `RMET` bounds and never mutate the mapping.
        let mmap = unsafe { memmap2::Mmap::map(&file)? };
        let Some((off, size)) = find_rmet_span(&mmap)? else {
            return Ok(None);
        };
        let ptr = unsafe { mmap.as_ptr().add(off) };
        let backing = if (ptr as usize).is_multiple_of(8) {
            MetaBacking::Mmap { _mmap: mmap, ptr, len: size }
        } else {
            MetaBacking::from_aligned_copy(&mmap[off..off + size])
        };
        Self::from_backing(backing).map(Some)
    }

    /// Parse the `RMET` section from an in-memory `.zpkg` buffer.
    /// Returns `Ok(None)` if the `.zpkg` does not carry an `RMET` section.
    pub fn from_zpkg_bytes(data: &[u8]) -> Result<Option<Arc<Self>>> {
        let Some((off, size)) = find_rmet_span(data)? else {
            return Ok(None);
        };
        let backing = MetaBacking::from_aligned_copy(&data[off..off + size]);
        Self::from_backing(backing).map(Some)
    }

    /// Parse a standalone `RMET` section buffer directly (primarily for tests).
    pub fn from_rmet_bytes(rmet: &[u8]) -> Result<Arc<Self>> {
        Self::from_backing(MetaBacking::from_aligned_copy(rmet))
    }

    fn from_backing(backing: MetaBacking) -> Result<Arc<Self>> {
        let bytes = backing.as_slice();
        ensure!(bytes.len() >= std::mem::size_of::<ZpkgMetaHeader>(), "RMET section truncated");
        ensure!((bytes.as_ptr() as usize).is_multiple_of(8), "RMET backing is not 8-byte aligned");
        // SAFETY: size >= 48 and 8-byte aligned.
        let header = unsafe { *bytes.as_ptr().cast::<ZpkgMetaHeader>() };
        ensure!(header.magic == RMET_MAGIC, "invalid RMET magic");
        ensure!(header.version == RMET_VERSION, "unsupported RMET version {}", header.version);

        validate_table::<ZpkgTypeDef>(bytes, header.types_off, header.type_count)?;
        validate_table::<ZpkgFieldDef>(bytes, header.fields_off, header.field_count)?;
        validate_table::<ZpkgMethodDef>(bytes, header.methods_off, header.method_count)?;

        let str_start = header.strings_off as usize;
        let str_end = str_start.checked_add(header.str_bytes_len as usize)
            .ok_or_else(|| anyhow::anyhow!("RMET string table overflow"))?;
        ensure!(str_end <= bytes.len(), "RMET string table out of bounds");
        let str_blob = std::str::from_utf8(&bytes[str_start..str_end])?;

        let types = slice_of::<ZpkgTypeDef>(bytes, header.types_off, header.type_count);
        let fields = slice_of::<ZpkgFieldDef>(bytes, header.fields_off, header.field_count);
        let methods = slice_of::<ZpkgMethodDef>(bytes, header.methods_off, header.method_count);

        for t in types {
            validate_str(str_blob, t.header.name_off, t.header.name_len)?;
            validate_str(str_blob, t.full_name_off, t.full_name_len)?;
            let f_end = (t.field_start as usize)
                .checked_add(t.field_count as usize + t.static_field_count as usize)
                .ok_or_else(|| anyhow::anyhow!("RMET type field range overflow"))?;
            ensure!(f_end <= fields.len(), "RMET type field range out of bounds");
        }
        for f in fields {
            validate_str(str_blob, f.header.name_off, f.header.name_len)?;
            validate_str(str_blob, f.type_name_off, f.type_name_len)?;
        }
        for m in methods {
            validate_str(str_blob, m.header.name_off, m.header.name_len)?;
            validate_str(str_blob, m.ret_type_off, m.ret_type_len)?;
        }

        Ok(Arc::new(Self {
            backing,
            header,
            type_by_name: std::sync::OnceLock::new(),
            method_by_name: std::sync::OnceLock::new(),
        }))
    }

    fn type_index(&self) -> &FxHashMap<Box<str>, u32> {
        self.type_by_name.get_or_init(|| {
            let types = self.types();
            let mut map = FxHashMap::with_capacity_and_hasher(types.len(), Default::default());
            for (i, t) in types.iter().enumerate() {
                let full = self.str_at(t.full_name_off, t.full_name_len);
                map.insert(full.into(), i as u32);
            }
            map
        })
    }

    fn method_index(&self) -> &FxHashMap<Box<str>, u32> {
        self.method_by_name.get_or_init(|| {
            let methods = self.methods();
            let mut map = FxHashMap::with_capacity_and_hasher(methods.len(), Default::default());
            for (i, m) in methods.iter().enumerate() {
                let name = self.str_at(m.header.name_off, m.header.name_len);
                map.entry(name.into()).or_insert(i as u32);
            }
            map
        })
    }

    #[inline]
    pub fn types(&self) -> &[ZpkgTypeDef] {
        slice_of(self.backing.as_slice(), self.header.types_off, self.header.type_count)
    }

    #[inline]
    pub fn fields(&self) -> &[ZpkgFieldDef] {
        slice_of(self.backing.as_slice(), self.header.fields_off, self.header.field_count)
    }

    #[inline]
    pub fn methods(&self) -> &[ZpkgMethodDef] {
        slice_of(self.backing.as_slice(), self.header.methods_off, self.header.method_count)
    }

    #[inline]
    pub fn str_blob(&self) -> &str {
        let s = self.header.strings_off as usize;
        let e = s + self.header.str_bytes_len as usize;
        // SAFETY: validated as UTF-8 in `from_backing`.
        unsafe { std::str::from_utf8_unchecked(&self.backing.as_slice()[s..e]) }
    }

    #[inline]
    pub fn str_at(&self, off: u32, len: u32) -> &str {
        let s = off as usize;
        let e = s + len as usize;
        &self.str_blob()[s..e]
    }

    #[inline]
    pub fn find_type_index(&self, full_name: &str) -> Option<usize> {
        self.type_index().get(full_name).map(|&i| i as usize)
    }

    #[inline]
    pub fn type_ptr(&self, idx: usize) -> Option<*const ZpkgTypeDef> {
        self.types().get(idx).map(|r| r as *const ZpkgTypeDef)
    }

    #[inline]
    pub fn type_ptr_of(&self, full_name: &str) -> Option<*const ZpkgTypeDef> {
        self.find_type_index(full_name).and_then(|i| self.type_ptr(i))
    }

    #[inline]
    pub fn field_ptr(&self, idx: usize) -> Option<*const ZpkgFieldDef> {
        self.fields().get(idx).map(|r| r as *const ZpkgFieldDef)
    }

    #[inline]
    pub fn method_ptr(&self, idx: usize) -> Option<*const ZpkgMethodDef> {
        self.methods().get(idx).map(|r| r as *const ZpkgMethodDef)
    }

    #[inline]
    pub fn method_ptr_of(&self, qualified_name: &str) -> Option<*const ZpkgMethodDef> {
        self.method_index()
            .get(qualified_name)
            .and_then(|&i| self.method_ptr(i as usize))
    }

    /// Look up the pinned `ZpkgFieldDef` pointer for `(full_type_name, slot_index, is_static)`.
    #[inline]
    pub fn field_ptr_of(&self, full_type_name: &str, slot_index: usize, is_static: bool) -> Option<*const ZpkgFieldDef> {
        let tidx = self.find_type_index(full_type_name)?;
        let td = self.types().get(tidx)?;
        let base = td.field_start as usize;
        let idx = if is_static {
            if slot_index >= td.static_field_count as usize { return None; }
            base + td.field_count as usize + slot_index
        } else {
            if slot_index >= td.field_count as usize { return None; }
            base + slot_index
        };
        self.field_ptr(idx)
    }

    /// True if this view is backed by an OS `mmap` (zero-copy file mapping).
    #[inline]
    pub fn is_mmap_backed(&self) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        {
            matches!(self.backing, MetaBacking::Mmap { .. })
        }
        #[cfg(target_arch = "wasm32")]
        {
            false
        }
    }
}

fn find_rmet_span(data: &[u8]) -> Result<Option<(usize, usize)>> {
    if data.len() < 16 || &data[0..4] != b"ZPK\0" {
        return Ok(None);
    }
    let sec_count = u16::from_le_bytes([data[10], data[11]]);
    let dir = read_directory(data, sec_count)?;
    let Some(&(off, size)) = dir.get(b"RMET") else {
        return Ok(None);
    };
    if get_section(data, &dir, b"RMET").is_none() {
        bail!("RMET section out of bounds");
    }
    Ok(Some((off, size)))
}

fn validate_table<T>(bytes: &[u8], off: u32, count: u32) -> Result<()> {
    let start = off as usize;
    ensure!(start.is_multiple_of(std::mem::align_of::<T>()), "RMET table offset misaligned");
    let size = (count as usize)
        .checked_mul(std::mem::size_of::<T>())
        .ok_or_else(|| anyhow::anyhow!("RMET table size overflow"))?;
    let end = start.checked_add(size)
        .ok_or_else(|| anyhow::anyhow!("RMET table end overflow"))?;
    ensure!(end <= bytes.len(), "RMET table out of bounds");
    Ok(())
}

fn validate_str(blob: &str, off: u32, len: u32) -> Result<&str> {
    let s = off as usize;
    let e = s.checked_add(len as usize).ok_or_else(|| anyhow::anyhow!("RMET string slice overflow"))?;
    blob.get(s..e).ok_or_else(|| anyhow::anyhow!("RMET string slice invalid UTF-8 bounds"))
}

#[inline]
fn slice_of<T>(bytes: &[u8], off: u32, count: u32) -> &[T] {
    if count == 0 {
        return &[];
    }
    // SAFETY: offset alignment and total byte range were validated in `from_backing`.
    unsafe {
        std::slice::from_raw_parts(bytes.as_ptr().add(off as usize).cast::<T>(), count as usize)
    }
}

#[cfg(test)]
#[path = "mmap_meta_tests.rs"]
mod tests;
