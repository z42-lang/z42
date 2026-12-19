use super::*;
use crate::fusion::plan_tails_slice;
use z42_rs::engine::ir::IrType;

fn prepare(
    blocks: &[IrBlock],
    insns: &[IrInsn],
    params: u32,
    types: &[IrType],
) -> Option<ScalarReturn> {
    let ir = IrFunction {
        blocks_ptr: blocks.as_ptr(),
        blocks_len: blocks.len(),
        insns_ptr: insns.as_ptr(),
        insns_len: insns.len(),
        param_count: params,
        ..IrFunction::EMPTY
    };
    let tails = plan_tails_slice(blocks, insns, types, true);
    let cfg = FusionKnobs::default();
    assert!(ScalarReturn::prepare(
        &ir,
        FusionKnobs {
            no_fusion: true,
            ..cfg
        },
        &tails
    )
    .is_none());
    assert!(ScalarReturn::prepare(
        &ir,
        FusionKnobs {
            typing_enabled: false,
            ..cfg
        },
        &tails
    )
    .is_none());
    assert!(ScalarReturn::prepare(
        &IrFunction {
            exceptions_len: 1,
            ..ir
        },
        cfg,
        &tails
    )
    .is_none());
    assert!(ScalarReturn::prepare(
        &IrFunction {
            method_flags: 1,
            ..ir
        },
        cfg,
        &tails
    )
    .is_none());
    ScalarReturn::prepare(&ir, cfg, &tails)
}

#[test]
fn guarded_return_preserves_operand_order_unsignedness_and_fallback() {
    let mut blocks = [
        IrBlock {
            insns_start: 0,
            insns_len: 2,
            terminator: IrTerm::BrCond {
                cond: 2,
                true_target: 1,
                false_target: 2,
            },
        },
        IrBlock {
            insns_start: 2,
            insns_len: 0,
            terminator: IrTerm::RetVal { reg: 0 },
        },
        IrBlock {
            insns_start: 2,
            insns_len: 1,
            terminator: IrTerm::RetVal { reg: 3 },
        },
    ];
    let mut body = [
        IrInsn::ConstI64 { dst: 1, val: 1 },
        IrInsn::Lt { dst: 2, a: 1, b: 0 },
        IrInsn::ConstI32 { dst: 3, val: -7 },
    ];
    let types = [IrType::U64, IrType::I64];
    let run = |plan: &ScalarReturn, x| {
        plan.evaluate(&[AbiValue::from_i64(x)], &[0])
            .map(|v| v.payload as i64)
    };
    let plan = prepare(&blocks, &body, 1, &types).unwrap();
    assert_eq!(run(&plan, -1), Some(-1));
    assert_eq!(run(&plan, 1), Some(-7));
    assert!(plan.evaluate(&[AbiValue::from_f64(1.0)], &[0]).is_none());
    body[2] = IrInsn::Call { dst: 3, site: 0 };
    let plan = prepare(&blocks, &body, 1, &types).unwrap();
    assert_eq!(run(&plan, 0), None);
    assert_eq!(run(&plan, 2), Some(2));
    blocks[1].terminator = IrTerm::RetVal { reg: 2 };
    assert!(prepare(&blocks, &body, 1, &types).is_none());
}

#[test]
fn rejects_clobbered_arguments_and_incorrect_call_shapes() {
    let blocks = [
        IrBlock {
            insns_start: 0,
            insns_len: 2,
            terminator: IrTerm::BrCond {
                cond: 0,
                true_target: 1,
                false_target: 0,
            },
        },
        IrBlock {
            insns_start: 2,
            insns_len: 0,
            terminator: IrTerm::RetVal { reg: 0 },
        },
    ];
    let body = [
        IrInsn::ConstI64 { dst: 1, val: 1 },
        IrInsn::Le { dst: 0, a: 0, b: 1 },
    ];
    assert!(prepare(&blocks, &body, 1, &[]).is_none());
    let block = [IrBlock {
        insns_start: 0,
        insns_len: 1,
        terminator: IrTerm::RetVal { reg: 2 },
    }];
    let plan = prepare(&block, &[IrInsn::Sub { dst: 2, a: 1, b: 0 }], 2, &[]).unwrap();
    let regs = [AbiValue::from_i64(i64::MIN), AbiValue::from_i64(1)];
    assert_eq!(
        plan.evaluate(&regs, &[1, 0]).unwrap().payload as i64,
        i64::MAX
    );
    assert!(plan.evaluate(&regs, &[0, 2]).is_none());
    assert!(plan.evaluate(&regs, &[0]).is_none());
    let plan = prepare(&block, &[IrInsn::Add { dst: 2, a: 0, b: 0 }], 2, &[]).unwrap();
    let reference = AbiValue {
        tag: value_tag::REF,
        ..AbiValue::NULL
    };
    assert!(plan.evaluate(&[regs[0], reference], &[0, 1]).is_none());
    assert!(prepare(&block, &[IrInsn::Mul { dst: 1, a: 0, b: 1 }], 2, &[]).is_none());
}

#[test]
fn unary_const_static_leaf_evaluates_wrapping_ops() {
    let blocks = [IrBlock {
        insns_start: 0,
        insns_len: 2,
        terminator: IrTerm::RetVal { reg: 2 },
    }];
    let insns = [
        IrInsn::ConstI64 { dst: 1, val: 9 },
        IrInsn::Sub { dst: 2, a: 1, b: 0 },
    ];
    let types = [IrType::I32, IrType::I64, IrType::I32];
    let ir = IrFunction {
        param_count: 1,
        method_flags: 0,
        reg_types_ptr: types.as_ptr(),
        reg_types_len: types.len(),
        blocks_ptr: blocks.as_ptr(),
        blocks_len: blocks.len(),
        insns_ptr: insns.as_ptr(),
        insns_len: insns.len(),
        ..IrFunction::EMPTY
    };
    let tails = plan_tails_slice(&blocks, &insns, &types, true);
    let plan = ScalarReturn::prepare(&ir, FusionKnobs::default(), &tails).unwrap();
    assert_eq!(
        plan.evaluate(&[AbiValue::from_i64(4)], &[0]),
        Some(AbiValue::from_i64(5))
    );
    assert!(plan.evaluate(&[AbiValue::from_f64(4.0)], &[0]).is_none());
    assert!(plan.evaluate(&[AbiValue::from_i64(4)], &[0, 0]).is_none());
    assert!(plan.evaluate_vcall_i64(4).is_none());
}

#[test]
fn vcall_leaf_evaluates_only_via_vcall_path() {
    let blocks = [IrBlock {
        insns_start: 0,
        insns_len: 2,
        terminator: IrTerm::RetVal { reg: 3 },
    }];
    let insns = [
        IrInsn::ConstI32 { dst: 2, val: 7 },
        IrInsn::Add { dst: 3, a: 1, b: 2 },
    ];
    let types = [IrType::Ref, IrType::I32, IrType::I32, IrType::I32];
    let ir = IrFunction {
        param_count: 2,
        method_flags: z42_rs::engine::ir::IR_METHOD_FLAG_VCALL_FORWARD,
        reg_types_ptr: types.as_ptr(),
        reg_types_len: types.len(),
        blocks_ptr: blocks.as_ptr(),
        blocks_len: blocks.len(),
        insns_ptr: insns.as_ptr(),
        insns_len: insns.len(),
        ..IrFunction::EMPTY
    };
    let tails = plan_tails_slice(&blocks, &insns, &types, true);
    let plan = ScalarReturn::prepare(&ir, FusionKnobs::default(), &tails).unwrap();
    assert_eq!(plan.evaluate_vcall_i64(10), Some(17));
    assert!(plan.evaluate(&[AbiValue::from_i64(10)], &[0]).is_none());
}
