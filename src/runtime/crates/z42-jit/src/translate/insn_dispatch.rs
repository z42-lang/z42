//! Per-instruction translation dispatch, guarded `Call + Convert` fusion, and
//! post-block loop-preheader hoist emission.

use cranelift_codegen::ir::{FuncRef, Type, Value};
use z42_rs::engine::ir::{AbiStr, IrBlock, IrCallSite, IrException, IrInsn, IrType};
use z42_rs::engine::layout::VmLayout;

use super::ctx::TxCtx;
use super::hoist::{self, LoopHoistPlan};
use super::EntryMode;

/// Fuse adjacent `call_dst = Call(2-arg guarded index get)` + `cv_dst = Convert(call_dst, to_tag)`
/// when `call_dst` is single-def, single-use `Unknown` and `to_tag` maps directly to a
/// packed backing array mode (`I32` / `I64` / `F32` / `F64` / `Char`).
/// Returns `true` if the pair was fused and emitted.
#[allow(clippy::too_many_arguments)]
pub(super) fn try_fuse_guarded_index_get_convert(
    cx: &mut TxCtx,
    entry_mode: EntryMode,
    instr: &IrInsn,
    next_instr: Option<&IrInsn>,
    reg_types: &[IrType],
    reg_defs: &[u32],
    reg_uses: &[u32],
    call_sites: &[IrCallSite],
) -> bool {
    if cx.is_aot() || entry_mode == EntryMode::AsyncResume {
        return false;
    }
    let (
        IrInsn::Call { dst: call_dst, site },
        Some(IrInsn::Convert {
            dst: cv_dst,
            src,
            to_tag,
        }),
    ) = (*instr, next_instr.copied())
    else {
        return false;
    };

    use z42_abi::types::type_tag;
    let cs = call_sites[site as usize];
    let args_slice = unsafe { cs.args.as_slice() };
    let fusable = src == call_dst
        && matches!(
            to_tag,
            type_tag::I32 | type_tag::I64 | type_tag::F32 | type_tag::F64 | type_tag::CHAR
        )
        && reg_types.get(call_dst as usize).copied() == Some(IrType::Unknown)
        && reg_defs.get(call_dst as usize).copied() == Some(1)
        && reg_uses.get(call_dst as usize).copied() == Some(1)
        && args_slice.len() == 2
        && cs.mta.len == 0
        && cs.direct_reader.entry.is_null()
        && (cs.guarded_exclude & z42_rs::engine::ir::GUARDED_EXCLUDE_INDEX_GET) == 0
        && reg_types
            .get(args_slice[1] as usize)
            .copied()
            .is_none_or(|t| {
                matches!(
                    t,
                    IrType::Unknown | IrType::I8 | IrType::I16 | IrType::I32 | IrType::I64
                )
            })
        && cx
            .str_intrinsic_of_call(cs.str_intrinsic, cs.mta, args_slice)
            .is_none();
    if !fusable {
        return false;
    }

    cx.emit_guarded_index_get_ic(
        call_dst,
        cs.func,
        cs.args,
        cs.method_id,
        cs.token_ptr,
        cs.linear_offset,
        Some((cv_dst, to_tag)),
    );
    if let Some(slot) = cx.block_int_consts.get_mut(call_dst as usize) {
        *slot = None;
    }
    if let Some(slot) = cx.block_int_consts.get_mut(cv_dst as usize) {
        *slot = None;
    }
    true
}

/// Dispatch a single IR instruction to its domain translator on [`TxCtx`].
pub(super) fn dispatch_insn(
    cx: &mut TxCtx,
    instr: &IrInsn,
    max_reg: u32,
    func_name: &str,
) -> Result<(), String> {
    match instr {
        // Type hints do not reserve frame slots. Copy has a void helper
        // and unsigned ToStr forms a slot address directly.
        IrInsn::Copy { src, .. } | IrInsn::ToStr { src, .. } if *src > max_reg => Err(format!(
            "JIT: source register %{src} outside frame of `{func_name}`"
        )),
        IrInsn::ConstI32 { .. }
        | IrInsn::ConstI64 { .. }
        | IrInsn::ConstF64 { .. }
        | IrInsn::ConstBool { .. }
        | IrInsn::ConstChar { .. }
        | IrInsn::ConstNull { .. }
        | IrInsn::ConstStr { .. }
        | IrInsn::Copy { .. }
        | IrInsn::StrConcat { .. }
        | IrInsn::ToStr { .. } => cx.tr_value(instr),

        IrInsn::Add { .. }
        | IrInsn::Sub { .. }
        | IrInsn::Mul { .. }
        | IrInsn::Div { .. }
        | IrInsn::Rem { .. }
        | IrInsn::And { .. }
        | IrInsn::Or { .. }
        | IrInsn::Not { .. }
        | IrInsn::Neg { .. }
        | IrInsn::BitAnd { .. }
        | IrInsn::BitOr { .. }
        | IrInsn::BitXor { .. }
        | IrInsn::BitNot { .. }
        | IrInsn::Shl { .. }
        | IrInsn::Shr { .. } => cx.tr_arith(instr),

        IrInsn::Eq { .. }
        | IrInsn::Ne { .. }
        | IrInsn::Lt { .. }
        | IrInsn::Le { .. }
        | IrInsn::Gt { .. }
        | IrInsn::Ge { .. } => cx.tr_compare(instr),

        IrInsn::Convert { .. } => cx.tr_convert(instr),

        IrInsn::Call { .. }
        | IrInsn::Builtin { .. }
        | IrInsn::CallNative { .. }
        | IrInsn::LoadFn { .. }
        | IrInsn::MkClos { .. }
        | IrInsn::CallIndirect { .. } => cx.tr_call(instr),

        IrInsn::ArrayNew { .. }
        | IrInsn::ArrayNewLit { .. }
        | IrInsn::ArrayGet { .. }
        | IrInsn::ArraySet { .. }
        | IrInsn::ArrayLen { .. } => cx.tr_array(instr),

        IrInsn::ObjNew { .. }
        | IrInsn::Typeof { .. }
        | IrInsn::FieldGet { .. }
        | IrInsn::FieldSet { .. }
        | IrInsn::VCall { .. }
        | IrInsn::IsInstance { .. }
        | IrInsn::AsCast { .. }
        | IrInsn::StaticGet { .. }
        | IrInsn::StaticSet { .. } => cx.tr_object(instr),

        IrInsn::StructAlloc { .. }
        | IrInsn::StructCopy { .. }
        | IrInsn::StructCopyDynamic { .. }
        | IrInsn::StructFieldGetPrim { .. }
        | IrInsn::StructFieldSetPrim { .. }
        | IrInsn::DefaultOf { .. }
        | IrInsn::MethodTypeArg { .. }
        | IrInsn::LoadMethodWitness { .. }
        | IrInsn::MethodStructAlloc { .. }
        | IrInsn::MethodDefault { .. }
        | IrInsn::LoadLocalAddr { .. }
        | IrInsn::LoadElemAddr { .. }
        | IrInsn::LoadFieldAddr { .. }
        | IrInsn::PinPtr { .. }
        | IrInsn::UnpinPtr { .. } => cx.tr_structs(instr),

        IrInsn::CallNativeVtable { .. } => Err(format!(
            "JIT: unsupported baseline-only opcode in `{func_name}`"
        )),
    }
}

/// Emit end-of-block loop-preheader hoists (entry-block global hoists and scoped
/// inner-loop preheader hoists) prior to translating the block terminator.
#[allow(clippy::too_many_arguments)]
pub(super) fn emit_post_block_hoists(
    cx: &mut TxCtx,
    is_bce_fast: bool,
    block_idx: usize,
    entry_mode: EntryMode,
    can_hoist_b0: bool,
    reg_types: &[IrType],
    max_reg: u32,
    blocks: &[IrBlock],
    in_loop: &[bool],
    insns: &[IrInsn],
    strs: &[AbiStr],
    call_sites: &[IrCallSite],
    reg_reads: &[bool],
    reg_defs: &[u32],
    reg_uses: &[u32],
    exceptions: &[IrException],
    layout: &VmLayout,
    ptr: Type,
    frame_val: Value,
    ctx_val: Value,
    regs_base: Value,
    hoist_arr_hr: Option<FuncRef>,
    hoist_ref_hr: Option<FuncRef>,
    ref_stores_inline: bool,
    hoist_plan: &LoopHoistPlan,
) {
    if is_bce_fast {
        return;
    }
    if block_idx == 0 && entry_mode == EntryMode::Normal && can_hoist_b0 {
        cx.cache.flush(cx.builder, cx.regs_base);
        let after_b0_written = hoist::collect_mutated_regs_after_entry(blocks, insns, exceptions);
        hoist::emit_hoists_into(
            cx.builder,
            reg_types,
            blocks,
            in_loop,
            insns,
            strs,
            layout,
            ptr,
            frame_val,
            ctx_val,
            regs_base,
            &after_b0_written,
            hoist_arr_hr,
            hoist_ref_hr,
            ref_stores_inline,
            true,
            cx.hoisted_arrays,
            cx.hoisted_fields,
            cx.hoisted_ref_arrays,
        );
        if !cx.is_aot() {
            for (_, loop_mask) in &hoist_plan.b0_loops {
                hoist::emit_pure_loop_index_get_hoist(
                    cx.builder,
                    cx.cache,
                    reg_types,
                    max_reg,
                    blocks,
                    loop_mask,
                    insns,
                    call_sites,
                    reg_reads,
                    reg_defs,
                    reg_uses,
                    exceptions,
                    layout,
                    ptr,
                    regs_base,
                    &mut cx.ics.append_ics,
                    cx.scoped_hoists,
                );
                hoist::emit_pure_loop_append_hoist(
                    cx.builder,
                    cx.cache,
                    reg_types,
                    max_reg,
                    blocks,
                    loop_mask,
                    insns,
                    call_sites,
                    reg_reads,
                    exceptions,
                    layout,
                    ptr,
                    regs_base,
                    &mut cx.ics.append_ics,
                    cx.scoped_hoists,
                );
            }
        }
    }
    if !hoist_plan.by_preheader[block_idx].is_empty() {
        for (header, loop_mask) in &hoist_plan.by_preheader[block_idx] {
            hoist::emit_scoped_hoists_into(
                cx.builder,
                cx.cache,
                reg_types,
                blocks,
                *header,
                loop_mask,
                insns,
                exceptions,
                ptr,
                frame_val,
                ctx_val,
                regs_base,
                hoist_arr_hr,
                hoist_ref_hr,
                cx.hoisted_arrays,
                cx.hoisted_ref_arrays,
                cx.scoped_hoists,
            );
            if !cx.is_aot() {
                hoist::emit_pure_loop_index_get_hoist(
                    cx.builder,
                    cx.cache,
                    reg_types,
                    max_reg,
                    blocks,
                    loop_mask,
                    insns,
                    call_sites,
                    reg_reads,
                    reg_defs,
                    reg_uses,
                    exceptions,
                    layout,
                    ptr,
                    regs_base,
                    &mut cx.ics.append_ics,
                    cx.scoped_hoists,
                );
                hoist::emit_pure_loop_append_hoist(
                    cx.builder,
                    cx.cache,
                    reg_types,
                    max_reg,
                    blocks,
                    loop_mask,
                    insns,
                    call_sites,
                    reg_reads,
                    exceptions,
                    layout,
                    ptr,
                    regs_base,
                    &mut cx.ics.append_ics,
                    cx.scoped_hoists,
                );
            }
        }
    }
}
