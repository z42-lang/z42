//! Sound bounds-check elimination (BCE) for rotated array loops with a straight body or closed diamond.
//!
//! Matches the `do-while` loop form emitted by `z42c --opt-all`:
//! ```text
//! pre:
//!   idx = const >= 0
//!   len = array_len bound_arr
//!   c0  = lt idx, len
//!   br.cond c0, body, exit
//! body:
//!   ... array_get/array_set bound_arr[idx] (and optional extra_arrs[idx]) ...
//!   idx = add idx, step     // positive constant step in 1..=i32::MAX
//!   c1  = lt idx, len
//!   br.cond c1, body, exit
//! ```
//!
//! When `pre` jumps to `body`, we emit a single preheader guard checking that:
//! - `bound_arr` is hoisted with non-zero width (packed) or stride 8 (`ArrayMode::Ref`), and
//! - every `extra_arr` is hoisted with matching static element width and `bound_len <=u extra_len`.
//!
//! If the guard succeeds, execution enters a cloned `fast_body` block where bounds checks (and
//! packed `ArraySet` width branches / `Ref` stride branches) are omitted for `(arr, idx)`
//! accesses strictly before `step_pos`. If the guard fails, execution enters the original
//! `body` block with full checks intact.
//!
//! Diamonds require a unit step and guard i32 length before entry. For i64, `bound_len` fits in `u32`, `0 <= idx < bound_len`, and `1 <= step <= i32::MAX`,
//! so `idx + step <= u32::MAX + i32::MAX < i64::MAX` can never wrap around.

use std::collections::HashMap;
use z42_rs::engine::ir::{IrBlock, IrException, IrInsn, IrTerm, IrType};

use super::predicates::{arr_prim_elem, arr_ref_elem, idx_int_ok};
use super::EntryMode;

#[derive(Clone, Debug)]
pub(super) struct BceLoop {
    pub(super) body_idx: usize,
    pub(super) latch_idx: usize,
    pub(super) exit_idx: usize,
    pub(super) bound_arr: u32,
    pub(super) idx_reg: u32,
    /// Optional additional arrays accessed with `idx_reg` before `step_pos`:
    /// `(arr_reg, required_packed_write_width_or_0)`.
    pub(super) extra_arrs: Vec<(u32, u8)>,
    /// True if `bound_arr` is accessed via `ArrayMode::Ref` (requires `stride == 8` guard).
    pub(super) bound_is_ref: bool,
    /// Non-zero (4 or 8) when `pre` guards `bound_width == w` so packed `ArraySet` skips `is_w4`.
    pub(super) bound_write_width: u8,
    /// Instruction index inside `body` where `idx_reg` is incremented (`idx = idx + step`).
    pub(super) step_pos: usize,
    /// True when `step == 1`, enabling `(idx & 63) == 0` batched back-edge safepoint polling.
    pub(super) step_is_one: bool,
}

fn block_slice<'a>(blocks: &[IrBlock], insns: &'a [IrInsn], bi: usize) -> Option<&'a [IrInsn]> {
    let b = blocks.get(bi)?;
    let start = b.insns_start as usize;
    let end = start.saturating_add(b.insns_len as usize);
    insns.get(start..end)
}

fn is_bce_allowed_body_insn(ins: &IrInsn) -> bool {
    use IrInsn as I;
    matches!(
        ins,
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
            | I::ArrayGet { .. }
            | I::ArraySet { .. }
            | I::FieldGet { .. }
    )
}

/// Find the constant value of `reg` if it is a positive integer in `1..=i32::MAX` defined in `pre`
/// or `blocks[0]` and never overwritten anywhere in `blocks[0..=pre]` after its definition (when
/// searching `pre`) or anywhere in `blocks` (for `blocks[0]`).
fn find_pos_step_const(
    blocks: &[IrBlock],
    insns: &[IrInsn],
    pre_idx: usize,
    reg: u32,
    reg_defs: &[u32],
) -> Option<i64> {
    let pre = block_slice(blocks, insns, pre_idx)?;
    let mut found: Option<i64> = None;
    for ins in pre {
        if ins.written_reg() == Some(reg) {
            found = match *ins {
                IrInsn::ConstI32 { val, .. } if val >= 1 => Some(val as i64),
                IrInsn::ConstI64 { val, .. } if val >= 1 && val <= i32::MAX as i64 => {
                    Some(val)
                }
                _ => None,
            };
        }
    }
    if found.is_some() {
        return found;
    }
    // Single-def integer constant in `blocks[0]` or a dominating earlier block.
    if reg_defs.get(reg as usize).copied() != Some(1) {
        return None;
    }
    for (bi, _) in blocks.iter().enumerate() {
        if bi > pre_idx {
            break;
        }
        let Some(sl) = block_slice(blocks, insns, bi) else {
            continue;
        };
        for ins in sl {
            if ins.written_reg() == Some(reg) {
                return match *ins {
                    IrInsn::ConstI32 { val, .. } if val >= 1 => Some(val as i64),
                    IrInsn::ConstI64 { val, .. } if val >= 1 && val <= i32::MAX as i64 => {
                        Some(val)
                    }
                    _ => None,
                };
            }
        }
    }
    None
}

/// Walk backwards to the value sampled at each copy, not the source's final
/// value. Only identical integer representations can be followed without a cast.
fn integer_origin<'a>(
    pre: &'a [IrInsn], rt: &[IrType], mut reg: u32,
) -> Option<(usize, &'a IrInsn)> {
    let ty = *rt.get(reg as usize)?;
    for (pos, ins) in pre.iter().enumerate().rev() {
        if ins.written_reg() != Some(reg) {
            continue;
        }
        match *ins {
            IrInsn::Copy { src, .. } if *rt.get(src as usize)? == ty => reg = src,
            _ => return Some((pos, ins)),
        }
    }
    None
}

/// Analyze `blocks` and return candidate [`BceLoop`]s keyed by `pre_idx` and `body_idx`.
// Requiring consecutive blocks keeps all internal edges forward and
// prevents jumps from other regions from bypassing the entry guard.
fn closed_diamond(
    blocks: &[IrBlock], preds: &[Vec<usize>], head: usize, latch: usize, exit: usize,
) -> bool {
    if latch != head + 3 || exit <= latch || preds[latch] != [head + 1, head + 2] {
        return false;
    }
    let IrTerm::BrCond { true_target, false_target, .. } = blocks[head].terminator else {
        return false;
    };
    let mut arms = [true_target as usize, false_target as usize];
    arms.sort_unstable();
    arms == [head + 1, head + 2] && arms.iter().all(|&arm| {
        preds[arm] == [head]
            && matches!(blocks[arm].terminator, IrTerm::Br { target } if target as usize == latch)
    })
}

pub(super) fn compute_bce_loops(
    blocks: &[IrBlock],
    insns: &[IrInsn],
    exceptions: &[IrException],
    rt: &[IrType],
    reg_defs: &[u32],
    strs: &[z42_rs::engine::ir::AbiStr],
    entry_mode: EntryMode,
) -> (HashMap<usize, BceLoop>, HashMap<usize, BceLoop>) {
    let mut by_pre = HashMap::new();
    let mut by_body = HashMap::new();
    if !exceptions.is_empty() || entry_mode != EntryMode::Normal || blocks.len() < 3 {
        return (by_pre, by_body);
    }

    let nb = blocks.len();
    let mut preds: Vec<Vec<usize>> = vec![Vec::new(); nb];
    for (bi, b) in blocks.iter().enumerate() {
        let mut add = |t: usize| {
            if t < nb && !preds[t].contains(&bi) {
                preds[t].push(bi);
            }
        };
        match b.terminator {
            IrTerm::Br { target } => add(target as usize),
            IrTerm::BrCond {
                true_target,
                false_target,
                ..
            } => {
                add(true_target as usize);
                add(false_target as usize);
            }
            _ => {}
        }
    }

    for latch_idx in 1..nb {
        let IrTerm::BrCond {
            cond: back_cond,
            true_target,
            false_target,
        } = blocks[latch_idx].terminator
        else {
            continue;
        };
        let body_idx = true_target as usize;
        let exit_idx = false_target as usize;
        if body_idx == 0 || body_idx > latch_idx {
            continue;
        }
        if body_idx != latch_idx && !closed_diamond(blocks, &preds, body_idx, latch_idx, exit_idx) {
            continue;
        }
        if exit_idx >= nb || exit_idx == body_idx {
            continue;
        }
        // Require exactly one outside predecessor `pre` (plus self backedge `body_idx`).
        let mut outside = preds[body_idx].iter().copied().filter(|&p| p != latch_idx);
        let Some(pre_idx) = outside.next() else {
            continue;
        };
        if outside.next().is_some() || pre_idx >= body_idx {
            continue;
        }
        if by_pre.contains_key(&pre_idx) || by_body.contains_key(&body_idx) {
            continue;
        }
        let IrTerm::BrCond {
            cond: entry_cond,
            true_target: p_true,
            false_target: p_false,
        } = blocks[pre_idx].terminator
        else {
            continue;
        };
        if p_true as usize != body_idx || p_false as usize != exit_idx {
            continue;
        }

        let Some(pre_slice) = block_slice(blocks, insns, pre_idx) else {
            continue;
        };
        let Some(latch) = block_slice(blocks, insns, latch_idx) else {
            continue;
        };
        // Flatten only for checking writes and access widths. All paths must
        // execute the increment and comparison in the common latch.
        let mut combined = Vec::new();
        let body_slice = if latch_idx == body_idx {
            latch
        } else {
            for bi in body_idx..=latch_idx {
                let Some(slice) = block_slice(blocks, insns, bi) else {
                    combined.clear();
                    break;
                };
                if combined.len() + slice.len() > 24 {
                    combined.clear();
                    break;
                }
                combined.extend_from_slice(slice);
            }
            combined.as_slice()
        };
        if body_slice.is_empty() || body_slice.len() > 24 {
            continue;
        }
        if !body_slice.iter().all(is_bce_allowed_body_insn) {
            continue;
        }

        // Match `pre`'s entry comparison `entry_cond = lt idx, len`.
        let Some((cmp_pos, IrInsn::Lt { a, b, .. })) = pre_slice.iter().enumerate()
            .rev().find(|(_, i)| i.written_reg() == Some(entry_cond))
        else {
            continue;
        };
        let (idx_reg, len_reg) = (*a, *b);
        // A comparison before a reassignment does not guard the value at entry.
        if pre_slice[cmp_pos..].iter().any(|ins| {
            matches!(ins.written_reg(), Some(r) if r == idx_reg || r == len_reg)
        }) {
            continue;
        }
        let before_cmp = &pre_slice[..cmp_pos];
        if !idx_int_ok(rt, idx_reg)
            || !rt.get(len_reg as usize).copied().is_some_and(IrType::is_integer)
        {
            continue;
        }

        // Verify `idx_reg` is initialized to a non-negative integer constant in `pre`.
        let idx_init_ok = match integer_origin(before_cmp, rt, idx_reg).map(|(_, ins)| ins) {
            Some(IrInsn::ConstI32 { val, .. }) => *val >= 0,
            Some(IrInsn::ConstI64 { val, .. }) => *val >= 0 && *val <= i32::MAX as i64,
            _ => false,
        };
        if !idx_init_ok {
            continue;
        }

        // Verify `len_reg` is produced by `ArrayLen(bound_arr)` or `FieldGet(bound_arr, "Length")`
        // in `pre`, and `bound_arr` is not overwritten afterwards in `pre`.
        let Some((len_pos, len_insn)) = integer_origin(before_cmp, rt, len_reg)
        else {
            continue;
        };
        let bound_arr = match *len_insn {
            IrInsn::ArrayLen { arr, .. } => arr,
            IrInsn::FieldGet { obj, name_idx, .. }
                if strs
                    .get(name_idx as usize)
                    .is_some_and(|s| unsafe { s.as_str() } == "Length") =>
            {
                obj
            }
            _ => continue,
        };
        if pre_slice[len_pos..]
            .iter()
            .any(|i| i.written_reg() == Some(bound_arr))
            || insns.iter().any(|i| {
                matches!(
                    *i,
                    IrInsn::LoadLocalAddr { slot, .. }
                        if slot == bound_arr || slot == idx_reg || slot == len_reg
                )
            })
        {
            continue;
        }

        // `bound_arr` and `len_reg` must not be modified in `body`.
        if body_slice
            .iter()
            .any(|i| matches!(i.written_reg(), Some(r) if r == bound_arr || r == len_reg))
        {
            continue;
        }

        // `idx_reg` must be modified exactly once in `body` by `Add(idx_reg, idx_reg, step)`.
        let mut step_info: Option<(usize, u32)> = None;
        let mut bad_idx_write = false;
        for (li, ins) in body_slice.iter().enumerate() {
            if ins.written_reg() == Some(idx_reg) {
                if step_info.is_some() {
                    bad_idx_write = true;
                    break;
                }
                match *ins {
                    IrInsn::Add { a, b, .. } if a == idx_reg => step_info = Some((li, b)),
                    IrInsn::Add { a, b, .. } if b == idx_reg => step_info = Some((li, a)),
                    _ => {
                        bad_idx_write = true;
                        break;
                    }
                }
            }
        }
        if bad_idx_write {
            continue;
        }
        let Some((step_pos, step_reg)) = step_info else {
            continue;
        };
        let prefix_len = body_slice.len() - latch.len();
        if step_pos < prefix_len || body_slice.iter().any(|i| i.written_reg() == Some(step_reg)) {
            continue;
        }
        let Some(step_val) = find_pos_step_const(blocks, insns, pre_idx, step_reg, reg_defs) else {
            continue;
        };

        if body_idx != latch_idx && (step_val != 1
            || !matches!(integer_origin(before_cmp, rt, step_reg),
                Some((_, IrInsn::ConstI32 { val: 1, .. } | IrInsn::ConstI64 { val: 1, .. })))
            || pre_slice[cmp_pos..].iter().any(|i| i.written_reg() == Some(step_reg)))
        {
            continue;
        }

        // `back_cond` must be `Lt { a: idx_reg, b: len_reg }` emitted strictly after `step_pos`.
        let back_ok = match body_slice
            .iter()
            .enumerate()
            .rev()
            .find(|(_, i)| i.written_reg() == Some(back_cond))
        {
            Some((pos, IrInsn::Lt { a, b, .. })) => {
                pos > step_pos && *a == idx_reg && *b == len_reg
            }
            _ => false,
        };
        if !back_ok {
            continue;
        }

        // Inspect array accesses on `idx_reg` strictly before `step_pos`.
        let mut bound_is_packed = false;
        let mut bound_is_ref = false;
        let mut bound_write_width: u8 = 0;
        let mut extra_arrs: Vec<(u32, u8)> = Vec::new();
        let mut bad_width = false;
        for ins in &body_slice[..step_pos] {
            match *ins {
                IrInsn::ArrayGet { dst, arr, idx, .. } if idx == idx_reg => {
                    if arr == bound_arr {
                        if arr_prim_elem(rt, dst).is_some() {
                            bound_is_packed = true;
                        } else if arr_ref_elem(rt, dst) {
                            bound_is_ref = true;
                        }
                    } else if arr_prim_elem(rt, dst).is_some()
                        && !body_slice.iter().any(|i| i.written_reg() == Some(arr))
                        && !extra_arrs.iter().any(|&(a, _)| a == arr)
                    {
                        extra_arrs.push((arr, 0));
                    }
                }
                IrInsn::ArraySet { arr, idx, val } if idx == idx_reg => {
                    if let Some((_, mode)) = arr_prim_elem(rt, val) {
                        let w = 1u8 << mode.shift();
                        if arr == bound_arr {
                            bound_is_packed = true;
                            if bound_write_width != 0 && bound_write_width != w {
                                bad_width = true;
                            }
                            bound_write_width = w;
                        } else if !body_slice.iter().any(|i| i.written_reg() == Some(arr)) {
                            if let Some(entry) = extra_arrs.iter_mut().find(|(a, _)| *a == arr) {
                                if entry.1 != 0 && entry.1 != w {
                                    bad_width = true;
                                }
                                entry.1 = w;
                            } else {
                                extra_arrs.push((arr, w));
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        if bad_width {
            continue;
        }
        // Only one mode (packed xor ref) per `bound_arr`.
        if bound_is_packed == bound_is_ref {
            continue;
        }
        // Extra arrays are only supported for packed loops.
        if bound_is_ref && !extra_arrs.is_empty() {
            extra_arrs.clear();
        }

        let info = BceLoop {
            body_idx,
            latch_idx,
            exit_idx,
            bound_arr,
            idx_reg,
            extra_arrs,
            bound_is_ref,
            bound_write_width,
            step_pos,
            step_is_one: step_val == 1,
        };
        by_pre.insert(pre_idx, info.clone());
        for bi in body_idx..=latch_idx {
            let mut local = info.clone();
            local.step_pos = if bi == latch_idx { step_pos - prefix_len } else { usize::MAX };
            by_body.insert(bi, local);
        }
    }

    (by_pre, by_body)
}

#[cfg(test)]
#[path = "bce_tests.rs"]
mod bce_tests;
