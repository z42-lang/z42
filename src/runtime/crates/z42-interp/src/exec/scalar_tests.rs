use super::*;
use z42_abi::types::AbiOpaqueSpan;

fn run(
    insns: &[IrInsn],
    types: &[IrType],
    term: IrTerm,
    args: &[AbiValue],
) -> (Option<usize>, usize, Vec<AbiValue>) {
    let blocks = [IrBlock {
        insns_start: 0,
        insns_len: insns.len() as u32,
        terminator: term,
    }];
    let tails = crate::fusion::plan_tails_slice(&blocks, insns, types, true);
    let program = Program::prepare(&blocks, insns, types, &tails).expect("scalar prefix");
    let mut frame = InterpFrame::from_values(args, 8, AbiOpaqueSpan::EMPTY);
    frame.sync_native_regs();
    let mut ii = 0;
    let target = program.advance(0, &mut frame, &mut ii);
    (target, ii, frame.regs().to_vec())
}

#[test]
fn straight_line_integer_semantics() {
    let body = [
        IrInsn::Div { dst: 2, a: 0, b: 1 },
        IrInsn::Rem { dst: 3, a: 0, b: 1 },
        IrInsn::Shr { dst: 4, a: 0, b: 1 },
        IrInsn::Lt { dst: 5, a: 0, b: 1 },
        IrInsn::Add { dst: 6, a: 0, b: 1 },
    ];
    let args = [-1, 2].map(AbiValue::from_i64);
    for (ty, expected, less) in [
        (IrType::I64, [0, -1, -1, 1], true),
        (IrType::U64, [i64::MAX, 1, i64::MAX >> 1, 1], false),
    ] {
        let (target, ii, regs) = run(&body, &[ty, IrType::I32], IrTerm::RetVal { reg: 2 }, &args);
        assert_eq!((target, ii), (None, body.len()));
        assert_eq!([2, 3, 4, 6].map(|r| regs[r].as_i64()), expected.map(Some));
        assert_eq!(regs[5].as_bool(), Some(less));
    }
}

#[test]
fn unexpected_tag_zero_and_generic_resume_at_unexecuted_instruction() {
    let add = IrInsn::Add { dst: 0, a: 0, b: 1 };
    for (next, operand) in [
        (IrInsn::Rem { dst: 0, a: 0, b: 2 }, AbiValue::from_i64(0)),
        (IrInsn::Mul { dst: 0, a: 0, b: 2 }, AbiValue::from_f64(2.0)),
        (IrInsn::ConstNull { dst: 0 }, AbiValue::NULL),
        (IrInsn::Copy { dst: 0, src: 100 }, AbiValue::NULL),
    ] {
        let args = [
            AbiValue::from_i64(i32::MAX.into()),
            AbiValue::from_i64(1),
            operand,
        ];
        let (target, ii, regs) = run(
            &[add, next, add],
            &[IrType::I32; 3],
            IrTerm::RetVal { reg: 0 },
            &args,
        );
        assert_eq!((target, ii), (None, 1));
        assert_eq!(regs[0].as_i64(), Some(1_i64 << 31));
    }
}

#[test]
fn forward_branch_preserves_comparison_result() {
    let term = IrTerm::BrCond {
        cond: 2,
        true_target: 1,
        false_target: 2,
    };
    let args = [-1, 1].map(AbiValue::from_i64);
    let (target, _, regs) = run(
        &[IrInsn::Lt { dst: 2, a: 0, b: 1 }],
        &[IrType::I64, IrType::U64],
        term,
        &args,
    );
    assert_eq!(target, Some(2));
    assert_eq!(regs[2].as_bool(), Some(false));
}

#[test]
fn binary_writes_transfer_and_empty_blocks_keep_their_target() {
    let insns = [
        IrInsn::ConstI64 { dst: 0, val: -7 },
        IrInsn::Copy { dst: 1, src: 0 },
        IrInsn::Sub { dst: 0, a: 0, b: 1 },
        IrInsn::Eq { dst: 2, a: 0, b: 1 },
    ];
    let blocks = [1, 2, 3, 4, 0].map(|target| IrBlock {
        insns_start: if target == 0 { 4 } else { target - 1 },
        insns_len: u32::from(target != 0),
        terminator: IrTerm::Br { target },
    });
    let tails = crate::fusion::plan_tails_slice(&blocks, &insns, &[], true);
    let program = Program::prepare(&blocks, &insns, &[], &tails).expect("scalar blocks");
    // The two binary ops consume their jumps. The empty block keeps its own.
    assert_eq!(program.code.len(), 7);
    let mut frame = InterpFrame::from_values(&[], 3, AbiOpaqueSpan::EMPTY);
    frame.sync_native_regs();
    let mut ii = 0;
    for block in 0..5 {
        assert_eq!(program.advance(block, &mut frame, &mut ii), Some((block + 1) % 5));
    }
    assert_eq!(frame.regs()[0].as_i64(), Some(0));
    assert_eq!(frame.regs()[1].as_i64(), Some(-7));
    assert_eq!(frame.regs()[2].as_bool(), Some(false));
}

#[test]
fn failed_last_write_falls_back_before_the_jump() {
    let body = [IrInsn::Add { dst: 0, a: 0, b: 1 }, IrInsn::Div { dst: 0, a: 0, b: 2 }];
    let term = IrTerm::Br { target: 1 };
    for divisor in [AbiValue::from_i64(0), AbiValue::from_f64(1.0)] {
        let args = [AbiValue::from_i64(7), AbiValue::from_i64(2), divisor];
        let (target, ii, regs) = run(&body, &[], term, &args);
        assert_eq!((target, ii), (None, 1));
        assert_eq!(regs[0].as_i64(), Some(9));
    }
    let (target, ii, _) = run(
        &body,
        &[],
        IrTerm::Br { target: u32::MAX },
        &[7, 2, 3].map(AbiValue::from_i64),
    );
    assert_eq!((target, ii), (None, 2));
}

#[test]
fn large_registers_and_targets_never_alias_low_indices() {
    let wide = u32::from(u16::MAX) + 1;
    let body = [
        IrInsn::ConstI64 { dst: 0, val: i64::MAX },
        IrInsn::Add { dst: 0, a: wide, b: 0 },
    ];
    let (target, ii, regs) = run(&body, &[], IrTerm::Br { target: 1 }, &[]);
    assert_eq!((target, ii), (None, 1));
    assert_eq!(regs[0].as_i64(), Some(i64::MAX));

    let cmp = [IrInsn::Lt { dst: 2, a: 0, b: 1 }];
    let blocks = [IrBlock {
        insns_start: 0,
        insns_len: 1,
        terminator: IrTerm::BrCond {
            cond: 2,
            true_target: wide,
            false_target: 0,
        },
    }];
    let tails = crate::fusion::plan_tails_slice(&blocks, &cmp, &[], true);
    assert!(Program::prepare(&blocks, &cmp, &[], &tails).is_none());
}
