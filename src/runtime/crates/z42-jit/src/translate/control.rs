//! Control-flow leaf emitters: exception-table scan + entry stack/safepoint checks.

use super::*;
use z42_rs::engine::layout::VmLayout;
use z42_rs::engine::ir::IrException;

/// Find every exception-table entry whose try region covers `block_idx`, in source order.
pub(super) fn find_handler_entries(exceptions: &[IrException], block_idx: usize) -> Vec<usize> {
    let mut out = Vec::new();
    for (i, entry) in exceptions.iter().enumerate() {
        let start = entry.try_start_block as usize;
        let end = entry.try_end_block as usize;
        if block_idx >= start && block_idx < end {
            out.push(i);
        }
    }
    out
}

/// Compare the stack pointer with `VmContext`'s `stack_limit`; on overflow call `hr_overflow`
/// and return `1`.
pub(super) fn emit_stack_check(
    builder: &mut FunctionBuilder,
    ptr: cranelift_codegen::ir::Type,
    layout: &VmLayout,
    ctx_val: cranelift_codegen::ir::Value,
    frame_val: cranelift_codegen::ir::Value,
    hr_overflow: cranelift_codegen::ir::FuncRef,
) {
    let flags = MemFlagsData::trusted();
    let sp = builder.ins().get_stack_pointer(ptr);
    let limit = builder
        .ins()
        .load(ptr, flags, ctx_val, layout.vm_stack_limit_offset);
    let over = builder.ins().icmp(IntCC::UnsignedLessThan, sp, limit);
    let ok_blk = builder.create_block();
    let over_blk = builder.create_block();
    builder.set_cold_block(over_blk);
    builder.ins().brif(over, over_blk, &[], ok_blk, &[]);
    builder.switch_to_block(over_blk);
    builder.ins().call(hr_overflow, &[frame_val, ctx_val]);
    let one = builder.ins().iconst(types::I8, 1);
    builder.ins().return_(&[one]);
    builder.switch_to_block(ok_blk);
}

/// Inline the mutator's countdown and call the VM slow path when it expires.
pub(super) fn emit_safepoint_check(
    builder: &mut FunctionBuilder,
    layout: &VmLayout,
    ctx_val: cranelift_codegen::ir::Value,
    frame_val: cranelift_codegen::ir::Value,
    hr_slow: cranelift_codegen::ir::FuncRef,
) {
    let fast_blk = builder.create_block();
    emit_safepoint_check_to(builder, layout, ctx_val, frame_val, hr_slow, fast_blk);
    builder.switch_to_block(fast_blk);
}

/// Inline the mutator's countdown and jump directly to `target_blk` on the fast path,
/// placing the slow-path helper call in an out-of-line cold block.
pub(super) fn emit_safepoint_check_to(
    builder: &mut FunctionBuilder,
    layout: &VmLayout,
    ctx_val: cranelift_codegen::ir::Value,
    frame_val: cranelift_codegen::ir::Value,
    hr_slow: cranelift_codegen::ir::FuncRef,
    target_blk: cranelift_codegen::ir::Block,
) {
    let flags = MemFlagsData::trusted();
    let skip_off = layout.vm_safepoint_skip_offset;
    let prev = builder.ins().load(types::I32, flags, ctx_val, skip_off);
    let newv = builder.ins().iadd_imm_s(prev, -1);
    builder.ins().store(flags, newv, ctx_val, skip_off);
    let cond = builder.ins().icmp_imm_s(IntCC::UnsignedGreaterThan, prev, 1);
    let slow_blk = builder.create_block();
    builder.set_cold_block(slow_blk);
    builder.ins().brif(cond, target_blk, &[], slow_blk, &[]);
    builder.switch_to_block(slow_blk);
    builder.ins().call(hr_slow, &[frame_val, ctx_val]);
    builder.ins().jump(target_blk, &[]);
}

/// Batched back-edge safepoint poll for pure single-block BCE loops (no calls/allocs/throws).
/// Checks `[ctx + safepoint_skip]` once every 64 iterations and decrements by 64 so the
/// effective polling cadence matches `Z42_SAFEPOINT_THROTTLE` while eliminating the
/// per-iteration store-to-load forwarding loop-carried dependency on `safepoint_skip`.
pub(super) fn emit_bce_safepoint_check_to(
    builder: &mut FunctionBuilder,
    layout: &VmLayout,
    ctx_val: cranelift_codegen::ir::Value,
    frame_val: cranelift_codegen::ir::Value,
    hr_slow: cranelift_codegen::ir::FuncRef,
    target_blk: cranelift_codegen::ir::Block,
    idx_val: cranelift_codegen::ir::Value,
) {
    let low = builder.ins().band_imm_u(idx_val, 63);
    let hit = builder.ins().icmp_imm_u(IntCC::Equal, low, 0);
    let poll_blk = builder.create_block();
    builder.set_cold_block(poll_blk);
    builder.ins().brif(hit, poll_blk, &[], target_blk, &[]);

    builder.switch_to_block(poll_blk);
    let flags = MemFlagsData::trusted();
    let skip_off = layout.vm_safepoint_skip_offset;
    let prev = builder.ins().load(types::I32, flags, ctx_val, skip_off);
    let newv = builder.ins().iadd_imm_s(prev, -64);
    builder.ins().store(flags, newv, ctx_val, skip_off);
    let cond = builder.ins().icmp_imm_s(IntCC::UnsignedGreaterThan, prev, 64);
    let slow_blk = builder.create_block();
    builder.set_cold_block(slow_blk);
    builder.ins().brif(cond, target_blk, &[], slow_blk, &[]);
    builder.switch_to_block(slow_blk);
    builder.ins().call(hr_slow, &[frame_val, ctx_val]);
    builder.ins().jump(target_blk, &[]);
}

/// Detect a unit-step (`±1`) integer counter register inside a pure single-block self-loop
/// (zero calls/allocs/throws on the fast path, allowing hoisted `index_get`/`append` sites)
/// so its back-edge can reuse [`emit_bce_safepoint_check_to`].
pub(super) fn find_unit_step_safepoint_reg(
    slice: &[z42_rs::engine::ir::IrInsn],
    block_idx: usize,
    reg_types: &[z42_rs::engine::ir::IrType],
    dom_int_consts: &super::analysis::DominatingIntConsts,
    exceptions_empty: bool,
    is_hoisted_call: impl Fn(usize, usize) -> bool,
) -> Option<u32> {
    use z42_rs::engine::ir::{IrInsn as I, IrType};
    if !exceptions_empty || slice.is_empty() {
        return None;
    }
    let mut local_unit_consts: Vec<(u32, i64)> = Vec::new();
    let mut candidates: Vec<u32> = Vec::new();
    let mut writes: Vec<(u32, u32)> = Vec::new();
    let bump_write = |writes: &mut Vec<(u32, u32)>, r: u32| {
        if let Some((_, c)) = writes.iter_mut().find(|(reg, _)| *reg == r) {
            *c = c.saturating_add(1);
        } else {
            writes.push((r, 1));
        }
    };
    let lookup_unit = |local: &[(u32, i64)], r: u32, li: usize| -> bool {
        if let Some(&(_, v)) = local.iter().find(|(reg, _)| *reg == r) {
            return v == 1 || v == -1;
        }
        matches!(dom_int_consts.lookup(r, block_idx, li), Some(1 | -1))
    };

    for (li, ins) in slice.iter().enumerate() {
        let allowed = match *ins {
            I::ConstI32 { .. }
            | I::ConstI64 { .. }
            | I::ConstF64 { .. }
            | I::ConstBool { .. }
            | I::ConstChar { .. }
            | I::ConstNull { .. }
            | I::Copy { .. }
            | I::Add { .. }
            | I::Sub { .. }
            | I::Mul { .. }
            | I::BitAnd { .. }
            | I::BitOr { .. }
            | I::BitXor { .. }
            | I::BitNot { .. }
            | I::Shl { .. }
            | I::Shr { .. }
            | I::Neg { .. }
            | I::Not { .. }
            | I::Eq { .. }
            | I::Ne { .. }
            | I::Lt { .. }
            | I::Le { .. }
            | I::Gt { .. }
            | I::Ge { .. }
            | I::Convert { .. }
            | I::ArrayLen { .. }
            | I::ArrayGet { .. }
            | I::ArraySet { .. }
            | I::FieldGet { .. }
            | I::FieldSet { .. }
            | I::StaticGet { .. } => true,
            I::Call { .. } => is_hoisted_call(block_idx, li),
            _ => false,
        };
        if !allowed {
            return None;
        }
        if let Some(dst) = ins.written_reg() {
            bump_write(&mut writes, dst);
            local_unit_consts.retain(|(reg, _)| *reg != dst);
            match *ins {
                I::ConstI32 { val, .. } if val == 1 || val == -1 => {
                    local_unit_consts.push((dst, val as i64));
                }
                I::ConstI64 { val, .. } if val == 1 || val == -1 => {
                    local_unit_consts.push((dst, val));
                }
                I::Add { a, b, .. } => {
                    let is_i32_or_i64 = matches!(
                        reg_types.get(dst as usize).copied(),
                        Some(IrType::I32 | IrType::I64)
                    );
                    if is_i32_or_i64
                        && ((a == dst && lookup_unit(&local_unit_consts, b, li))
                            || (b == dst && lookup_unit(&local_unit_consts, a, li)))
                    {
                        candidates.push(dst);
                    }
                }
                I::Sub { a, b, .. } => {
                    let is_i32_or_i64 = matches!(
                        reg_types.get(dst as usize).copied(),
                        Some(IrType::I32 | IrType::I64)
                    );
                    if is_i32_or_i64 && a == dst && lookup_unit(&local_unit_consts, b, li) {
                        candidates.push(dst);
                    }
                }
                _ => {}
            }
        }
    }

    candidates
        .into_iter()
        .find(|&r| writes.iter().any(|&(reg, c)| reg == r && c == 1))
}

#[cfg(test)]
mod tests {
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
}
