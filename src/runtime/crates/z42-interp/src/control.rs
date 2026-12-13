//! Interpret an unfused terminator without owning a VM frame or values.
use z42_zpkg::ir::{BranchTargets, Reg, Terminator};

#[derive(Debug, PartialEq, Eq)]
pub enum BlockExit {
    ReturnVoid,
    Return(Reg),
    Branch(usize),
    Throw(Reg),
}

/// A resolved target is usable only for the corresponding terminator shape.
/// Hand-built IR can lack a target table. Resolve only the taken label in that case.
#[inline(always)]
pub fn decode_exit<E>(
    term: &Terminator,
    targets: &[BranchTargets],
    block: usize,
    condition: impl FnOnce(Reg) -> Result<bool, E>,
    resolve: impl FnOnce(&str) -> Result<usize, E>,
) -> Result<BlockExit, E> {
    Ok(match term {
        Terminator::Ret { reg: None } => BlockExit::ReturnVoid,
        Terminator::Ret { reg: Some(reg) } => BlockExit::Return(*reg),
        Terminator::Throw { reg } => BlockExit::Throw(*reg),
        Terminator::Br { label } => BlockExit::Branch(match targets.get(block) {
            Some(BranchTargets::Br(target)) => *target,
            _ => resolve(label)?,
        }),
        Terminator::BrCond { cond, true_label, false_label } => {
            let taken = condition(*cond)?;
            BlockExit::Branch(match targets.get(block) {
                Some(BranchTargets::BrCond(t, f)) => if taken { *t } else { *f },
                _ => resolve(if taken { true_label } else { false_label })?,
            })
        }
    })
}
