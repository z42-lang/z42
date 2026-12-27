use super::BcOp;

// Block indices fit in u16 after IrAnalysis. Final PCs may be larger even
// after compaction. Discard the unpublished program if a fused edge overflows.
pub(super) fn relocate(code: &mut [BcOp], starts: &[u32]) -> Option<()> {
    for op in code {
        match op {
            BcOp::Jump { target_pc }
            | BcOp::Backedge { target_pc }
            | BcOp::AddImmBackedge { target_pc, .. }
            | BcOp::SubImmBackedge { target_pc, .. }
            | BcOp::AddBackedge { target_pc, .. } => {
                *target_pc = starts[*target_pc as usize];
            }
            BcOp::Branch { yes_pc, no_pc, .. }
            | BcOp::CmpJumpI64 { yes_pc, no_pc, .. }
            | BcOp::CmpImmJumpI64 { yes_pc, no_pc, .. }
            | BcOp::CmpJumpAny { yes_pc, no_pc, .. } => {
                *yes_pc = starts[*yes_pc as usize];
                *no_pc = starts[*no_pc as usize];
            }
            BcOp::CmpSetJumpI64 { yes_pc, no_pc, .. }
            | BcOp::AddImmCmpJumpI64 { yes_pc, no_pc, .. }
            | BcOp::ArrayGetI32CmpJump { yes_pc, no_pc, .. }
            | BcOp::ArrayGetI32CmpImmJump { yes_pc, no_pc, .. } => {
                *yes_pc = u16::try_from(starts[usize::from(*yes_pc)]).ok()?;
                *no_pc = u16::try_from(starts[usize::from(*no_pc)]).ok()?;
            }
            _ => {}
        }
    }
    Some(())
}
