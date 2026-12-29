//! Choose the suffix reserved for terminator lowering before emitting the block body.
use super::analysis::IrAnalysis;
use super::prepare_helpers::is_int_reg;
use super::*;

#[derive(Clone, Copy)]
pub(super) enum BlockTail {
    Plain,
    ArithmeticBackedge,
    Compare {
        prefix: ComparePrefix,
        dst_dead: bool,
    },
}

#[derive(Clone, Copy)]
pub(super) enum ComparePrefix {
    None,
    Step {
        idx_reg: u32,
        step_reg: u32,
        is_sub: bool,
    },
    Array {
        element: u32,
        arr: u32,
        idx: u32,
    },
}

impl BlockTail {
    pub(super) fn body_end(self, len: usize) -> usize {
        match self {
            Self::Plain => len,
            Self::ArithmeticBackedge
            | Self::Compare {
                prefix: ComparePrefix::None,
                ..
            } => len - 1,
            Self::Compare { .. } => len - 2,
        }
    }

    pub(super) fn classify(
        body: &[IrInsn],
        block: &IrBlock,
        index: usize,
        tail: Option<SuperInsn>,
        types: &[IrType],
        analysis: &IrAnalysis,
        allow_fusion: bool,
        allow_typed_fusion: bool,
    ) -> Self {
        if !allow_fusion {
            return Self::Plain;
        }
        let Some((last, preceding)) = body.split_last() else {
            return Self::Plain;
        };
        if let Some(SuperInsn::CmpBr {
            dst,
            a,
            b,
            typed,
            unsigned,
            ..
        }) = tail
        {
            let typed = typed && allow_typed_fusion;
            let dead = !analysis.pinned[dst as usize] && analysis.uses[dst as usize] == 1;
            if typed || dead {
                let prefix = if typed
                    && dead
                    && a != b
                    && is_int_reg(types, a)
                    && is_int_reg(types, b)
                    && !reg_is_u64(types, a)
                    && !reg_is_u64(types, b)
                {
                    preceding
                        .last()
                        .and_then(|op| compare_prefix(op, a, b, unsigned, types, analysis))
                } else {
                    None
                };
                return Self::Compare {
                    prefix: prefix.unwrap_or(ComparePrefix::None),
                    dst_dead: dead,
                };
            }
        }
        if allow_typed_fusion
            && matches!(block.terminator, IrTerm::Br { target } if target as usize <= index)
            && matches!(*last, IrInsn::Add { a, b, .. } | IrInsn::Sub { a, b, .. }
                if is_int_reg(types, a) && is_int_reg(types, b))
        {
            return Self::ArithmeticBackedge;
        }
        Self::Plain
    }
}

// For an in-place update, the immediate is checked later, after constant propagation.
fn compare_prefix(
    op: &IrInsn,
    left: u32,
    right: u32,
    unsigned: bool,
    types: &[IrType],
    analysis: &IrAnalysis,
) -> Option<ComparePrefix> {
    let compared = |reg| reg == left || reg == right;
    let (idx_reg, step_reg, is_sub) = match *op {
        IrInsn::Add { dst, a, b } if dst == a => (dst, b, false),
        IrInsn::Add { dst, a, b } if dst == b => (dst, a, false),
        IrInsn::Sub { dst, a, b } if dst == a => (dst, b, true),
        IrInsn::ArrayGet {
            dst,
            arr,
            idx,
            erased: 0,
        } if !unsigned
            && compared(dst)
            && types.get(dst as usize) == Some(&IrType::I32)
            && !analysis.pinned[dst as usize]
            && analysis.defs[dst as usize] == 1
            && analysis.uses[dst as usize] == 1 =>
        {
            return Some(ComparePrefix::Array {
                element: dst,
                arr,
                idx,
            });
        }
        _ => return None,
    };
    // Compared operands are already checked integers. Excluding both also rules out i += i.
    (compared(idx_reg)
        && !compared(step_reg)
        && is_int_reg(types, step_reg)
        && !reg_is_u64(types, step_reg))
    .then_some(ComparePrefix::Step {
        idx_reg,
        step_reg,
        is_sub,
    })
}
