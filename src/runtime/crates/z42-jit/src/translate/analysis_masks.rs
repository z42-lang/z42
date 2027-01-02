//! Register definition/use counting and prologue null-init / GC root mask dataflow.

use super::analysis::for_each_insn_read;
use z42_rs::engine::ir::{
    IrAuxSite, IrBlock, IrCallSite, IrException, IrInsn, IrTerm, IrType, IrVCallSite,
};

/// Compute `(addr_taken_regs, may_hold_ref)`:
/// - `addr_taken_regs[r]` is true iff `LoadLocalAddr { slot: r, .. }` appears anywhere in `insns`.
/// - `may_hold_ref[r]` is true iff `r` is produced by `LoadLocalAddr`, `LoadElemAddr`, or
///   `LoadFieldAddr` (or transitively copied via `Copy`) so inline direct-call ICs avoid
///   bypassing `call_entry`'s `CopyIn`/`WriteBack` protocol.
pub(super) fn compute_ref_and_addr_regs(max_reg: usize, insns: &[IrInsn]) -> (Vec<bool>, Vec<bool>) {
    let n = max_reg + 1;
    let mut addr_taken = vec![false; n];
    let mut may_hold_ref = vec![false; n];
    for instr in insns {
        match *instr {
            IrInsn::LoadLocalAddr { dst, slot } => {
                if let Some(s) = addr_taken.get_mut(slot as usize) {
                    *s = true;
                }
                if let Some(d) = may_hold_ref.get_mut(dst as usize) {
                    *d = true;
                }
            }
            IrInsn::LoadElemAddr { dst, .. } | IrInsn::LoadFieldAddr { dst, .. } => {
                if let Some(d) = may_hold_ref.get_mut(dst as usize) {
                    *d = true;
                }
            }
            _ => {}
        }
    }
    if may_hold_ref.iter().any(|&b| b) {
        let mut changed = true;
        while changed {
            changed = false;
            for instr in insns {
                if let IrInsn::Copy { dst, src } = *instr {
                    if may_hold_ref.get(src as usize).copied().unwrap_or(false)
                        && !may_hold_ref.get(dst as usize).copied().unwrap_or(true)
                    {
                        may_hold_ref[dst as usize] = true;
                        changed = true;
                    }
                }
            }
        }
    }
    (addr_taken, may_hold_ref)
}

/// Count per-register definitions and reads across the function (instructions, terminators,
/// exception catch registers, and implicit exit writebacks of mutated parameter slots).
#[allow(clippy::too_many_arguments)]
pub(super) fn compute_reg_counts(
    max_reg: usize,
    first_local: usize,
    blocks: &[IrBlock],
    insns: &[IrInsn],
    exceptions: &[IrException],
    call_sites: &[IrCallSite],
    vcall_sites: &[IrVCallSite],
    aux_sites: &[IrAuxSite],
) -> (Vec<u32>, Vec<u32>) {
    let mut defs = vec![0u32; max_reg + 1];
    let mut uses = vec![0u32; max_reg + 1];
    let mut mark_use = |r: u32| {
        if let Some(slot) = uses.get_mut(r as usize) {
            *slot = slot.saturating_add(1);
        }
    };
    for ex in exceptions {
        if let Some(slot) = defs.get_mut(ex.catch_reg as usize) {
            *slot = slot.saturating_add(1);
        }
    }
    for block in blocks {
        let start = block.insns_start as usize;
        let end = start.saturating_add(block.insns_len as usize).min(insns.len());
        for instr in &insns[start..end] {
            if let Some(d) = instr.written_reg() {
                if let Some(slot) = defs.get_mut(d as usize) {
                    *slot = slot.saturating_add(1);
                }
                if (d as usize) < first_local {
                    mark_use(d);
                }
            }
            if let IrInsn::LoadLocalAddr { slot, .. } = *instr {
                if let Some(d) = defs.get_mut(slot as usize) {
                    *d = d.saturating_add(2);
                }
                mark_use(slot);
            }
            for_each_insn_read(instr, call_sites, vcall_sites, aux_sites, &mut mark_use);
        }
        match block.terminator {
            IrTerm::RetVal { reg }
            | IrTerm::Throw { reg, .. }
            | IrTerm::BrCond { cond: reg, .. } => {
                mark_use(reg);
            }
            IrTerm::RetVoid | IrTerm::Br { .. } => {}
        }
    }
    (defs, uses)
}

/// Mark every register read by an instruction/terminator or implicitly read back on exit
/// (`ref` parameter writeback for mutated parameter slots `< first_local`).
pub(super) fn compute_reg_reads(
    max_reg: usize,
    first_local: usize,
    blocks: &[IrBlock],
    insns: &[IrInsn],
    call_sites: &[IrCallSite],
    vcall_sites: &[IrVCallSite],
    aux_sites: &[IrAuxSite],
) -> Vec<bool> {
    let mut reads = vec![false; max_reg + 1];
    let mut mark = |r: u32| {
        if let Some(slot) = reads.get_mut(r as usize) {
            *slot = true;
        }
    };
    for block in blocks {
        let start = block.insns_start as usize;
        let end = start.saturating_add(block.insns_len as usize).min(insns.len());
        for instr in &insns[start..end] {
            if let Some(d) = instr.written_reg() {
                if (d as usize) < first_local {
                    mark(d);
                }
            }
            for_each_insn_read(instr, call_sites, vcall_sites, aux_sites, &mut mark);
        }
        match block.terminator {
            IrTerm::RetVal { reg }
            | IrTerm::Throw { reg, .. }
            | IrTerm::BrCond { cond: reg, .. } => {
                mark(reg);
            }
            IrTerm::RetVoid | IrTerm::Br { .. } => {}
        }
    }
    reads
}

/// True iff `instr` can only ever write a non-GC scalar value (`I64`, `F64`, `Bool`, `Char`,
/// or `Null`) regardless of dynamic operand types (never an `ObjRef`, `ArrRef`, `Str`,
/// `Closure`, or `StructRefHeap`).
#[inline]
fn insn_guaranteed_non_gc_producer(instr: &IrInsn) -> bool {
    use IrInsn as I;
    match *instr {
        I::ConstI32 { .. }
        | I::ConstI64 { .. }
        | I::ConstF64 { .. }
        | I::ConstBool { .. }
        | I::ConstChar { .. }
        | I::ConstNull { .. }
        | I::ArrayLen { .. }
        | I::IsInstance { .. }
        | I::Not { .. }
        | I::And { .. }
        | I::Or { .. }
        | I::Eq { .. }
        | I::Ne { .. }
        | I::Lt { .. }
        | I::Le { .. }
        | I::Gt { .. }
        | I::Ge { .. }
        | I::Sub { .. }
        | I::Mul { .. }
        | I::Div { .. }
        | I::Rem { .. }
        | I::BitAnd { .. }
        | I::BitOr { .. }
        | I::BitXor { .. }
        | I::BitNot { .. }
        | I::Shl { .. }
        | I::Shr { .. }
        | I::Neg { .. }
        | I::StructFieldGetPrim { .. } => true,
        // `type_tag::BOOL` (0x01) ..= `type_tag::CHAR` (0x0C); excludes `STR` (0x0D) and refs.
        I::Convert { to_tag, .. } => (0x01..=0x0C).contains(&to_tag),
        _ => false,
    }
}

/// Compute tight `(null_mask, gc_local_mask)` over `first_local..frame_len` (`frame_len <= 128`).
///
/// Always maintains `gc_local_mask ⊆ null_mask` so every slot scanned by GC is initialized to
/// `TAG_NULL` before the entry safepoint. Omits locals that are:
/// - promoted to Cranelift SSA variables,
/// - fused comparison `Bool` registers never stored to memory,
/// - never read (and not address-taken / catch-bound), or
/// - proven to only ever be written by guaranteed non-GC scalar producers (excluded from
///   `gc_local_mask`, and also excluded from `null_mask` when definitely assigned before every read).
#[allow(clippy::too_many_arguments)]
pub(super) fn compute_local_null_and_gc_masks(
    rt: &[IrType],
    first_local: usize,
    frame_len: usize,
    promoted: &[bool],
    bool_mem_needed: &[bool],
    reg_reads: &[bool],
    blocks: &[IrBlock],
    insns: &[IrInsn],
    exceptions: &[IrException],
    call_sites: &[IrCallSite],
    vcall_sites: &[IrVCallSite],
    aux_sites: &[IrAuxSite],
) -> (u128, u128) {
    debug_assert!(frame_len <= 128);
    let nb = blocks.len();
    if nb == 0 || first_local >= frame_len {
        return (0, 0);
    }

    let param_mask: u128 = if first_local >= 128 {
        u128::MAX
    } else {
        (1u128 << first_local) - 1
    };

    let mut addr_taken: u128 = 0;
    let mut catch_regs: u128 = 0;
    let mut has_def: u128 = 0;
    let mut maybe_gc_def: u128 = 0;
    for ex in exceptions {
        let r = ex.catch_reg as usize;
        if r < frame_len {
            catch_regs |= 1u128 << r;
        }
    }

    let mut gen: Vec<u128> = vec![0; nb];
    let mut succs: Vec<[usize; 2]> = vec![[usize::MAX; 2]; nb];
    let mut succ_lens: Vec<u8> = vec![0; nb];
    let mut preds: Vec<Vec<usize>> = vec![Vec::new(); nb];
    let mut ex_preds: Vec<Vec<(usize, u32)>> = vec![Vec::new(); nb];

    for (bi, block) in blocks.iter().enumerate() {
        let start = block.insns_start as usize;
        let end = start.saturating_add(block.insns_len as usize).min(insns.len());
        let mut blk_gen: u128 = 0;
        for instr in &insns[start..end] {
            if let IrInsn::LoadLocalAddr { slot, .. } = *instr {
                if (slot as usize) < frame_len {
                    addr_taken |= 1u128 << slot;
                }
            }
            if let Some(d) = instr.written_reg() {
                if (d as usize) < frame_len {
                    let bit = 1u128 << d;
                    blk_gen |= bit;
                    has_def |= bit;
                    if !insn_guaranteed_non_gc_producer(instr) {
                        maybe_gc_def |= bit;
                    }
                }
            }
        }
        gen[bi] = blk_gen;
        match block.terminator {
            IrTerm::Br { target } => {
                let t = target as usize;
                if t < nb {
                    succs[bi][0] = t;
                    succ_lens[bi] = 1;
                    preds[t].push(bi);
                }
            }
            IrTerm::BrCond {
                true_target,
                false_target,
                ..
            } => {
                let t = true_target as usize;
                let f = false_target as usize;
                let mut len = 0usize;
                if t < nb {
                    succs[bi][len] = t;
                    len += 1;
                    preds[t].push(bi);
                }
                if f < nb && f != t {
                    succs[bi][len] = f;
                    len += 1;
                    preds[f].push(bi);
                }
                succ_lens[bi] = len as u8;
            }
            IrTerm::RetVoid | IrTerm::RetVal { .. } | IrTerm::Throw { .. } => {}
        }
        for ex in exceptions {
            let s = ex.try_start_block as usize;
            let e = ex.try_end_block as usize;
            let c = ex.catch_block as usize;
            if bi >= s && bi < e && c < nb {
                ex_preds[c].push((bi, ex.catch_reg));
            }
        }
    }

    // Reachability from entry block 0 (normal + exception edges).
    let mut reachable = vec![false; nb];
    let mut ex_succs: Vec<Vec<usize>> = vec![Vec::new(); nb];
    for (c, list) in ex_preds.iter().enumerate() {
        for &(tb, _) in list {
            ex_succs[tb].push(c);
        }
    }
    let mut work = vec![0usize];
    reachable[0] = true;
    while let Some(u) = work.pop() {
        for i in 0..(succ_lens[u] as usize) {
            let v = succs[u][i];
            if !reachable[v] {
                reachable[v] = true;
                work.push(v);
            }
        }
        for &c in &ex_succs[u] {
            if !reachable[c] {
                reachable[c] = true;
                work.push(c);
            }
        }
    }

    // Forward must-def dataflow (meet = intersection).
    let mut in_def: Vec<u128> = vec![u128::MAX; nb];
    let mut out_def: Vec<u128> = vec![u128::MAX; nb];
    in_def[0] = param_mask;
    out_def[0] = param_mask | gen[0];
    let mut changed = true;
    while changed {
        changed = false;
        for bi in 1..nb {
            if !reachable[bi] {
                continue;
            }
            let mut m = u128::MAX;
            for &p in &preds[bi] {
                if reachable[p] {
                    m &= out_def[p];
                }
            }
            for &(tb, creg) in &ex_preds[bi] {
                if reachable[tb] {
                    let cbit = if (creg as usize) < frame_len {
                        1u128 << creg
                    } else {
                        0
                    };
                    m &= in_def[tb] | cbit;
                }
            }
            if m != in_def[bi] {
                in_def[bi] = m;
                out_def[bi] = m | gen[bi];
                changed = true;
            }
        }
    }

    // Record reads that may occur before a definition.
    let mut may_read_before_def: u128 = 0;
    for (bi, block) in blocks.iter().enumerate() {
        if !reachable[bi] {
            continue;
        }
        let start = block.insns_start as usize;
        let end = start.saturating_add(block.insns_len as usize).min(insns.len());
        let mut cur = in_def[bi];
        for instr in &insns[start..end] {
            for_each_insn_read(instr, call_sites, vcall_sites, aux_sites, |u| {
                let ui = u as usize;
                if ui < frame_len && (cur & (1u128 << ui)) == 0 {
                    may_read_before_def |= 1u128 << ui;
                }
            });
            if let Some(d) = instr.written_reg() {
                let di = d as usize;
                if di < frame_len {
                    cur |= 1u128 << di;
                }
            }
        }
        let term_read = match block.terminator {
            IrTerm::RetVal { reg }
            | IrTerm::BrCond { cond: reg, .. }
            | IrTerm::Throw { reg, .. } => Some(reg),
            IrTerm::RetVoid | IrTerm::Br { .. } => None,
        };
        if let Some(u) = term_read {
            let ui = u as usize;
            if ui < frame_len && (cur & (1u128 << ui)) == 0 {
                may_read_before_def |= 1u128 << ui;
            }
        }
    }

    let mut null_mask: u128 = 0;
    let mut gc_local_mask: u128 = 0;
    for r in first_local..frame_len {
        let bit = 1u128 << r;
        let is_prom = promoted.get(r).copied().unwrap_or(false);
        let is_fused_bool = !bool_mem_needed.get(r).copied().unwrap_or(true)
            && rt.get(r).copied() == Some(IrType::Bool);
        let pinned = ((addr_taken | catch_regs) & bit) != 0;
        let is_dead = !pinned && !reg_reads.get(r).copied().unwrap_or(true);
        if is_prom || is_fused_bool || is_dead {
            continue;
        }
        if !pinned && (has_def & bit) != 0 && (maybe_gc_def & bit) == 0 {
            if (may_read_before_def & bit) != 0 {
                null_mask |= bit;
            }
            continue;
        }
        null_mask |= bit;
        gc_local_mask |= bit;
    }

    (null_mask, gc_local_mask)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn should_enable_direct_call_ic(
    is_aot: bool,
    has_call_or_obj_new: bool,
    func_name: &str,
    max_reg: u32,
    blocks: &[IrBlock],
    in_loop: &[bool],
    is_throw_block: &[bool],
    insns: &[IrInsn],
    call_sites: &[IrCallSite],
    vcall_sites: &[IrVCallSite],
    aux_sites: &[IrAuxSite],
) -> (bool, bool) {
    use z42_rs::engine::ir::IrStrIntrinsic;
    if is_aot || !cfg!(target_pointer_width = "64") || !has_call_or_obj_new {
        return (false, false);
    }
    let mut direct_call_candidates = 0usize;
    let mut max_calls_in_block = 0usize;
    let mut has_hot_direct_call = false;
    for (bi, blk) in blocks.iter().enumerate() {
        if is_throw_block[bi] {
            continue;
        }
        let start = blk.insns_start as usize;
        let end = start + blk.insns_len as usize;
        let mut blk_calls = 0usize;
        for insn in &insns[start..end] {
            match *insn {
                IrInsn::Call { dst, site } => {
                    let cs = call_sites[site as usize];
                    let args_slice = unsafe { cs.args.as_slice() };
                    if cs.mta.len == 0
                        && cs.direct_reader.entry.is_null()
                        && cs.str_intrinsic == IrStrIntrinsic::None
                        && args_slice.len() <= 8
                        && dst <= max_reg
                        && args_slice.iter().all(|&r| r <= max_reg)
                    {
                        direct_call_candidates += 1;
                        blk_calls += 1;
                        if in_loop[bi] || unsafe { cs.func.as_str() } == func_name {
                            has_hot_direct_call = true;
                        }
                    }
                }
                IrInsn::VCall { dst, obj, site } => {
                    let vs = vcall_sites[site as usize];
                    let args_slice = unsafe { vs.args.as_slice() };
                    if vs.mta.len == 0
                        && vs.str_intrinsic == IrStrIntrinsic::None
                        && !vs.ic_ptr.is_null()
                        && args_slice.len() <= 7
                        && dst <= max_reg
                        && obj <= max_reg
                        && args_slice.iter().all(|&r| r <= max_reg)
                    {
                        direct_call_candidates += 1;
                        blk_calls += 1;
                        if in_loop[bi] {
                            has_hot_direct_call = true;
                        }
                    }
                }
                IrInsn::ObjNew { dst, site } => {
                    if let IrAuxSite::ObjNew {
                        args,
                        object_args_raw,
                        site_ptr,
                        ctor_known,
                        stack_alloc,
                        ..
                    } = aux_sites[site as usize]
                    {
                        let args_slice = unsafe { args.as_slice() };
                        if object_args_raw.is_null()
                            && !site_ptr.is_null()
                            && stack_alloc == 0
                            && (ctor_known & 2) == 0
                            && (!args_slice.is_empty() || (ctor_known & 1) != 0)
                            && args_slice.len() <= 7
                            && dst <= max_reg
                            && args_slice.iter().all(|&r| r <= max_reg)
                        {
                            direct_call_candidates += 1;
                            if in_loop[bi] {
                                has_hot_direct_call = true;
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        if blk_calls > max_calls_in_block {
            max_calls_in_block = blk_calls;
        }
    }
    let allow_non_loop_direct_calls =
        direct_call_candidates <= 4 || (direct_call_candidates <= 12 && max_calls_in_block <= 2);
    let enable =
        has_hot_direct_call || (allow_non_loop_direct_calls && direct_call_candidates > 0);
    (enable, allow_non_loop_direct_calls)
}
