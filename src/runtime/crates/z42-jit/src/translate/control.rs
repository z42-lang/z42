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
