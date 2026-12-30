//! Pure-loop preheader hoisting for `GuardedIndexGet` and `GuardedAppend` ICs.

use super::hoist::{collect_mutated_regs_in_blocks, HoistedAppend, HoistedIndexGet, ScopedHoists};
use super::reg_access::TAG_OBJECT;
use super::*;
use cranelift_codegen::ir::Value;
use cranelift_frontend::Variable;
use z42_rs::engine::ir::{IrBlock, IrException, IrInsn, IrType};
use z42_rs::engine::layout::VmLayout;

fn is_pure_index_loop_insn(ins: &IrInsn) -> bool {
    use IrInsn as I;
    matches!(
        ins,
        I::ConstI32 { .. }
            | I::ConstI64 { .. }
            | I::ConstF64 { .. }
            | I::ConstBool { .. }
            | I::ConstChar { .. }
            | I::ConstNull { .. }
            | I::ConstStr { .. }
            | I::Copy { .. }
            | I::Neg { .. }
            | I::Not { .. }
            | I::BitNot { .. }
            | I::Convert { .. }
            | I::Add { .. }
            | I::Sub { .. }
            | I::Mul { .. }
            | I::Div { .. }
            | I::Rem { .. }
            | I::And { .. }
            | I::Or { .. }
            | I::BitAnd { .. }
            | I::BitOr { .. }
            | I::BitXor { .. }
            | I::Shl { .. }
            | I::Shr { .. }
            | I::Eq { .. }
            | I::Ne { .. }
            | I::Lt { .. }
            | I::Le { .. }
            | I::Gt { .. }
            | I::Ge { .. }
            | I::ArrayGet { .. }
            | I::ArrayLen { .. }
            | I::ArraySet { .. }
            | I::FieldGet { .. }
            | I::StaticGet { .. }
    )
}

/// If `loop_mask` describes a pure single-call loop whose sole `Call` is a loop-invariant
/// `GuardedIndexGet` candidate, hoist its IC/receiver/array/count guards into the current
/// preheader block and record the hoisted values in `scoped.index_gets`.
#[allow(clippy::too_many_arguments)]
pub(super) fn emit_pure_loop_index_get_hoist(
    builder: &mut FunctionBuilder,
    cache: &mut super::RegCache,
    rt: &[IrType],
    max_reg: u32,
    blocks: &[IrBlock],
    loop_mask: &[bool],
    insns: &[IrInsn],
    call_sites: &[z42_rs::engine::ir::IrCallSite],
    reg_reads: &[bool],
    reg_defs: &[u32],
    reg_uses: &[u32],
    exceptions: &[IrException],
    layout: &VmLayout,
    ptr: cranelift_codegen::ir::Type,
    regs_base: Value,
    append_ics: &mut Vec<Box<crate::ic::JitAppendIc>>,
    scoped: &mut ScopedHoists,
) {
    if !super::field_ic::FIELD_IC_SUPPORTED || !exceptions.is_empty() {
        return;
    }

    let mut single_call: Option<(usize, usize, u32, u32)> = None;
    for (bi, b) in blocks.iter().enumerate() {
        if !loop_mask.get(bi).copied().unwrap_or(false) {
            continue;
        }
        let start = b.insns_start as usize;
        let end = start.saturating_add(b.insns_len as usize).min(insns.len());
        for (li, ins) in insns[start..end].iter().enumerate() {
            if let IrInsn::Call { dst, site } = *ins {
                if single_call.is_some() {
                    return;
                }
                single_call = Some((bi, li, dst, site));
            } else if !is_pure_index_loop_insn(ins) {
                return;
            }
        }
    }

    let Some((call_bi, call_li, dst, site)) = single_call else {
        return;
    };
    if scoped.index_gets.contains_key(&(call_bi, call_li)) {
        return;
    }

    let cs = call_sites[site as usize];
    let args_slice = unsafe { cs.args.as_slice() };
    if args_slice.len() != 2
        || cs.mta.len != 0
        || !cs.direct_reader.entry.is_null()
        || cs.str_intrinsic != z42_rs::engine::ir::IrStrIntrinsic::None
    {
        return;
    }
    let [recv, idx] = [args_slice[0], args_slice[1]];
    if recv > max_reg || idx > max_reg || dst > max_reg {
        return;
    }
    let written = collect_mutated_regs_in_blocks(blocks, insns, exceptions, loop_mask);
    if written.contains(&recv) {
        return;
    }
    let recv_ok = rt
        .get(recv as usize)
        .copied()
        .is_none_or(|t| matches!(t, IrType::Unknown | IrType::Ref));
    let idx_ok = rt
        .get(idx as usize)
        .copied()
        .is_none_or(|t| t == IrType::Unknown || t.is_integer());
    if !recv_ok || !idx_ok {
        return;
    }

    // Match the exact `Call + Convert` fusion rule in `translate/mod.rs` to determine expected mode.
    let blk = &blocks[call_bi];
    let b_start = blk.insns_start as usize;
    let b_end = b_start
        .saturating_add(blk.insns_len as usize)
        .min(insns.len());
    let next_insn = insns[b_start..b_end].get(call_li + 1).copied();
    let expected: Option<(u8, u8)> = if let Some(IrInsn::Convert {
        dst: cv_dst,
        src,
        to_tag,
    }) = next_insn
    {
        if src == dst
            && cv_dst <= max_reg
            && rt.get(dst as usize).copied() == Some(IrType::Unknown)
            && reg_defs.get(dst as usize).copied() == Some(1)
            && reg_uses.get(dst as usize).copied() == Some(1)
        {
            use z42_abi::types::type_tag;
            match to_tag {
                type_tag::I32 => Some((layout.arr_mode_i32, 2)),
                type_tag::I64 => Some((layout.arr_mode_i64, 3)),
                type_tag::F32 | type_tag::F64 => Some((layout.arr_mode_f64, 3)),
                type_tag::CHAR => Some((layout.arr_mode_chars, 2)),
                _ => None,
            }
        } else {
            None
        }
    } else {
        let dst_ty = rt.get(dst as usize).copied();
        let dst_read = reg_reads.get(dst as usize).copied().unwrap_or(false);
        if dst_ty == Some(IrType::Void) || !dst_read {
            return;
        }
        match dst_ty {
            Some(IrType::I32) => Some((layout.arr_mode_i32, 2)),
            Some(IrType::I64) => Some((layout.arr_mode_i64, 3)),
            Some(IrType::F64) => Some((layout.arr_mode_f64, 3)),
            Some(IrType::Char) => Some((layout.arr_mode_chars, 2)),
            _ => None,
        }
    };
    let Some((expected_mode, elem_shift)) = expected else {
        return;
    };

    cache.flush(builder, regs_base);

    let ic_box = Box::new(crate::ic::JitAppendIc::new(crate::ic::CALL_IC_INDEX_GET));
    let ic_ptr: *const crate::ic::JitAppendIc = &*ic_box;
    append_ics.push(ic_box);

    let flags = MemFlagsData::trusted();
    let fail = builder.create_block();
    let merge = builder.create_block();
    builder.append_block_param(merge, ptr);
    builder.append_block_param(merge, types::I64);
    builder.append_block_param(merge, ptr);
    builder.append_block_param(merge, ptr);

    let br_ok = |b: &mut FunctionBuilder, cond: Value| {
        let next = b.create_block();
        b.ins().brif(cond, next, &[], fail, &[]);
        b.switch_to_block(next);
    };

    let ic_addr = builder.ins().iconst(ptr, ic_ptr as i64);
    let mono = builder.ins().atomic_load(types::I64, flags, ic_addr);
    let warm = builder
        .ins()
        .icmp_imm_s(IntCC::NotEqual, mono, z42_rs::engine::append::MONO_EMPTY as i64);
    br_ok(builder, warm);
    let tag_word = builder.ins().load(
        types::I64,
        flags,
        ic_addr,
        crate::ic::JitAppendIc::TAG_GUARD_OFFSET,
    );
    let no_tag = builder.ins().icmp_imm_u(IntCC::Equal, tag_word, 0);
    br_ok(builder, no_tag);

    let recv_addr = reg_addr(builder, regs_base, recv);
    let recv_tag = load_tag(builder, recv_addr);
    let is_obj = builder
        .ins()
        .icmp_imm_s(IntCC::Equal, recv_tag, TAG_OBJECT as i64);
    br_ok(builder, is_obj);

    let recv_bits = load_payload_i64(builder, recv_addr);
    let hdr = super::object_layout::mask_object_header(builder, layout, recv_bits);
    let tid = super::object_layout::load_object_type_id_u64(builder, layout, hdr);
    let cached_tid = builder.ins().ushr_imm_u(mono, 32);
    let tid_ok = builder.ins().icmp(IntCC::Equal, cached_tid, tid);
    br_ok(builder, tid_ok);

    let ready_ptr = builder.ins().load(
        ptr,
        flags,
        ic_addr,
        crate::ic::JitAppendIc::READY_PTR_OFFSET,
    );
    let epoch_ptr = builder.ins().load(
        ptr,
        flags,
        ic_addr,
        crate::ic::JitAppendIc::EPOCH_PTR_OFFSET,
    );
    let ready = builder.ins().atomic_load(types::I32, flags, ready_ptr);
    let epoch = builder.ins().atomic_load(types::I32, flags, epoch_ptr);
    let settled = builder.ins().icmp(IntCC::Equal, ready, epoch);
    br_ok(builder, settled);

    let fields = builder
        .ins()
        .iadd_imm_s(hdr, layout.obj_fields_offset as i64);
    let count_shift = builder.ins().ushr_imm_u(mono, 16);
    let count_off = builder.ins().band_imm_u(count_shift, 0xFFFF);
    let arr_off = builder.ins().band_imm_u(mono, 0xFFFF);

    let count_addr = builder.ins().iadd(fields, count_off);
    let count32 = builder.ins().load(types::I32, flags, count_addr, 0);
    let count_s64 = builder.ins().sextend(types::I64, count32);
    let zero64 = builder.ins().iconst(types::I64, 0);
    let count_neg = builder.ins().icmp_imm_s(IntCC::SignedLessThan, count_s64, 0);
    let nonneg_count = builder.ins().select(count_neg, zero64, count_s64);

    let arr_field_addr = builder.ins().iadd(fields, arr_off);
    let arr_raw = builder.ins().atomic_load(types::I64, flags, arr_field_addr);
    let arr_rk = builder
        .ins()
        .band_imm_u(arr_raw, layout.ref_word_kind_mask as i64);
    let is_arr = builder
        .ins()
        .icmp_imm_u(IntCC::Equal, arr_rk, layout.ref_word_rk_array as i64);
    br_ok(builder, is_arr);

    let arr_hdr_mask = (layout.arr_handle_addr_mask & !layout.ref_word_kind_mask) as i64;
    let arr_hdr = builder.ins().band_imm_s(arr_raw, arr_hdr_mask);
    let exp_gen_raw = builder
        .ins()
        .ushr_imm_u(arr_raw, layout.arr_handle_gen_shift as i64);
    let exp_gen = if layout.arr_handle_gen_shift == 48 {
        exp_gen_raw
    } else {
        builder.ins().band_imm_u(exp_gen_raw, 0xFFFF)
    };
    let act_gen = builder
        .ins()
        .uload16(types::I64, flags, arr_hdr, layout.arr_gen_offset);
    let gen_ok = builder.ins().icmp(IntCC::Equal, act_gen, exp_gen);
    br_ok(builder, gen_ok);

    let kind_word = builder
        .ins()
        .load(types::I64, flags, arr_hdr, layout.arr_kind_offset);
    let mode = builder
        .ins()
        .band_imm_u(kind_word, layout.arr_mode_mask_bits as i64);
    let mode_ok = builder
        .ins()
        .icmp_imm_u(IntCC::Equal, mode, expected_mode as i64);
    br_ok(builder, mode_ok);

    let arr_size = builder
        .ins()
        .uload32(flags, arr_hdr, layout.arr_size_offset);
    let cap = builder.ins().ushr_imm_u(arr_size, elem_shift as i64);
    let count_lt_cap = builder
        .ins()
        .icmp(IntCC::UnsignedLessThan, nonneg_count, cap);
    let eff_len = builder.ins().select(count_lt_cap, nonneg_count, cap);
    let data = builder
        .ins()
        .iadd_imm_s(arr_hdr, layout.arr_data_offset as i64);
    builder.ins().jump(
        merge,
        &[
            cranelift_codegen::ir::BlockArg::Value(data),
            cranelift_codegen::ir::BlockArg::Value(eff_len),
            cranelift_codegen::ir::BlockArg::Value(ready_ptr),
            cranelift_codegen::ir::BlockArg::Value(epoch_ptr),
        ],
    );

    builder.switch_to_block(fail);
    let null_ptr = builder.ins().iconst(ptr, 0);
    let zero_len = builder.ins().iconst(types::I64, 0);
    builder.ins().jump(
        merge,
        &[
            cranelift_codegen::ir::BlockArg::Value(null_ptr),
            cranelift_codegen::ir::BlockArg::Value(zero_len),
            cranelift_codegen::ir::BlockArg::Value(null_ptr),
            cranelift_codegen::ir::BlockArg::Value(null_ptr),
        ],
    );

    builder.switch_to_block(merge);
    let params = builder.block_params(merge);
    let m_data = params[0];
    let m_eff_len = params[1];
    let m_ready_ptr = params[2];
    let m_epoch_ptr = params[3];
    let eff_len_var = builder.declare_var(types::I64);
    builder.def_var(eff_len_var, m_eff_len);

    scoped.index_gets.insert(
        (call_bi, call_li),
        HoistedIndexGet {
            ic_ptr,
            data: m_data,
            eff_len_var,
            ready_ptr: m_ready_ptr,
            epoch_ptr: m_epoch_ptr,
            arr_mode: expected_mode,
        },
    );
}

fn is_pure_append_loop_insn(ins: &IrInsn) -> bool {
    use IrInsn as I;
    matches!(
        ins,
        I::ConstI32 { .. }
            | I::ConstI64 { .. }
            | I::ConstF64 { .. }
            | I::ConstBool { .. }
            | I::ConstChar { .. }
            | I::ConstNull { .. }
            | I::ConstStr { .. }
            | I::Copy { .. }
            | I::Neg { .. }
            | I::Not { .. }
            | I::BitNot { .. }
            | I::Convert { .. }
            | I::Add { .. }
            | I::Sub { .. }
            | I::Mul { .. }
            | I::Div { .. }
            | I::Rem { .. }
            | I::And { .. }
            | I::Or { .. }
            | I::BitAnd { .. }
            | I::BitOr { .. }
            | I::BitXor { .. }
            | I::Shl { .. }
            | I::Shr { .. }
            | I::Eq { .. }
            | I::Ne { .. }
            | I::Lt { .. }
            | I::Le { .. }
            | I::Gt { .. }
            | I::Ge { .. }
            | I::ArrayGet { .. }
            | I::ArrayLen { .. }
            | I::FieldGet { .. }
            | I::StaticGet { .. }
    )
}

/// Probe `ic_ptr` and `recv`'s fields/backing array and populate the five hoisted
/// `GuardedAppend` SSA variables. Used both in the loop preheader and on the cold
/// slow-path refresh after `jit_call_append` warms the IC or grows the backing array.
#[allow(clippy::too_many_arguments)]
pub(super) fn emit_append_guard_probe(
    builder: &mut FunctionBuilder,
    layout: &VmLayout,
    ptr: cranelift_codegen::ir::Type,
    regs_base: Value,
    recv: u32,
    ic_ptr: *const crate::ic::JitAppendIc,
    expected_mode: u8,
    elem_shift: u8,
    count_var: Variable,
    count_addr_var: Variable,
    data_var: Variable,
    eff_limit_var: Variable,
) {
    let flags = MemFlagsData::trusted();
    let fail = builder.create_block();
    let merge = builder.create_block();

    let br_ok = |b: &mut FunctionBuilder, cond: Value| {
        let next = b.create_block();
        b.ins().brif(cond, next, &[], fail, &[]);
        b.switch_to_block(next);
    };

    let ic_addr = builder.ins().iconst(ptr, ic_ptr as i64);
    let mono = builder.ins().atomic_load(types::I64, flags, ic_addr);
    let warm = builder
        .ins()
        .icmp_imm_s(IntCC::NotEqual, mono, z42_rs::engine::append::MONO_EMPTY as i64);
    br_ok(builder, warm);

    let recv_addr = reg_addr(builder, regs_base, recv);
    let recv_tag = load_tag(builder, recv_addr);
    let is_obj = builder
        .ins()
        .icmp_imm_s(IntCC::Equal, recv_tag, TAG_OBJECT as i64);
    br_ok(builder, is_obj);

    let recv_bits = load_payload_i64(builder, recv_addr);
    let hdr = super::object_layout::mask_object_header(builder, layout, recv_bits);
    let tid = super::object_layout::load_object_type_id_u64(builder, layout, hdr);
    let cached_tid = builder.ins().ushr_imm_u(mono, 32);
    let tid_ok = builder.ins().icmp(IntCC::Equal, cached_tid, tid);
    br_ok(builder, tid_ok);

    let ready_ptr = builder.ins().load(
        ptr,
        flags,
        ic_addr,
        crate::ic::JitAppendIc::READY_PTR_OFFSET,
    );
    let epoch_ptr = builder.ins().load(
        ptr,
        flags,
        ic_addr,
        crate::ic::JitAppendIc::EPOCH_PTR_OFFSET,
    );
    let ready = builder.ins().atomic_load(types::I32, flags, ready_ptr);
    let epoch = builder.ins().atomic_load(types::I32, flags, epoch_ptr);
    let settled = builder.ins().icmp(IntCC::Equal, ready, epoch);
    br_ok(builder, settled);

    let fields = builder
        .ins()
        .iadd_imm_s(hdr, layout.obj_fields_offset as i64);
    let count_shift = builder.ins().ushr_imm_u(mono, 20);
    let count_off = builder.ins().band_imm_u(count_shift, 0xFFF);
    let limit_shift = builder.ins().ushr_imm_u(mono, 10);
    let limit_off = builder.ins().band_imm_u(limit_shift, 0x3FF);
    let arr_off = builder.ins().band_imm_u(mono, 0x3FF);

    let limit_addr = builder.ins().iadd(fields, limit_off);
    let limit32 = builder.ins().load(types::I32, flags, limit_addr, 0);
    let limit_s64 = builder.ins().sextend(types::I64, limit32);
    let limit_pos = builder.ins().icmp_imm_s(IntCC::SignedGreaterThan, limit_s64, 0);
    br_ok(builder, limit_pos);

    let arr_field_addr = builder.ins().iadd(fields, arr_off);
    let arr_raw = builder.ins().atomic_load(types::I64, flags, arr_field_addr);
    let arr_rk = builder
        .ins()
        .band_imm_u(arr_raw, layout.ref_word_kind_mask as i64);
    let is_arr = builder
        .ins()
        .icmp_imm_u(IntCC::Equal, arr_rk, layout.ref_word_rk_array as i64);
    br_ok(builder, is_arr);

    let arr_hdr_mask = (layout.arr_handle_addr_mask & !layout.ref_word_kind_mask) as i64;
    let arr_hdr = builder.ins().band_imm_s(arr_raw, arr_hdr_mask);
    let exp_gen_raw = builder
        .ins()
        .ushr_imm_u(arr_raw, layout.arr_handle_gen_shift as i64);
    let exp_gen = if layout.arr_handle_gen_shift == 48 {
        exp_gen_raw
    } else {
        builder.ins().band_imm_u(exp_gen_raw, 0xFFFF)
    };
    let act_gen = builder
        .ins()
        .uload16(types::I64, flags, arr_hdr, layout.arr_gen_offset);
    let gen_ok = builder.ins().icmp(IntCC::Equal, act_gen, exp_gen);
    br_ok(builder, gen_ok);

    let kind_word = builder
        .ins()
        .load(types::I64, flags, arr_hdr, layout.arr_kind_offset);
    let mode = builder
        .ins()
        .band_imm_u(kind_word, layout.arr_mode_mask_bits as i64);
    let mode_ok = builder
        .ins()
        .icmp_imm_u(IntCC::Equal, mode, expected_mode as i64);
    br_ok(builder, mode_ok);

    let arr_size = builder
        .ins()
        .uload32(flags, arr_hdr, layout.arr_size_offset);
    let cap = builder.ins().ushr_imm_u(arr_size, elem_shift as i64);
    let lim_lt_cap = builder.ins().icmp(IntCC::UnsignedLessThan, limit_s64, cap);
    let eff_limit = builder.ins().select(lim_lt_cap, limit_s64, cap);
    let data = builder
        .ins()
        .iadd_imm_s(arr_hdr, layout.arr_data_offset as i64);
    let count_addr = builder.ins().iadd(fields, count_off);
    let count32 = builder.ins().load(types::I32, flags, count_addr, 0);
    let count_s64 = builder.ins().sextend(types::I64, count32);

    builder.def_var(count_var, count_s64);
    builder.def_var(count_addr_var, count_addr);
    builder.def_var(data_var, data);
    builder.def_var(eff_limit_var, eff_limit);
    builder.ins().jump(merge, &[]);

    builder.switch_to_block(fail);
    let null_ptr = builder.ins().iconst(ptr, 0);
    let zero_lim = builder.ins().iconst(types::I64, 0);
    builder.def_var(count_var, zero_lim);
    builder.def_var(count_addr_var, regs_base);
    builder.def_var(data_var, null_ptr);
    builder.def_var(eff_limit_var, zero_lim);
    builder.ins().jump(merge, &[]);

    builder.switch_to_block(merge);
}

/// If `loop_mask` describes a pure single-call loop whose sole `Call` is a loop-invariant
/// `GuardedAppend` candidate, hoist its IC/receiver/array/limit guards into the current
/// preheader block and record the refreshable SSA variables in `scoped.appends`.
#[allow(clippy::too_many_arguments)]
pub(super) fn emit_pure_loop_append_hoist(
    builder: &mut FunctionBuilder,
    cache: &mut super::RegCache,
    rt: &[IrType],
    max_reg: u32,
    blocks: &[IrBlock],
    loop_mask: &[bool],
    insns: &[IrInsn],
    call_sites: &[z42_rs::engine::ir::IrCallSite],
    reg_reads: &[bool],
    exceptions: &[IrException],
    layout: &VmLayout,
    ptr: cranelift_codegen::ir::Type,
    regs_base: Value,
    append_ics: &mut Vec<Box<crate::ic::JitAppendIc>>,
    scoped: &mut ScopedHoists,
) {
    if !super::field_ic::FIELD_IC_SUPPORTED || !exceptions.is_empty() {
        return;
    }

    let mut single_call: Option<(usize, usize, u32, u32)> = None;
    for (bi, b) in blocks.iter().enumerate() {
        if !loop_mask.get(bi).copied().unwrap_or(false) {
            continue;
        }
        let start = b.insns_start as usize;
        let end = start.saturating_add(b.insns_len as usize).min(insns.len());
        for (li, ins) in insns[start..end].iter().enumerate() {
            if let IrInsn::Call { dst, site } = *ins {
                if single_call.is_some() {
                    return;
                }
                single_call = Some((bi, li, dst, site));
            } else if !is_pure_append_loop_insn(ins) {
                return;
            }
        }
    }

    let Some((call_bi, call_li, dst, site)) = single_call else {
        return;
    };
    if scoped.appends.contains_key(&(call_bi, call_li)) {
        return;
    }

    let cs = call_sites[site as usize];
    let args_slice = unsafe { cs.args.as_slice() };
    if args_slice.len() != 2
        || cs.mta.len != 0
        || !cs.direct_reader.entry.is_null()
        || cs.str_intrinsic != z42_rs::engine::ir::IrStrIntrinsic::None
    {
        return;
    }
    let dst_ty = rt
        .get(dst as usize)
        .copied()
        .unwrap_or(IrType::Unknown);
    let dst_read = reg_reads.get(dst as usize).copied().unwrap_or(false);
    if dst_ty != IrType::Void && dst_read {
        return;
    }

    let [recv, item] = [args_slice[0], args_slice[1]];
    if recv > max_reg || item > max_reg || dst > max_reg {
        return;
    }
    let written = collect_mutated_regs_in_blocks(blocks, insns, exceptions, loop_mask);
    if written.contains(&recv) {
        return;
    }
    let recv_ok = rt
        .get(recv as usize)
        .copied()
        .is_none_or(|t| matches!(t, IrType::Unknown | IrType::Ref));
    if !recv_ok {
        return;
    }

    let item_ty = rt.get(item as usize).copied();
    let expected: Option<(u8, u8, bool)> = match item_ty {
        Some(IrType::I32) => Some((layout.arr_mode_i32, 2, true)),
        Some(IrType::I64) => Some((layout.arr_mode_i64, 3, false)),
        Some(IrType::F64) => Some((layout.arr_mode_f64, 3, false)),
        Some(IrType::Char) => Some((layout.arr_mode_chars, 2, true)),
        _ => None,
    };
    let Some((expected_mode, elem_shift, narrow_u32)) = expected else {
        return;
    };

    cache.flush(builder, regs_base);

    let ic_box = Box::new(crate::ic::JitAppendIc::new(crate::ic::CALL_IC_APPEND));
    let ic_ptr: *const crate::ic::JitAppendIc = &*ic_box;
    append_ics.push(ic_box);

    let count_var = builder.declare_var(types::I64);
    let count_addr_var = builder.declare_var(ptr);
    let data_var = builder.declare_var(ptr);
    let eff_limit_var = builder.declare_var(types::I64);

    emit_append_guard_probe(
        builder,
        layout,
        ptr,
        regs_base,
        recv,
        ic_ptr,
        expected_mode,
        elem_shift,
        count_var,
        count_addr_var,
        data_var,
        eff_limit_var,
    );

    scoped.appends.insert(
        (call_bi, call_li),
        HoistedAppend {
            ic_ptr,
            count_var,
            count_addr_var,
            data_var,
            eff_limit_var,
            arr_mode: expected_mode,
            elem_shift,
            narrow_u32,
        },
    );
}
