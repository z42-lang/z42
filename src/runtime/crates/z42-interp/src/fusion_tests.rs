//! interp-typed-superinstr : recognizer tests for the fused
//! super-instruction rule table — covers CmpBr recognition, the `typed`
//! (integer `reg_types`) fast-path flag, and the untyped fallback.

use z42_zpkg::ir::{BasicBlock, BranchTargets, Instruction, Terminator};
use z42_zpkg::ir::reg_type::IrType;
use z42_zpkg::ir::CmpOp;
use crate::{plan_tails, SuperInstr};

/// Build a block whose last instruction is `cmp dst, a, b` and whose
/// terminator is `BrCond(dst)` — the canonical loop-condition shape.
fn cmp_br_block(dst: u32, a: u32, b: u32) -> BasicBlock {
    BasicBlock {
        label: "L".into(),
        instructions: vec![Instruction::Lt { dst, a, b }],
        terminator: Terminator::BrCond {
            cond: dst,
            true_label: "T".into(),
            false_label: "F".into(),
        },
    }
}

#[test]
fn recognizes_cmp_br_and_types_it_when_operands_are_integer() {
    let block = cmp_br_block(2, 0, 1);
    let targets = BranchTargets::BrCond(3, 4);
    // reg 0 = I64, reg 1 = I32 (both stored as Value::I64 at runtime), reg 2 = Bool (the cmp result).
    let reg_types = [IrType::I64, IrType::I32, IrType::Bool];
    match SuperInstr::recognize(&block, &targets, &reg_types, true) {
        Some(SuperInstr::CmpBr { op, a, b, dst, t_blk, f_blk, typed, unsigned }) => {
            assert_eq!((op, a, b, dst, t_blk, f_blk), (CmpOp::Lt, 0, 1, 2, 3, 4));
            assert!(typed, "I64+I32 operands ⇒ typed (both are Value::I64 at runtime)");
            assert!(!unsigned, "no U64 operand ⇒ signed domain");
        }
        other => panic!("expected typed CmpBr, got {other:?}"),
    }
}

/// fix-u64-semantics: 任一侧静态 U64 ⇒ 融合比较切 u64 位域（否则 `while (hi > limit)`
/// 走融合路径绕过 standalone handler 的无符号分派）。
#[test]
fn cmp_br_goes_unsigned_when_an_operand_is_u64() {
    let block = cmp_br_block(2, 0, 1);
    let targets = BranchTargets::BrCond(3, 4);
    let reg_types = [IrType::U64, IrType::I32, IrType::Bool];
    match SuperInstr::recognize(&block, &targets, &reg_types, true) {
        Some(SuperInstr::CmpBr { typed, unsigned, .. }) => {
            assert!(typed, "U64+I32 operands ⇒ typed (both are Value::I64 at runtime)");
            assert!(unsigned, "any U64 operand ⇒ u64 domain");
        }
        other => panic!("expected unsigned CmpBr, got {other:?}"),
    }
}

#[test]
fn cmp_br_is_untyped_when_an_operand_is_non_integer() {
    let block = cmp_br_block(2, 0, 1);
    let targets = BranchTargets::BrCond(3, 4);
    // reg 1 is a string → cannot use the unchecked i64 path.
    let reg_types = [IrType::I64, IrType::Str, IrType::Bool];
    match SuperInstr::recognize(&block, &targets, &reg_types, true) {
        Some(SuperInstr::CmpBr { typed, .. }) => assert!(!typed, "non-integer operand ⇒ untyped"),
        other => panic!("expected CmpBr, got {other:?}"),
    }
}

#[test]
fn cmp_br_is_untyped_when_reg_types_unavailable() {
    // Empty reg_types (e.g. hand-built / pre-typing functions) ⇒ safe fallback.
    let block = cmp_br_block(2, 0, 1);
    let targets = BranchTargets::BrCond(3, 4);
    match SuperInstr::recognize(&block, &targets, &[], true) {
        Some(SuperInstr::CmpBr { typed, .. }) => assert!(!typed, "no reg_types ⇒ untyped"),
        other => panic!("expected CmpBr, got {other:?}"),
    }
}

#[test]
fn typing_disabled_forces_untyped_even_for_integer_operands() {
    // The `Z42_NO_TYPED_FUSION` A/B knob (typing_enabled=false) forces the
    // untyped path so the typed win can be measured on the same binary.
    let block = cmp_br_block(2, 0, 1);
    let targets = BranchTargets::BrCond(3, 4);
    let reg_types = [IrType::I64, IrType::I64, IrType::Bool];
    match SuperInstr::recognize(&block, &targets, &reg_types, false) {
        Some(SuperInstr::CmpBr { typed, .. }) => assert!(!typed, "typing disabled ⇒ untyped"),
        other => panic!("expected CmpBr, got {other:?}"),
    }
}

#[test]
fn no_fusion_when_terminator_is_not_brcond_on_the_cmp_dst() {
    // cmp writes reg 2 but the BrCond branches on reg 9 → not the loop-condition
    // shape, no fusion.
    let block = BasicBlock {
        label: "L".into(),
        instructions: vec![Instruction::Lt { dst: 2, a: 0, b: 1 }],
        terminator: Terminator::BrCond { cond: 9, true_label: "T".into(), false_label: "F".into() },
    };
    let targets = BranchTargets::BrCond(3, 4);
    let reg_types = [IrType::I64, IrType::I64, IrType::Bool];
    assert!(SuperInstr::recognize(&block, &targets, &reg_types, true).is_none(),
        "BrCond on a different reg than the cmp dst ⇒ no fusion");
}

#[test]
fn add_br_requires_typed_integer_operands_and_resolved_branch() {
    let block = BasicBlock {
        label: "L".into(),
        instructions: vec![Instruction::Add { dst: 0, a: 0, b: 1 }],
        terminator: Terminator::Br { label: "L".into() },
    };
    let targets = BranchTargets::Br(0);
    let ints = [IrType::I32, IrType::U64];
    assert!(matches!(SuperInstr::recognize(&block, &targets, &ints, true),
        Some(SuperInstr::AddBr { dst: 0, a: 0, b: 1, target: 0 })));
    assert!(SuperInstr::recognize(&block, &targets, &ints, false).is_none());
    assert!(SuperInstr::recognize(&block, &targets, &ints[..1], true).is_none());
    assert!(SuperInstr::recognize(&block, &targets, &[IrType::Str, IrType::I32], true).is_none());
    assert!(SuperInstr::recognize(&block, &BranchTargets::BrCond(0, 0), &ints, true).is_none());
}

#[test]
fn plans_keep_unresolved_blocks_in_position() {
    let blocks = [cmp_br_block(2, 0, 1), cmp_br_block(2, 0, 1)];
    let plan = plan_tails(&blocks, &[BranchTargets::BrCond(1, 0)], &[], false);
    assert!(matches!(plan.as_slice(), [
        Some(SuperInstr::CmpBr { t_blk: 1, f_blk: 0, typed: false, .. }), None,
    ]));
}

#[test]
fn dispatch_preserves_original_offsets_and_never_replays_a_fused_tail() {
    use crate::dispatch_range;
    let mut block = cmp_br_block(2, 0, 1);
    block.instructions.insert(0, Instruction::Lt { dst: 3, a: 0, b: 1 });
    let tails = plan_tails(std::slice::from_ref(&block), &[BranchTargets::BrCond(3, 4)], &[], false);
    let (range, fused) = dispatch_range::<false>(&block, &tails, 0, 0);
    assert_eq!(range, 0..1);
    assert!(matches!(fused, Some(SuperInstr::CmpBr { .. })));
    for (start, expected) in [(1, 1..2), (2, 2..2), (usize::MAX, 2..2)] {
        let (range, fused) = dispatch_range::<false>(&block, &tails, 0, start);
        assert_eq!(range, expected);
        assert!(fused.is_none());
    }
    let (range, fused) = dispatch_range::<true>(&block, &tails, 0, 0);
    assert_eq!(range, 0..2);
    assert!(fused.is_none());
    assert_eq!(dispatch_range::<false>(&block, &[], 0, 0).0, 0..2);
}

#[test]
fn fused_order_preserves_u64_without_typed_integer_loads() {
    let block = cmp_br_block(2, 0, 1);
    for (types, typing) in [
        ([IrType::U64, IrType::I32], false),
        ([IrType::F64, IrType::U64], true),
    ] {
        let plan = SuperInstr::recognize(&block, &BranchTargets::BrCond(3, 4), &types, typing);
        assert!(matches!(plan, Some(SuperInstr::CmpBr { typed: false, unsigned: true, .. })));
    }
}

#[test]
fn resumed_block_stops_on_exit_or_error_and_keeps_original_positions() {
    use crate::engine::{instructions, BlockStep};
    let mut block = cmp_br_block(2, 0, 1);
    block.instructions = vec![block.instructions[0].clone(); 3];
    let run = |result: Result<Option<u32>, u32>| {
        instructions::<false, _, _>(&block, &[], 0, 1, |pc, _| {
            assert_eq!(pc, 1);
            result
        })
    };
    assert!(matches!(run(Ok(Some(7))), Ok(BlockStep::Exit(7))));
    assert!(matches!(run(Err(42)), Err((1, 42))));
    let tail = instructions::<true, (), ()>(&block, &[], 0, 3, |_, _| panic!("replay"));
    assert!(matches!(tail, Ok(BlockStep::Tail { offset: 3, fused: None })));
}
