//! Loop-invariant hoists computed once in the entry block: array data
//! ptr/len/width and field cells (`field_ic`'s guard, evaluated once).

use super::*;
use core::ffi::c_void;
use cranelift_codegen::ir::{FuncRef, Value};
use cranelift_frontend::Variable;
use std::collections::{HashMap, HashSet};
use z42_rs::engine::layout::{PackedArrayMode, VmLayout};
use z42_rs::engine::ir::{IrBlock, IrException, IrInsn, IrType, IrTerm};

#[allow(clippy::too_many_arguments)]
pub(super) fn emit_hoists_into(
    builder: &mut FunctionBuilder,
    rt: &[IrType],
    blocks: &[IrBlock],
    in_loop: &[bool],
    insns: &[IrInsn],
    strs: &[AbiStr],
    layout: &VmLayout,
    ptr: cranelift_codegen::ir::Type,
    frame_val: Value,
    ctx_val: Value,
    regs_base: Value,
    written: &HashSet<u32>,
    hr_array_data_opt: Option<FuncRef>,
    hr_array_ref_data: Option<FuncRef>,
    ref_stores_inline: bool,
    inline_packed: bool,
    hoisted_arrays: &mut HashMap<u32, (Value, Value, Value)>,
    hoisted_fields: &mut super::field_ic::HoistedFields,
    hoisted_ref_arrays: &mut HashMap<u32, (Value, Value, Value)>,
) {
    if !in_loop.iter().any(|&b| b) {
        return;
    }

    if let Some(hr_opt) = hr_array_data_opt {
        let mut candidates: Vec<u32> = Vec::new();
        let mut mode_map: HashMap<u32, Option<PackedArrayMode>> = HashMap::new();
        let mut get_mode_map: HashMap<u32, Option<PackedArrayMode>> = HashMap::new();
        let consider = |arr: u32,
                        mode_opt: Option<PackedArrayMode>,
                        idx_ok: bool,
                        is_get: bool,
                        candidates: &mut Vec<u32>,
                        mode_map: &mut HashMap<u32, Option<PackedArrayMode>>,
                        get_mode_map: &mut HashMap<u32, Option<PackedArrayMode>>| {
            let Some(mode) = mode_opt else { return };
            if !idx_ok || written.contains(&arr) || hoisted_arrays.contains_key(&arr) {
                return;
            }
            match mode_map.get_mut(&arr) {
                None => {
                    candidates.push(arr);
                    mode_map.insert(arr, Some(mode));
                }
                Some(existing) => {
                    if *existing != Some(mode) {
                        *existing = None;
                    }
                }
            }
            if is_get {
                match get_mode_map.get_mut(&arr) {
                    None => {
                        get_mode_map.insert(arr, Some(mode));
                    }
                    Some(existing) => {
                        if *existing != Some(mode) {
                            *existing = None;
                        }
                    }
                }
            }
        };
        for (bi, b) in blocks.iter().enumerate() {
            if !in_loop[bi] {
                continue;
            }
            let start = b.insns_start as usize;
            let end = start.saturating_add(b.insns_len as usize).min(insns.len());
            for ins in &insns[start..end] {
                match *ins {
                    IrInsn::ArrayGet { dst, arr, idx, .. } => consider(
                        arr,
                        arr_prim_elem(rt, dst).map(|(_, m)| m),
                        idx_int_ok(rt, idx),
                        true,
                        &mut candidates,
                        &mut mode_map,
                        &mut get_mode_map,
                    ),
                    IrInsn::ArraySet { arr, idx, val } => consider(
                        arr,
                        arr_prim_elem(rt, val).map(|(_, m)| m),
                        idx_int_ok(rt, idx),
                        false,
                        &mut candidates,
                        &mut mode_map,
                        &mut get_mode_map,
                    ),
                    _ => {}
                }
            }
        }
        let loop_has_vcall = inline_packed
            && blocks.iter().enumerate().any(|(bi, b)| {
                if !in_loop[bi] {
                    return false;
                }
                let start = b.insns_start as usize;
                let end = start.saturating_add(b.insns_len as usize).min(insns.len());
                insns[start..end].iter().any(|ins| {
                    matches!(ins, IrInsn::VCall { .. } | IrInsn::CallIndirect { .. })
                })
            });
        candidates.sort_unstable();
        for arr in candidates {
            // Skip hoisting if two ArrayGets on the same array expect different element widths.
            if matches!(get_mode_map.get(&arr), Some(None)) {
                continue;
            }
            #[cfg(target_pointer_width = "64")]
            if loop_has_vcall {
                if let Some(Some(mode)) = mode_map.get(&arr).copied() {
                    let vals = emit_inline_packed_array_mode(
                        builder, layout, ptr, regs_base, arr, mode, None,
                    );
                    hoisted_arrays.insert(arr, vals);
                    continue;
                }
            }
            let _ = loop_has_vcall;
            use cranelift_codegen::ir::{StackSlotData, StackSlotKind};
            let ss_ptr =
                builder.create_sized_stack_slot(StackSlotData::new(StackSlotKind::ExplicitSlot, 8, 3));
            let ss_len =
                builder.create_sized_stack_slot(StackSlotData::new(StackSlotKind::ExplicitSlot, 8, 3));
            let ss_width =
                builder.create_sized_stack_slot(StackSlotData::new(StackSlotKind::ExplicitSlot, 8, 3));
            let ptr_addr = builder.ins().stack_addr(ptr, ss_ptr, 0);
            let len_addr = builder.ins().stack_addr(ptr, ss_len, 0);
            let width_addr = builder.ins().stack_addr(ptr, ss_width, 0);
            let a_c = builder.ins().iconst(types::I32, arr as i64);
            builder.ins().call(
                hr_opt,
                &[frame_val, ctx_val, a_c, ptr_addr, len_addr, width_addr],
            );
            let dptr = builder.ins().stack_load(ptr, ptr, ss_ptr, 0);
            let mut dlen = builder.ins().stack_load(ptr, types::I64, ss_len, 0);
            let mut dwidth = builder.ins().stack_load(ptr, types::I64, ss_width, 0);
            if let Some(Some(gmode)) = get_mode_map.get(&arr).copied() {
                let expected_w = 1i64 << gmode.shift();
                let w_ok = builder.ins().icmp_imm_s(IntCC::Equal, dwidth, expected_w);
                let zero = builder.ins().iconst(types::I64, 0);
                dlen = builder.ins().select(w_ok, dlen, zero);
                dwidth = builder.ins().select(w_ok, dwidth, zero);
            }
            hoisted_arrays.insert(arr, (dptr, dlen, dwidth));
        }
    }

    hoist_fields(
        builder,
        rt,
        blocks,
        in_loop,
        insns,
        strs,
        layout,
        ptr,
        regs_base,
        written,
        ref_stores_inline,
        hoisted_fields,
    );

    if let Some(hr_ref) = hr_array_ref_data {
        let mut cands: Vec<u32> = Vec::new();
        for (bi, b) in blocks.iter().enumerate() {
            if !in_loop[bi] {
                continue;
            }
            let start = b.insns_start as usize;
            let end = start.saturating_add(b.insns_len as usize).min(insns.len());
            for ins in &insns[start..end] {
                if let IrInsn::ArrayGet { dst, arr, idx, .. } = *ins {
                    if arr_prim_elem(rt, dst).is_none()
                        && arr_ref_elem(rt, dst)
                        && idx_int_ok(rt, idx)
                        && !written.contains(&arr)
                        && !hoisted_ref_arrays.contains_key(&arr)
                        && !cands.contains(&arr)
                    {
                        cands.push(arr);
                    }
                }
            }
        }
        cands.sort_unstable();
        for arr in cands {
            hoisted_ref_arrays.insert(
                arr,
                ref_array_data(builder, ptr, frame_val, ctx_val, hr_ref, arr),
            );
        }
    }
}

/// True when the end of `blocks[0]` strictly dominates all loop blocks (`blocks[1..]`)
/// and `blocks[0]` is neither part of a loop nor covered by an exception handler that
/// could bypass the end of `blocks[0]`.
pub(super) fn can_hoist_after_entry(
    blocks: &[IrBlock],
    in_loop: &[bool],
    exceptions: &[IrException],
) -> bool {
    blocks.len() > 1
        && !in_loop[0]
        && in_loop[1..].iter().any(|&b| b)
        && find_handler_entries(exceptions, 0).is_empty()
}

/// Registers that may be mutated inside the function: direct destinations,
/// `LoadLocalAddr` slots (aliased via `ref`/`out`), and exception `catch_reg`s.
pub(super) fn collect_mutated_regs(
    insns: &[IrInsn],
    exceptions: &[IrException],
) -> HashSet<u32> {
    let mut w = HashSet::new();
    for ins in insns {
        if let Some(d) = ins.written_reg() {
            w.insert(d);
        }
        if let IrInsn::LoadLocalAddr { slot, .. } = *ins {
            w.insert(slot);
        }
    }
    w.extend(exceptions.iter().map(|e| e.catch_reg));
    w
}

/// Registers that may be mutated after `blocks[0]` completes: direct destinations
/// in `blocks[1..]`, `LoadLocalAddr` slots anywhere in the function (an address
/// taken in `blocks[0]` may still be written through inside a loop), and any
/// exception `catch_reg`.
pub(super) fn collect_mutated_regs_after_entry(
    blocks: &[IrBlock],
    insns: &[IrInsn],
    exceptions: &[IrException],
) -> HashSet<u32> {
    let mut w = HashSet::new();
    for b in blocks.iter().skip(1) {
        let start = b.insns_start as usize;
        let end = start.saturating_add(b.insns_len as usize).min(insns.len());
        for ins in &insns[start..end] {
            if let Some(d) = ins.written_reg() {
                w.insert(d);
            }
        }
    }
    for ins in insns {
        if let IrInsn::LoadLocalAddr { slot, .. } = *ins {
            w.insert(slot);
        }
    }
    w.extend(exceptions.iter().map(|e| e.catch_reg));
    w
}

/// Blocks inside a loop: every block between a backward branch's target and its source.
pub(super) fn loop_blocks(blocks: &[IrBlock]) -> Vec<bool> {
    let mut in_loop = vec![false; blocks.len()];
    for (s, b) in blocks.iter().enumerate() {
        let mut mark = |t: usize| {
            if t <= s && t < in_loop.len() {
                in_loop[t..=s].iter_mut().for_each(|x| *x = true);
            }
        };
        match b.terminator {
            IrTerm::Br { target } => mark(target as usize),
            IrTerm::BrCond {
                true_target,
                false_target,
                ..
            } => {
                mark(true_target as usize);
                mark(false_target as usize);
            }
            _ => {}
        }
    }
    in_loop
}

#[allow(clippy::too_many_arguments)]
fn hoist_fields(
    builder: &mut FunctionBuilder,
    rt: &[IrType],
    blocks: &[IrBlock],
    in_loop: &[bool],
    insns: &[IrInsn],
    strs: &[AbiStr],
    layout: &VmLayout,
    ptr: cranelift_codegen::ir::Type,
    regs_base: Value,
    written: &HashSet<u32>,
    ref_stores_inline: bool,
    map: &mut super::field_ic::HoistedFields,
) {
    use super::field_ic::{emit_guard, InlineCell};
    if !super::field_ic::FIELD_IC_SUPPORTED {
        return;
    }
    let mut cands: Vec<(u32, &str, u8, *const c_void)> = Vec::new();
    for (bi, b) in blocks.iter().enumerate() {
        if !in_loop[bi] {
            continue;
        }
        let start = b.insns_start as usize;
        let end = start.saturating_add(b.insns_len as usize).min(insns.len());
        for ins in &insns[start..end] {
            let (obj, name, cell, ic) = match *ins {
                IrInsn::FieldGet {
                    dst,
                    obj,
                    ic_ptr,
                    name_idx,
                } => (
                    obj,
                    unsafe { strs[name_idx as usize].as_str() },
                    InlineCell::of_reg(rt, dst, layout),
                    ic_ptr,
                ),
                IrInsn::FieldSet {
                    obj,
                    val,
                    ic_ptr,
                    name_idx,
                } => (
                    obj,
                    unsafe { strs[name_idx as usize].as_str() },
                    InlineCell::of_reg(rt, val, layout)
                        .filter(|c| matches!(c, InlineCell::Prim(_)) || ref_stores_inline),
                    ic_ptr,
                ),
                _ => continue,
            };
            let Some(cell) = cell else { continue };
            let kind = cell.ic_kind(layout);
            if ic.is_null()
                || z42_rs::engine::layout::is_aot_site(ic)
                || written.contains(&obj)
                || map.contains_key(&(obj, name.to_string(), kind))
                || cands
                    .iter()
                    .any(|&(o, f, k, _)| o == obj && f == name && k == kind)
            {
                continue;
            }
            cands.push((obj, name, kind, ic));
        }
    }
    cands.sort_unstable_by(|a, b| (a.0, a.1, a.2).cmp(&(b.0, b.1, b.2)));
    for (obj, name, kind, ic) in cands {
        let join = builder.create_block();
        builder.append_block_param(join, types::I64);
        builder.append_block_param(join, types::I64);
        let miss = builder.create_block();
        emit_guard(builder, layout, ptr, regs_base, obj, ic, kind, 4, join, miss);
        builder.switch_to_block(miss);
        let zero = builder.ins().iconst(types::I64, 0);
        let none = builder.ins().iconst(types::I64, -1);
        builder.ins().jump(
            join,
            &[
                cranelift_codegen::ir::BlockArg::Value(zero),
                cranelift_codegen::ir::BlockArg::Value(none),
            ],
        );
        builder.switch_to_block(join);
        let hdr = builder.block_params(join)[0];
        let off = builder.block_params(join)[1];
        map.insert((obj, name.to_string(), kind), (hdr, off));
    }
}

/// Preheader-hoisted invariants for a single `GuardedIndexGet` call site inside a pure
/// loop (zero heap-mutating ops and at most one `Call` inside the loop).
#[derive(Clone, Copy)]
pub(super) struct HoistedIndexGet {
    pub(super) ic_ptr: *const crate::ic::JitAppendIc,
    pub(super) data: Value,
    pub(super) eff_len_var: Variable,
    pub(super) ready_ptr: Value,
    pub(super) epoch_ptr: Value,
    pub(super) arr_mode: u8,
}

/// Preheader-hoisted `GuardedAppend` state for a pure single-call loop.
///
/// The four mutable SSA variables (`count_var`, `count_addr_var`, `data_var`,
/// `eff_limit_var`) are initialized in the loop preheader and refreshed on the
/// cold slow path after `jit_call_append` warms the IC or grows the backing
/// array. `count_var` caches the sign-extended `i64` element count in a
/// register across iterations (eliminating per-iteration reload and
/// store-to-load forwarding latency while still writing `count + 1` back to
/// `[count_addr_var]` on every append). `ready_ptr`/`epoch_ptr` are loaded from
/// the constant `ic_ptr` slot (guaranteed published whenever `eff_limit > 0`)
/// instead of occupying two extra loop-carried registers. When unhoisted or
/// invalidated, `eff_limit_var` and `count_var` are `0` so `count <u 0`
/// branches to `slow`.
#[derive(Clone, Copy)]
pub(super) struct HoistedAppend {
    pub(super) ic_ptr: *const crate::ic::JitAppendIc,
    pub(super) count_var: Variable,
    pub(super) count_addr_var: Variable,
    pub(super) data_var: Variable,
    pub(super) eff_limit_var: Variable,
    pub(super) arr_mode: u8,
    pub(super) elem_shift: u8,
    pub(super) narrow_u32: bool,
}

/// Loop-scoped hoisted values emitted in a loop's unique preheader block.
/// Each entry carries the boolean block membership mask of the loop `L` it covers
/// (every block in `L` is strictly dominated by its preheader), ensuring SSA validity
/// even across disjoint loops reusing the same register numbers.
#[derive(Default)]
pub(super) struct ScopedHoists {
    arrays: HashMap<u32, Vec<(Vec<bool>, (Value, Value, Value))>>,
    ref_arrays: HashMap<u32, Vec<(Vec<bool>, (Value, Value, Value))>>,
    pub(super) index_gets: HashMap<(usize, usize), HoistedIndexGet>,
    pub(super) appends: HashMap<(usize, usize), HoistedAppend>,
}

impl ScopedHoists {
    pub(super) fn get_array(&self, arr: u32, block_idx: usize) -> Option<(Value, Value, Value)> {
        self.arrays.get(&arr).and_then(|entries| {
            entries
                .iter()
                .find(|(mask, _)| mask.get(block_idx).copied().unwrap_or(false))
                .map(|&(_, vals)| vals)
        })
    }

    pub(super) fn get_ref_array(
        &self,
        arr: u32,
        block_idx: usize,
    ) -> Option<(Value, Value, Value)> {
        self.ref_arrays.get(&arr).and_then(|entries| {
            entries
                .iter()
                .find(|(mask, _)| mask.get(block_idx).copied().unwrap_or(false))
                .map(|&(_, vals)| vals)
        })
    }
}

/// Precomputed natural loops eligible for preheader array hoisting (e.g. inner loops over
/// local arrays initialized inside an outer loop or after an entry branch).
pub(super) struct LoopHoistPlan {
    /// Indexed by preheader block index: list of `(header, loop_mask)` to hoist at end of `pre`.
    pub(super) by_preheader: Vec<Vec<(usize, Vec<bool>)>>,
    /// Natural loops whose unique outside predecessor is block 0 (when `can_hoist_b0` is true).
    pub(super) b0_loops: Vec<(usize, Vec<bool>)>,
    /// True for blocks that act as a loop hoist preheader (excluded from if-conversion skipping).
    pub(super) is_preheader: Vec<bool>,
}

impl LoopHoistPlan {
    pub(super) fn compute(
        blocks: &[IrBlock],
        exceptions: &[IrException],
        entry_mode: super::EntryMode,
        can_hoist_b0: bool,
    ) -> Self {
        let nb = blocks.len();
        let mut by_preheader: Vec<Vec<(usize, Vec<bool>)>> = vec![Vec::new(); nb];
        let mut b0_loops: Vec<(usize, Vec<bool>)> = Vec::new();
        let mut is_preheader = vec![false; nb];
        if !exceptions.is_empty() || entry_mode == super::EntryMode::AsyncResume || nb < 2 {
            return Self {
                by_preheader,
                b0_loops,
                is_preheader,
            };
        }

        let idom = super::analysis::compute_idom(blocks, exceptions);
        let mut preds: Vec<Vec<usize>> = vec![Vec::new(); nb];
        for (bi, b) in blocks.iter().enumerate() {
            let mut add_edge = |t: usize| {
                if t < nb && !preds[t].contains(&bi) {
                    preds[t].push(bi);
                }
            };
            match b.terminator {
                IrTerm::Br { target } => add_edge(target as usize),
                IrTerm::BrCond {
                    true_target,
                    false_target,
                    ..
                } => {
                    add_edge(true_target as usize);
                    add_edge(false_target as usize);
                }
                _ => {}
            }
        }

        // Group all backedge latches by their dominating loop header.
        let mut latches_by_header: Vec<Vec<usize>> = vec![Vec::new(); nb];
        for (bi, b) in blocks.iter().enumerate() {
            if idom[bi] == usize::MAX {
                continue;
            }
            let mut check_back = |t: usize| {
                if t < nb && super::analysis::dominates(&idom, t, bi) {
                    latches_by_header[t].push(bi);
                }
            };
            match b.terminator {
                IrTerm::Br { target } => check_back(target as usize),
                IrTerm::BrCond {
                    true_target,
                    false_target,
                    ..
                } => {
                    check_back(true_target as usize);
                    check_back(false_target as usize);
                }
                _ => {}
            }
        }

        for (header, latches) in latches_by_header.into_iter().enumerate() {
            if latches.is_empty() {
                continue;
            }
            // Build natural loop block set via reverse DFS from latches stopping at `header`.
            let mut mask = vec![false; nb];
            mask[header] = true;
            let mut work = Vec::new();
            for l in latches {
                if !mask[l] {
                    mask[l] = true;
                    work.push(l);
                }
            }
            while let Some(u) = work.pop() {
                for &p in &preds[u] {
                    if !mask[p] {
                        mask[p] = true;
                        work.push(p);
                    }
                }
            }

            // Require a unique reachable predecessor `pre` outside the loop.
            let mut outside_preds = preds[header]
                .iter()
                .copied()
                .filter(|&p| !mask[p] && idom[p] != usize::MAX);
            let Some(pre) = outside_preds.next() else {
                continue;
            };
            if outside_preds.next().is_some() {
                continue;
            }
            // `pre` must precede every block in the loop in translation order so SSA
            // Values emitted at the end of `pre` exist before any block in `mask`.
            let min_loop_blk = mask.iter().position(|&m| m).unwrap_or(nb);
            if pre >= min_loop_blk {
                continue;
            }
            // `blocks[0]` array hoists are already handled globally when `can_hoist_b0` is true,
            // but record the exact natural loop mask in `b0_loops` for pure-loop index-get hoists.
            if pre == 0 && can_hoist_b0 && entry_mode == super::EntryMode::Normal {
                b0_loops.push((header, mask));
                continue;
            }
            // In OSR mode, the OSR entry jumps straight to `cl_blocks[osr_h]`, so only
            // inner loops strictly dominated by `osr_h` (and not containing `osr_h`) are safe.
            if let super::EntryMode::Osr(osr_h) = entry_mode {
                if mask[osr_h] || !super::analysis::dominates(&idom, osr_h, pre) {
                    continue;
                }
            }

            is_preheader[pre] = true;
            by_preheader[pre].push((header, mask));
        }

        Self {
            by_preheader,
            b0_loops,
            is_preheader,
        }
    }
}

pub(super) fn collect_mutated_regs_in_blocks(
    blocks: &[IrBlock],
    insns: &[IrInsn],
    exceptions: &[IrException],
    mask: &[bool],
) -> HashSet<u32> {
    let mut w = HashSet::new();
    for (bi, b) in blocks.iter().enumerate() {
        if !mask.get(bi).copied().unwrap_or(false) {
            continue;
        }
        let start = b.insns_start as usize;
        let end = start.saturating_add(b.insns_len as usize).min(insns.len());
        for ins in &insns[start..end] {
            if let Some(d) = ins.written_reg() {
                w.insert(d);
            }
        }
    }
    for ins in insns {
        if let IrInsn::LoadLocalAddr { slot, .. } = *ins {
            w.insert(slot);
        }
    }
    w.extend(exceptions.iter().map(|e| e.catch_reg));
    w
}

#[allow(clippy::too_many_arguments)]
pub(super) fn emit_scoped_hoists_into(
    builder: &mut FunctionBuilder,
    cache: &mut super::RegCache,
    rt: &[IrType],
    blocks: &[IrBlock],
    header: usize,
    loop_mask: &[bool],
    insns: &[IrInsn],
    exceptions: &[IrException],
    ptr: cranelift_codegen::ir::Type,
    frame_val: Value,
    ctx_val: Value,
    regs_base: Value,
    hr_array_data_opt: Option<FuncRef>,
    hr_array_ref_data: Option<FuncRef>,
    global_arrays: &HashMap<u32, (Value, Value, Value)>,
    global_ref_arrays: &HashMap<u32, (Value, Value, Value)>,
    scoped: &mut ScopedHoists,
) {
    let written = collect_mutated_regs_in_blocks(blocks, insns, exceptions, loop_mask);

    let mut arr_cands: Vec<u32> = Vec::new();
    if hr_array_data_opt.is_some() {
        let consider = |arr: u32, ok: bool, candidates: &mut Vec<u32>| {
            if ok
                && !written.contains(&arr)
                && !global_arrays.contains_key(&arr)
                && scoped.get_array(arr, header).is_none()
                && !candidates.contains(&arr)
            {
                candidates.push(arr);
            }
        };
        for (bi, b) in blocks.iter().enumerate() {
            if !loop_mask[bi] {
                continue;
            }
            let start = b.insns_start as usize;
            let end = start.saturating_add(b.insns_len as usize).min(insns.len());
            for ins in &insns[start..end] {
                match *ins {
                    IrInsn::ArrayGet { dst, arr, idx, .. } => consider(
                        arr,
                        arr_prim_elem(rt, dst).is_some() && idx_int_ok(rt, idx),
                        &mut arr_cands,
                    ),
                    IrInsn::ArraySet { arr, idx, val } => consider(
                        arr,
                        arr_prim_elem(rt, val).is_some() && idx_int_ok(rt, idx),
                        &mut arr_cands,
                    ),
                    _ => {}
                }
            }
        }
        arr_cands.sort_unstable();
    }

    let mut ref_cands: Vec<u32> = Vec::new();
    if hr_array_ref_data.is_some() {
        for (bi, b) in blocks.iter().enumerate() {
            if !loop_mask[bi] {
                continue;
            }
            let start = b.insns_start as usize;
            let end = start.saturating_add(b.insns_len as usize).min(insns.len());
            for ins in &insns[start..end] {
                if let IrInsn::ArrayGet { dst, arr, idx, .. } = *ins {
                    if arr_prim_elem(rt, dst).is_none()
                        && arr_ref_elem(rt, dst)
                        && idx_int_ok(rt, idx)
                        && !written.contains(&arr)
                        && !global_ref_arrays.contains_key(&arr)
                        && scoped.get_ref_array(arr, header).is_none()
                        && !ref_cands.contains(&arr)
                    {
                        ref_cands.push(arr);
                    }
                }
            }
        }
        ref_cands.sort_unstable();
    }

    if arr_cands.is_empty() && ref_cands.is_empty() {
        return;
    }

    cache.flush(builder, regs_base);

    if let Some(hr_opt) = hr_array_data_opt {
        for arr in arr_cands {
            use cranelift_codegen::ir::{StackSlotData, StackSlotKind};
            let ss_ptr =
                builder.create_sized_stack_slot(StackSlotData::new(StackSlotKind::ExplicitSlot, 8, 3));
            let ss_len =
                builder.create_sized_stack_slot(StackSlotData::new(StackSlotKind::ExplicitSlot, 8, 3));
            let ss_width =
                builder.create_sized_stack_slot(StackSlotData::new(StackSlotKind::ExplicitSlot, 8, 3));
            let ptr_addr = builder.ins().stack_addr(ptr, ss_ptr, 0);
            let len_addr = builder.ins().stack_addr(ptr, ss_len, 0);
            let width_addr = builder.ins().stack_addr(ptr, ss_width, 0);
            let a_c = builder.ins().iconst(types::I32, arr as i64);
            builder.ins().call(
                hr_opt,
                &[frame_val, ctx_val, a_c, ptr_addr, len_addr, width_addr],
            );
            let dptr = builder.ins().stack_load(ptr, ptr, ss_ptr, 0);
            let dlen = builder.ins().stack_load(ptr, types::I64, ss_len, 0);
            let dwidth = builder.ins().stack_load(ptr, types::I64, ss_width, 0);
            scoped
                .arrays
                .entry(arr)
                .or_default()
                .push((loop_mask.to_vec(), (dptr, dlen, dwidth)));
        }
    }

    if let Some(hr_ref) = hr_array_ref_data {
        for arr in ref_cands {
            let vals = ref_array_data(builder, ptr, frame_val, ctx_val, hr_ref, arr);
            scoped
                .ref_arrays
                .entry(arr)
                .or_default()
                .push((loop_mask.to_vec(), vals));
        }
    }
}

/// Collect single-mode packed array hoist candidates for `in_loop` when the loop body
/// contains at least one call/vcall (so inline hoisting avoids cross-DSO `jit_array_data_opt`
/// overhead on early-exit loops without adding register pressure to call-free tight loops).
pub(super) fn collect_inline_packed_modes(
    rt: &[IrType],
    blocks: &[IrBlock],
    in_loop: &[bool],
    insns: &[IrInsn],
    written: &HashSet<u32>,
    already_hoisted: &HashMap<u32, (Value, Value, Value)>,
) -> HashMap<u32, PackedArrayMode> {
    let loop_has_vcall = blocks.iter().enumerate().any(|(bi, b)| {
        if !in_loop[bi] {
            return false;
        }
        let start = b.insns_start as usize;
        let end = start.saturating_add(b.insns_len as usize).min(insns.len());
        insns[start..end]
            .iter()
            .any(|ins| matches!(ins, IrInsn::VCall { .. } | IrInsn::CallIndirect { .. }))
    });
    if !loop_has_vcall {
        return HashMap::new();
    }
    let mut mode_map: HashMap<u32, Option<PackedArrayMode>> = HashMap::new();
    let mut consider = |arr: u32, mode_opt: Option<PackedArrayMode>, idx_ok: bool| {
        let Some(mode) = mode_opt else { return };
        if !idx_ok || written.contains(&arr) || already_hoisted.contains_key(&arr) {
            return;
        }
        match mode_map.get_mut(&arr) {
            None => {
                mode_map.insert(arr, Some(mode));
            }
            Some(existing) => {
                if *existing != Some(mode) {
                    *existing = None;
                }
            }
        }
    };
    for (bi, b) in blocks.iter().enumerate() {
        if !in_loop[bi] {
            continue;
        }
        let start = b.insns_start as usize;
        let end = start.saturating_add(b.insns_len as usize).min(insns.len());
        for ins in &insns[start..end] {
            match *ins {
                IrInsn::ArrayGet { dst, arr, idx, .. } => {
                    consider(arr, arr_prim_elem(rt, dst).map(|(_, m)| m), idx_int_ok(rt, idx));
                }
                IrInsn::ArraySet { arr, idx, val } => {
                    consider(arr, arr_prim_elem(rt, val).map(|(_, m)| m), idx_int_ok(rt, idx));
                }
                _ => {}
            }
        }
    }
    mode_map
        .into_iter()
        .filter_map(|(arr, m)| m.map(|mode| (arr, mode)))
        .collect()
}

/// Inline 64-bit equivalent of `jit_array_data_opt` specialized to a single statically known
/// [`PackedArrayMode`]: verifies `TAG_ARRAY`, live generation, and exact mode in one branch
/// chain with constant shift/width (no shift table or variable shifts), returning `(0, 0, 0)`
/// on mismatch so loop accesses fall back to `jit_array_get`/`jit_array_set`.
#[cfg(target_pointer_width = "64")]
pub(super) fn emit_inline_packed_array_mode(
    builder: &mut FunctionBuilder,
    layout: &VmLayout,
    ptr: cranelift_codegen::ir::Type,
    regs_base: Value,
    arr: u32,
    expected_mode: PackedArrayMode,
    cached_val: Option<(Value, Value)>,
) -> (Value, Value, Value) {
    use cranelift_codegen::ir::BlockArg;
    let flags = MemFlagsData::trusted();
    let (tag, addr_or_payload) = match cached_val {
        Some((t, p)) => (t, Err(p)),
        None => {
            let arr_addr = reg_addr(builder, regs_base, arr);
            (load_tag(builder, arr_addr), Ok(arr_addr))
        }
    };
    let is_arr = builder
        .ins()
        .icmp_imm_s(IntCC::Equal, tag, super::reg_access::TAG_ARRAY as i64);

    let check_gen = builder.create_block();
    let check_mode = builder.create_block();
    let ok_blk = builder.create_block();
    let miss_blk = builder.create_block();
    let done_blk = builder.create_block();
    builder.set_cold_block(miss_blk);
    builder.append_block_param(done_blk, ptr);
    builder.append_block_param(done_blk, types::I64);
    builder.append_block_param(done_blk, types::I64);

    builder.ins().brif(is_arr, check_gen, &[], miss_blk, &[]);

    builder.switch_to_block(check_gen);
    let payload = match addr_or_payload {
        Err(p) => p,
        Ok(arr_addr) => load_payload_i64(builder, arr_addr),
    };
    let hdr = builder
        .ins()
        .band_imm_s(payload, layout.arr_handle_addr_mask as i64);
    let exp_gen = builder
        .ins()
        .ushr_imm_u(payload, layout.arr_handle_gen_shift as i64);
    let act_gen = builder
        .ins()
        .uload16(types::I64, flags, hdr, layout.arr_gen_offset);
    let gen_ok = builder.ins().icmp(IntCC::Equal, exp_gen, act_gen);
    builder.ins().brif(gen_ok, check_mode, &[], miss_blk, &[]);

    builder.switch_to_block(check_mode);
    let kind_word = builder
        .ins()
        .load(types::I64, flags, hdr, layout.arr_kind_offset);
    let mode = builder
        .ins()
        .band_imm_u(kind_word, layout.arr_mode_mask_bits);
    let mode_ok = builder.ins().icmp_imm_u(
        IntCC::Equal,
        mode,
        layout.array_mode_value(expected_mode) as i64,
    );
    builder.ins().brif(mode_ok, ok_blk, &[], miss_blk, &[]);

    builder.switch_to_block(ok_blk);
    let shift = expected_mode.shift();
    let size = builder.ins().uload32(flags, hdr, layout.arr_size_offset);
    let dlen = builder.ins().ushr_imm_u(size, shift as i64);
    let dwidth = builder.ins().iconst(types::I64, 1i64 << shift);
    let dptr = builder.ins().iadd_imm_s(hdr, layout.arr_data_offset);
    builder.ins().jump(
        done_blk,
        &[
            BlockArg::Value(dptr),
            BlockArg::Value(dlen),
            BlockArg::Value(dwidth),
        ],
    );

    builder.switch_to_block(miss_blk);
    let zero_p = builder.ins().iconst(ptr, 0);
    let zero_i = builder.ins().iconst(types::I64, 0);
    builder.ins().jump(
        done_blk,
        &[
            BlockArg::Value(zero_p),
            BlockArg::Value(zero_i),
            BlockArg::Value(zero_i),
        ],
    );

    builder.switch_to_block(done_blk);
    let params = builder.block_params(done_blk);
    (params[0], params[1], params[2])
}

/// Emit a `jit_array_ref_data_opt(arr)` call and load its `(data_ptr, len, stride)` results.
pub(super) fn ref_array_data(
    builder: &mut FunctionBuilder,
    ptr: cranelift_codegen::ir::Type,
    frame_val: Value,
    ctx_val: Value,
    hr_array_ref_data: FuncRef,
    arr: u32,
) -> (Value, Value, Value) {
    use cranelift_codegen::ir::{StackSlotData, StackSlotKind};
    let slot = |b: &mut FunctionBuilder| {
        b.create_sized_stack_slot(StackSlotData::new(StackSlotKind::ExplicitSlot, 8, 3))
    };
    let (ss_ptr, ss_len, ss_stride) = (slot(builder), slot(builder), slot(builder));
    let ptr_addr = builder.ins().stack_addr(ptr, ss_ptr, 0);
    let len_addr = builder.ins().stack_addr(ptr, ss_len, 0);
    let stride_addr = builder.ins().stack_addr(ptr, ss_stride, 0);
    let a_c = builder.ins().iconst(types::I32, arr as i64);
    builder.ins().call(
        hr_array_ref_data,
        &[frame_val, ctx_val, a_c, ptr_addr, len_addr, stride_addr],
    );
    (
        builder.ins().stack_load(ptr, ptr, ss_ptr, 0),
        builder.ins().stack_load(ptr, types::I64, ss_len, 0),
        builder.ins().stack_load(ptr, types::I64, ss_stride, 0),
    )
}

pub(super) use super::hoist_append::{
    emit_append_guard_probe, emit_pure_loop_append_hoist, emit_pure_loop_index_get_hoist,
};

#[cfg(test)]
#[path = "hoist_tests.rs"]
mod tests;
