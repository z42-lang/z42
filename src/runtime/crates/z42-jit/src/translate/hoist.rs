//! Loop-invariant hoists computed once in the entry block: array data
//! ptr/len/width and field cells (`field_ic`'s guard, evaluated once).

use super::*;
use core::ffi::c_void;
use cranelift_codegen::ir::{FuncRef, Value};
use std::collections::{HashMap, HashSet};
use z42_abi::jit::JitVmLayout;
use z42_abi::jit_ir::{JitBlock, JitExceptionEntry, JitInsn, JitIrType, JitTerminator};

#[allow(clippy::too_many_arguments)]
pub(super) fn compute_hoists(
    builder: &mut FunctionBuilder,
    rt: &[JitIrType],
    blocks: &[JitBlock],
    insns: &[JitInsn],
    exceptions: &[JitExceptionEntry],
    layout: &JitVmLayout,
    ptr: cranelift_codegen::ir::Type,
    frame_val: Value,
    ctx_val: Value,
    regs_base: Value,
    hr_array_data_opt: FuncRef,
    hr_array_ref_data: FuncRef,
    ref_stores_inline: bool,
) -> (
    HashMap<u32, (Value, Value, Value)>,
    super::field_ic::HoistedFields,
    HashMap<u32, (Value, Value, Value)>,
) {
    let written: HashSet<u32> = {
        let mut w = HashSet::new();
        for ins in insns {
            if let Some(d) = ins.written_reg() {
                w.insert(d);
            }
        }
        w.extend(exceptions.iter().map(|e| e.catch_reg));
        w
    };

    let hoisted_arrays: HashMap<u32, (Value, Value, Value)> = {
        let mut candidates: Vec<u32> = Vec::new();
        let consider = |arr: u32, ok: bool, candidates: &mut Vec<u32>| {
            if ok && !written.contains(&arr) && !candidates.contains(&arr) {
                candidates.push(arr);
            }
        };
        for ins in insns {
            match *ins {
                JitInsn::ArrayGet { dst, arr, idx, .. } => consider(
                    arr,
                    arr_prim_elem(rt, dst).is_some() && idx_int_ok(rt, idx),
                    &mut candidates,
                ),
                JitInsn::ArraySet { arr, idx, val } => consider(
                    arr,
                    arr_prim_elem(rt, val).is_some() && idx_int_ok(rt, idx),
                    &mut candidates,
                ),
                _ => {}
            }
        }
        candidates.sort_unstable();
        let mut map = HashMap::new();
        for arr in candidates {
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
                hr_array_data_opt,
                &[frame_val, ctx_val, a_c, ptr_addr, len_addr, width_addr],
            );
            let dptr = builder.ins().stack_load(ptr, ptr, ss_ptr, 0);
            let dlen = builder.ins().stack_load(ptr, types::I64, ss_len, 0);
            let dwidth = builder.ins().stack_load(ptr, types::I64, ss_width, 0);
            map.insert(arr, (dptr, dlen, dwidth));
        }
        map
    };

    let hoisted_fields = hoist_fields(
        builder,
        rt,
        blocks,
        insns,
        layout,
        ptr,
        regs_base,
        &written,
        ref_stores_inline,
    );

    let hoisted_ref_arrays: HashMap<u32, (Value, Value, Value)> = {
        let mut cands: Vec<u32> = Vec::new();
        for ins in insns {
            if let JitInsn::ArrayGet { dst, arr, idx, .. } = *ins {
                if arr_prim_elem(rt, dst).is_none()
                    && arr_ref_elem(rt, dst)
                    && idx_int_ok(rt, idx)
                    && !written.contains(&arr)
                    && !cands.contains(&arr)
                {
                    cands.push(arr);
                }
            }
        }
        cands.sort_unstable();
        let mut map = HashMap::new();
        for arr in cands {
            map.insert(
                arr,
                ref_array_data(builder, ptr, frame_val, ctx_val, hr_array_ref_data, arr),
            );
        }
        map
    };
    (hoisted_arrays, hoisted_fields, hoisted_ref_arrays)
}

/// Blocks inside a loop: every block between a backward branch's target and its source.
pub(super) fn loop_blocks(blocks: &[JitBlock]) -> Vec<bool> {
    let mut in_loop = vec![false; blocks.len()];
    for (s, b) in blocks.iter().enumerate() {
        let mut mark = |t: usize| {
            if t <= s && t < in_loop.len() {
                in_loop[t..=s].iter_mut().for_each(|x| *x = true);
            }
        };
        match b.terminator {
            JitTerminator::Br { target } => mark(target as usize),
            JitTerminator::BrCond {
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
    rt: &[JitIrType],
    blocks: &[JitBlock],
    insns: &[JitInsn],
    layout: &JitVmLayout,
    ptr: cranelift_codegen::ir::Type,
    regs_base: Value,
    written: &HashSet<u32>,
    ref_stores_inline: bool,
) -> super::field_ic::HoistedFields {
    use super::field_ic::{emit_guard, InlineCell};
    let mut map = super::field_ic::HoistedFields::new();
    if !super::field_ic::FIELD_IC_SUPPORTED {
        return map;
    }
    let in_loop = loop_blocks(blocks);
    let mut cands: Vec<(u32, &str, u8, *const c_void)> = Vec::new();
    for (bi, b) in blocks.iter().enumerate() {
        if !in_loop[bi] {
            continue;
        }
        let start = b.insns_start as usize;
        let end = start.saturating_add(b.insns_len as usize).min(insns.len());
        for ins in &insns[start..end] {
            let (obj, name, cell, ic) = match *ins {
                JitInsn::FieldGet {
                    dst,
                    obj,
                    field_name,
                    ic_ptr,
                } => (
                    obj,
                    unsafe { field_name.as_str() },
                    InlineCell::of_reg(rt, dst, layout),
                    ic_ptr,
                ),
                JitInsn::FieldSet {
                    obj,
                    val,
                    field_name,
                    ic_ptr,
                } => (
                    obj,
                    unsafe { field_name.as_str() },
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
        emit_guard(builder, layout, ptr, regs_base, obj, ic, kind, join, miss);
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
    map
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loop_blocks_marks_back_edge_range() {
        let blocks = [
            JitBlock {
                insns_start: 0,
                insns_len: 0,
                terminator: JitTerminator::Br { target: 1 },
            },
            JitBlock {
                insns_start: 0,
                insns_len: 0,
                terminator: JitTerminator::BrCond {
                    cond: 0,
                    true_target: 2,
                    false_target: 3,
                },
            },
            JitBlock {
                insns_start: 0,
                insns_len: 0,
                terminator: JitTerminator::Br { target: 1 },
            },
            JitBlock {
                insns_start: 0,
                insns_len: 0,
                terminator: JitTerminator::RetVoid,
            },
        ];
        assert_eq!(loop_blocks(&blocks), vec![false, true, true, false]);
    }
}
