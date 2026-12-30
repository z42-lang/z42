//! Loop-invariant hoists computed once in the entry block: array data
//! ptr/len/width and field cells (`field_ic`'s guard, evaluated once).

use super::*;
use super::reg_access::TAG_OBJECT;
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
    pub(super) ic_ptr: *const crate::compiler::JitAppendIc,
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
    pub(super) ic_ptr: *const crate::compiler::JitAppendIc,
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

fn collect_mutated_regs_in_blocks(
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
    append_ics: &mut Vec<Box<crate::compiler::JitAppendIc>>,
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
    if args_slice.len() != 2 || cs.mta.len != 0
        || (cs.guarded_exclude & z42_rs::engine::ir::GUARDED_EXCLUDE_INDEX_GET) != 0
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

    let ic_box = Box::new(crate::compiler::JitAppendIc::new(
        crate::compiler::CALL_IC_INDEX_GET,
    ));
    let ic_ptr: *const crate::compiler::JitAppendIc = &*ic_box;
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
        crate::compiler::JitAppendIc::TAG_GUARD_OFFSET,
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
        crate::compiler::JitAppendIc::READY_PTR_OFFSET,
    );
    let epoch_ptr = builder.ins().load(
        ptr,
        flags,
        ic_addr,
        crate::compiler::JitAppendIc::EPOCH_PTR_OFFSET,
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
    ic_ptr: *const crate::compiler::JitAppendIc,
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
        crate::compiler::JitAppendIc::READY_PTR_OFFSET,
    );
    let epoch_ptr = builder.ins().load(
        ptr,
        flags,
        ic_addr,
        crate::compiler::JitAppendIc::EPOCH_PTR_OFFSET,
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
    append_ics: &mut Vec<Box<crate::compiler::JitAppendIc>>,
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
    if args_slice.len() != 2 || cs.mta.len != 0
        || (cs.guarded_exclude & z42_rs::engine::ir::GUARDED_EXCLUDE_APPEND) != 0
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

    let ic_box = Box::new(crate::compiler::JitAppendIc::new(
        crate::compiler::CALL_IC_APPEND,
    ));
    let ic_ptr: *const crate::compiler::JitAppendIc = &*ic_box;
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

#[cfg(test)]
#[path = "hoist_tests.rs"]
mod tests;
