use super::*;
use crate::fusion::plan_tails_slice;
use z42_abi::types::AbiOpaqueSpan;

fn lower(insns: &[IrInsn], types: &[IrType]) -> Option<Box<Program>> {
    let blocks = [IrBlock {
        insns_start: 0,
        insns_len: insns.len() as u32,
        terminator: IrTerm::Br { target: 0 },
    }];
    let tails = plan_tails_slice(&blocks, insns, types, true);
    Program::lower(&blocks, insns, types, &tails)
}

#[test]
fn guard_miss_preserves_prefix_and_exact_resume_position() {
    let code = lower(
        &[
            IrInsn::Add { dst: 0, a: 0, b: 1 },
            IrInsn::Rem { dst: 0, a: 0, b: 2 },
        ],
        &[],
    )
    .unwrap();
    for divisor in [
        AbiValue::from_i64(0),
        AbiValue::from_f64(3.0),
        AbiValue::NULL,
    ] {
        let args = [AbiValue::from_i64(i64::MAX), AbiValue::from_i64(1), divisor];
        let mut frame = InterpFrame::from_values(&args, 3, AbiOpaqueSpan::EMPTY);
        frame.sync_native_regs();
        let mut resume = 0;
        assert_eq!(code.run_block(0, &mut frame, &mut resume), None);
        assert_eq!(resume, 1);
        assert_eq!(frame.regs()[0].payload as i64, i64::MIN);
    }
}

#[test]
fn signed_and_unsigned_division_match_scalar_helpers() {
    let insns = [
        IrInsn::Div { dst: 2, a: 0, b: 1 },
        IrInsn::Rem { dst: 3, a: 0, b: 1 },
    ];
    for ty in [IrType::I64, IrType::U64] {
        let code = lower(&insns, &[ty]).unwrap();
        for (x, y) in [(i64::MIN, -1), (-7, 3), (i64::MAX, -2)] {
            let args = [AbiValue::from_i64(x), AbiValue::from_i64(y)];
            let mut frame = InterpFrame::from_values(&args, 4, AbiOpaqueSpan::EMPTY);
            frame.sync_native_regs();
            assert_eq!(code.run_block(0, &mut frame, &mut 0), Some(0));
            let unsigned = ty == IrType::U64;
            assert_eq!(
                frame.regs()[2].payload,
                z42_abi::scalar::div_numeric(args[0], args[1], unsigned)
                    .unwrap()
                    .payload
            );
            assert_eq!(
                frame.regs()[3].payload,
                z42_abi::scalar::rem_numeric(args[0], args[1], unsigned)
                    .unwrap()
                    .payload
            );
        }
    }
}

#[test]
fn comparison_writes_boolean_and_selects_unsigned_target() {
    let insns = [IrInsn::Lt { dst: 2, a: 0, b: 1 }];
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
            insns_len: 0,
            terminator: IrTerm::Br { target: 0 },
        },
        IrBlock {
            insns_start: 1,
            insns_len: 0,
            terminator: IrTerm::RetVoid,
        },
    ];
    let types = [IrType::I64, IrType::U64];
    let tails = plan_tails_slice(&blocks, &insns, &types, true);
    let code = Program::lower(&blocks, &insns, &types, &tails).unwrap();
    let mut frame = InterpFrame::from_values(
        &[AbiValue::from_i64(-1), AbiValue::from_i64(1)],
        3,
        AbiOpaqueSpan::EMPTY,
    );
    frame.sync_native_regs();
    assert_eq!(code.run_block(0, &mut frame, &mut 0), Some(2));
    assert_eq!(frame.regs()[2].tag, AbiValue::from_bool(false).tag);
    assert_eq!(frame.regs()[2].payload, 0);
    assert_eq!(code.run_block(2, &mut frame, &mut 0), None);
    frame.set(0, AbiValue::from_i64(0));
    assert_eq!(code.run_block(0, &mut frame, &mut 0), Some(1));
    assert_eq!(frame.regs()[2].payload, 1);
}

#[test]
fn unsupported_instruction_rejects_whole_block() {
    assert!(lower(
        &[
            IrInsn::Mul { dst: 0, a: 0, b: 1 },
            IrInsn::ConstNull { dst: 1 }
        ],
        &[]
    )
    .is_none());
}

#[test]
fn constants_and_wrapping_arithmetic_work_with_aliased_destinations() {
    let code = lower(
        &[
            IrInsn::ConstI32 { dst: 0, val: -2 },
            IrInsn::ConstI64 {
                dst: 1,
                val: i64::MAX,
            },
            IrInsn::Mul { dst: 0, a: 0, b: 1 },
            IrInsn::Sub { dst: 1, a: 0, b: 1 },
        ],
        &[],
    )
    .unwrap();
    let mut frame = InterpFrame::from_values(&[], 2, AbiOpaqueSpan::EMPTY);
    frame.sync_native_regs();
    assert_eq!(code.run_block(0, &mut frame, &mut 0), Some(0));
    assert_eq!(frame.regs()[0].payload, 2);
    assert_eq!(frame.regs()[1].payload as i64, 2 - i64::MAX);
}
