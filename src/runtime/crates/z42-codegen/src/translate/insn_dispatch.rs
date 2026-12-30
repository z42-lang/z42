//! Opcode helper prescan and per-block instruction dispatch pass for [`super::translate_function`].

use super::analysis::instr_uses_int_cache;
use super::bce::BceLoop;
use super::ctx::TxCtx;
use super::{hoist, native_mem, EntryMode};
use cranelift_codegen::ir::{Block, FuncRef, InstBuilder};
use std::collections::HashMap;
use z42_rs::engine::ir::{IrAuxSite, IrBlock, IrException, IrInsn, IrTerm, IrType};

pub(super) const F_CONST_I32: u128 = 1 << 0;
pub(super) const F_CONST_I64: u128 = 1 << 1;
pub(super) const F_CONST_F64: u128 = 1 << 2;
pub(super) const F_CONST_BOOL: u128 = 1 << 3;
pub(super) const F_CONST_CHAR: u128 = 1 << 4;
pub(super) const F_CONST_NULL: u128 = 1 << 5;
pub(super) const F_CONST_STR: u128 = 1 << 6;
pub(super) const F_COPY: u128 = 1 << 7;
pub(super) const F_ADD: u128 = 1 << 8;
pub(super) const F_SUB: u128 = 1 << 9;
pub(super) const F_MUL: u128 = 1 << 10;
pub(super) const F_DIV: u128 = 1 << 11;
pub(super) const F_REM: u128 = 1 << 12;
pub(super) const F_EQ: u128 = 1 << 13;
pub(super) const F_NE: u128 = 1 << 14;
pub(super) const F_LT: u128 = 1 << 15;
pub(super) const F_LE: u128 = 1 << 16;
pub(super) const F_GT: u128 = 1 << 17;
pub(super) const F_GE: u128 = 1 << 18;
pub(super) const F_AND: u128 = 1 << 19;
pub(super) const F_OR: u128 = 1 << 20;
pub(super) const F_NOT: u128 = 1 << 21;
pub(super) const F_NEG: u128 = 1 << 22;
pub(super) const F_BIT_AND: u128 = 1 << 23;
pub(super) const F_BIT_OR: u128 = 1 << 24;
pub(super) const F_BIT_XOR: u128 = 1 << 25;
pub(super) const F_BIT_NOT: u128 = 1 << 26;
pub(super) const F_SHL: u128 = 1 << 27;
pub(super) const F_SHR: u128 = 1 << 28;
pub(super) const F_STR_CONCAT: u128 = 1 << 29;
pub(super) const F_TO_STR: u128 = 1 << 30;
pub(super) const F_CALL: u128 = 1 << 31;
pub(super) const F_BUILTIN: u128 = 1 << 32;
pub(super) const F_NATIVE_MODULE: u128 = 1 << 33;
pub(super) const F_ARRAY_NEW: u128 = 1 << 34;
pub(super) const F_ARRAY_NEW_LIT: u128 = 1 << 35;
pub(super) const F_ARRAY_GET: u128 = 1 << 36;
pub(super) const F_ARRAY_SET: u128 = 1 << 37;
pub(super) const F_ARRAY_LEN: u128 = 1 << 38;
pub(super) const F_OBJ_NEW: u128 = 1 << 39;
pub(super) const F_TYPEOF: u128 = 1 << 40;
pub(super) const F_FIELD_GET: u128 = 1 << 41;
pub(super) const F_FIELD_SET: u128 = 1 << 42;
pub(super) const F_VCALL: u128 = 1 << 43;
pub(super) const F_IS_INSTANCE: u128 = 1 << 44;
pub(super) const F_AS_CAST: u128 = 1 << 45;
pub(super) const F_STATIC_GET: u128 = 1 << 46;
pub(super) const F_STATIC_SET: u128 = 1 << 47;
pub(super) const F_STRUCT_ALLOC: u128 = 1 << 48;
pub(super) const F_STRUCT_COPY: u128 = 1 << 49;
pub(super) const F_STRUCT_COPY_DYN: u128 = 1 << 50;
pub(super) const F_STRUCT_GET_PRIM: u128 = 1 << 51;
pub(super) const F_STRUCT_SET_PRIM: u128 = 1 << 52;
pub(super) const F_LOAD_FN: u128 = 1 << 53;
pub(super) const F_MK_CLOS: u128 = 1 << 54;
pub(super) const F_CALL_INDIRECT: u128 = 1 << 55;
pub(super) const F_DEFAULT_OF: u128 = 1 << 56;
pub(super) const F_METHOD_TYPE_ARG: u128 = 1 << 57;
pub(super) const F_LOAD_WITNESS: u128 = 1 << 58;
pub(super) const F_METHOD_STRUCT: u128 = 1 << 59;
pub(super) const F_METHOD_DEFAULT: u128 = 1 << 60;
pub(super) const F_CONVERT: u128 = 1 << 61;
pub(super) const F_GET_BOOL: u128 = 1 << 62;
pub(super) const F_THROW: u128 = 1 << 63;
pub(super) const F_EXCEPTIONS: u128 = 1 << 64;
pub(super) const F_LOAD_LOCAL_ADDR: u128 = 1 << 65;
pub(super) const F_LOAD_ELEM_ADDR: u128 = 1 << 66;
pub(super) const F_LOAD_FIELD_ADDR: u128 = 1 << 67;
pub(super) const F_PIN_PTR: u128 = 1 << 68;
pub(super) const F_UNPIN_PTR: u128 = 1 << 69;

/// Pre-scan opcodes so only helper `FuncRef`s actually reachable in this function are declared.
pub(super) fn prescan_needed_helpers(
    blocks: &[IrBlock],
    insns: &[IrInsn],
    aux_sites: &[IrAuxSite],
    exceptions: &[IrException],
    reg_types: &[IrType],
) -> (u128, bool) {
    let mut need: u128 = 0;
    if !exceptions.is_empty() {
        need |= F_EXCEPTIONS;
    }
    for b in blocks {
        match b.terminator {
            IrTerm::BrCond { cond, .. } => {
                if reg_types.get(cond as usize).copied() != Some(IrType::Bool) {
                    need |= F_GET_BOOL;
                }
            }
            IrTerm::Throw { .. } => need |= F_THROW | F_EXCEPTIONS,
            _ => {}
        }
    }
    let mut has_async_builtin = false;
    for ins in insns {
        if let IrInsn::Builtin { site, .. } = *ins {
            if let Some(IrAuxSite::Builtin { name, .. }) = aux_sites.get(site as usize) {
                let s = unsafe { name.as_str() };
                if matches!(s, "__async_suspend" | "__await_task" | "__sync_await") {
                    has_async_builtin = true;
                }
            }
        }
        need |= match *ins {
            IrInsn::ConstI32 { .. } => F_CONST_I32,
            IrInsn::ConstI64 { .. } => F_CONST_I64,
            IrInsn::ConstF64 { .. } => F_CONST_F64,
            IrInsn::ConstBool { .. } => F_CONST_BOOL,
            IrInsn::ConstChar { .. } => F_CONST_CHAR,
            IrInsn::ConstNull { .. } => F_CONST_NULL,
            IrInsn::ConstStr { .. } => F_CONST_STR,
            IrInsn::Copy { .. } => F_COPY,
            IrInsn::Add { .. } => F_ADD,
            IrInsn::Sub { .. } => F_SUB,
            IrInsn::Mul { .. } => F_MUL,
            IrInsn::Div { .. } => F_DIV,
            IrInsn::Rem { .. } => F_REM,
            IrInsn::Eq { .. } => F_EQ,
            IrInsn::Ne { .. } => F_NE,
            IrInsn::Lt { .. } => F_LT,
            IrInsn::Le { .. } => F_LE,
            IrInsn::Gt { .. } => F_GT,
            IrInsn::Ge { .. } => F_GE,
            IrInsn::And { .. } => F_AND,
            IrInsn::Or { .. } => F_OR,
            IrInsn::Not { .. } => F_NOT,
            IrInsn::Neg { .. } => F_NEG,
            IrInsn::BitAnd { .. } => F_BIT_AND,
            IrInsn::BitOr { .. } => F_BIT_OR,
            IrInsn::BitXor { .. } => F_BIT_XOR,
            IrInsn::BitNot { .. } => F_BIT_NOT,
            IrInsn::Shl { .. } => F_SHL,
            IrInsn::Shr { .. } => F_SHR,
            IrInsn::StrConcat { .. } => F_STR_CONCAT,
            IrInsn::ToStr { .. } => F_TO_STR,
            IrInsn::Call { .. } => F_CALL,
            IrInsn::Builtin { .. } => F_BUILTIN | F_COPY,
            IrInsn::CallNative { .. } => F_NATIVE_MODULE,
            IrInsn::ArrayNew { .. } => F_ARRAY_NEW,
            IrInsn::ArrayNewLit { .. } => F_ARRAY_NEW_LIT,
            IrInsn::ArrayGet { .. } => F_ARRAY_GET,
            IrInsn::ArraySet { .. } => F_ARRAY_SET,
            IrInsn::ArrayLen { .. } => F_ARRAY_LEN,
            IrInsn::ObjNew { .. } => F_OBJ_NEW,
            IrInsn::Typeof { .. } => F_TYPEOF,
            IrInsn::FieldGet { .. } => F_FIELD_GET,
            IrInsn::FieldSet { .. } => F_FIELD_SET,
            IrInsn::VCall { .. } => F_VCALL,
            IrInsn::IsInstance { .. } => F_IS_INSTANCE,
            IrInsn::AsCast { .. } => F_AS_CAST,
            IrInsn::StaticGet { .. } => F_STATIC_GET,
            IrInsn::StaticSet { .. } => F_STATIC_SET,
            IrInsn::StructAlloc { .. } => F_STRUCT_ALLOC,
            IrInsn::StructCopy { .. } => F_STRUCT_COPY,
            IrInsn::StructCopyDynamic { .. } => F_STRUCT_COPY_DYN,
            IrInsn::StructFieldGetPrim { .. } => F_STRUCT_GET_PRIM,
            IrInsn::StructFieldSetPrim { .. } => F_STRUCT_SET_PRIM,
            IrInsn::LoadFn { .. } => F_LOAD_FN,
            IrInsn::MkClos { .. } => F_MK_CLOS,
            IrInsn::CallIndirect { .. } => F_CALL_INDIRECT,
            IrInsn::DefaultOf { .. } => F_DEFAULT_OF,
            IrInsn::MethodTypeArg { .. } => F_METHOD_TYPE_ARG,
            IrInsn::LoadMethodWitness { .. } => F_LOAD_WITNESS,
            IrInsn::MethodStructAlloc { .. } => F_METHOD_STRUCT,
            IrInsn::MethodDefault { .. } => F_METHOD_DEFAULT,
            IrInsn::Convert { .. } => F_CONVERT,
            IrInsn::LoadLocalAddr { .. } => F_LOAD_LOCAL_ADDR,
            IrInsn::LoadElemAddr { .. } => F_LOAD_ELEM_ADDR,
            IrInsn::LoadFieldAddr { .. } => F_LOAD_FIELD_ADDR,
            IrInsn::PinPtr { .. } => F_PIN_PTR,
            IrInsn::UnpinPtr { .. } => F_UNPIN_PTR,
            _ => 0,
        };
    }
    (need, has_async_builtin)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn scan_direct_call_policy(
    is_aot: bool,
    need: u128,
    blocks: &[IrBlock],
    insns: &[IrInsn],
    call_sites: &[z42_rs::engine::ir::IrCallSite],
    vcall_sites: &[z42_rs::engine::ir::IrVCallSite],
    aux_sites: &[IrAuxSite],
    in_loop: &[bool],
    is_throw_block: &[bool],
    max_reg: u32,
    func_name: &str,
) -> (bool, bool) {
    if is_aot || !cfg!(target_pointer_width = "64") {
        return (false, false);
    }
    let mut direct_call_candidates = 0usize;
    let mut max_calls_in_block = 0usize;
    let mut has_hot_direct_call = false;
    if (need & (F_CALL | F_VCALL | F_OBJ_NEW)) != 0 {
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
                            && cs.str_intrinsic == z42_rs::engine::ir::IrStrIntrinsic::None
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
                            && vs.str_intrinsic == z42_rs::engine::ir::IrStrIntrinsic::None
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
    }
    let allow_non_loop = direct_call_candidates <= 4
        || (direct_call_candidates <= 12 && max_calls_in_block <= 2);
    let enable = has_hot_direct_call || (allow_non_loop && direct_call_candidates > 0);
    (allow_non_loop, enable)
}

pub(super) fn is_legacy_suspend_follower(next: Option<&IrInsn>, aux_sites: &[IrAuxSite]) -> bool {
    if let Some(IrInsn::Builtin { site, .. }) = next {
        if let IrAuxSite::Builtin { name, .. } = aux_sites[*site as usize] {
            let s = unsafe { name.as_str() };
            return s == "__async_suspend" || s == "__sync_await";
        }
    }
    false
}

pub(super) fn is_resume_site(instr: &IrInsn, next: Option<&IrInsn>, aux_sites: &[IrAuxSite]) -> bool {
    match *instr {
        IrInsn::Builtin { site, .. } => {
            if let IrAuxSite::Builtin { name, .. } = aux_sites[site as usize] {
                let s = unsafe { name.as_str() };
                if s == "__async_suspend" || s == "__await_task" {
                    return true;
                }
                if s == "__sync_await" || native_mem::is_inline_native_mem_builtin(s) {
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

impl<'a, 'b> TxCtx<'a, 'b> {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn translate_block_pass(
        &mut self,
        slice: &[IrInsn],
        block_insns_len: usize,
        terminator: IrTerm,
        is_bce_fast: bool,
        entry_mode: EntryMode,
        can_hoist_b0: bool,
        hoist_arr_hr: Option<FuncRef>,
        hoist_ref_hr: Option<FuncRef>,
        reg_uses: &[u32],
        hoist_plan: &hoist::LoopHoistPlan,
        bce_by_pre: &'a HashMap<usize, BceLoop>,
        fast_targets: &[Block],
        bce_fast_blocks: &mut HashMap<usize, (Block, Vec<u32>)>,
        resume_after_blocks: &[Block],
        next_resume_site: &mut usize,
    ) -> Result<(), String> {
        let block_idx = self.block_idx;
        let is_aot = self.is_aot();

        let early_b0_modes = if cfg!(target_pointer_width = "64")
            && !is_bce_fast
            && block_idx == 0
            && entry_mode == EntryMode::Normal
            && can_hoist_b0
            && hoist_arr_hr.is_some()
        {
            let after_b0_written = hoist::collect_mutated_regs_after_entry(
                self.blocks,
                self.insns,
                self.exceptions,
            );
            hoist::collect_inline_packed_modes(
                self.reg_types,
                self.blocks,
                self.in_loop,
                self.insns,
                &after_b0_written,
                self.hoisted_arrays,
            )
            .into_iter()
            .filter(|&(arr, _)| self.reg_defs.get(arr as usize).copied() == Some(1))
            .collect::<HashMap<_, _>>()
        } else {
            HashMap::new()
        };

        let mut local_i = 0usize;
        while local_i < slice.len() {
            let instr = &slice[local_i];
            let next_instr = slice.get(local_i + 1);
            self.local_i = local_i;
            self.pending_br_cond = None;
            self.prev_tagged_reg = self.pending_tagged_reg.take();
            let early_hoist_dst = instr
                .written_reg()
                .filter(|d| early_b0_modes.contains_key(d));
            self.next_field_obj = early_hoist_dst.or_else(|| match next_instr {
                Some(
                    IrInsn::FieldGet { obj, .. }
                    | IrInsn::FieldSet { obj, .. }
                    | IrInsn::VCall { obj, .. },
                ) => Some(*obj),
                _ => None,
            });
            self.next_is_legacy_suspend = is_legacy_suspend_follower(next_instr, self.aux_sites);
            if !instr_uses_int_cache(self.reg_types, instr) {
                self.cache.flush(self.builder, self.regs_base);
            }
            // Fuse adjacent `call_dst = Call(2-arg guarded index get)` + `cv_dst = Convert(call_dst, to_tag)`
            // when `call_dst` is single-def, single-use `Unknown` and `to_tag` maps directly to a
            // packed backing array mode (I32 / I64 / F32 / F64 / Char).
            if !is_aot && entry_mode != EntryMode::AsyncResume {
                if let (
                    IrInsn::Call { dst: call_dst, site },
                    Some(IrInsn::Convert {
                        dst: cv_dst,
                        src,
                        to_tag,
                    }),
                ) = (*instr, next_instr.copied())
                {
                    use z42_abi::types::type_tag;
                    let cs = self.call_sites[site as usize];
                    let args_slice = unsafe { cs.args.as_slice() };
                    let fusable = src == call_dst
                        && matches!(
                            to_tag,
                            type_tag::I32
                                | type_tag::I64
                                | type_tag::F32
                                | type_tag::F64
                                | type_tag::CHAR
                        )
                        && self.reg_types.get(call_dst as usize).copied() == Some(IrType::Unknown)
                        && self.reg_defs.get(call_dst as usize).copied() == Some(1)
                        && reg_uses.get(call_dst as usize).copied() == Some(1)
                        && args_slice.len() == 2
                        && cs.mta.len == 0
                        && cs.direct_reader.entry.is_null()
                        && self
                            .str_intrinsic_of_call(cs.str_intrinsic, cs.mta, args_slice)
                            .is_none();
                    if fusable {
                        self.emit_guarded_index_get_ic(
                            call_dst,
                            cs.func,
                            cs.args,
                            cs.method_id,
                            cs.token_ptr,
                            cs.linear_offset,
                            Some((cv_dst, to_tag)),
                        );
                        if let Some(slot) = self.block_int_consts.get_mut(call_dst as usize) {
                            *slot = None;
                        }
                        if let Some(slot) = self.block_int_consts.get_mut(cv_dst as usize) {
                            *slot = None;
                        }
                        local_i += 2;
                        continue;
                    }
                }
            }
            match instr {
                // Type hints do not reserve frame slots. Copy has a void helper
                // and unsigned ToStr forms a slot address directly.
                IrInsn::Copy { src, .. } | IrInsn::ToStr { src, .. } if *src > self.max_reg => {
                    return Err(format!(
                        "JIT: source register %{src} outside frame of `{}`",
                        self.func_name
                    ));
                }
                IrInsn::ConstI32 { .. }
                | IrInsn::ConstI64 { .. }
                | IrInsn::ConstF64 { .. }
                | IrInsn::ConstBool { .. }
                | IrInsn::ConstChar { .. }
                | IrInsn::ConstNull { .. }
                | IrInsn::ConstStr { .. }
                | IrInsn::Copy { .. }
                | IrInsn::StrConcat { .. }
                | IrInsn::ToStr { .. } => self.tr_value(instr)?,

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
                | IrInsn::Shr { .. } => self.tr_arith(instr)?,

                IrInsn::Eq { .. }
                | IrInsn::Ne { .. }
                | IrInsn::Lt { .. }
                | IrInsn::Le { .. }
                | IrInsn::Gt { .. }
                | IrInsn::Ge { .. } => self.tr_compare(instr)?,

                IrInsn::Convert { .. } => self.tr_convert(instr)?,

                IrInsn::Call { .. }
                | IrInsn::Builtin { .. }
                | IrInsn::CallNative { .. }
                | IrInsn::LoadFn { .. }
                | IrInsn::MkClos { .. }
                | IrInsn::CallIndirect { .. } => self.tr_call(instr)?,

                IrInsn::ArrayNew { .. }
                | IrInsn::ArrayNewLit { .. }
                | IrInsn::ArrayGet { .. }
                | IrInsn::ArraySet { .. }
                | IrInsn::ArrayLen { .. } => self.tr_array(instr)?,

                IrInsn::ObjNew { .. }
                | IrInsn::Typeof { .. }
                | IrInsn::FieldGet { .. }
                | IrInsn::FieldSet { .. }
                | IrInsn::VCall { .. }
                | IrInsn::IsInstance { .. }
                | IrInsn::AsCast { .. }
                | IrInsn::StaticGet { .. }
                | IrInsn::StaticSet { .. } => self.tr_object(instr)?,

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
                | IrInsn::UnpinPtr { .. } => self.tr_structs(instr)?,

                IrInsn::CallNativeVtable { .. } => {
                    return Err(format!(
                        "JIT: unsupported baseline-only opcode in `{}`",
                        self.func_name
                    ));
                }
            }
            if let Some(dst) = instr.written_reg() {
                #[cfg(target_pointer_width = "64")]
                if let Some(mode) = early_b0_modes.get(&dst).copied() {
                    if !self.hoisted_arrays.contains_key(&dst) {
                        self.cache.flush(self.builder, self.regs_base);
                        let cached = self
                            .pending_tagged_reg
                            .take()
                            .filter(|(r, _, _)| *r == dst)
                            .map(|(_, t, p)| (t, p));
                        let vals = hoist::emit_inline_packed_array_mode(
                            self.builder,
                            self.layout,
                            self.ptr,
                            self.regs_base,
                            dst,
                            mode,
                            cached,
                        );
                        self.hoisted_arrays.insert(dst, vals);
                    }
                }
                let idx = dst as usize;
                let is_int = self
                    .reg_types
                    .get(idx)
                    .copied()
                    .is_some_and(IrType::is_integer)
                    && !self.addr_taken_regs.get(idx).copied().unwrap_or(false);
                if let Some(slot) = self.block_int_consts.get_mut(idx) {
                    *slot = if is_int {
                        match *instr {
                            IrInsn::ConstI32 { val, .. } => Some(val as i64),
                            IrInsn::ConstI64 { val, .. } => Some(val),
                            _ => None,
                        }
                    } else {
                        None
                    };
                }
            }
            if entry_mode == EntryMode::AsyncResume
                && is_resume_site(instr, next_instr, self.aux_sites)
            {
                let after_blk = resume_after_blocks[*next_resume_site];
                *next_resume_site += 1;
                self.pending_br_cond = None;
                self.block_int_consts.fill(None);
                self.cache.flush(self.builder, self.regs_base);
                self.builder.ins().jump(after_blk, &[]);
                self.builder.switch_to_block(after_blk);
            }
            local_i += 1;
        }
        if !is_bce_fast && block_idx == 0 && entry_mode == EntryMode::Normal && can_hoist_b0 {
            self.cache.flush(self.builder, self.regs_base);
            let after_b0_written = hoist::collect_mutated_regs_after_entry(
                self.blocks,
                self.insns,
                self.exceptions,
            );
            hoist::emit_hoists_into(
                self.builder,
                self.reg_types,
                self.blocks,
                self.in_loop,
                self.insns,
                self.strs,
                self.layout,
                self.ptr,
                self.frame_val,
                self.ctx_val,
                self.regs_base,
                &after_b0_written,
                hoist_arr_hr,
                hoist_ref_hr,
                self.barrier.is_some(),
                true,
                self.hoisted_arrays,
                self.hoisted_fields,
                self.hoisted_ref_arrays,
            );
            if !is_aot {
                for (_, loop_mask) in &hoist_plan.b0_loops {
                    hoist::emit_pure_loop_index_get_hoist(
                        self.builder,
                        self.cache,
                        self.reg_types,
                        self.max_reg,
                        self.blocks,
                        loop_mask,
                        self.insns,
                        self.call_sites,
                        self.reg_reads,
                        self.reg_defs,
                        reg_uses,
                        self.exceptions,
                        self.layout,
                        self.ptr,
                        self.regs_base,
                        &mut self.ics.append_ics,
                        self.scoped_hoists,
                    );
                    hoist::emit_pure_loop_append_hoist(
                        self.builder,
                        self.cache,
                        self.reg_types,
                        self.max_reg,
                        self.blocks,
                        loop_mask,
                        self.insns,
                        self.call_sites,
                        self.reg_reads,
                        self.exceptions,
                        self.layout,
                        self.ptr,
                        self.regs_base,
                        &mut self.ics.append_ics,
                        self.scoped_hoists,
                    );
                }
            }
        }
        if !is_bce_fast && !hoist_plan.by_preheader[block_idx].is_empty() {
            for (header, loop_mask) in &hoist_plan.by_preheader[block_idx] {
                hoist::emit_scoped_hoists_into(
                    self.builder,
                    self.cache,
                    self.reg_types,
                    self.blocks,
                    *header,
                    loop_mask,
                    self.insns,
                    self.exceptions,
                    self.ptr,
                    self.frame_val,
                    self.ctx_val,
                    self.regs_base,
                    hoist_arr_hr,
                    hoist_ref_hr,
                    self.hoisted_arrays,
                    self.hoisted_ref_arrays,
                    self.scoped_hoists,
                );
                if !is_aot {
                    hoist::emit_pure_loop_index_get_hoist(
                        self.builder,
                        self.cache,
                        self.reg_types,
                        self.max_reg,
                        self.blocks,
                        loop_mask,
                        self.insns,
                        self.call_sites,
                        self.reg_reads,
                        self.reg_defs,
                        reg_uses,
                        self.exceptions,
                        self.layout,
                        self.ptr,
                        self.regs_base,
                        &mut self.ics.append_ics,
                        self.scoped_hoists,
                    );
                    hoist::emit_pure_loop_append_hoist(
                        self.builder,
                        self.cache,
                        self.reg_types,
                        self.max_reg,
                        self.blocks,
                        loop_mask,
                        self.insns,
                        self.call_sites,
                        self.reg_reads,
                        self.exceptions,
                        self.layout,
                        self.ptr,
                        self.regs_base,
                        &mut self.ics.append_ics,
                        self.scoped_hoists,
                    );
                }
            }
        }
        self.bce_pre_target = if !is_bce_fast {
            bce_by_pre.get(&block_idx).and_then(|bce| {
                let bound_ok = if bce.bound_is_ref {
                    self.hoisted_ref_arrays.contains_key(&bce.bound_arr)
                        || self
                            .scoped_hoists
                            .get_ref_array(bce.bound_arr, bce.body_idx)
                            .is_some()
                } else {
                    self.hoisted_arrays.contains_key(&bce.bound_arr)
                        || self
                            .scoped_hoists
                            .get_array(bce.bound_arr, bce.body_idx)
                            .is_some()
                };
                if !bound_ok {
                    return None;
                }
                let active_extra: Vec<u32> = bce
                    .extra_arrs
                    .iter()
                    .map(|&(a, _)| a)
                    .filter(|&a| {
                        self.hoisted_arrays.contains_key(&a)
                            || self.scoped_hoists.get_array(a, bce.body_idx).is_some()
                    })
                    .collect();
                let fast_blk = if bce.body_idx == bce.latch_idx {
                    let target = self.builder.create_block();
                    bce_fast_blocks.insert(bce.body_idx, (target, active_extra.clone()));
                    target
                } else {
                    for (offset, &target) in
                        fast_targets[bce.body_idx..=bce.latch_idx].iter().enumerate()
                    {
                        bce_fast_blocks
                            .insert(bce.body_idx + offset, (target, active_extra.clone()));
                    }
                    fast_targets[bce.body_idx]
                };
                Some((bce, fast_blk, active_extra))
            })
        } else {
            None
        };
        self.local_i = block_insns_len;
        self.tr_terminator(terminator)
    }
}
