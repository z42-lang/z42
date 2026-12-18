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
