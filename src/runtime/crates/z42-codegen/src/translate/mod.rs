//! Cranelift IR translation: pure C ABI [`IrFunction`] → native machine code.

use core::ffi::c_void;
use cranelift_codegen::ir::condcodes::IntCC;
use cranelift_codegen::ir::types;
use cranelift_codegen::ir::{AbiParam, InstBuilder, MemFlagsData};
use cranelift_codegen::Context;
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext, Variable};
use cranelift_module::Module as CraneliftModule;
use z42_rs::engine::ir::{AbiStr, IrFunction, IrInsn, IrType};
use z42_rs::engine::layout::VmLayout;

pub use crate::imports::HelperIds;
use insn_dispatch::{
    prescan_needed_helpers, F_ADD, F_AND, F_ARRAY_GET, F_ARRAY_LEN, F_ARRAY_NEW, F_ARRAY_NEW_LIT,
    F_ARRAY_SET, F_AS_CAST, F_BIT_AND, F_BIT_NOT, F_BIT_OR, F_BIT_XOR, F_BUILTIN, F_CALL,
    F_CALL_INDIRECT, F_CONST_BOOL, F_CONST_CHAR, F_CONST_F64, F_CONST_I32, F_CONST_I64,
    F_CONST_NULL, F_CONST_STR, F_CONVERT, F_COPY, F_DEFAULT_OF, F_DIV, F_EQ, F_EXCEPTIONS,
    F_FIELD_GET, F_FIELD_SET, F_GE, F_GET_BOOL, F_GT, F_IS_INSTANCE, F_LE, F_LOAD_ELEM_ADDR,
    F_LOAD_FIELD_ADDR, F_LOAD_FN, F_LOAD_LOCAL_ADDR, F_LOAD_WITNESS, F_LT, F_METHOD_DEFAULT,
    F_METHOD_STRUCT, F_METHOD_TYPE_ARG, F_MK_CLOS, F_MUL, F_NATIVE_MODULE, F_NE, F_NEG, F_NOT,
    F_OBJ_NEW, F_OR, F_PIN_PTR, F_REM, F_SHL, F_SHR, F_STATIC_GET, F_STATIC_SET, F_STRUCT_ALLOC,
    F_STRUCT_COPY, F_STRUCT_COPY_DYN, F_STRUCT_GET_PRIM, F_STRUCT_SET_PRIM, F_STR_CONCAT, F_SUB,
    F_THROW, F_TO_STR, F_TYPEOF, F_UNPIN_PTR, F_VCALL,
};
use reg_access::{
    load_payload, load_payload_i64, load_tag, reg_addr, store_const_tag, store_tag_const,
    store_tagged, RegCache, TAG_BOOL, TAG_CHAR, TAG_F64, TAG_FUNCREF, TAG_I64, TAG_NULL, TAG_STR,
};

mod reg_access;
mod ctx;
mod hoist;
mod hoist_append;
mod bce;
use ctx::TxCtx;
mod value;
mod arith;
mod compare;
mod convert;
mod call;
mod call_direct;
mod array;
mod array_ref;
mod array_new;
#[cfg(target_pointer_width = "64")]
mod array_layout;
#[cfg(target_pointer_width = "64")]
mod object_layout;
mod object;
mod object_ic;
mod structs;
mod term;
mod str_intrinsics;
mod native_mem;
mod barrier;
mod field_ic;
mod ic_append;
mod ic_guarded_field;
mod ic_index_get;
mod ic_index_get_vcall;
mod ic_key_get;
mod ic_vcall;
mod ic_vcall_expr;
mod static_field;
mod insn_dispatch;

mod control;
mod analysis;
mod analysis_masks;
mod liveness;
mod reg_var;
mod predicates;
mod emit_int;
mod emit_fc;

use analysis::*;
use control::*;
use emit_fc::*;
use emit_int::*;
use predicates::*;
use reg_var::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EntryMode {
    Normal,
    Osr(usize),
    AsyncResume,
}

#[allow(clippy::too_many_arguments)]
pub fn translate_function<M: CraneliftModule>(
    module: &mut M,
    ctx: &mut Context,
    fb_ctx: &mut FunctionBuilderContext,
    helper_ids: &HelperIds,
    layout: &VmLayout,
    ics: &mut crate::ic::IcArena,
    mut rodata: Option<&mut crate::rodata::AotRodataPool>,
    func: &IrFunction,
    entry_mode: EntryMode,
    debug_promote: bool,
) -> Result<(Vec<(u32, u32)>, [u64; 2]), String> {
    debug_assert_eq!(layout.value_stride, reg_access::VALUE_STRIDE);

    let is_aot = rodata.is_some();
    let func_name = unsafe { func.name.as_str() };
    let reg_types = unsafe { func.reg_types() };
    let blocks = unsafe { func.blocks() };
    let insns = unsafe { func.insns() };
    let exceptions = unsafe { func.exceptions() };
    let call_sites = unsafe { func.call_sites() };
    let vcall_sites = unsafe { func.vcall_sites() };
    let aux_sites = unsafe { func.aux_sites() };
    let strs = unsafe { func.strs() };

    if blocks.is_empty() {
        return Err(format!("JIT: function `{func_name}` has zero blocks"));
    }
    if let EntryMode::Osr(k) = entry_mode {
        if k >= blocks.len() {
            return Err(format!(
                "JIT: OSR entry block {k} out of range (blocks={})",
                blocks.len()
            ));
        }
    }

    let (resume_sites, suspend_site_count) = if entry_mode == EntryMode::AsyncResume {
        let (sites, suspend_count) =
            control::collect_resume_sites(blocks, insns, aux_sites, exceptions);
        if sites.is_empty() {
            return Err(format!("JIT: async resume for `{func_name}` has zero suspend sites"));
        }
        (sites, suspend_count)
    } else {
        (Vec::new(), 0)
    };

    let barrier = if !is_aot
        && !func.barrier_mode_ptr.is_null()
        && !func.barrier_promo_ptr.is_null()
    {
        Some((func.barrier_mode_ptr, func.barrier_promo_ptr))
    } else {
        None
    };

    let ptr = module.target_config().pointer_type();

    let mut cl_sig = module.make_signature();
    cl_sig.params.push(AbiParam::new(ptr));
    cl_sig.params.push(AbiParam::new(ptr));
    if entry_mode == EntryMode::AsyncResume {
        cl_sig.params.push(AbiParam::new(types::I32));
    }
    cl_sig.returns.push(AbiParam::new(types::I8));

    ctx.func.signature = cl_sig;

    let mut builder = FunctionBuilder::new(&mut ctx.func, fb_ctx);

    let cl_blocks: Vec<cranelift_codegen::ir::Block> =
        (0..blocks.len()).map(|_| builder.create_block()).collect();
    let resume_after_blocks: Vec<cranelift_codegen::ir::Block> =
        (0..suspend_site_count).map(|_| builder.create_block()).collect();

    let entry_blk = match entry_mode {
        EntryMode::Normal => cl_blocks[0],
        EntryMode::Osr(_) | EntryMode::AsyncResume => builder.create_block(),
    };
    builder.append_block_params_for_function_params(entry_blk);
    builder.switch_to_block(entry_blk);

    let frame_val = builder.block_params(entry_blk)[0];
    let ctx_val = builder.block_params(entry_blk)[1];
    let site_idx_val = if entry_mode == EntryMode::AsyncResume {
        Some(builder.block_params(entry_blk)[2])
    } else {
        None
    };

    let (need, has_async_builtin) =
        prescan_needed_helpers(blocks, insns, aux_sites, exceptions, reg_types);

    // Sentinel placeholder for helpers unreachable in this function (must stay < u32::MAX,
    // which Cranelift reserves as the PackedOption None tag).
    let unused_ref = cranelift_codegen::ir::FuncRef::from_u32(u32::MAX - 1);
    macro_rules! imp {
        ($id:expr) => {
            module.declare_func_in_func($id, builder.func)
        };
    }
    macro_rules! imp_if {
        ($mask:expr, $id:expr) => {
            if (need & ($mask)) != 0 {
                module.declare_func_in_func($id, builder.func)
            } else {
                unused_ref
            }
        };
    }

    let hr_check_safepoint_slow = imp!(helper_ids.check_safepoint_slow);
    let hr_stack_overflow = imp!(helper_ids.stack_overflow);

    let hr_const_i32 = imp_if!(F_CONST_I32, helper_ids.const_i32);
    let hr_const_i64 = imp_if!(F_CONST_I64, helper_ids.const_i64);
    let hr_const_f64 = imp_if!(F_CONST_F64, helper_ids.const_f64);
    let hr_const_bool = imp_if!(F_CONST_BOOL, helper_ids.const_bool);
    let hr_const_char = imp_if!(F_CONST_CHAR, helper_ids.const_char);
    let hr_const_null = imp_if!(F_CONST_NULL, helper_ids.const_null);
    let hr_const_str = imp_if!(F_CONST_STR, helper_ids.const_str);
    let hr_copy = imp_if!(F_COPY, helper_ids.copy);
    let hr_add = imp_if!(F_ADD, helper_ids.arith.add);
    let hr_sub = imp_if!(F_SUB, helper_ids.arith.sub);
    let hr_mul = imp_if!(F_MUL, helper_ids.arith.mul);
    let hr_div = imp_if!(F_DIV, helper_ids.arith.div);
    let hr_rem = imp_if!(F_REM, helper_ids.arith.rem);
    let hr_eq = imp_if!(F_EQ, helper_ids.arith.eq);
    let hr_ne = imp_if!(F_NE, helper_ids.arith.ne);
    let hr_lt = imp_if!(F_LT, helper_ids.arith.lt);
    let hr_le = imp_if!(F_LE, helper_ids.arith.le);
    let hr_gt = imp_if!(F_GT, helper_ids.arith.gt);
    let hr_ge = imp_if!(F_GE, helper_ids.arith.ge);
    let hr_and = imp_if!(F_AND, helper_ids.arith.and);
    let hr_or = imp_if!(F_OR, helper_ids.arith.or);
    let hr_not = imp_if!(F_NOT, helper_ids.arith.not);
    let hr_neg = imp_if!(F_NEG, helper_ids.arith.neg);
    let hr_bit_and = imp_if!(F_BIT_AND, helper_ids.arith.bit_and);
    let hr_bit_or = imp_if!(F_BIT_OR, helper_ids.arith.bit_or);
    let hr_bit_xor = imp_if!(F_BIT_XOR, helper_ids.arith.bit_xor);
    let hr_bit_not = imp_if!(F_BIT_NOT, helper_ids.arith.bit_not);
    let hr_shl = imp_if!(F_SHL, helper_ids.arith.shl);
    let hr_shr = imp_if!(F_SHR, helper_ids.arith.shr);
    let hr_eq_str = imp_if!(F_EQ | F_NE, helper_ids.arith.eq_str);
    let hr_str_index_of = imp_if!(F_CALL | F_VCALL, helper_ids.arith.str_index_of);
    let hr_add_str = imp_if!(F_ADD, helper_ids.arith.add_str);
    let hr_to_str_u64 = imp_if!(F_TO_STR, helper_ids.arith.to_str_u64);
    let hr_add_str_u64 = imp_if!(F_ADD, helper_ids.arith.add_str_u64);
    let hr_str_concat = imp_if!(F_STR_CONCAT, helper_ids.str_concat);
    let hr_to_str = imp_if!(F_TO_STR, helper_ids.to_str);
    let in_loop = hoist::loop_blocks(blocks);
    let is_throw_block: Vec<bool> = blocks
        .iter()
        .map(|b| matches!(b.terminator, z42_rs::engine::ir::IrTerm::Throw { .. }))
        .collect();
    let (allow_non_loop_direct_calls, enable_direct_call_ic) =
        insn_dispatch::scan_direct_call_policy(
            is_aot,
            need,
            blocks,
            insns,
            call_sites,
            vcall_sites,
            aux_sites,
            &in_loop,
            &is_throw_block,
            func.max_reg,
            func_name,
        );

    let hr_call = imp_if!(F_CALL, helper_ids.call);
    let hr_call_append = imp_if!(F_CALL, helper_ids.call_append);
    let hr_call_direct = if enable_direct_call_ic {
        module.declare_func_in_func(helper_ids.call_direct, builder.func)
    } else {
        hr_stack_overflow
    };
    let hr_call_mta = imp_if!(F_CALL, helper_ids.call_mta);
    let hr_direct_call_post_cold = if enable_direct_call_ic {
        module.declare_func_in_func(helper_ids.direct_call_post_cold, builder.func)
    } else {
        hr_stack_overflow
    };
    let (sig_jit_fn, direct_call_frame_slot) = if enable_direct_call_ic {
        let mut s = module.make_signature();
        s.params.push(AbiParam::new(ptr));
        s.params.push(AbiParam::new(ptr));
        s.returns.push(AbiParam::new(types::I8));
        let sig_ref = builder.import_signature(s);
        let slot = builder.create_sized_stack_slot(cranelift_codegen::ir::StackSlotData::new(
            cranelift_codegen::ir::StackSlotKind::ExplicitSlot,
            core::mem::size_of::<z42_rs::engine::layout::NativeFrame>() as u32,
            3, // 8-byte aligned
        ));
        (Some(sig_ref), Some(slot))
    } else {
        (None, None)
    };
    let first_local = (func.param_count as usize).saturating_add(usize::from(
        (func.method_flags & z42_rs::engine::ir::IR_METHOD_FLAG_SRET) != 0,
    ));
    let frame_len_normal = (func.max_reg as usize + 1).max(first_local);
    let local_count_normal = if entry_mode == EntryMode::Normal {
        frame_len_normal.saturating_sub(first_local)
    } else {
        0
    };
    let promoted = compute_promotable_regs(
        reg_types,
        func.max_reg as usize,
        first_local,
        blocks,
        insns,
        exceptions,
        true,
    );
    let reg_reads = compute_reg_reads(
        func.max_reg as usize,
        first_local,
        blocks,
        insns,
        call_sites,
        vcall_sites,
        aux_sites,
    );
    let (reg_defs, reg_uses) = compute_reg_counts(
        func.max_reg as usize,
        first_local,
        blocks,
        insns,
        exceptions,
        call_sites,
        vcall_sites,
        aux_sites,
    );
    let (addr_taken_regs, may_hold_ref) =
        compute_ref_and_addr_regs(func.max_reg as usize, insns);
    let allow_vcall_br_forward = !is_aot
        && entry_mode != EntryMode::AsyncResume
        && layout.vcall_prim_i64_id != 0
        && layout.vcall_prim_i64_id != layout.unresolved_token;
    let bool_mem_needed = compute_bool_mem_needed(
        reg_types,
        func.max_reg as usize,
        blocks,
        insns,
        exceptions,
        call_sites,
        vcall_sites,
        aux_sites,
        allow_vcall_br_forward,
    );
    const INLINE_NULL_LOCAL_LIMIT: usize = 16;
    let use_gc_mask =
        entry_mode == EntryMode::Normal && !has_async_builtin && frame_len_normal <= 128;
    let param_mask: u128 = if first_local >= 128 {
        u128::MAX
    } else {
        (1u128 << first_local) - 1
    };
    let (null_mask, gc_local_mask) = if use_gc_mask {
        compute_local_null_and_gc_masks(
            reg_types,
            first_local,
            frame_len_normal,
            &promoted,
            &bool_mem_needed,
            &reg_reads,
            blocks,
            insns,
            exceptions,
            call_sites,
            vcall_sites,
            aux_sites,
        )
    } else {
        (0, 0)
    };
    let gc_root_mask: [u64; 2] = if use_gc_mask {
        let full = param_mask | gc_local_mask;
        [full as u64, (full >> 64) as u64]
    } else {
        [u64::MAX; 2]
    };
    let need_null_helper = if use_gc_mask {
        (null_mask.count_ones() as usize) > INLINE_NULL_LOCAL_LIMIT
    } else {
        local_count_normal > 8
    };
    let hr_null_locals = if need_null_helper {
        Some(module.declare_func_in_func(helper_ids.null_locals, builder.func))
    } else {
        None
    };
    let hr_builtin = imp_if!(F_BUILTIN, helper_ids.builtin);
    let hr_capture_direct_suspend = imp_if!(
        F_CALL | F_VCALL | F_CALL_INDIRECT | F_BUILTIN,
        helper_ids.capture_direct_suspend
    );
    let hr_native_module = imp_if!(F_NATIVE_MODULE, helper_ids.native_module);
    let hr_array_new = imp_if!(F_ARRAY_NEW, helper_ids.array_new);
    let hr_array_new_zeroed_fast = imp_if!(F_ARRAY_NEW, helper_ids.array_new_zeroed_fast);
    let hr_str_from_utf8_fast = imp_if!(F_CALL, helper_ids.str_from_utf8_fast);
    let hr_array_new_lit = imp_if!(F_ARRAY_NEW_LIT, helper_ids.array_new_lit);
    let hr_array_get = imp_if!(F_ARRAY_GET, helper_ids.array_get);
    let hr_array_data_opt = imp_if!(F_ARRAY_GET | F_ARRAY_SET, helper_ids.array_data_opt);
    let hr_array_data = hr_array_data_opt;
    let hr_array_ref_data = imp_if!(F_ARRAY_GET, helper_ids.array_ref_data_opt);
    let hr_array_set = imp_if!(F_ARRAY_SET, helper_ids.array_set);
    let hr_array_len = imp_if!(F_ARRAY_LEN, helper_ids.array_len);
    let hr_obj_new = imp_if!(F_OBJ_NEW, helper_ids.obj_new);
    let hr_obj_new_ctorless_fast = imp_if!(F_OBJ_NEW, helper_ids.obj_new_ctorless_fast);
    let hr_obj_new_plain_alloc_fast = if enable_direct_call_ic && (need & F_OBJ_NEW) != 0 {
        module.declare_func_in_func(helper_ids.obj_new_plain_alloc_fast, builder.func)
    } else {
        hr_stack_overflow
    };
    let hr_obj_new_direct = if enable_direct_call_ic && (need & F_OBJ_NEW) != 0 {
        module.declare_func_in_func(helper_ids.obj_new_direct, builder.func)
    } else {
        hr_stack_overflow
    };
    let hr_typeof = imp_if!(F_TYPEOF, helper_ids.typeof_op);
    let hr_field_get = imp_if!(F_FIELD_GET, helper_ids.field_get);
    let hr_field_set = imp_if!(F_FIELD_SET, helper_ids.field_set);
    let hr_vcall = imp_if!(F_VCALL, helper_ids.vcall);
    let hr_vcall_leaf = imp_if!(F_VCALL, helper_ids.vcall_leaf);
    let hr_vcall_direct = if enable_direct_call_ic && (need & F_VCALL) != 0 {
        module.declare_func_in_func(helper_ids.vcall_direct, builder.func)
    } else {
        hr_stack_overflow
    };
    let hr_vcall_mta = imp_if!(F_VCALL, helper_ids.vcall_mta);
    let hr_is_instance = imp_if!(F_IS_INSTANCE, helper_ids.is_instance);
    let hr_is_instance_ic = imp_if!(F_IS_INSTANCE, helper_ids.is_instance_ic);
    let hr_as_cast = imp_if!(F_AS_CAST, helper_ids.as_cast);
    let hr_as_cast_ic = imp_if!(F_AS_CAST, helper_ids.as_cast_ic);
    let hr_static_get = imp_if!(F_STATIC_GET, helper_ids.static_get);
    let hr_static_set = imp_if!(F_STATIC_SET, helper_ids.static_set);
    let hr_struct_alloc = imp_if!(F_STRUCT_ALLOC, helper_ids.struct_alloc);
    let hr_struct_copy = imp_if!(F_STRUCT_COPY, helper_ids.struct_copy);
    let hr_struct_copy_dynamic = imp_if!(F_STRUCT_COPY_DYN, helper_ids.struct_copy_dynamic);
    let hr_struct_field_get_prim = imp_if!(F_STRUCT_GET_PRIM, helper_ids.struct_field_get_prim);
    let hr_struct_field_set_prim = imp_if!(F_STRUCT_SET_PRIM, helper_ids.struct_field_set_prim);
    let hr_load_local_addr = imp_if!(F_LOAD_LOCAL_ADDR, helper_ids.load_local_addr);
    let hr_load_elem_addr = imp_if!(F_LOAD_ELEM_ADDR, helper_ids.load_elem_addr);
    let hr_load_field_addr = imp_if!(F_LOAD_FIELD_ADDR, helper_ids.load_field_addr);
    let hr_pin_ptr = imp_if!(F_PIN_PTR, helper_ids.pin_ptr);
    let hr_unpin_ptr = imp_if!(F_UNPIN_PTR, helper_ids.unpin_ptr);
    let hr_get_bool = imp_if!(F_GET_BOOL, helper_ids.get_bool);
    let hr_throw = imp_if!(F_THROW, helper_ids.throw);
    let hr_install_catch = imp_if!(F_EXCEPTIONS, helper_ids.install_catch);
    let hr_install_local_catch = imp_if!(F_EXCEPTIONS, helper_ids.install_local_catch);
    let hr_match_catch_type = imp_if!(F_EXCEPTIONS, helper_ids.match_catch_type);
    let hr_fatal_pending = imp_if!(F_EXCEPTIONS, helper_ids.fatal_pending);
    let hr_load_fn = imp_if!(F_LOAD_FN, helper_ids.load_fn);
    let hr_mk_clos = imp_if!(F_MK_CLOS, helper_ids.mk_clos);
    let hr_call_indirect = imp_if!(F_CALL_INDIRECT, helper_ids.call_indirect);
    let hr_default_of = imp_if!(F_DEFAULT_OF, helper_ids.default_of);
    let hr_method_type_arg = imp_if!(F_METHOD_TYPE_ARG, helper_ids.method_type_arg);
    let hr_load_method_witness = imp_if!(F_LOAD_WITNESS, helper_ids.load_method_witness);
    let hr_method_struct_alloc = imp_if!(F_METHOD_STRUCT, helper_ids.method_struct_alloc);
    let hr_method_default = imp_if!(F_METHOD_DEFAULT, helper_ids.method_default);
    let hr_convert = imp_if!(F_CONVERT, helper_ids.convert);

    emit_stack_check(
        &mut builder,
        ptr,
        layout,
        ctx_val,
        frame_val,
        hr_stack_overflow,
    );

    let regs_base = builder.ins().load(
        ptr,
        MemFlagsData::trusted(),
        frame_val,
        layout.jit_frame_regs_ptr_offset,
    );

    // Null-initialize live local slots BEFORE the entry safepoint so GC root scans always see
    // valid `TAG_NULL` discriminants even when entered via `emit_direct_call_ic`. `Value::Null`
    // is discriminant-only (payload is never read), and writing the full 8-byte tag+pad word
    // matches subsequent 8-byte slot copies without 1B->8B x86_64 store-forwarding stalls.
    // When `use_gc_mask` holds, promoted scalar, fused-bool, and unused local slots are excluded
    // from both prologue nulling and `Function::jit_gc_root_mask`.
    if entry_mode == EntryMode::Normal {
        let flags = MemFlagsData::trusted();
        if let Some(hr_nl) = hr_null_locals {
            let start = builder.ins().iconst(ptr, first_local as i64);
            let end = builder.ins().iconst(ptr, frame_len_normal as i64);
            builder.ins().call(hr_nl, &[regs_base, start, end]);
        } else if use_gc_mask {
            if null_mask != 0 {
                let null_tag64 = builder.ins().iconst(types::I64, TAG_NULL as i64);
                let mut m = null_mask;
                while m != 0 {
                    let r = m.trailing_zeros() as i32;
                    builder.ins().store(flags, null_tag64, regs_base, r * 16);
                    m &= m - 1;
                }
            }
        } else if local_count_normal > 0 {
            let null_tag64 = builder.ins().iconst(types::I64, TAG_NULL as i64);
            for r in first_local..frame_len_normal {
                builder.ins().store(flags, null_tag64, regs_base, (r as i32) * 16);
            }
        }
    }

    emit_safepoint_check(
        &mut builder,
        layout,
        ctx_val,
        frame_val,
        hr_check_safepoint_slow,
        0,
    );

    let direct_call_ctx = if let (Some(sig), Some(nf_slot)) = (sig_jit_fn, direct_call_frame_slot) {
        let flags = MemFlagsData::trusted();
        let nf_init = builder.ins().stack_addr(ptr, nf_slot, 0);
        // Zero `method_type_args` (`AbiOpaqueSpan::EMPTY`) once for all direct calls in this frame.
        let z0 = builder.ins().iconst(types::I64, 0);
        builder.ins().store(flags, z0, nf_init, 48);
        builder.ins().store(flags, z0, nf_init, 56);
        Some((sig, nf_slot))
    } else {
        None
    };
    let dom_int_consts = DominatingIntConsts::compute(
        reg_types,
        func.max_reg as usize,
        func.param_count,
        func.method_flags,
        blocks,
        insns,
        exceptions,
    );
    let mut block_int_consts: Vec<Option<i64>> =
        vec![None; reg_types.len().max(func.max_reg as usize + 1)];
    let any_promoted = promoted.iter().any(|&p| p);
    let promoted_liveness = liveness::PromotedLiveness::compute(
        &promoted,
        blocks,
        insns,
        exceptions,
        call_sites,
        vcall_sites,
        aux_sites,
    );
    let mut live_scratch: Vec<u64> = Vec::new();
    if debug_promote {
        let cnt = promoted.iter().filter(|&&p| p).count();
        eprintln!(
            "[2C] {} promoted {}/{} int regs (mode={:?})",
            func_name,
            cnt,
            promoted.len(),
            entry_mode
        );
    }
    if any_promoted {
        for (reg, &p) in promoted.iter().enumerate() {
            let is_f64 = reg_types.get(reg).copied() == Some(IrType::F64);
            let ty = match reg_types.get(reg) {
                Some(IrType::I32) => types::I32,
                Some(IrType::F64) => types::F64,
                _ => types::I64,
            };
            let var = builder.declare_var(ty);
            debug_assert_eq!(var, Variable::from_u32(reg as u32));
            if p {
                let seed = if entry_mode == EntryMode::Normal && reg >= first_local {
                    if is_f64 {
                        builder.ins().f64const(0.0)
                    } else {
                        builder.ins().iconst(types::I64, 0)
                    }
                } else {
                    let addr = reg_addr(&mut builder, regs_base, reg as u32);
                    if is_f64 {
                        load_payload(&mut builder, addr, types::F64)
                    } else {
                        load_payload_i64(&mut builder, addr)
                    }
                };
                write_promoted(&mut builder, reg_types, reg as u32, seed);
            }
        }
    }

    let can_hoist_b0 = hoist::can_hoist_after_entry(blocks, &in_loop, exceptions);
    let hoist_arr_hr = ((need & (F_ARRAY_GET | F_ARRAY_SET)) != 0).then_some(hr_array_data_opt);
    let hoist_ref_hr = ((need & F_ARRAY_GET) != 0).then_some(hr_array_ref_data);

    let mut hoisted_arrays = std::collections::HashMap::new();
    let mut hoisted_fields = field_ic::HoistedFields::new();
    let mut hoisted_ref_arrays = std::collections::HashMap::new();
    let mut scoped_hoists = hoist::ScopedHoists::default();
    let hoist_plan = hoist::LoopHoistPlan::compute(blocks, exceptions, entry_mode, can_hoist_b0);
    let entry_written = if matches!(entry_mode, EntryMode::Osr(k) if k >= 1) && can_hoist_b0 {
        hoist::collect_mutated_regs_after_entry(blocks, insns, exceptions)
    } else {
        hoist::collect_mutated_regs(insns, exceptions)
    };
    hoist::emit_hoists_into(
        &mut builder,
        reg_types,
        blocks,
        &in_loop,
        insns,
        strs,
        layout,
        ptr,
        frame_val,
        ctx_val,
        regs_base,
        &entry_written,
        hoist_arr_hr,
        hoist_ref_hr,
        barrier.is_some(),
        false,
        &mut hoisted_arrays,
        &mut hoisted_fields,
        &mut hoisted_ref_arrays,
    );

    match entry_mode {
        EntryMode::Normal => {}
        EntryMode::Osr(k) => {
            builder.ins().jump(cl_blocks[k], &[]);
        }
        EntryMode::AsyncResume => {
            if let Some(site_val) = site_idx_val {
                control::emit_async_resume_dispatch(
                    &mut builder,
                    site_val,
                    &resume_sites,
                    &resume_after_blocks,
                    &cl_blocks,
                );
            }
        }
    }

    let pred_counts = term::compute_pred_counts(blocks, entry_mode);
    let mut skipped_blocks = vec![false; blocks.len()];
    let allow_if_convert = exceptions.is_empty() && entry_mode != EntryMode::AsyncResume;
    let (bce_by_pre, bce_by_body) = bce::compute_bce_loops(
        blocks,
        insns,
        exceptions,
        reg_types,
        &reg_defs,
        strs,
        entry_mode,
    );
    let mut fast_targets = if bce_by_pre.values().any(|b| b.body_idx != b.latch_idx) {
        cl_blocks.clone()
    } else {
        Vec::new()
    };
    for (bi, target) in fast_targets.iter_mut().enumerate() {
        if bce_by_body.get(&bi).is_some_and(|b| b.body_idx != b.latch_idx) {
            *target = builder.create_block();
        }
    }
    let mut bce_fast_blocks: std::collections::HashMap<
        usize,
        (cranelift_codegen::ir::Block, Vec<u32>),
    > = std::collections::HashMap::new();

    let mut next_resume_site = 0usize;
    for (block_idx, block) in blocks.iter().enumerate() {
        if skipped_blocks[block_idx] {
            continue;
        }
        if block_idx != 0 || entry_mode != EntryMode::Normal {
            builder.switch_to_block(cl_blocks[block_idx]);
        }

        let mut catch_chain: Vec<(
            cranelift_codegen::ir::Block,
            u32,
            Option<(AbiStr, *const c_void)>,
        )> = Vec::new();
        for ei in find_handler_entries(exceptions, block_idx) {
            let entry = &exceptions[ei];
            let catch_idx = entry.catch_block as usize;
            if catch_idx >= cl_blocks.len() {
                return Err(format!("JIT: catch block {catch_idx} out of range"));
            }
            let ty = if entry.catch_type.is_null() {
                None
            } else {
                Some((entry.catch_type, entry.catch_key_ptr))
            };
            catch_chain.push((cl_blocks[catch_idx], entry.catch_reg, ty));
        }

        let catch_info: Option<(cranelift_codegen::ir::Block, u32)> =
            if catch_chain.len() == 1 && catch_chain[0].2.is_none() {
                Some((catch_chain[0].0, catch_chain[0].1))
            } else {
                None
            };

        let start = block.insns_start as usize;
        let end = start.saturating_add(block.insns_len as usize);
        if end > insns.len() {
            return Err(format!(
                "JIT: block {block_idx} insns range {start}..{end} exceeds {}",
                insns.len()
            ));
        }
        let slice = &insns[start..end];

        block_int_consts.fill(None);
        let bce_fast_pair = bce_fast_blocks
            .get(&block_idx)
            .cloned()
            .zip(bce_by_body.get(&block_idx));
        let num_passes = if bce_fast_pair.is_some() { 2 } else { 1 };

        for pass in 0..num_passes {
            let is_bce_fast = pass == 1;
            let (cur_bce_active, cur_bce_back) = if is_bce_fast {
                let Some(((fast_blk, active_extra), bce)) = bce_fast_pair.as_ref() else {
                    continue;
                };
                builder.switch_to_block(*fast_blk);
                block_int_consts.fill(None);
                let back = if bce.body_idx == bce.latch_idx {
                    Some(*fast_blk)
                } else if block_idx == bce.latch_idx {
                    Some(fast_targets[bce.body_idx])
                } else {
                    None
                };
                (Some((*bce, active_extra.as_slice())), back)
            } else {
                (None, None)
            };
            let unit_step_safepoint_reg = if bce_fast_pair.is_none() {
                let is_self_loop = match blocks[block_idx].terminator {
                    z42_rs::engine::ir::IrTerm::BrCond {
                        true_target,
                        false_target,
                        ..
                    } => true_target as usize == block_idx || false_target as usize == block_idx,
                    _ => false,
                };
                if is_self_loop {
                    control::find_unit_step_safepoint_reg(
                        slice,
                        block_idx,
                        reg_types,
                        &dom_int_consts,
                        exceptions.is_empty(),
                        |bi, li| {
                            scoped_hoists.index_gets.contains_key(&(bi, li))
                                || scoped_hoists.appends.contains_key(&(bi, li))
                        },
                    )
                } else {
                    None
                }
            } else {
                None
            };
            let mut cache = RegCache::new(reg_types);
            let mut bound_rodata = rodata.as_deref_mut().map(|pool| pool.bind(module));
            let mut cx = TxCtx {
                builder: &mut builder,
                cache: &mut cache,
                func_name,
                reg_types,
                blocks,
                insns,
                exceptions,
                pred_counts: &pred_counts,
                skipped_blocks: &mut skipped_blocks,
                allow_if_convert,
                call_sites,
                vcall_sites,
                aux_sites,
                strs,
                layout,
                ics,
                rodata: bound_rodata
                    .as_mut()
                    .map(|b| b as &mut dyn crate::rodata::RodataEmitter),
                barrier,
                promoted: &promoted,
                promoted_liveness: &promoted_liveness,
                live_scratch: &mut live_scratch,
                reg_reads: &reg_reads,
                reg_defs: &reg_defs,
                first_local: first_local as u32,
                max_reg: func.max_reg,
                cl_blocks: if is_bce_fast && cur_bce_back.is_none() {
                    &fast_targets
                } else {
                    &cl_blocks
                },
                regs_base,
                frame_val,
                ctx_val,
                ptr,
                block_idx,
                catch_info,
                catch_chain: &catch_chain,
                hoisted_arrays: &mut hoisted_arrays,
                hoisted_fields: &mut hoisted_fields,
                hoisted_ref_arrays: &mut hoisted_ref_arrays,
                scoped_hoists: &mut scoped_hoists,
                hoist_preheaders: &hoist_plan.is_preheader,
                hr_array_ref_data,
                hr_const_i32,
                hr_const_i64,
                hr_const_f64,
                hr_const_bool,
                hr_const_char,
                hr_const_null,
                hr_const_str,
                hr_copy,
                hr_add,
                hr_sub,
                hr_mul,
                hr_div,
                hr_rem,
                hr_eq,
                hr_ne,
                hr_lt,
                hr_le,
                hr_gt,
                hr_ge,
                hr_and,
                hr_or,
                hr_not,
                hr_neg,
                hr_bit_and,
                hr_bit_or,
                hr_bit_xor,
                hr_bit_not,
                hr_shl,
                hr_shr,
                hr_eq_str,
                hr_str_index_of,
                hr_add_str,
                hr_to_str_u64,
                hr_add_str_u64,
                hr_str_concat,
                hr_to_str,
                hr_call,
                hr_call_append,
                hr_call_direct,
                hr_call_mta,
                hr_direct_call_post_cold,
                direct_call_ctx,
                in_cold_path: false,
                in_loop: &in_loop,
                is_throw_block: &is_throw_block,
                allow_non_loop_direct_calls,
                hr_builtin,
                hr_capture_direct_suspend,
                hr_native_module,
                hr_array_new,
                hr_array_new_zeroed_fast,
                hr_str_from_utf8_fast,
                hr_array_new_lit,
                hr_array_get,
                hr_array_data,
                hr_array_set,
                hr_array_len,
                hr_obj_new,
                hr_obj_new_ctorless_fast,
                hr_obj_new_plain_alloc_fast,
                hr_obj_new_direct,
                hr_typeof,
                hr_field_get,
                hr_field_set,
                hr_vcall,
                hr_vcall_leaf,
                hr_vcall_direct,
                hr_vcall_mta,
                hr_is_instance,
                hr_is_instance_ic,
                hr_as_cast,
                hr_as_cast_ic,
                hr_static_get,
                hr_static_set,
                hr_struct_alloc,
                hr_struct_copy,
                hr_struct_copy_dynamic,
                hr_struct_field_get_prim,
                hr_struct_field_set_prim,
                hr_load_local_addr,
                hr_load_elem_addr,
                hr_load_field_addr,
                hr_pin_ptr,
                hr_unpin_ptr,
                hr_get_bool,
                hr_throw,
                hr_install_catch,
                hr_install_local_catch,
                hr_match_catch_type,
                hr_load_fn,
                hr_mk_clos,
                hr_call_indirect,
                hr_default_of,
                hr_method_type_arg,
                hr_load_method_witness,
                hr_method_struct_alloc,
                hr_method_default,
                hr_convert,
                hr_check_safepoint_slow,
                hr_fatal_pending,
                bool_mem_needed: &bool_mem_needed,
                addr_taken_regs: &addr_taken_regs,
                may_hold_ref: &may_hold_ref,
                dom_int_consts: &dom_int_consts,
                block_int_consts: &mut block_int_consts,
                pending_br_cond: None,
                pending_tagged_reg: None,
                prev_tagged_reg: None,
                next_field_obj: None,
                slice_len: slice.len(),
                local_i: 0,
                next_is_legacy_suspend: false,
                bce_active: cur_bce_active,
                bce_pre_target: None,
                bce_back_target: cur_bce_back,
                unit_step_safepoint_reg,
            };

            cx.translate_block_pass(
                slice,
                block.insns_len as usize,
                block.terminator,
                is_bce_fast,
                entry_mode,
                can_hoist_b0,
                hoist_arr_hr,
                hoist_ref_hr,
                &reg_uses,
                &hoist_plan,
                &bce_by_pre,
                &fast_targets,
                &mut bce_fast_blocks,
                &resume_after_blocks,
                &mut next_resume_site,
            )?;
        }
    }

    builder.seal_all_blocks();
    builder.finalize(module.target_config());
    Ok((resume_sites, gc_root_mask))
}

#[cfg(test)]
#[path = "test_compiler_tests.rs"]
mod test_compiler;

#[cfg(test)]
#[path = "translate_tests.rs"]
mod translate_tests;
