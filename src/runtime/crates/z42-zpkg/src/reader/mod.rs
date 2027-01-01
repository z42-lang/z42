/// Binary zbc/zpkg decoders. Format constants and validation live in `format`.
///
/// zbc layout:
///   Header (16): magic[4] + major[2] + minor[2] + flags[2] + sec_count[2] + reserved[4]
///   Directory (sec_count × 12): tag[4] + offset[4] + size[4]
///   Sections at absolute offsets.
///
/// zpkg layout: same header/directory structure, different section tags.
use std::collections::HashMap;

use anyhow::{bail, Result};

use super::ir::{
    BasicBlock, ClassDesc, ConstraintBundle, ExceptionEntry, FieldDesc, Function, Instruction, Module, Terminator,
};
use super::ir::{
    AsCastInsn, BuiltinInsn, CallInsn, CallNativeInsn, FieldGetInsn, FieldSetInsn, IsInstanceInsn,
    LoadFieldAddrInsn, LoadFnInsn, MkClosInsn, ObjNewInsn, StaticGetInsn,
    StaticSetInsn, StructAllocInsn, TypeofInsn, VCallInsn,
};
use super::format::{ZpkgDep, ZPKG_MAGIC, ZBC_MAGIC, verify_zbc_version, verify_zpkg_version,
    ZBC_VERSION_MAJOR, ZBC_VERSION_MINOR, ZPKG_VERSION_MAJOR, ZPKG_VERSION_MINOR};
use super::debug::DebugFuncEntry;
use super::ir::ExecMode;

// Section decoders and sidecar/container readers.
mod opcodes;
mod cursor;
mod string_pool;
mod type_reader;
mod signature_reader;
mod union_layout;
mod func_reader;
mod instr_decode;
mod lazy_body;
mod sidecar;
mod zpkg;
mod zpkg_index;
pub mod mmap_meta;

pub use mmap_meta::{
    MmapZpkgMeta, ZpkgFieldDef, ZpkgMemberHeader, ZpkgMetaHeader, ZpkgMethodDef, ZpkgTypeDef,
};

// Internal hub: private re-glob of every submodule so `read_zbc` (here) and each
// sibling's own `use super::*` resolve all reader helpers uniformly.
use opcodes::*;
use cursor::*;
use string_pool::*;
use type_reader::*;
use signature_reader::*;
use func_reader::*;
use instr_decode::*;
use zpkg::*;

pub use lazy_body::LazyMemberBodies;
pub use string_pool::LazyStrings;
pub use sidecar::{LazySidecar, ZbcSidecarData, ZpkgSidecarData, read_build_id, parse_zbc_sidecar, parse_zpkg_sidecar};
pub use zpkg::{ZpkgInfo, ZpkgReader, read_zpkg_meta, read_zpkg_modules, read_zpkg_namespaces, read_zpkg_candidate_namespaces};
pub use zpkg_index::{
    ZpkgFileEntry, read_zpkg_impl_pairs, read_zpkg_file_entries,
};

// ── Section directory ─────────────────────────────────────────────────────────

/// Inline-backed section directory (every `.zbc`/`.zbin` carries ≤12 sections, so
/// lookup stays stack-resident with zero heap allocation or SipHash overhead).
pub struct SectionDirectory {
    inline: [([u8; 4], (usize, usize)); 16],
    len: usize,
    overflow: Vec<([u8; 4], (usize, usize))>,
}

impl SectionDirectory {
    #[inline]
    fn new() -> Self {
        Self {
            inline: [([0; 4], (0, 0)); 16],
            len: 0,
            overflow: Vec::new(),
        }
    }

    #[inline]
    fn insert(&mut self, tag: [u8; 4], span: (usize, usize)) {
        for entry in &mut self.inline[..self.len] {
            if entry.0 == tag {
                entry.1 = span;
                return;
            }
        }
        for entry in &mut self.overflow {
            if entry.0 == tag {
                entry.1 = span;
                return;
            }
        }
        if self.len < self.inline.len() {
            self.inline[self.len] = (tag, span);
            self.len += 1;
        } else {
            self.overflow.push((tag, span));
        }
    }

    #[inline]
    pub fn get(&self, tag: &[u8; 4]) -> Option<&(usize, usize)> {
        for entry in &self.inline[..self.len] {
            if &entry.0 == tag {
                return Some(&entry.1);
            }
        }
        for entry in &self.overflow {
            if &entry.0 == tag {
                return Some(&entry.1);
            }
        }
        None
    }
}

impl std::ops::Index<&[u8; 4]> for SectionDirectory {
    type Output = (usize, usize);

    fn index(&self, tag: &[u8; 4]) -> &Self::Output {
        self.get(tag).expect("section tag not found in directory")
    }
}

/// Public re-export for loader.rs (namespace fast-scan).
pub fn read_directory_pub(data: &[u8], sec_count: u16) -> Result<SectionDirectory> {
    read_directory(data, sec_count)
}

fn read_directory(data: &[u8], sec_count: u16) -> Result<SectionDirectory> {
    let mut dir = SectionDirectory::new();
    if sec_count == 0 {
        // Legacy v0.2 sequential scan (no directory): header is 16 bytes,
        // each section: tag[4] + len[4] + data[len]
        let mut pos = 16usize;
        while pos + 8 <= data.len() {
            let tag: [u8; 4] = data[pos..pos + 4].try_into().unwrap();
            let len = u32::from_le_bytes(data[pos + 4..pos + 8].try_into().unwrap()) as usize;
            dir.insert(tag, (pos + 8, len));
            pos += 8 + len;
        }
    } else {
        // v0.3 directory: starts at byte 16
        let mut pos = 16usize;
        for _ in 0..sec_count {
            if pos + 12 > data.len() { break; }
            let tag: [u8; 4] = data[pos..pos + 4].try_into().unwrap();
            let offset = u32::from_le_bytes(data[pos + 4..pos + 8].try_into().unwrap()) as usize;
            let size   = u32::from_le_bytes(data[pos + 8..pos + 12].try_into().unwrap()) as usize;
            dir.insert(tag, (offset, size));
            pos += 12;
        }
    }
    Ok(dir)
}

#[inline]
fn get_section<'d>(data: &'d [u8], dir: &SectionDirectory, tag: &[u8; 4]) -> Option<&'d [u8]> {
    dir.get(tag).and_then(|&(off, size)| data.get(off..off.checked_add(size)?))
}

/// Read a full-mode binary zbc file and reconstruct a Module.
pub fn read_zbc(data: &[u8]) -> Result<Module> {
    verify_zbc_version(data)?;  // strict-pin: magic + exact major/minor (versions.rs)
    let sec_count = u16::from_le_bytes([data[10], data[11]]);
    let flags = u16::from_le_bytes([data[8], data[9]]);
    if (flags & 0x04) != 0 {
        bail!(
            "zbc file has SymOnly flag set: it is a debug-symbol sidecar (.zsym), \
             not a loadable module"
        );
    }
    let dir = read_directory(data, sec_count)?;

    let namespace = get_section(data, &dir, b"NSPC")
        .map(|s| read_nspc(s))
        .transpose()?
        .unwrap_or_default();

    let pool_raw = get_section(data, &dir, b"STRS")
        .or_else(|| get_section(data, &dir, b"BSTR"))
        .map(|s| read_strs(s))
        .transpose()?
        .unwrap_or_default();

    let classes = get_section(data, &dir, b"TYPE")
        .map(|s| read_type(s, &pool_raw))
        .transpose()?
        .unwrap_or_default();

    let mut shared_pool = SharedStrPool::new(pool_raw.len());

    let sigs = get_section(data, &dir, b"SIGS")
        .map(|s| read_sigs(s, &pool_raw, &mut shared_pool))
        .transpose()?
        .unwrap_or_default();

    // Phase 3 S3c: zbc 1.0+ exclusive — IdMap always v1.0.
    let mut id_map = IdMap::for_v1(&pool_raw, &sigs, &classes);
    let mut local_strings = LocalStringPool::default();

    let func_bodies = get_section(data, &dir, b"FUNC")
        .map(|s| read_func(s, &mut shared_pool, &mut id_map, &mut local_strings))
        .transpose()?
        .unwrap_or_default();

    let dbug_entries = get_section(data, &dir, b"DBUG")
        .map(|s| read_dbug(s, &pool_raw, &mut shared_pool))
        .transpose()?
        .unwrap_or_default();

    // jit-type-specialization C2 P0 step 0.4 (zbc 1.8): per-
    // function register IrType bytes. Absent (legacy zbc / writer-only-bumped
    // path) → all functions get empty reg_types.
    let regt_entries = get_section(data, &dir, b"REGT")
        .map(read_regt)
        .transpose()?
        .unwrap_or_default();

    let mut sigs = sigs.into_iter();
    let mut dbug_entries = dbug_entries.into_iter();
    let mut regt_entries = regt_entries.into_iter();
    let functions = func_bodies.into_iter().enumerate().map(|(index, body)| {
        assemble_function(
            index,
            body,
            sigs.next(),
            dbug_entries.next().unwrap_or_default(),
            regt_entries.next().unwrap_or_default(),
        )
    }).collect::<Vec<_>>();

    let name = if namespace.is_empty() { "unknown".to_owned() } else { namespace };
    Ok(Module {
        name,
        string_pool: local_strings.into_vec(),
        classes,
        functions,
        func_index: rustc_hash::FxHashMap::default(),
    })
}

#[cfg(test)]
#[path = "reader_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "sidecar_tests.rs"]
mod sidecar_tests;
