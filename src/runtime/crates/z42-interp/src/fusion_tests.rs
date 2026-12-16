use super::*;
use z42_abi::ir::{IrBlock, IrInsn, IrTerm, IrType};
use z42_abi::scalar::CmpOp;

#[test]
fn recognizes_typed_and_unsigned_cmp_br_and_add_br() {
    let insns = [
        IrInsn::Lt { dst: 2, a: 0, b: 1 },
        IrInsn::Add { dst: 3, a: 0, b: 1 },
        IrInsn::Eq { dst: 4, a: 0, b: 1 },
    ];
    let blocks = [
        IrBlock {
            insns_start: 0,
            insns_len: 1,
            terminator: IrTerm::BrCond {
                cond: 2,
                true_target: 1,
                false_target: 2,
            },
        },
        IrBlock {
            insns_start: 1,
            insns_len: 1,
            terminator: IrTerm::Br { target: 0 },
        },
        IrBlock {
            insns_start: 2,
            insns_len: 1,
            terminator: IrTerm::BrCond {
                cond: 99,
                true_target: 0,
                false_target: 1,
            },
        },
    ];
    let types = [IrType::U64, IrType::I32, IrType::Bool, IrType::I64, IrType::Bool];
    let plan = plan_tails_slice(&blocks, &insns, &types, true);
    assert_eq!(
        plan[0],
        Some(SuperInstr::CmpBr {
            op: CmpOp::Lt,
            a: 0,
            b: 1,
            dst: 2,
            t_blk: 1,
            f_blk: 2,
            typed: true,
            unsigned: true,
        })
    );
    assert_eq!(
        plan[1],
        Some(SuperInstr::AddBr {
            dst: 3,
            a: 0,
            b: 1,
            target: 0,
        })
    );
    // Mismatched cond reg must not fuse.
    assert_eq!(plan[2], None);

    // Disabling typed fusion preserves unsigned domain but clears typed flag and disables AddBr.
    let untyped = plan_tails_slice(&blocks, &insns, &types, false);
    assert_eq!(
        untyped[0],
        Some(SuperInstr::CmpBr {
            op: CmpOp::Lt,
            a: 0,
            b: 1,
            dst: 2,
            t_blk: 1,
            f_blk: 2,
            typed: false,
            unsigned: true,
        })
    );
    assert_eq!(untyped[1], None);
}

#[test]
fn skips_fusion_when_branch_target_is_unresolved() {
    let insns = [IrInsn::Add { dst: 2, a: 0, b: 1 }];
    let types = [IrType::I64, IrType::I64, IrType::I64];
    assert_eq!(
        recognize(&insns, IrTerm::Br { target: u32::MAX }, &types, true),
        None
    );
}

#[test]
fn baseline_config_no_fusion_disables_all_block_tail_fusion() {
    let insns = [IrInsn::Add { dst: 2, a: 0, b: 1 }];
    let types = [IrType::I64, IrType::I64, IrType::I64];
    let blocks = [IrBlock {
        insns_start: 0,
        insns_len: 1,
        terminator: IrTerm::Br { target: 0 },
    }];
    let ir = IrFunction {
        blocks_ptr: blocks.as_ptr(),
        blocks_len: blocks.len(),
        insns_ptr: insns.as_ptr(),
        insns_len: insns.len(),
        reg_types_ptr: types.as_ptr(),
        reg_types_len: types.len(),
        ..IrFunction::EMPTY
    };
    let enabled = plan_ir_tails_with(&ir, FusionKnobs::from(AbiBaselineConfig::default()));
    assert!(matches!(enabled[0], Some(SuperInstr::AddBr { .. })));

    let disabled = plan_ir_tails_with(
        &ir,
        FusionKnobs::from(AbiBaselineConfig {
            no_fusion: 1,
            no_typed_fusion: 0,
            fusion_debug: 0,
            _pad: 0,
        }),
    );
    assert_eq!(disabled[0], None);
}
