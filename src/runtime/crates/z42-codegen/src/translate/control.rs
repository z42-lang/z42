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

pub(super) fn is_legacy_suspend_follower(
    next: Option<&IrInsn>,
    aux_sites: &[IrAuxSite],
) -> bool {
    if let Some(IrInsn::Builtin { site, .. }) = next {
        if let IrAuxSite::Builtin { name, .. } = aux_sites[*site as usize] {
            let s = unsafe { name.as_str() };
            return s == "__async_suspend" || s == "__sync_await";
        }
    }
    false
}

pub(super) fn is_resume_site(
    instr: &IrInsn,
    next: Option<&IrInsn>,
    aux_sites: &[IrAuxSite],
) -> bool {
    match *instr {
        IrInsn::Builtin { site, .. } => {
            if let IrAuxSite::Builtin { name, .. } = aux_sites[site as usize] {
                let s = unsafe { name.as_str() };
                if s == "__async_suspend" || s == "__await_task" {
                    return true;
                }
                if s == "__sync_await"
                    || super::native_mem::is_inline_native_mem_builtin(s)
                    || super::num_intrinsics::is_inline_num_builtin(s)
                {
                    return false;
                }
            }
            !is_legacy_suspend_follower(next, aux_sites)
        }
        IrInsn::Call { .. } | IrInsn::VCall { .. } | IrInsn::CallIndirect { .. } => {
            !is_legacy_suspend_follower(next, aux_sites)
        }
        _ => false,
    }
}

/// Collect ordered `(block, instr)` async resume sites: suspend-site return points first,
/// followed by unique catch-handler block entries `(catch_block, 0)`. Returns `(sites, suspend_count)`.
pub(super) fn collect_resume_sites(
    blocks: &[z42_rs::engine::ir::IrBlock],
    insns: &[z42_rs::engine::ir::IrInsn],
    aux_sites: &[z42_rs::engine::ir::IrAuxSite],
    exceptions: &[IrException],
) -> (Vec<(u32, u32)>, usize) {
    let mut resume_sites: Vec<(u32, u32)> = Vec::new();
    for (bi, block) in blocks.iter().enumerate() {
        let start = block.insns_start as usize;
        let end = start.saturating_add(block.insns_len as usize).min(insns.len());
        let slice = &insns[start..end];
        for (local_i, instr) in slice.iter().enumerate() {
            if is_resume_site(instr, slice.get(local_i + 1), aux_sites) {
                resume_sites.push((bi as u32, (local_i + 1) as u32));
            }
        }
    }
    let suspend_site_count = resume_sites.len();
    for ex in exceptions {
        if ex.catch_block != u32::MAX
            && (ex.catch_block as usize) < blocks.len()
            && !resume_sites.contains(&(ex.catch_block, 0))
        {
            resume_sites.push((ex.catch_block, 0));
        }
    }
    (resume_sites, suspend_site_count)
}

/// Emit the `EntryMode::AsyncResume` jump/switch table from `site_val` to either a post-suspend
/// block (`resume_after_blocks`) or a catch-handler block (`cl_blocks[catch_block]`).
pub(super) fn emit_async_resume_dispatch(
    builder: &mut FunctionBuilder,
    site_val: cranelift_codegen::ir::Value,
    resume_sites: &[(u32, u32)],
    resume_after_blocks: &[cranelift_codegen::ir::Block],
    cl_blocks: &[cranelift_codegen::ir::Block],
) {
    let target_of = |idx: usize| -> cranelift_codegen::ir::Block {
        if idx < resume_after_blocks.len() {
            resume_after_blocks[idx]
        } else {
            cl_blocks[resume_sites[idx].0 as usize]
        }
    };
    if resume_sites.len() == 1 {
        builder.ins().jump(target_of(0), &[]);
    } else {
        let default_blk = builder.create_block();
        let mut switch = cranelift_frontend::Switch::new();
        for idx in 0..resume_sites.len() {
            switch.set_entry(idx as u128, target_of(idx));
        }
        switch.emit(builder, site_val, default_blk);
        builder.switch_to_block(default_blk);
        let four = builder.ins().iconst(types::I8, 4);
        builder.ins().return_(&[four]);
    }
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
    pc: u32,
) {
    let fast_blk = builder.create_block();
    emit_safepoint_check_to(builder, layout, ctx_val, frame_val, hr_slow, fast_blk, pc);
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
    pc: u32,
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
    let pc_val = builder.ins().iconst(types::I32, pc as i64);
    builder.ins().call(hr_slow, &[frame_val, ctx_val, pc_val]);
    builder.ins().jump(target_blk, &[]);
}

/// Batched back-edge safepoint poll for pure single-block BCE loops (no calls/allocs/throws).
/// Checks `[ctx + safepoint_skip]` once every 64 iterations and decrements by 64 so the
/// effective polling cadence matches `Z42_SAFEPOINT_THROTTLE` while eliminating the
/// per-iteration store-to-load forwarding loop-carried dependency on `safepoint_skip`.
#[allow(clippy::too_many_arguments)]
pub(super) fn emit_bce_safepoint_check_to(
    builder: &mut FunctionBuilder,
    layout: &VmLayout,
    ctx_val: cranelift_codegen::ir::Value,
    frame_val: cranelift_codegen::ir::Value,
    hr_slow: cranelift_codegen::ir::FuncRef,
    target_blk: cranelift_codegen::ir::Block,
    idx_val: cranelift_codegen::ir::Value,
    pc: u32,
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
    let pc_val = builder.ins().iconst(types::I32, pc as i64);
    builder.ins().call(hr_slow, &[frame_val, ctx_val, pc_val]);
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
#[path = "control_tests.rs"]
mod tests;
