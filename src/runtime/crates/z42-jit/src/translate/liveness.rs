//! Backward liveness analysis for 2C-promoted registers.
//!
//! Used by `TxCtx::spill_promoted_regs` so cold continuation-capture paths
//! (`check_call_site_nonzero`, `__async_suspend`, `__await_task`) only read and
//! spill promoted registers that are actually live after the suspend point.
//! Spilling every promoted register at every call site forces Cranelift's SSA
//! builder and `regalloc2` to keep hundreds of dead single-block temporaries
//! live across the entire CFG of large methods (e.g. `JsonParser`), inflating
//! compile-time RSS, compile latency, and hot-loop register spills.

use z42_rs::engine::ir::{IrAuxSite, IrBlock, IrCallSite, IrException, IrInsn, IrTerm, IrVCallSite};

use super::analysis::for_each_insn_read;

pub(super) struct PromotedLiveness {
    words_per_block: usize,
    live_in: Vec<u64>,
    live_out: Vec<u64>,
}

impl PromotedLiveness {
    pub(super) fn compute(
        promoted: &[bool],
        blocks: &[IrBlock],
        insns: &[IrInsn],
        exceptions: &[IrException],
        call_sites: &[IrCallSite],
        vcall_sites: &[IrVCallSite],
        aux_sites: &[IrAuxSite],
    ) -> Self {
        let num_regs = promoted.len();
        if blocks.is_empty() || !promoted.iter().any(|&p| p) {
            return Self {
                words_per_block: 0,
                live_in: Vec::new(),
                live_out: Vec::new(),
            };
        }
        let words = num_regs.div_ceil(64);
        let nb = blocks.len();
        let mut use_bits = vec![0u64; nb * words];
        let mut def_bits = vec![0u64; nb * words];
        let mut succs: Vec<Vec<usize>> = vec![Vec::new(); nb];

        for (bi, block) in blocks.iter().enumerate() {
            let base = bi * words;
            let start = block.insns_start as usize;
            let end = start.saturating_add(block.insns_len as usize).min(insns.len());
            for instr in &insns[start..end] {
                for_each_insn_read(instr, call_sites, vcall_sites, aux_sites, |r| {
                    let ri = r as usize;
                    if ri < num_regs && promoted[ri] {
                        let w = ri / 64;
                        let mask = 1u64 << (ri & 63);
                        if (def_bits[base + w] & mask) == 0 {
                            use_bits[base + w] |= mask;
                        }
                    }
                });
                if let Some(d) = instr.written_reg() {
                    let di = d as usize;
                    if di < num_regs && promoted[di] {
                        def_bits[base + (di / 64)] |= 1u64 << (di & 63);
                    }
                }
            }
            match block.terminator {
                IrTerm::RetVal { reg }
                | IrTerm::Throw { reg, .. }
                | IrTerm::BrCond { cond: reg, .. } => {
                    let ri = reg as usize;
                    if ri < num_regs && promoted[ri] {
                        let w = ri / 64;
                        let mask = 1u64 << (ri & 63);
                        if (def_bits[base + w] & mask) == 0 {
                            use_bits[base + w] |= mask;
                        }
                    }
                }
                IrTerm::RetVoid | IrTerm::Br { .. } => {}
            }
            match block.terminator {
                IrTerm::Br { target } => {
                    let t = target as usize;
                    if t < nb {
                        succs[bi].push(t);
                    }
                }
                IrTerm::BrCond {
                    true_target,
                    false_target,
                    ..
                } => {
                    let t = true_target as usize;
                    let f = false_target as usize;
                    if t < nb {
                        succs[bi].push(t);
                    }
                    if f < nb && f != t {
                        succs[bi].push(f);
                    }
                }
                IrTerm::RetVoid | IrTerm::RetVal { .. } | IrTerm::Throw { .. } => {}
            }
            for ex in exceptions {
                let s = ex.try_start_block as usize;
                let e = ex.try_end_block as usize;
                let c = ex.catch_block as usize;
                if bi >= s && bi < e && c < nb && !succs[bi].contains(&c) {
                    succs[bi].push(c);
                }
            }
        }

        let mut live_in = use_bits.clone();
        let mut live_out = vec![0u64; nb * words];
        let mut changed = true;
        while changed {
            changed = false;
            for bi in (0..nb).rev() {
                let base = bi * words;
                for w in 0..words {
                    let mut out_w = 0u64;
                    for &s in &succs[bi] {
                        out_w |= live_in[s * words + w];
                    }
                    live_out[base + w] = out_w;
                    let in_w = use_bits[base + w] | (out_w & !def_bits[base + w]);
                    if in_w != live_in[base + w] {
                        live_in[base + w] = in_w;
                        changed = true;
                    }
                }
            }
        }

        Self {
            words_per_block: words,
            live_in,
            live_out,
        }
    }

    /// Fill `out` with the bitset of promoted registers live immediately after
    /// instruction `(block_idx, local_i)`.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn live_after(
        &self,
        block_idx: usize,
        local_i: usize,
        blocks: &[IrBlock],
        insns: &[IrInsn],
        exceptions: &[IrException],
        call_sites: &[IrCallSite],
        vcall_sites: &[IrVCallSite],
        aux_sites: &[IrAuxSite],
        promoted: &[bool],
        out: &mut Vec<u64>,
    ) {
        let words = self.words_per_block;
        out.clear();
        if words == 0 {
            return;
        }
        let base = block_idx * words;
        out.extend_from_slice(&self.live_out[base..base + words]);
        let num_regs = promoted.len();
        let block = &blocks[block_idx];
        match block.terminator {
            IrTerm::RetVal { reg }
            | IrTerm::Throw { reg, .. }
            | IrTerm::BrCond { cond: reg, .. } => {
                let ri = reg as usize;
                if ri < num_regs && promoted[ri] {
                    out[ri / 64] |= 1u64 << (ri & 63);
                }
            }
            IrTerm::RetVoid | IrTerm::Br { .. } => {}
        }
        let start = block.insns_start as usize;
        let end = start.saturating_add(block.insns_len as usize).min(insns.len());
        let after = start.saturating_add(local_i).saturating_add(1).min(end);
        for instr in insns[after..end].iter().rev() {
            if let Some(d) = instr.written_reg() {
                let di = d as usize;
                if di < num_regs && promoted[di] {
                    out[di / 64] &= !(1u64 << (di & 63));
                }
            }
            for_each_insn_read(instr, call_sites, vcall_sites, aux_sites, |r| {
                let ri = r as usize;
                if ri < num_regs && promoted[ri] {
                    out[ri / 64] |= 1u64 << (ri & 63);
                }
            });
        }
        // Any register live into an enclosing catch handler may still be read if a
        // subsequent instruction in this block throws before redefining it.
        let nb = blocks.len();
        for ex in exceptions {
            let s = ex.try_start_block as usize;
            let e = ex.try_end_block as usize;
            let c = ex.catch_block as usize;
            if block_idx >= s && block_idx < e && c < nb {
                let cbase = c * words;
                for w in 0..words {
                    out[w] |= self.live_in[cbase + w];
                }
            }
        }
    }
}

#[cfg(test)]
#[path = "liveness_tests.rs"]
mod liveness_tests;
