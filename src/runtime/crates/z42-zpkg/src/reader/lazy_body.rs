//! Lazy per-function ZBC body decoder for packed `.zpkg` inner modules.
//!
//! Scans each member's `FUNC` section once in O(1) per function (using the
//! existing `instr_len` varint) to record `(start, end)` byte slices, deferring
//! `Vec<BasicBlock>` / `Vec<Instruction>` decoding until a function is actually
//! called or inspected.

use std::sync::Arc;

use anyhow::{bail, Result};

use super::*;
use crate::ir::Function;

/// Shared raw `FUNC` section + symbol tables for lazily decoding individual
/// function bodies on demand within one `.zpkg` inner module.
#[derive(Debug)]
pub struct LazyMemberBodies {
    pool: Arc<LazyStrings>,
    func_sec: Box<[u8]>,
    ranges: Box<[(u32, u32)]>,
    local_func_names: Box<[Arc<str>]>,
    local_class_names: Box<[Arc<str>]>,
}

impl LazyMemberBodies {
    pub(super) fn from_member(
        pool: Arc<LazyStrings>,
        func_sec: &[u8],
        signatures: &[FuncSig],
        classes: &[ClassDesc],
    ) -> Result<Self> {
        let ranges = scan_func_ranges(func_sec)?;
        let local_func_names = signatures
            .iter()
            .map(|s| Arc::from(s.name.as_str()))
            .collect::<Vec<_>>()
            .into_boxed_slice();
        let local_class_names = classes
            .iter()
            .map(|c| Arc::from(c.name.as_str()))
            .collect::<Vec<_>>()
            .into_boxed_slice();
        Ok(Self {
            pool,
            func_sec: Box::from(func_sec),
            ranges,
            local_func_names,
            local_class_names,
        })
    }

    /// Number of function body slots scanned in this member.
    #[inline]
    pub fn len(&self) -> usize {
        self.ranges.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.ranges.is_empty()
    }

    /// The package's original STRS entries. Holding this pool does not pin
    /// the member's bytecode or its local symbol tables.
    pub fn strings(&self) -> &Arc<LazyStrings> {
        &self.pool
    }

    /// True if `needle` is present in this member's `STRS` string pool.
    #[inline]
    pub fn contains_string(&self, needle: &str) -> bool {
        self.pool.contains(needle)
    }

    /// Decode function `slot` and materialize a prepared [`Function`] by
    /// combining the decoded body with `stub`'s already-loaded signature,
    /// generics, attributes, debug info, and register types.
    pub fn decode_function(&self, slot: usize, stub: &Function) -> Result<Function> {
        let &(start, end) = self.ranges.get(slot).ok_or_else(|| {
            anyhow::anyhow!("lazy func slot {slot} out of range (len {})", self.ranges.len())
        })?;
        let slice = self.func_sec.get(start as usize..end as usize).ok_or_else(|| {
            anyhow::anyhow!("lazy func byte range {start}..{end} out of bounds")
        })?;
        let mut c = Cursor::new(slice);
        let mut shared_pool = SharedStrPool::for_body(self.pool.len());
        let mut id_map = IdMap::for_lazy(&self.pool, &self.local_func_names, &self.local_class_names);
        let mut local_strings = LocalStringPool::passthrough();
        let mut block_lens = Vec::new();
        let mut raw_exc = Vec::new();
        let body = decode_func_entry(
            &mut c,
            &mut shared_pool,
            &mut id_map,
            &mut local_strings,
            &mut block_lens,
            &mut raw_exc,
        )?;

        let mut func = stub.clone();
        func.blocks = body.blocks;
        func.branch_targets = body.branch_targets;
        func.max_reg = body
            .max_written_reg
            .max(func.param_count.saturating_sub(1) as u32)
            + 1;
        if !body.exception_table.is_empty() {
            func.cold_mut().exception_table = body.exception_table.into_boxed_slice();
        }
        func.prepare();
        Ok(func)
    }
}

/// Scan a `FUNC` section header-by-header in O(1) per function without
/// decoding any basic blocks or instructions.
pub(super) fn scan_func_ranges(sec: &[u8]) -> Result<Box<[(u32, u32)]>> {
    let mut c = Cursor::new(sec);
    let func_count = c.read_u32()? as usize;
    let mut ranges = Vec::with_capacity(func_count);
    for _ in 0..func_count {
        let start = u32::try_from(c.pos())
            .map_err(|_| anyhow::anyhow!("FUNC section offset exceeds u32"))?;
        let flags = c.read_u8()?;
        let wide_regs   = (flags & 1) != 0;
        let wide_blocks = (flags & 2) != 0;
        let has_exc     = (flags & 4) != 0;
        let block_count = c.read_varint()? as usize;
        let instr_len   = c.read_varint()? as usize;

        if has_exc {
            let exc_count = c.read_varint()? as usize;
            for _ in 0..exc_count {
                if wide_blocks {
                    c.read_bytes(6)?;
                } else {
                    c.read_bytes(3)?;
                }
                let _ct_raw = c.read_varint()?;
                if wide_regs {
                    c.read_bytes(2)?;
                } else {
                    c.read_bytes(1)?;
                }
            }
        }

        for _ in 0..block_count {
            let _blen = c.read_varint()?;
        }
        c.read_bytes(instr_len)?;
        let end = u32::try_from(c.pos())
            .map_err(|_| anyhow::anyhow!("FUNC section offset exceeds u32"))?;
        ranges.push((start, end));
    }
    if ranges.len() != func_count {
        bail!("scanned {} functions != header count {}", ranges.len(), func_count);
    }
    Ok(ranges.into_boxed_slice())
}

#[cfg(test)]
#[path = "lazy_body_tests.rs"]
mod lazy_body_tests;

