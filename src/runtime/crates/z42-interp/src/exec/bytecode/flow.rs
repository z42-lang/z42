//! Cross-block facts for bytecode preparation, after IrAnalysis validates the IR.
use super::analysis::IrAnalysis;
use super::dom::{compute_idom, strictly_dominates, UNREACHABLE_DOM};
use super::prepare_helpers::as_int_const;
use super::{IrBlock, IrFunction, IrInsn, IrTerm};

#[derive(Default)]
pub(super) struct BlockFlow {
    idom: Vec<usize>,
    incoming: Vec<u32>,
    constants: Vec<(usize, usize, i64)>,
}

impl BlockFlow {
    pub(super) fn build(
        ir: &IrFunction,
        blocks: &[IrBlock],
        insns: &[IrInsn],
        analysis: &IrAnalysis,
    ) -> Self {
        // A catch can be entered after only part of a defining block executed.
        if ir.exceptions_len != 0 || blocks.len() <= 1 {
            return Self::default();
        }
        let idom = compute_idom(blocks);
        let mut incoming = vec![0; blocks.len()];
        let mut constants = Vec::new();
        for (index, block) in blocks.iter().enumerate() {
            // Unlike dominator predecessors, count both arms of a conditional
            // and edges from unreachable blocks before deciding to skip an arm.
            match block.terminator {
                IrTerm::Br { target } => incoming[target as usize] += 1,
                IrTerm::BrCond { true_target, false_target, .. } => {
                    incoming[true_target as usize] += 1;
                    incoming[false_target as usize] += 1;
                }
                _ => {}
            }
            if idom[index] == UNREACHABLE_DOM {
                continue;
            }
            let start = block.insns_start as usize;
            for insn in &insns[start..start + block.insns_len as usize] {
                if let Some((reg, value)) = as_int_const(insn) {
                    let reg = reg as usize;
                    if !analysis.pinned[reg] && analysis.defs[reg] == 1 {
                        constants.push((index, reg, value));
                    }
                }
            }
        }
        Self { idom, incoming, constants }
    }

    pub(super) fn single_incoming_edge(&self, block: usize) -> bool {
        self.incoming.get(block) == Some(&1)
    }

    pub(super) fn dominators(&self) -> &[usize] {
        &self.idom
    }

    pub(super) fn seed_constants(&self, block: usize, values: &mut [Option<i64>]) {
        values.fill(None);
        if self.constants.is_empty() || self.idom[block] == UNREACHABLE_DOM {
            return;
        }
        for &(source, reg, value) in &self.constants {
            if strictly_dominates(&self.idom, source, block) {
                values[reg] = Some(value);
            }
        }
    }
}
