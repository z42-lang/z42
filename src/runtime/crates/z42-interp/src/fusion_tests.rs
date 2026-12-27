use super::*;
use z42_rs::engine::ir::{IrBlock, IrInsn, IrTerm, IrType};
use z42_rs::engine::scalar::CmpOp;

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
        Some(SuperInsn::CmpBr {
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
        Some(SuperInsn::AddBr {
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
        Some(SuperInsn::CmpBr {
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
    assert!(matches!(enabled[0], Some(SuperInsn::AddBr { .. })));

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

#[test]
fn append_requires_exact_data_flow_and_enabled_fusion() {
    use IrInsn::*;
    let field = |dst, name_idx| FieldGet {
        dst,
        name_idx,
        obj: 0,
        ic_ptr: core::ptr::null(),
    };
    let mut insns = [
        field(3, 0),
        field(4, 1),
        Eq { dst: 5, a: 3, b: 4 },
        field(7, 2),
        ArraySet {
            arr: 7,
            idx: 3,
            val: 1,
        },
        ConstI64 { dst: 8, val: 1 },
        Add { dst: 9, a: 3, b: 8 },
        FieldSet {
            obj: 0,
            val: 9,
            name_idx: 0,
            ic_ptr: core::ptr::null(),
        },
    ];
    let blocks = [
        IrBlock {
            insns_start: 0,
            insns_len: 3,
            terminator: IrTerm::BrCond {
                cond: 5,
                true_target: 1,
                false_target: 2,
            },
        },
        IrBlock {
            insns_start: 3,
            insns_len: 0,
            terminator: IrTerm::RetVoid,
        },
        IrBlock {
            insns_start: 3,
            insns_len: 5,
            terminator: IrTerm::RetVoid,
        },
    ];
    let ir = IrFunction {
        blocks_ptr: blocks.as_ptr(),
        blocks_len: blocks.len(),
        insns_ptr: insns.as_ptr(),
        insns_len: insns.len(),
        max_reg: 10,
        param_count: 2,
        ..IrFunction::EMPTY
    };
    let cfg = FusionKnobs::default();
    assert!(guarded_append(&ir, cfg).is_some());
    assert!(guarded_append(
        &ir,
        FusionKnobs {
            no_fusion: true,
            ..cfg
        }
    )
    .is_none());
    assert!(guarded_append(
        &ir,
        FusionKnobs {
            typing_enabled: false,
            ..cfg
        }
    )
    .is_none());
    assert!(guarded_append(
        &IrFunction {
            exceptions_len: 1,
            ..ir
        },
        cfg
    )
    .is_none());
    assert!(guarded_append(
        &IrFunction {
            blocks_len: 2,
            ..ir
        },
        cfg
    )
    .is_none());
    assert!(guarded_append(&IrFunction { max_reg: 9, ..ir }, cfg).is_none());
    for (i, replacement) in [
        (1, field(1, 1)),
        (2, Eq { dst: 5, a: 4, b: 4 }),
        (
            4,
            ArraySet {
                arr: 7,
                idx: 4,
                val: 1,
            },
        ),
        (5, ConstI64 { dst: 8, val: 2 }),
        (6, Add { dst: 9, a: 4, b: 8 }),
    ] {
        let original = core::mem::replace(&mut insns[i], replacement);
        let changed = IrFunction {
            insns_ptr: insns.as_ptr(),
            ..ir
        };
        assert!(guarded_append(&changed, cfg).is_none());
        insns[i] = original;
    }
}

#[test]
fn constructor_fusion_only_accepts_writes_to_an_unmodified_receiver() {
    use IrInsn::*;
    let field = |obj, val| FieldSet {
        obj,
        val,
        name_idx: 0,
        ic_ptr: core::ptr::dangling(),
    };
    let block = IrBlock {
        insns_start: 0,
        insns_len: 3,
        terminator: IrTerm::RetVoid,
    };
    let body = [field(0, 1), ConstNull { dst: 2 }, field(0, 2)];
    let ir = IrFunction {
        insns_ptr: body.as_ptr(),
        insns_len: body.len(),
        blocks_ptr: &block,
        blocks_len: 1,
        param_count: 2,
        max_reg: 3,
        ..IrFunction::EMPTY
    };
    let cfg = FusionKnobs::default();
    assert!(receiver_stores(&ir, cfg));
    assert!(!receiver_stores(&ir, FusionKnobs { no_fusion: true, ..cfg }));
    assert!(!receiver_stores(&ir, FusionKnobs { typing_enabled: false, ..cfg }));
    assert!(!receiver_stores(&IrFunction { method_flags: 1, ..ir }, cfg));
    assert!(!receiver_stores(
        &IrFunction { method_flags: z42_rs::engine::ir::IR_METHOD_FLAG_SRET, ..ir },
        cfg,
    ));
    assert!(receiver_stores(
        &IrFunction {
            method_flags: z42_rs::engine::ir::IR_METHOD_FLAG_FIELD_EXPR_ELIGIBLE,
            ..ir
        },
        cfg,
    ));
    assert!(receiver_stores(
        &IrFunction {
            method_flags: z42_rs::engine::ir::IR_METHOD_FLAG_VCALL_FORWARD
                | z42_rs::engine::ir::IR_METHOD_FLAG_FIELD_EXPR_ELIGIBLE,
            ..ir
        },
        cfg,
    ));
    assert!(!receiver_stores(&IrFunction { exceptions_len: 1, ..ir }, cfg));
    for (index, replacement) in [
        (0, field(1, 1)),
        (0, field(0, 0)),
        (0, field(0, 2)),
        (1, ConstNull { dst: 0 }),
        (1, ConstNull { dst: 1 }),
        (1, Call { dst: 2, site: 0 }),
        (2, field(0, 3)),
    ] {
        let mut changed = body;
        changed[index] = replacement;
        assert!(!receiver_stores(&IrFunction { insns_ptr: changed.as_ptr(), ..ir }, cfg));
    }
}
