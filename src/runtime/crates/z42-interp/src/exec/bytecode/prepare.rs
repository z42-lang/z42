use super::*;

use super::analysis::IrAnalysis;
use super::lower::lower_body_insn;

use super::dom::{compute_idom, strictly_dominates, UNREACHABLE_DOM};
use super::if_convert::{
    is_definitely_i64_at, match_diamond_arm, match_triangle_arm, DiamondArm, TriangleAction,
};
#[inline]
pub(super) fn as_int_const(insn: &IrInsn) -> Option<(u32, i64)> {
    match *insn {
        IrInsn::ConstI32 { dst, val } => Some((dst, i64::from(val))),
        IrInsn::ConstI64 { dst, val } => Some((dst, val)),
        _ => None,
    }
}

#[inline]
fn may_suspend_or_call(insn: &IrInsn) -> bool {
    matches!(
        insn,
        IrInsn::Call { .. }
            | IrInsn::VCall { .. }
            | IrInsn::CallIndirect { .. }
            | IrInsn::Builtin { .. }
            | IrInsn::ObjNew { .. }
            | IrInsn::CallNative { .. }
            | IrInsn::CallNativeVtable { .. }
    )
}

#[inline]
pub(super) fn pow2_shift(val: i64) -> Option<u8> {
    if val >= 2 && (val & (val - 1)) == 0 {
        let shift = val.trailing_zeros() as u8;
        (shift >= 1 && shift < 63).then_some(shift)
    } else {
        None
    }
}

#[inline(always)]
pub(super) fn is_int_reg(types: &[IrType], r: u32) -> bool {
    types.get(r as usize).copied().is_some_and(IrType::is_integer)
}

#[inline(always)]
pub(super) fn reg_is_i32(types: &[IrType], r: u32) -> bool {
    types.get(r as usize).copied() == Some(IrType::I32)
}

#[inline(always)]
pub(super) fn encode_add_flags(types: &[IrType], dst: u32, a: u32, b: u32, imm_is_lhs: bool) -> u8 {
    u8::from(reg_is_u64(types, a))
        | (u8::from(reg_is_u64(types, b)) << 1)
        | if imm_is_lhs { ADD_FLAG_IMM_LHS } else { 0 }
        | if reg_is_i32(types, dst) { ADD_FLAG_WRAP_I32 } else { 0 }
}

#[inline(always)]
pub(super) fn encode_sub_flags(types: &[IrType], dst: u32, a: u32, b: u32) -> u8 {
    (if pair_u64(types, a, b) { SUB_FLAG_ANY_U64 } else { 0 })
        | if reg_is_i32(types, dst) { SUB_FLAG_WRAP_I32 } else { 0 }
}


impl Program {
    pub(crate) fn prepare(ir: &IrFunction, tails: &[Option<SuperInsn>]) -> Option<Box<Self>> {
        let blocks = unsafe { ir.blocks() };
        let insns = unsafe { ir.insns() };
        let types = unsafe { ir.reg_types() };
        let strs = unsafe { ir.strs() };
        let vcall_sites = unsafe { ir.vcall_sites() };
        let call_sites = unsafe { ir.call_sites() };
        if blocks.len() != tails.len() {
            return None;
        }

        let analysis = IrAnalysis::build(ir, blocks, insns)?;
        let max_reg = ir.max_reg as usize;

        let cap = insns.len() + blocks.len();
        let mut starts = Vec::with_capacity(blocks.len());
        let mut code = Vec::with_capacity(cap);
        let mut locs = Vec::with_capacity(cap);
        let mut dead_code = Vec::with_capacity(cap);

        // Single-def unpinned integer constants whose defining block strictly dominates
        // a target block (only enabled when `exceptions_len == 0` so no in-function catch
        // block can be entered from a partially executed defining block).
        let idom: Vec<usize> = if ir.exceptions_len == 0 && blocks.len() > 1 {
            compute_idom(blocks)
        } else {
            Vec::new()
        };
        let mut pred_count: Vec<u32> = vec![0; blocks.len()];
        if ir.exceptions_len == 0 && blocks.len() > 2 {
            for blk in blocks {
                match blk.terminator {
                    IrTerm::Br { target } => {
                        if let Some(c) = pred_count.get_mut(target as usize) {
                            *c += 1;
                        }
                    }
                    IrTerm::BrCond {
                        true_target,
                        false_target,
                        ..
                    } => {
                        if let Some(c) = pred_count.get_mut(true_target as usize) {
                            *c += 1;
                        }
                        if let Some(c) = pred_count.get_mut(false_target as usize) {
                            *c += 1;
                        }
                    }
                    _ => {}
                }
            }
        }
        let mut skipped_blocks: Vec<bool> = vec![false; blocks.len()];
        let mut dom_consts: Vec<(usize, usize, i64)> = Vec::new();
        if !idom.is_empty() {
            for (bi, blk) in blocks.iter().enumerate() {
                if idom[bi] == UNREACHABLE_DOM {
                    continue;
                }
                let start = blk.insns_start as usize;
                let end = start + blk.insns_len as usize;
                for insn in &insns[start..end] {
                    if let Some((c_reg, c_val)) = as_int_const(insn) {
                        let r = c_reg as usize;
                        if !analysis.pinned[r] && analysis.defs[r] == 1 {
                            dom_consts.push((bi, r, c_val));
                        }
                    }
                }
            }
        }
        let mut block_consts: Vec<Option<i64>> = vec![None; max_reg];
        // Intra-block slot index of an unpinned single-def single-use `ConstI64` emitted in
        // the current block without an intervening call/suspend point. Marked dead ONLY at the
        // exact moment a consumer instruction actually embeds that register as an immediate.
        let mut elidable_slot: Vec<Option<usize>> = vec![None; max_reg];

        let mut u16_pc_targets: Vec<(usize, usize)> = Vec::new();
        let mut fused_call_tails: Vec<(usize, u8, u16)> = Vec::new();
        let mut fused_array_arg_calls: Vec<(usize, u16, u16)> = Vec::new();
        let mut any_dead = false;

        macro_rules! push_op {
            ($op:expr, $loc:expr) => {{
                code.push($op);
                locs.push($loc);
                dead_code.push(false);
            }};
        }

        macro_rules! mark_absorbed {
            ($reg:expr) => {{
                if let Some(slot_idx) = elidable_slot[$reg as usize].take() {
                    dead_code[slot_idx] = true;
                    any_dead = true;
                }
            }};
        }

        for (b_idx, (blk, tail)) in blocks.iter().zip(tails).enumerate() {
            let block_code_start = code.len();
            starts.push(u32::try_from(block_code_start).ok()?);
            if skipped_blocks[b_idx] {
                continue;
            }

            block_consts.fill(None);
            if !dom_consts.is_empty() && idom[b_idx] != UNREACHABLE_DOM {
                for &(def_blk, r, val) in &dom_consts {
                    if strictly_dominates(&idom, def_blk, b_idx) {
                        block_consts[r] = Some(val);
                    }
                }
            }
            elidable_slot.fill(None);

            let b_start = blk.insns_start as usize;
            let b_len = blk.insns_len as usize;
            let body = &insns[b_start..b_start + b_len];
            let b_u16 = b_idx as u16;

            let has_cmp_tail = b_len > 0
                && match *tail {
                    Some(SuperInsn::CmpBr { dst, typed, .. }) => {
                        typed || (!analysis.pinned[dst as usize] && analysis.uses[dst as usize] == 1)
                    }
                    _ => false,
                };
            let add_cmp_candidate = if has_cmp_tail && b_len >= 2 {
                match *tail {
                    Some(SuperInsn::CmpBr {
                        a,
                        b,
                        dst,
                        typed: true,
                        ..
                    }) if !analysis.pinned[dst as usize]
                        && analysis.uses[dst as usize] == 1
                        && a != b
                        && is_int_reg(types, a)
                        && is_int_reg(types, b)
                        && !reg_is_u64(types, a)
                        && !reg_is_u64(types, b) =>
                    {
                        match body[b_len - 2] {
                            IrInsn::Add {
                                dst: ad,
                                a: aa,
                                b: ab,
                            } if is_int_reg(types, ad)
                                && is_int_reg(types, aa)
                                && is_int_reg(types, ab)
                                && (ad == a || ad == b) =>
                            {
                                let step_reg = if ad == aa && ad != ab {
                                    Some(ab)
                                } else if ad == ab && ad != aa {
                                    Some(aa)
                                } else {
                                    None
                                };
                                step_reg
                                    .filter(|&sr| sr != a && sr != b && !reg_is_u64(types, sr))
                                    .map(|sr| (ad, sr, false))
                            }
                            IrInsn::Sub {
                                dst: sd,
                                a: sa,
                                b: sb,
                            } if is_int_reg(types, sd)
                                && is_int_reg(types, sa)
                                && is_int_reg(types, sb)
                                && sd == sa
                                && sd != sb
                                && (sd == a || sd == b)
                                && sb != a
                                && sb != b
                                && !reg_is_u64(types, sb) =>
                            {
                                Some((sd, sb, true))
                            }
                            _ => None,
                        }
                    }
                    _ => None,
                }
            } else {
                None
            };
            let array_cmp_candidate = if has_cmp_tail && add_cmp_candidate.is_none() && b_len >= 2 {
                match *tail {
                    Some(SuperInsn::CmpBr {
                        a,
                        b,
                        dst,
                        typed: true,
                        unsigned: false,
                        ..
                    }) if !analysis.pinned[dst as usize]
                        && analysis.uses[dst as usize] == 1
                        && a != b
                        && is_int_reg(types, a)
                        && is_int_reg(types, b)
                        && !reg_is_u64(types, a)
                        && !reg_is_u64(types, b) =>
                    {
                        match body[b_len - 2] {
                            IrInsn::ArrayGet {
                                dst: t,
                                arr,
                                idx,
                                erased: 0,
                            } if types.get(t as usize).copied() == Some(IrType::I32)
                                && !analysis.pinned[t as usize]
                                && analysis.defs[t as usize] == 1
                                && analysis.uses[t as usize] == 1
                                && (t == a || t == b) =>
                            {
                                Some((t, arr, idx))
                            }
                            _ => None,
                        }
                    }
                    _ => None,
                }
            } else {
                None
            };
            let has_backedge_br = matches!(
                blk.terminator,
                IrTerm::Br { target } if (target as usize) <= b_idx
            );
            // Fuse trailing integer `Add` or `Sub` with a back-edge `Br`.
            let has_arith_backedge_tail = has_backedge_br
                && b_len > 0
                && matches!(
                    body[b_len - 1],
                    IrInsn::Add { a, b, .. } | IrInsn::Sub { a, b, .. }
                        if is_int_reg(types, a) && is_int_reg(types, b)
                );

            let body_end = if add_cmp_candidate.is_some() || array_cmp_candidate.is_some() {
                b_len - 2
            } else if has_cmp_tail || has_arith_backedge_tail {
                b_len - 1
            } else {
                b_len
            };

            let mut ii = 0usize;
            while ii < body_end {
                let insn = &body[ii];
                if let Some((c_reg, c_val)) = as_int_const(insn) {
                    let c_idx = c_reg as usize;
                    let slot_idx = code.len();
                    push_op!(
                        BcOp::ConstI64 {
                            dst: c_reg as u16,
                            val: c_val,
                        },
                        (b_u16, ii as u16)
                    );
                    if !analysis.pinned[c_idx] {
                        block_consts[c_idx] = Some(c_val);
                        if analysis.defs[c_idx] == 1 && analysis.uses[c_idx] == 1 {
                            elidable_slot[c_idx] = Some(slot_idx);
                        } else {
                            elidable_slot[c_idx] = None;
                        }
                    } else {
                        block_consts[c_idx] = None;
                        elidable_slot[c_idx] = None;
                    }
                    ii += 1;
                    continue;
                }

                if ii + 1 < body_end {
                    if let Some((op, temp, dst)) = load_add(insn, &body[ii + 1], types, &analysis) {
                        for r in [temp, dst] {
                            block_consts[r] = None;
                            elidable_slot[r] = None;
                        }
                        push_op!(op, (b_u16, ii as u16));
                        ii += 2;
                        continue;
                    }
                    if let IrInsn::ArrayGet {
                        dst: t,
                        arr,
                        idx,
                        erased: 0,
                    } = *insn
                    {
                        if t < ir.max_reg
                            && arr < ir.max_reg
                            && idx < ir.max_reg
                            && !analysis.pinned[t as usize]
                            && analysis.defs[t as usize] == 1
                            && analysis.uses[t as usize] == 1
                        {
                            if let IrInsn::Call {
                                dst: call_dst,
                                site,
                            } = body[ii + 1]
                            {
                                if call_dst < ir.max_reg {
                                    if let (
                                        Some(cs),
                                        Ok(site_u16),
                                        Ok(call_dst_u16),
                                        Ok(arr_u16),
                                        Ok(idx_u16),
                                    ) = (
                                        call_sites.get(site as usize),
                                        u16::try_from(site),
                                        u16::try_from(call_dst),
                                        u16::try_from(arr),
                                        u16::try_from(idx),
                                    ) {
                                        if arr_u16 < CALL_FAST_INELIGIBLE
                                            && idx_u16 < CALL_FAST_INELIGIBLE
                                            && cs.has_forwarded_mta == 0
                                            && cs.mta.len == 0
                                            && cs.str_intrinsic == IrStrIntrinsic::None
                                            && cs.direct_reader.entry.is_null()
                                            && cs.args.len == 2
                                            && !cs.args.ptr.is_null()
                                        {
                                            let args = unsafe { cs.args.as_slice() };
                                            let recv = args[0];
                                            let next_consumes_call_dst = ii + 2 < body_end
                                                && match body[ii + 2] {
                                                    IrInsn::Convert { src, .. } => src == call_dst,
                                                    IrInsn::Add { a, b, .. } => {
                                                        a == call_dst || b == call_dst
                                                    }
                                                    _ => false,
                                                };
                                            if args[1] == t
                                                && recv != t
                                                && recv < ir.max_reg
                                                && recv < u32::from(CALL_FAST_INELIGIBLE)
                                                && !next_consumes_call_dst
                                            {
                                                elidable_slot.fill(None);
                                                block_consts[t as usize] = None;
                                                block_consts[call_dst as usize] = None;
                                                fused_array_arg_calls.push((
                                                    site as usize,
                                                    arr_u16,
                                                    idx_u16,
                                                ));
                                                push_op!(
                                                    BcOp::Call {
                                                        dst: call_dst_u16,
                                                        site: site_u16,
                                                        block: b_u16,
                                                        ii: (ii + 1) as u16,
                                                    },
                                                    (b_u16, (ii + 1) as u16)
                                                );
                                                ii += 2;
                                                continue;
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    // Fuse 2-arg CallFastSlot-eligible `Call` with trailing `Convert` and/or
                    // integer `Add` when intermediate temps are single-def, single-use, unpinned.
                    if let IrInsn::Call { dst: call_dst, site } = *insn {
                        if call_dst < ir.max_reg
                            && !analysis.pinned[call_dst as usize]
                            && analysis.defs[call_dst as usize] == 1
                            && analysis.uses[call_dst as usize] == 1
                        {
                            if let (Ok(call_dst_u16), Ok(site_u16)) =
                                (u16::try_from(call_dst), u16::try_from(site))
                            {
                                let eligible = call_sites.get(site as usize).is_some_and(|cs| {
                                    cs.has_forwarded_mta == 0
                                        && cs.mta.len == 0
                                        && cs.str_intrinsic == IrStrIntrinsic::None
                                        && cs.direct_reader.entry.is_null()
                                        && cs.args.len == 2
                                        && !cs.args.ptr.is_null()
                                        && {
                                            let args = unsafe { cs.args.as_slice() };
                                            args[0] < ir.max_reg
                                                && args[1] < ir.max_reg
                                                && args[0] < u32::from(CALL_FAST_INELIGIBLE)
                                                && args[1] < u32::from(CALL_FAST_INELIGIBLE)
                                        }
                                });
                                if eligible {
                                    // Pattern A: `call_dst = Call; cv_dst = Convert(call_dst, to_tag)`
                                    // optionally followed by `add_dst = Add(acc, cv_dst)`.
                                    if let IrInsn::Convert {
                                        dst: cv_dst,
                                        src,
                                        to_tag,
                                    } = body[ii + 1]
                                    {
                                        if src == call_dst
                                            && cv_dst < ir.max_reg
                                            && matches!(
                                                types.get(call_dst as usize),
                                                Some(IrType::Unknown)
                                            )
                                            && is_fast_convert_prim_tag(to_tag)
                                        {
                                            if let Ok(cv_dst_u16) = u16::try_from(cv_dst) {
                                                let mut add_pair: Option<(u16, u16)> = None;
                                                if ii + 2 < body_end
                                                    && matches!(to_tag, type_tag::I32 | type_tag::I64)
                                                    && !analysis.pinned[cv_dst as usize]
                                                    && analysis.defs[cv_dst as usize] == 1
                                                    && analysis.uses[cv_dst as usize] == 1
                                                {
                                                    if let IrInsn::Add { dst: d, a, b } =
                                                        body[ii + 2]
                                                    {
                                                        if d < ir.max_reg
                                                            && is_int_reg(types, d)
                                                            && is_int_reg(types, a)
                                                            && is_int_reg(types, b)
                                                            && !reg_is_u64(types, a)
                                                            && !reg_is_u64(types, b)
                                                        {
                                                            let acc = if a == cv_dst && b != cv_dst
                                                            {
                                                                Some(b)
                                                            } else if b == cv_dst && a != cv_dst {
                                                                Some(a)
                                                            } else {
                                                                None
                                                            };
                                                            if let Some(acc) = acc {
                                                                if acc != call_dst {
                                                                    if let (Ok(acc_u16), Ok(d_u16)) =
                                                                        (u16::try_from(acc), u16::try_from(d))
                                                                    {
                                                                        add_pair = Some((acc_u16, d_u16));
                                                                    }
                                                                }
                                                            }
                                                        }
                                                    }
                                                }
                                                elidable_slot.fill(None);
                                                block_consts[call_dst as usize] = None;
                                                block_consts[cv_dst as usize] = None;
                                                let (op_dst, tail_flags, tail_dst, advance) =
                                                    if let Some((acc_u16, d_u16)) = add_pair {
                                                        block_consts[usize::from(d_u16)] = None;
                                                        let wrap = if reg_is_i32(types, u32::from(d_u16)) {
                                                            CALL_FAST_WRAP_I32
                                                        } else {
                                                            0
                                                        };
                                                        (
                                                            acc_u16,
                                                            CALL_FAST_HAS_ADD | wrap | to_tag,
                                                            d_u16,
                                                            3,
                                                        )
                                                    } else {
                                                        (call_dst_u16, to_tag, cv_dst_u16, 2)
                                                    };
                                                fused_call_tails.push((
                                                    site as usize,
                                                    tail_flags,
                                                    tail_dst,
                                                ));
                                                push_op!(
                                                    BcOp::Call {
                                                        dst: op_dst,
                                                        site: site_u16,
                                                        block: b_u16,
                                                        ii: ii as u16,
                                                    },
                                                    (b_u16, ii as u16)
                                                );
                                                ii += advance;
                                                continue;
                                            }
                                        }
                                    }
                                    // Pattern B: `call_dst = Call; add_dst = Add(acc, call_dst)`.
                                    if let IrInsn::Add { dst: d, a, b } = body[ii + 1] {
                                        let acc = if a == call_dst && b != call_dst {
                                            Some(b)
                                        } else if b == call_dst && a != call_dst {
                                            Some(a)
                                        } else {
                                            None
                                        };
                                        if let Some(acc) = acc {
                                            let call_dst_ok = is_int_reg(types, call_dst)
                                                || matches!(
                                                    types.get(call_dst as usize),
                                                    Some(IrType::Unknown)
                                                );
                                            if d < ir.max_reg
                                                && call_dst_ok
                                                && is_int_reg(types, d)
                                                && is_int_reg(types, acc)
                                                && !reg_is_u64(types, a)
                                                && !reg_is_u64(types, b)
                                            {
                                                if let (Ok(acc_u16), Ok(d_u16)) =
                                                    (u16::try_from(acc), u16::try_from(d))
                                                {
                                                    let wrap = if reg_is_i32(types, d) {
                                                        CALL_FAST_WRAP_I32
                                                    } else {
                                                        0
                                                    };
                                                    elidable_slot.fill(None);
                                                    block_consts[call_dst as usize] = None;
                                                    block_consts[d as usize] = None;
                                                    fused_call_tails.push((
                                                        site as usize,
                                                        CALL_FAST_HAS_ADD | wrap,
                                                        d_u16,
                                                    ));
                                                    push_op!(
                                                        BcOp::Call {
                                                            dst: acc_u16,
                                                            site: site_u16,
                                                            block: b_u16,
                                                            ii: ii as u16,
                                                        },
                                                        (b_u16, ii as u16)
                                                    );
                                                    ii += 2;
                                                    continue;
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }

                let (op, absorbed) = lower_body_insn(
                    insn,
                    types,
                    strs,
                    &block_consts,
                    b_u16,
                    ii as u16,
                    (b_start + ii) as u32,
                );
                if let Some(abs_reg) = absorbed {
                    mark_absorbed!(abs_reg);
                }
                if may_suspend_or_call(insn) {
                    elidable_slot.fill(None);
                }
                if let Some(w) = insn.written_reg() {
                    block_consts[w as usize] = None;
                    elidable_slot[w as usize] = None;
                }
                push_op!(op, (b_u16, ii as u16));
                ii += 1;
            }

            // Emit fused tail or terminator (temporarily encoding block indices in `*_pc`).
            if has_cmp_tail {
                let Some(SuperInsn::CmpBr {
                    op,
                    a,
                    b,
                    dst,
                    t_blk,
                    f_blk,
                    typed,
                    unsigned,
                }) = *tail
                else {
                    unreachable!()
                };
                let last_ii = (b_len - 1) as u16;
                let dst_dead = !analysis.pinned[dst as usize] && analysis.uses[dst as usize] == 1;
                let base_flags = (if unsigned { CMP_UNSIGNED } else { 0 })
                    | (if t_blk <= b_idx { CMP_YES_BACKEDGE } else { 0 })
                    | (if f_blk <= b_idx { CMP_NO_BACKEDGE } else { 0 });

                let mut fused_tail = false;
                if let Some((idx_reg, step_reg, is_sub)) = add_cmp_candidate {
                    let step_imm = block_consts[step_reg as usize].and_then(|v| {
                        let signed = if is_sub { v.checked_neg()? } else { v };
                        i16::try_from(signed).ok()
                    });
                    if let Some(step) = step_imm {
                        mark_absorbed!(step_reg);
                        let (eff_op, bound) = if idx_reg == a {
                            (op, b)
                        } else {
                            (flip_cmp_op(op), a)
                        };
                        block_consts[idx_reg as usize] = None;
                        elidable_slot[idx_reg as usize] = None;
                        push_op!(
                            BcOp::AddImmCmpJumpI64 {
                                op_flags: encode_cmp_op(eff_op)
                                    | base_flags
                                    | if reg_is_i32(types, idx_reg) { CMP_WRAP_I32 } else { 0 },
                                idx: idx_reg as u16,
                                step,
                                bound: bound as u16,
                                yes_pc: t_blk as u16,
                                no_pc: f_blk as u16,
                            },
                            (b_u16, (b_len - 2) as u16)
                        );
                        u16_pc_targets.push((t_blk, f_blk));
                        fused_tail = true;
                    } else {
                        let ii = b_len - 2;
                        let insn = &body[ii];
                        let (body_op, absorbed) = lower_body_insn(
                            insn,
                            types,
                            strs,
                            &block_consts,
                            b_u16,
                            ii as u16,
                            (b_start + ii) as u32,
                        );
                        if let Some(abs_reg) = absorbed {
                            mark_absorbed!(abs_reg);
                        }
                        if let Some(w) = insn.written_reg() {
                            block_consts[w as usize] = None;
                            elidable_slot[w as usize] = None;
                        }
                        push_op!(body_op, (b_u16, ii as u16));
                    }
                } else if typed
                    && dst_dead
                    && ir.exceptions_len == 0
                    && (base_flags & (CMP_YES_BACKEDGE | CMP_NO_BACKEDGE)) == 0
                    && ((t_blk == b_idx + 1 && f_blk == b_idx + 2)
                        || (f_blk == b_idx + 1 && t_blk == b_idx + 2))
                    && pred_count[t_blk] == 1
                    && pred_count[f_blk] == 1
                {
                    let diamond_join = match (blocks[t_blk].terminator, blocks[f_blk].terminator) {
                        (IrTerm::Br { target: jt }, IrTerm::Br { target: jf })
                            if jt == jf
                                && (jt as usize) < blocks.len()
                                && (jt as usize) != t_blk
                                && (jt as usize) != f_blk =>
                        {
                            Some(jt as usize)
                        }
                        _ => None,
                    };
                    let mut emitted_diamond = false;
                    if let Some(join) = diamond_join {
                        let t_start = blocks[t_blk].insns_start as usize;
                        let t_end = t_start + blocks[t_blk].insns_len as usize;
                        let f_start = blocks[f_blk].insns_start as usize;
                        let f_end = f_start + blocks[f_blk].insns_len as usize;
                        if let (Some(t_arm), Some(f_arm)) = (
                            match_diamond_arm(
                                &insns[t_start..t_end],
                                types,
                                &analysis,
                                &block_consts,
                            ),
                            match_diamond_arm(
                                &insns[f_start..f_end],
                                types,
                                &analysis,
                                &block_consts,
                            ),
                        ) {
                            let t_dst = t_arm.dst();
                            let f_dst = f_arm.dst();
                            let mut used_cmp_dst = false;
                            let mut alloc_scratch = |explicit: Option<u32>| -> Option<u32> {
                                if let Some(s) = explicit {
                                    Some(s)
                                } else if !used_cmp_dst {
                                    used_cmp_dst = true;
                                    Some(dst)
                                } else {
                                    None
                                }
                            };
                            let add_src_ok = |src: u32| {
                                is_definitely_i64_at(
                                    src,
                                    b_idx,
                                    &body[..b_len - 1],
                                    ir,
                                    blocks,
                                    insns,
                                    types,
                                    &idom,
                                )
                            };
                            let t_val = match t_arm {
                                DiamondArm::CopyReg { src, .. } => Some((src, None)),
                                DiamondArm::AddImm {
                                    src,
                                    imm,
                                    scratch,
                                    add_ii,
                                    ..
                                } if add_src_ok(src) => alloc_scratch(scratch)
                                    .map(|s| (s, Some((true, src, i64::from(imm), add_ii)))),
                                DiamondArm::AddImm { .. } => None,
                                DiamondArm::SetImm { imm, scratch, .. } => {
                                    alloc_scratch(scratch).map(|s| (s, Some((false, 0, imm, 0))))
                                }
                            };
                            let f_val = match f_arm {
                                DiamondArm::CopyReg { src, .. } => Some((src, None)),
                                DiamondArm::AddImm {
                                    src,
                                    imm,
                                    scratch,
                                    add_ii,
                                    ..
                                } if add_src_ok(src) => alloc_scratch(scratch)
                                    .map(|s| (s, Some((true, src, i64::from(imm), add_ii)))),
                                DiamondArm::AddImm { .. } => None,
                                DiamondArm::SetImm { imm, scratch, .. } => {
                                    alloc_scratch(scratch).map(|s| (s, Some((false, 0, imm, 0))))
                                }
                            };
                            if let (Some((t_vreg, t_pre)), Some((f_vreg, f_pre))) = (t_val, f_val) {
                                let t_scratch = t_pre.map(|_| t_vreg);
                                let f_scratch = f_pre.map(|_| f_vreg);
                                let scratch_ok = |s: u32| {
                                    s != a
                                        && s != b
                                        && s != t_dst
                                        && s != f_dst
                                        && Some(s) != t_arm.src_reg()
                                        && Some(s) != f_arm.src_reg()
                                };
                                let disjoint = t_dst != a
                                    && t_dst != b
                                    && f_dst != a
                                    && f_dst != b
                                    && t_dst != f_vreg
                                    && t_scratch.is_none_or(scratch_ok)
                                    && f_scratch.is_none_or(scratch_ok)
                                    && match (t_scratch, f_scratch) {
                                        (Some(st), Some(sf)) => st != sf,
                                        _ => true,
                                    };
                                if disjoint {
                                    if let Some((t_reg, arr, idx)) = array_cmp_candidate {
                                        block_consts[t_reg as usize] = None;
                                        elidable_slot[t_reg as usize] = None;
                                        push_op!(
                                            BcOp::ArrayGetI32 {
                                                dst: t_reg as u16,
                                                arr: arr as u16,
                                                idx: idx as u16,
                                            },
                                            (b_u16, (b_len - 2) as u16)
                                        );
                                    }
                                    for (arm_blk, vreg, pre) in
                                        [(t_blk, t_vreg, t_pre), (f_blk, f_vreg, f_pre)]
                                    {
                                        if let Some((is_add, src, imm, add_ii)) = pre {
                                            if is_add {
                                                push_op!(
                                                    BcOp::AddImm {
                                                        add_flags: if reg_is_i32(types, vreg) {
                                                            ADD_FLAG_WRAP_I32
                                                        } else {
                                                            0
                                                        },
                                                        dst: vreg as u16,
                                                        src: src as u16,
                                                        imm: imm as i32,
                                                    },
                                                    (arm_blk as u16, add_ii)
                                                );
                                            } else {
                                                push_op!(
                                                    BcOp::ConstI64 {
                                                        dst: vreg as u16,
                                                        val: imm,
                                                    },
                                                    (arm_blk as u16, 0)
                                                );
                                            }
                                        }
                                    }
                                    let cmp_unsigned = base_flags & CMP_UNSIGNED;
                                    push_op!(
                                        BcOp::SelectOpI64 {
                                            op_flags: encode_cmp_op(op)
                                                | cmp_unsigned
                                                | SELECT_MODE_REG,
                                            dst: t_dst as u16,
                                            a: a as u16,
                                            b: b as u16,
                                            cmp_imm: 0,
                                            val_imm: t_vreg as i32,
                                        },
                                        (b_u16, last_ii)
                                    );
                                    push_op!(
                                        BcOp::SelectOpI64 {
                                            op_flags: encode_cmp_op(invert_cmp_op(op))
                                                | cmp_unsigned
                                                | SELECT_MODE_REG,
                                            dst: f_dst as u16,
                                            a: a as u16,
                                            b: b as u16,
                                            cmp_imm: 0,
                                            val_imm: f_vreg as i32,
                                        },
                                        (b_u16, last_ii)
                                    );
                                    skipped_blocks[t_blk] = true;
                                    skipped_blocks[f_blk] = true;
                                    if join <= b_idx {
                                        push_op!(
                                            BcOp::Backedge {
                                                target_pc: join as u32,
                                            },
                                            (t_blk as u16, 0)
                                        );
                                    } else if join != b_idx + 3 {
                                        push_op!(
                                            BcOp::Jump {
                                                target_pc: join as u32,
                                            },
                                            (t_blk as u16, 0)
                                        );
                                    }
                                    emitted_diamond = true;
                                    fused_tail = true;
                                }
                            }
                        }
                    }
                    if !emitted_diamond {
                        if let Some((t_reg, arr, idx)) = array_cmp_candidate {
                            let (eff_op, other) = if t_reg == a {
                                (op, b)
                            } else {
                                (flip_cmp_op(op), a)
                            };
                            let other_imm = block_consts[other as usize]
                                .and_then(|v| i16::try_from(v).ok());
                            block_consts[t_reg as usize] = None;
                            elidable_slot[t_reg as usize] = None;
                            if let Some(imm) = other_imm {
                                mark_absorbed!(other);
                                push_op!(
                                    BcOp::ArrayGetI32CmpImmJump {
                                        op_flags: encode_cmp_op(eff_op) | base_flags,
                                        arr: arr as u16,
                                        idx: idx as u16,
                                        imm,
                                        yes_pc: t_blk as u16,
                                        no_pc: f_blk as u16,
                                    },
                                    (b_u16, (b_len - 2) as u16)
                                );
                            } else {
                                push_op!(
                                    BcOp::ArrayGetI32CmpJump {
                                        op_flags: encode_cmp_op(eff_op) | base_flags,
                                        arr: arr as u16,
                                        idx: idx as u16,
                                        other: other as u16,
                                        yes_pc: t_blk as u16,
                                        no_pc: f_blk as u16,
                                    },
                                    (b_u16, (b_len - 2) as u16)
                                );
                            }
                            u16_pc_targets.push((t_blk, f_blk));
                            fused_tail = true;
                        }
                    }
                } else if let Some((t_reg, arr, idx)) = array_cmp_candidate {
                    let (eff_op, other) = if t_reg == a {
                        (op, b)
                    } else {
                        (flip_cmp_op(op), a)
                    };
                    let other_imm = block_consts[other as usize]
                        .and_then(|v| i16::try_from(v).ok());
                    block_consts[t_reg as usize] = None;
                    elidable_slot[t_reg as usize] = None;
                    if let Some(imm) = other_imm {
                        mark_absorbed!(other);
                        push_op!(
                            BcOp::ArrayGetI32CmpImmJump {
                                op_flags: encode_cmp_op(eff_op) | base_flags,
                                arr: arr as u16,
                                idx: idx as u16,
                                imm,
                                yes_pc: t_blk as u16,
                                no_pc: f_blk as u16,
                            },
                            (b_u16, (b_len - 2) as u16)
                        );
                    } else {
                        push_op!(
                            BcOp::ArrayGetI32CmpJump {
                                op_flags: encode_cmp_op(eff_op) | base_flags,
                                arr: arr as u16,
                                idx: idx as u16,
                                other: other as u16,
                                yes_pc: t_blk as u16,
                                no_pc: f_blk as u16,
                            },
                            (b_u16, (b_len - 2) as u16)
                        );
                    }
                    u16_pc_targets.push((t_blk, f_blk));
                    fused_tail = true;
                }

                if fused_tail {
                    // Already emitted fused tail op.
                } else if !typed {
                    debug_assert!(dst_dead);
                    push_op!(
                        BcOp::CmpJumpAny {
                            op_flags: encode_cmp_op(op) | base_flags,
                            a: a as u16,
                            b: b as u16,
                            yes_pc: t_blk as u32,
                            no_pc: f_blk as u32,
                        },
                        (b_u16, last_ii)
                    );
                } else if dst_dead {
                    let mut emitted_triangle = false;
                    if ir.exceptions_len == 0
                        && (base_flags & (CMP_YES_BACKEDGE | CMP_NO_BACKEDGE)) == 0
                        && t_blk > b_idx
                        && f_blk > b_idx
                    {
                        let tri = if t_blk == b_idx + 1
                            && f_blk == b_idx + 2
                            && pred_count[t_blk] == 1
                        {
                            Some((t_blk, f_blk, op))
                        } else if f_blk == b_idx + 1 && t_blk == b_idx + 2 && pred_count[f_blk] == 1
                        {
                            Some((f_blk, t_blk, invert_cmp_op(op)))
                        } else {
                            None
                        };
                        if let Some((arm, join, eff_op)) = tri {
                            if matches!(blocks[arm].terminator, IrTerm::Br { target } if target as usize == join)
                            {
                                let a_start = blocks[arm].insns_start as usize;
                                let a_end = a_start + blocks[arm].insns_len as usize;
                                let arm_body = &insns[a_start..a_end];
                                let signed_cmp_pair = a != b
                                    && is_int_reg(types, a)
                                    && is_int_reg(types, b)
                                    && !reg_is_u64(types, a)
                                    && !reg_is_u64(types, b);
                                let b_imm32 = signed_cmp_pair
                                    .then(|| block_consts[b as usize])
                                    .flatten()
                                    .and_then(|v| i32::try_from(v).ok());
                                let a_imm32 = signed_cmp_pair
                                    .then(|| block_consts[a as usize])
                                    .flatten()
                                    .and_then(|v| i32::try_from(v).ok());
                                let cmp_unsigned = base_flags & CMP_UNSIGNED;
                                if let Some(action) =
                                    match_triangle_arm(arm_body, types, &analysis, &block_consts)
                                {
                                    match action {
                                        TriangleAction::SetImm {
                                            dst: td,
                                            imm: v_imm,
                                        } => {
                                            if let Some(c_imm) = b_imm32 {
                                                mark_absorbed!(b);
                                                push_op!(
                                                    BcOp::SelectOpI64 {
                                                        op_flags: encode_cmp_op(eff_op)
                                                            | SELECT_MODE_IMM,
                                                        dst: td as u16,
                                                        a: a as u16,
                                                        b: td as u16,
                                                        cmp_imm: c_imm,
                                                        val_imm: v_imm,
                                                    },
                                                    (b_u16, last_ii)
                                                );
                                                skipped_blocks[arm] = true;
                                                emitted_triangle = true;
                                            } else if let Some(c_imm) = a_imm32 {
                                                mark_absorbed!(a);
                                                push_op!(
                                                    BcOp::SelectOpI64 {
                                                        op_flags: encode_cmp_op(flip_cmp_op(
                                                            eff_op
                                                        )) | CMP_IMM_SWAPPED
                                                            | SELECT_MODE_IMM,
                                                        dst: td as u16,
                                                        a: b as u16,
                                                        b: td as u16,
                                                        cmp_imm: c_imm,
                                                        val_imm: v_imm,
                                                    },
                                                    (b_u16, last_ii)
                                                );
                                                skipped_blocks[arm] = true;
                                                emitted_triangle = true;
                                            }
                                        }
                                        TriangleAction::SetReg { dst: td, src: val } => {
                                            push_op!(
                                                BcOp::SelectOpI64 {
                                                    op_flags: encode_cmp_op(eff_op)
                                                        | cmp_unsigned
                                                        | SELECT_MODE_REG,
                                                    dst: td as u16,
                                                    a: a as u16,
                                                    b: b as u16,
                                                    cmp_imm: 0,
                                                    val_imm: val as i32,
                                                },
                                                (b_u16, last_ii)
                                            );
                                            skipped_blocks[arm] = true;
                                            emitted_triangle = true;
                                        }
                                        TriangleAction::AddReg { dst: td, rhs } => {
                                            let wrap = if reg_is_i32(types, td) {
                                                CMP_WRAP_I32
                                            } else {
                                                0
                                            };
                                            if let Some(c_imm) = b_imm32 {
                                                mark_absorbed!(b);
                                                push_op!(
                                                    BcOp::SelectOpI64 {
                                                        op_flags: encode_cmp_op(eff_op)
                                                            | SELECT_MODE_ADD
                                                            | wrap,
                                                        dst: td as u16,
                                                        a: a as u16,
                                                        b: rhs as u16,
                                                        cmp_imm: c_imm,
                                                        val_imm: 0,
                                                    },
                                                    (b_u16, last_ii)
                                                );
                                                skipped_blocks[arm] = true;
                                                emitted_triangle = true;
                                            } else if let Some(c_imm) = a_imm32 {
                                                mark_absorbed!(a);
                                                push_op!(
                                                    BcOp::SelectOpI64 {
                                                        op_flags: encode_cmp_op(flip_cmp_op(
                                                            eff_op
                                                        )) | CMP_IMM_SWAPPED
                                                            | SELECT_MODE_ADD
                                                            | wrap,
                                                        dst: td as u16,
                                                        a: b as u16,
                                                        b: rhs as u16,
                                                        cmp_imm: c_imm,
                                                        val_imm: 0,
                                                    },
                                                    (b_u16, last_ii)
                                                );
                                                skipped_blocks[arm] = true;
                                                emitted_triangle = true;
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }

                    if !emitted_triangle {
                        let b_imm = (a != b && is_int_reg(types, a) && is_int_reg(types, b))
                            .then(|| block_consts[b as usize])
                            .flatten()
                            .and_then(|v| i16::try_from(v).ok());
                        let a_imm = (a != b && is_int_reg(types, a) && is_int_reg(types, b))
                            .then(|| block_consts[a as usize])
                            .flatten()
                            .and_then(|v| i16::try_from(v).ok());

                        if let Some(imm) = b_imm {
                            mark_absorbed!(b);
                            push_op!(
                                BcOp::CmpImmJumpI64 {
                                    op_flags: encode_cmp_op(op) | base_flags,
                                    src: a as u16,
                                    imm,
                                    yes_pc: t_blk as u32,
                                    no_pc: f_blk as u32,
                                },
                                (b_u16, last_ii)
                            );
                        } else if let Some(imm) = a_imm {
                            mark_absorbed!(a);
                            push_op!(
                                BcOp::CmpImmJumpI64 {
                                    op_flags: encode_cmp_op(flip_cmp_op(op))
                                        | base_flags
                                        | CMP_IMM_SWAPPED,
                                    src: b as u16,
                                    imm,
                                    yes_pc: t_blk as u32,
                                    no_pc: f_blk as u32,
                                },
                                (b_u16, last_ii)
                            );
                        } else {
                            push_op!(
                                BcOp::CmpJumpI64 {
                                    op_flags: encode_cmp_op(op) | base_flags,
                                    a: a as u16,
                                    b: b as u16,
                                    yes_pc: t_blk as u32,
                                    no_pc: f_blk as u32,
                                },
                                (b_u16, last_ii)
                            );
                        }
                    }
                } else {
                    block_consts[dst as usize] = None;
                    elidable_slot[dst as usize] = None;
                    push_op!(
                        BcOp::CmpSetJumpI64 {
                            op_flags: encode_cmp_op(op) | base_flags,
                            dst: dst as u16,
                            a: a as u16,
                            b: b as u16,
                            yes_pc: t_blk as u16,
                            no_pc: f_blk as u16,
                        },
                        (b_u16, last_ii)
                    );
                    u16_pc_targets.push((t_blk, f_blk));
                }
            } else if has_arith_backedge_tail {
                let IrTerm::Br { target } = blk.terminator else {
                    unreachable!()
                };
                let last_ii = (b_len - 1) as u16;
                match body[b_len - 1] {
                    IrInsn::Add { dst, a, b } => {
                        let b_imm = (a != b)
                            .then(|| block_consts[b as usize])
                            .flatten()
                            .and_then(|v| i32::try_from(v).ok());
                        let a_imm = (a != b)
                            .then(|| block_consts[a as usize])
                            .flatten()
                            .and_then(|v| i32::try_from(v).ok());
                        let op = if let Some(imm) = b_imm {
                            mark_absorbed!(b);
                            BcOp::AddImmBackedge {
                                add_flags: encode_add_flags(types, dst, a, b, false),
                                dst: dst as u16,
                                src: a as u16,
                                imm,
                                target_pc: target,
                            }
                        } else if let Some(imm) = a_imm {
                            mark_absorbed!(a);
                            BcOp::AddImmBackedge {
                                add_flags: encode_add_flags(types, dst, a, b, true),
                                dst: dst as u16,
                                src: b as u16,
                                imm,
                                target_pc: target,
                            }
                        } else {
                            BcOp::AddBackedge {
                                wrap_i32: reg_is_i32(types, dst),
                                dst: dst as u16,
                                a: a as u16,
                                b: b as u16,
                                target_pc: target,
                            }
                        };
                        block_consts[dst as usize] = None;
                        elidable_slot[dst as usize] = None;
                        push_op!(op, (b_u16, last_ii));
                    }
                    IrInsn::Sub { dst, a, b } => {
                        let b_imm = (a != b)
                            .then(|| block_consts[b as usize])
                            .flatten()
                            .and_then(|v| i32::try_from(v).ok());
                        block_consts[dst as usize] = None;
                        elidable_slot[dst as usize] = None;
                        if let Some(imm) = b_imm {
                            mark_absorbed!(b);
                            push_op!(
                                BcOp::SubImmBackedge {
                                    sub_flags: encode_sub_flags(types, dst, a, b),
                                    dst: dst as u16,
                                    src: a as u16,
                                    imm,
                                    target_pc: target,
                                },
                                (b_u16, last_ii)
                            );
                        } else {
                            push_op!(
                                BcOp::SubI64 {
                                    wrap_i32: reg_is_i32(types, dst),
                                    dst: dst as u16,
                                    a: a as u16,
                                    b: b as u16,
                                },
                                (b_u16, last_ii)
                            );
                            push_op!(BcOp::Backedge { target_pc: target }, (b_u16, b_len as u16));
                        }
                    }
                    _ => unreachable!(),
                }
            } else {
                match blk.terminator {
                    IrTerm::RetVoid => {
                        push_op!(BcOp::RetVoid, (b_u16, b_len as u16));
                    }
                    IrTerm::RetVal { reg } => {
                        // Only fuse a plain final call. An array-argument or
                        // conversion fold already owns a span of source instructions.
                        let tail = if ir.exceptions_len == 0 && code.len() > block_code_start {
                            match code.last().copied() {
                                Some(BcOp::Call {
                                    dst,
                                    site,
                                    block,
                                    ii,
                                }) if block == b_u16
                                    && u32::from(dst) == reg
                                    && !analysis.pinned[usize::from(dst)]
                                    && usize::from(ii) + 1 == b_len
                                    && !fused_array_arg_calls
                                        .last()
                                        .is_some_and(|a| a.0 == usize::from(site))
                                    && locs.last() == Some(&(block, ii))
                                    && matches!(body.last(), Some(IrInsn::Call { dst, .. }) if *dst == reg) =>
                                {
                                    Some(BcOp::CallRet {
                                        dst,
                                        site,
                                        block,
                                        ii,
                                    })
                                }
                                _ => None,
                            }
                        } else {
                            None
                        };
                        if let Some(op) = tail {
                            *code.last_mut()? = op;
                        } else {
                            push_op!(BcOp::RetVal { reg: reg as u16 }, (b_u16, b_len as u16));
                        }
                    }
                    IrTerm::Br { target } => {
                        let tgt = target as usize;
                        if tgt <= b_idx {
                            push_op!(BcOp::Backedge { target_pc: target }, (b_u16, b_len as u16));
                        } else if tgt == b_idx + 1 && code.len() > block_code_start {
                            // Non-empty block jumping forward to the immediately following block:
                            // sequential `pc.add(1)` falls straight through with zero jump op!
                        } else {
                            push_op!(BcOp::Jump { target_pc: target }, (b_u16, b_len as u16));
                        }
                    }
                    IrTerm::BrCond {
                        cond,
                        true_target,
                        false_target,
                    } => {
                        let flags = (if (true_target as usize) <= b_idx {
                            BRANCH_YES_BACKEDGE
                        } else {
                            0
                        }) | (if (false_target as usize) <= b_idx {
                            BRANCH_NO_BACKEDGE
                        } else {
                            0
                        });
                        push_op!(
                            BcOp::Branch {
                                flags,
                                cond: cond as u16,
                                yes_pc: true_target,
                                no_pc: false_target,
                            },
                            (b_u16, b_len as u16)
                        );
                    }
                    IrTerm::Throw { reg, linear_offset } => {
                        push_op!(
                            BcOp::Throw {
                                reg: reg as u16,
                                block: b_u16,
                                linear_offset,
                            },
                            (b_u16, b_len as u16)
                        );
                    }
                }
            }

            debug_assert!(code.len() > block_code_start);
        }

        // Compact out `ConstI64` slots that were absorbed into immediate operands.
        if any_dead {
            let mut remap = Vec::with_capacity(code.len() + 1);
            let mut live_count: u32 = 0;
            for &is_dead in &dead_code {
                remap.push(live_count);
                if !is_dead {
                    live_count = live_count.checked_add(1)?;
                }
            }
            remap.push(live_count);
            for s in &mut starts {
                *s = remap[*s as usize];
            }
            let mut write = 0usize;
            for read in 0..code.len() {
                if !dead_code[read] {
                    if write != read {
                        code[write] = code[read];
                        locs[write] = locs[read];
                    }
                    write += 1;
                }
            }
            code.truncate(write);
            locs.truncate(write);
            debug_assert!(starts.windows(2).all(|w| w[0] <= w[1]));
        }

        // If any u16-PC fused op target exceeds `u16::MAX`, fall back to generic loop.
        for &(t_blk, f_blk) in &u16_pc_targets {
            if u16::try_from(starts[t_blk]).is_err() || u16::try_from(starts[f_blk]).is_err() {
                return None;
            }
        }

        // Pass 2: patch block indices in branch ops to resolved target PCs.
        for op in &mut code {
            match op {
                BcOp::Jump { target_pc }
                | BcOp::Backedge { target_pc }
                | BcOp::AddImmBackedge { target_pc, .. }
                | BcOp::SubImmBackedge { target_pc, .. }
                | BcOp::AddBackedge { target_pc, .. } => {
                    *target_pc = starts[*target_pc as usize];
                }
                BcOp::Branch { yes_pc, no_pc, .. }
                | BcOp::CmpJumpI64 { yes_pc, no_pc, .. }
                | BcOp::CmpImmJumpI64 { yes_pc, no_pc, .. }
                | BcOp::CmpJumpAny { yes_pc, no_pc, .. } => {
                    *yes_pc = starts[*yes_pc as usize];
                    *no_pc = starts[*no_pc as usize];
                }
                BcOp::CmpSetJumpI64 { yes_pc, no_pc, .. }
                | BcOp::AddImmCmpJumpI64 { yes_pc, no_pc, .. }
                | BcOp::ArrayGetI32CmpJump { yes_pc, no_pc, .. }
                | BcOp::ArrayGetI32CmpImmJump { yes_pc, no_pc, .. } => {
                    *yes_pc = starts[*yes_pc as usize] as u16;
                    *no_pc = starts[*no_pc as usize] as u16;
                }
                _ => {}
            }
        }

        let call_sites = unsafe { ir.call_sites() };
        let call_plans: Box<[AtomicPtr<PreparedPlan>]> = (0..call_sites.len())
            .map(|_| AtomicPtr::new(core::ptr::null_mut()))
            .collect::<Vec<_>>()
            .into_boxed_slice();
        let vcall_leaf_pics: Box<[VCallLeafPic]> = vcall_sites
            .iter()
            .map(|vs| {
                let arg = if vs.has_forwarded_mta != 0
                    || vs.mta.len != 0
                    || vs.str_intrinsic != IrStrIntrinsic::None
                    || vs.ic_ptr.is_null()
                {
                    VCALL_ARG_INELIGIBLE
                } else {
                    match vs.args.len {
                        0 => VCALL_ARG_NONE,
                        1 if !vs.args.ptr.is_null() => {
                            let r = unsafe { *vs.args.ptr };
                            if r < ir.max_reg && r < u32::from(VCALL_ARG_INELIGIBLE) {
                                r as u16
                            } else {
                                VCALL_ARG_INELIGIBLE
                            }
                        }
                        _ => VCALL_ARG_INELIGIBLE,
                    }
                };
                VCallLeafPic::new(arg)
            })
            .collect();
        let call_fasts: Box<[CallFastSlot]> = call_sites
            .iter()
            .map(|cs| {
                let (recv, arg1) = if cs.has_forwarded_mta == 0
                    && cs.mta.len == 0
                    && cs.str_intrinsic == IrStrIntrinsic::None
                    && cs.direct_reader.entry.is_null()
                    && cs.args.len == 2
                    && !cs.args.ptr.is_null()
                {
                    let args = unsafe { cs.args.as_slice() };
                    let r0 = args[0];
                    let r1 = args[1];
                    if r0 < ir.max_reg
                        && r1 < ir.max_reg
                        && r0 < u32::from(CALL_FAST_INELIGIBLE)
                        && r1 < u32::from(CALL_FAST_INELIGIBLE)
                    {
                        (r0 as u16, r1 as u16)
                    } else {
                        (CALL_FAST_INELIGIBLE, CALL_FAST_INELIGIBLE)
                    }
                } else {
                    (CALL_FAST_INELIGIBLE, CALL_FAST_INELIGIBLE)
                };
                CallFastSlot {
                    mono: AtomicU64::new(MONO_EMPTY),
                    ready_ptr: AtomicPtr::new(core::ptr::null_mut()),
                    epoch_ptr: AtomicPtr::new(core::ptr::null_mut()),
                    amb_ptr: AtomicPtr::new(core::ptr::null_mut()),
                    kind: AtomicU8::new(CALL_FAST_NONE),
                    tail_flags: 0,
                    recv,
                    arg1,
                    tail_dst: 0,
                }
            })
            .collect::<Vec<_>>()
            .into_boxed_slice();
        let mut call_fasts = call_fasts;
        for (site_idx, tail_flags, tail_dst) in fused_call_tails {
            if let Some(cf) = call_fasts.get_mut(site_idx) {
                cf.tail_flags = tail_flags;
                cf.tail_dst = tail_dst;
            }
        }
        for (site_idx, arr_u16, idx_u16) in fused_array_arg_calls {
            if let Some(cf) = call_fasts.get_mut(site_idx) {
                cf.tail_flags = CALL_FAST_HAS_ARRAY_ARG;
                cf.arg1 = arr_u16;
                cf.tail_dst = idx_u16;
            }
        }

        let aux_sites = unsafe { ir.aux_sites() };
        let has_obj_new = aux_sites
            .iter()
            .any(|s| matches!(s, z42_rs::engine::ir::IrAuxSite::ObjNew { .. }));
        let obj_new_fasts: Box<[ObjNewFastSlot]> = if has_obj_new {
            aux_sites
                .iter()
                .map(|s| match *s {
                    z42_rs::engine::ir::IrAuxSite::ObjNew {
                        args,
                        object_args_raw,
                        site_ptr,
                        ctor_known,
                        stack_alloc,
                        ..
                    } if object_args_raw.is_null()
                        && !site_ptr.is_null()
                        && stack_alloc == 0
                        && (ctor_known & 2) == 0 =>
                    {
                        ObjNewFastSlot::new(site_ptr, args)
                    }
                    _ => ObjNewFastSlot::empty(),
                })
                .collect()
        } else {
            Box::new([])
        };

        Some(Box::new(Self {
            starts: starts.into_boxed_slice(),
            code: code.into_boxed_slice(),
            locs: locs.into_boxed_slice(),
            call_plans,
            vcall_leaf_pics,
            call_fasts,
            obj_new_fasts,
            min_regs: ir.max_reg as u16,
        }))
    }
}

fn load_add(
    load: &IrInsn,
    add: &IrInsn,
    types: &[IrType],
    analysis: &IrAnalysis,
) -> Option<(BcOp, usize, usize)> {
    let IrInsn::Add { dst, a, b } = *add else {
        return None;
    };
    let t = match *load {
        IrInsn::ArrayGet { dst, erased: 0, .. } | IrInsn::FieldGet { dst, .. } => dst,
        _ => return None,
    };
    if a == b
        || (a != t && b != t)
        || analysis.pinned[t as usize]
        || analysis.defs[t as usize] != 1
        || analysis.uses[t as usize] != 1
        || !is_int_reg(types, dst)
        || !is_int_reg(types, a)
        || !is_int_reg(types, b)
        || reg_is_u64(types, a)
        || reg_is_u64(types, b)
    {
        return None;
    }
    let acc = if a == t { b as u16 } else { a as u16 };
    let wrap_i32 = reg_is_i32(types, dst);
    let dst = dst as u16;
    let op = match (*load, types.get(t as usize)?) {
        (IrInsn::ArrayGet { arr, idx, .. }, IrType::I32) => BcOp::ArrayGetI32AddI64 {
            wrap_i32,
            dst,
            acc,
            arr: arr as u16,
            idx: idx as u16,
        },
        (IrInsn::ArrayGet { arr, idx, .. }, IrType::I64) => BcOp::ArrayGetI64Add {
            wrap_i32,
            dst,
            acc,
            arr: arr as u16,
            idx: idx as u16,
        },
        (IrInsn::FieldGet { obj, ic_ptr, .. }, IrType::I32 | IrType::I64) if !ic_ptr.is_null() => {
            BcOp::FieldGetAdd {
                wrap_i32,
                dst,
                acc,
                obj: obj as u16,
                ic_ptr,
            }
        }
        _ => return None,
    };
    Some((op, t as usize, usize::from(dst)))
}
