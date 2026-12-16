//! Bytecode superinstruction recognition over flat [`z42_abi::ir::IrFunction`].
//!
//! Recognizes hot block-tail pairs (`Cmp + BrCond` → [`SuperInstr::CmpBr`],
//! integer `Add + Br` → [`SuperInstr::AddBr`]) once per function without touching
//! `z42-zpkg`.

use z42_abi::component::AbiBaselineConfig;
use z42_abi::ir::{IrBlock, IrFunction, IrInsn, IrTerm, IrType};
use z42_abi::scalar::CmpOp;

/// Fused block-tail operation replacing the last instruction + terminator of an [`IrBlock`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SuperInstr {
    /// Fused `Add { dst, a, b }` + unconditional `Br { target }` when both operands are
    /// statically integer (loop counter increment + jump).
    AddBr {
        dst: u32,
        a: u32,
        b: u32,
        target: usize,
    },
    /// Fused comparison (`Lt`/`Le`/`Gt`/`Ge`/`Eq`/`Ne`) + `BrCond` consuming its result.
    CmpBr {
        op: CmpOp,
        a: u32,
        b: u32,
        dst: u32,
        t_blk: usize,
        f_blk: usize,
        typed: bool,
        unsigned: bool,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct FusionKnobs {
    pub(crate) no_fusion: bool,
    pub(crate) typing_enabled: bool,
    pub(crate) debug: bool,
}

impl Default for FusionKnobs {
    fn default() -> Self {
        Self {
            no_fusion: false,
            typing_enabled: true,
            debug: false,
        }
    }
}

impl From<AbiBaselineConfig> for FusionKnobs {
    fn from(cfg: AbiBaselineConfig) -> Self {
        Self {
            no_fusion: cfg.no_fusion != 0,
            typing_enabled: cfg.no_typed_fusion == 0,
            debug: cfg.fusion_debug != 0,
        }
    }
}

/// Plan fused block tails for every block in `ir` using per-VM [`FusionKnobs`]
/// supplied by Core's `RuntimeConfig`.
pub(crate) fn plan_ir_tails_with(ir: &IrFunction, cfg: FusionKnobs) -> Box<[Option<SuperInstr>]> {
    let blocks = unsafe { ir.blocks() };
    if cfg.no_fusion {
        return vec![None; blocks.len()].into_boxed_slice();
    }
    let insns = unsafe { ir.insns() };
    let reg_types = unsafe { ir.reg_types() };
    let out = plan_tails_slice(blocks, insns, reg_types, cfg.typing_enabled);
    if cfg.debug {
        let n = out.iter().filter(|o| o.is_some()).count();
        if n > 0 {
            let typed = out
                .iter()
                .filter(|o| matches!(o, Some(SuperInstr::CmpBr { typed: true, .. })))
                .count();
            let adds = out
                .iter()
                .filter(|o| matches!(o, Some(SuperInstr::AddBr { .. })))
                .count();
            eprintln!(
                "[FUSION] {} of {} blocks fused (CmpBr: {} typed i64; AddBr: {})",
                n,
                blocks.len(),
                typed,
                adds
            );
        }
    }
    out
}

/// Plan fused block tails for every block in `ir` using default fusion settings.
pub fn plan_ir_tails(ir: &IrFunction) -> Box<[Option<SuperInstr>]> {
    plan_ir_tails_with(ir, FusionKnobs::default())
}

/// Pure recognizer over slices (also called directly by unit tests).
pub fn plan_tails_slice(
    blocks: &[IrBlock],
    insns: &[IrInsn],
    reg_types: &[IrType],
    typing_enabled: bool,
) -> Box<[Option<SuperInstr>]> {
    let mut out = Vec::with_capacity(blocks.len());
    for block in blocks {
        let start = block.insns_start as usize;
        let end = start.saturating_add(block.insns_len as usize).min(insns.len());
        let slice = if start <= end { &insns[start..end] } else { &[] };
        out.push(recognize(slice, block.terminator, reg_types, typing_enabled));
    }
    out.into_boxed_slice()
}

/// Recognize a fusable tail `(last_insn, terminator)` for a single basic block.
pub fn recognize(
    block_insns: &[IrInsn],
    term: IrTerm,
    reg_types: &[IrType],
    typing_enabled: bool,
) -> Option<SuperInstr> {
    let last = block_insns.last()?;
    match term {
        IrTerm::BrCond {
            cond,
            true_target,
            false_target,
        } if true_target != u32::MAX && false_target != u32::MAX => {
            let (op, dst, a, b) = as_cmp(last)?;
            if dst != cond {
                return None;
            }
            let typed = typing_enabled && is_int(reg_types, a) && is_int(reg_types, b);
            let unsigned = is_u64(reg_types, a) || is_u64(reg_types, b);
            Some(SuperInstr::CmpBr {
                op,
                a,
                b,
                dst,
                t_blk: true_target as usize,
                f_blk: false_target as usize,
                typed,
                unsigned,
            })
        }
        IrTerm::Br { target } if target != u32::MAX => {
            if let IrInsn::Add { dst, a, b } = *last {
                if typing_enabled && is_int(reg_types, a) && is_int(reg_types, b) {
                    return Some(SuperInstr::AddBr {
                        dst,
                        a,
                        b,
                        target: target as usize,
                    });
                }
            }
            None
        }
        _ => None,
    }
}

#[inline(always)]
fn is_int(reg_types: &[IrType], r: u32) -> bool {
    reg_types
        .get(r as usize)
        .copied()
        .is_some_and(IrType::is_integer)
}

#[inline(always)]
fn is_u64(reg_types: &[IrType], r: u32) -> bool {
    reg_types.get(r as usize).copied() == Some(IrType::U64)
}

#[inline(always)]
fn as_cmp(ins: &IrInsn) -> Option<(CmpOp, u32, u32, u32)> {
    match *ins {
        IrInsn::Lt { dst, a, b } => Some((CmpOp::Lt, dst, a, b)),
        IrInsn::Le { dst, a, b } => Some((CmpOp::Le, dst, a, b)),
        IrInsn::Gt { dst, a, b } => Some((CmpOp::Gt, dst, a, b)),
        IrInsn::Ge { dst, a, b } => Some((CmpOp::Ge, dst, a, b)),
        IrInsn::Eq { dst, a, b } => Some((CmpOp::Eq, dst, a, b)),
        IrInsn::Ne { dst, a, b } => Some((CmpOp::Ne, dst, a, b)),
        _ => None,
    }
}

#[cfg(test)]
#[path = "fusion_tests.rs"]
mod tests;
