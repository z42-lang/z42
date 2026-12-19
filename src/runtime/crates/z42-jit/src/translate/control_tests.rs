use super::find_unit_step_safepoint_reg;
use crate::translate::analysis::DominatingIntConsts;
use z42_rs::engine::ir::{IrBlock, IrInsn, IrTerm, IrType};

fn dom_for(blocks: &[IrBlock], insns: &[IrInsn], rt: &[IrType], max_reg: usize) -> DominatingIntConsts {
    DominatingIntConsts::compute(rt, max_reg, 1, 0, blocks, insns, &[])
}

#[test]
fn matches_unit_step_add_sub_and_hoisted_call() {
    let rt = [IrType::I64, IrType::I64, IrType::I64, IrType::I64, IrType::Bool];
    let insns = [
        // block 0: r1 = 1
        IrInsn::ConstI64 { dst: 1, val: 1 },
        // block 1: hoisted call + r2 = r2 + r1
        IrInsn::Call { dst: 3, site: 0 },
        IrInsn::Add { dst: 2, a: 2, b: 1 },
        IrInsn::Lt { dst: 4, a: 2, b: 0 },
    ];
    let blocks = [
        IrBlock { insns_start: 0, insns_len: 1, terminator: IrTerm::Br { target: 1 } },
        IrBlock { insns_start: 1, insns_len: 3, terminator: IrTerm::BrCond { cond: 4, true_target: 1, false_target: 2 } },
        IrBlock { insns_start: 4, insns_len: 0, terminator: IrTerm::RetVal { reg: 2 } },
    ];
    let dom = dom_for(&blocks, &insns, &rt, 4);
    assert_eq!(
        find_unit_step_safepoint_reg(&insns[1..4], 1, &rt, &dom, true, |bi, li| bi == 1 && li == 0),
        Some(2),
        "hoisted call loop with dominating +1 step must match"
    );
    assert_eq!(
        find_unit_step_safepoint_reg(&insns[1..4], 1, &rt, &dom, true, |_, _| false),
        None,
        "unhoisted call inside loop must be rejected"
    );

    let sub_insns = [
        IrInsn::ConstI32 { dst: 1, val: 1 },
        IrInsn::Sub { dst: 2, a: 2, b: 1 },
    ];
    let rt_i32 = [IrType::I32, IrType::I32, IrType::I32];
    let sub_blocks = [
        IrBlock { insns_start: 0, insns_len: 2, terminator: IrTerm::BrCond { cond: 0, true_target: 0, false_target: 1 } },
    ];
    let sub_dom = dom_for(&sub_blocks, &sub_insns, &rt_i32, 2);
    assert_eq!(
        find_unit_step_safepoint_reg(&sub_insns, 0, &rt_i32, &sub_dom, true, |_, _| false),
        Some(2),
        "in-block -1 step via Sub must match"
    );
}

#[test]
fn rejects_exceptions_div_multi_write_and_non_unit_step() {
    let rt = [IrType::I64, IrType::I64, IrType::I64];
    let insns_non_unit = [
        IrInsn::ConstI64 { dst: 1, val: 2 },
        IrInsn::Add { dst: 2, a: 2, b: 1 },
    ];
    let blocks = [
        IrBlock { insns_start: 0, insns_len: 2, terminator: IrTerm::BrCond { cond: 0, true_target: 0, false_target: 1 } },
    ];
    let dom = dom_for(&blocks, &insns_non_unit, &rt, 2);
    assert_eq!(find_unit_step_safepoint_reg(&insns_non_unit, 0, &rt, &dom, true, |_, _| false), None);

    let insns_unit = [
        IrInsn::ConstI64 { dst: 1, val: 1 },
        IrInsn::Add { dst: 2, a: 2, b: 1 },
    ];
    let dom_u = dom_for(&blocks, &insns_unit, &rt, 2);
    assert_eq!(find_unit_step_safepoint_reg(&insns_unit, 0, &rt, &dom_u, false, |_, _| false), None);

    let insns_div = [
        IrInsn::ConstI64 { dst: 1, val: 1 },
        IrInsn::Add { dst: 2, a: 2, b: 1 },
        IrInsn::Div { dst: 0, a: 2, b: 1 },
    ];
    assert_eq!(find_unit_step_safepoint_reg(&insns_div, 0, &rt, &dom_u, true, |_, _| false), None);

    let insns_multi = [
        IrInsn::ConstI64 { dst: 1, val: 1 },
        IrInsn::Add { dst: 2, a: 2, b: 1 },
        IrInsn::Add { dst: 2, a: 2, b: 1 },
    ];
    assert_eq!(find_unit_step_safepoint_reg(&insns_multi, 0, &rt, &dom_u, true, |_, _| false), None);
}
