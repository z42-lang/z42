//! Cranelift IR translation: pure C ABI [`IrFunction`] → native machine code.

use core::ffi::c_void;
use cranelift_codegen::ir::condcodes::IntCC;
use cranelift_codegen::ir::types;
use cranelift_codegen::ir::{AbiParam, InstBuilder, MemFlagsData};
use cranelift_codegen::Context;
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext, Variable};
use cranelift_jit::JITModule;
use cranelift_module::Module as CraneliftModule;
use z42_rs::engine::layout::VmLayout;
use z42_rs::engine::ir::{AbiStr, IrAuxSite, IrFunction, IrInsn, IrType};

pub(crate) use crate::imports::HelperIds;
use reg_access::{
    load_payload, load_payload_i64, load_tag, reg_addr, store_const_tag, store_tag_const,
    store_tagged, RegCache, TAG_BOOL, TAG_CHAR, TAG_F64, TAG_FUNCREF, TAG_I64, TAG_NULL, TAG_STR,
};

mod reg_access;
mod ctx;
mod hoist;
mod bce;
use ctx::TxCtx;
mod value;
mod arith;
mod compare;
mod convert;
mod call;
mod array;
mod array_new;
#[cfg(target_pointer_width = "64")]
mod array_layout;
#[cfg(target_pointer_width = "64")]
mod object_layout;
mod object;
mod structs;
mod term;
mod str_intrinsics;
mod native_mem;
mod barrier;
mod field_ic;
mod ic_append;
mod ic_guarded_field;
mod ic_index_get;
mod ic_key_get;
mod ic_vcall;
mod ic_vcall_expr;
mod static_field;

mod control;
mod analysis;
mod reg_var;
mod predicates;
mod emit_int;
mod emit_fc;

use control::*;
use analysis::*;
use reg_var::*;
use predicates::*;
use emit_int::*;
use emit_fc::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EntryMode {
    Normal,
    Osr(usize),
    AsyncResume,
}

fn is_legacy_suspend_follower(next: Option<&IrInsn>, aux_sites: &[IrAuxSite]) -> bool {
    if let Some(IrInsn::Builtin { site, .. }) = next {
        if let IrAuxSite::Builtin { name, .. } = aux_sites[*site as usize] {
            let s = unsafe { name.as_str() };
            return s == "__async_suspend" || s == "__sync_await";
        }
    }
    false
}

fn is_resume_site(instr: &IrInsn, next: Option<&IrInsn>, aux_sites: &[IrAuxSite]) -> bool {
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

pub(crate) fn translate_function(
    jit: &mut JITModule,
    ctx: &mut Context,
    fb_ctx: &mut FunctionBuilderContext,
    helper_ids: &HelperIds,
    layout: &VmLayout,
    ics: &mut crate::compiler::IcArena,
    func: &IrFunction,
    entry_mode: EntryMode,
    debug_promote: bool,
) -> Result<(Vec<(u32, u32)>, [u64; 2]), String> {
    debug_assert_eq!(layout.value_stride, reg_access::VALUE_STRIDE);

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

    let mut resume_sites: Vec<(u32, u32)> = Vec::new();
    if entry_mode == EntryMode::AsyncResume {
        for (bi, block) in blocks.iter().enumerate() {
            let start = block.insns_start as usize;
            let end = start.saturating_add(block.insns_len as usize).min(insns.len());
            let slice = &insns[start..end];
            for (local_i, instr) in slice.iter().enumerate() {
                if is_resume_site(instr, slice.get(local_i + 1), aux_sites) {
                    resume_sites.push((bi as u32, (local_i + 1) as u32));
                }
            }
        }
        if resume_sites.is_empty() {
            return Err(format!("JIT: async resume for `{func_name}` has zero suspend sites"));
        }
    }

    let barrier = if !func.barrier_mode_ptr.is_null() && !func.barrier_promo_ptr.is_null() {
        Some((func.barrier_mode_ptr, func.barrier_promo_ptr))
    } else {
        None
    };

    let ptr = jit.target_config().pointer_type();

    let mut cl_sig = jit.make_signature();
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
        (0..resume_sites.len()).map(|_| builder.create_block()).collect();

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

    // Pre-scan opcodes so we only declare helper FuncRefs actually reachable in this function,
    // avoiding ~70 unused Cranelift Signature heap allocations per compiled function.
    let mut need: u128 = 0;
    const F_CONST_I32: u128 = 1 << 0;
    const F_CONST_I64: u128 = 1 << 1;
    const F_CONST_F64: u128 = 1 << 2;
    const F_CONST_BOOL: u128 = 1 << 3;
    const F_CONST_CHAR: u128 = 1 << 4;
    const F_CONST_NULL: u128 = 1 << 5;
    const F_CONST_STR: u128 = 1 << 6;
    const F_COPY: u128 = 1 << 7;
    const F_ADD: u128 = 1 << 8;
    const F_SUB: u128 = 1 << 9;
    const F_MUL: u128 = 1 << 10;
    const F_DIV: u128 = 1 << 11;
    const F_REM: u128 = 1 << 12;
    const F_EQ: u128 = 1 << 13;
    const F_NE: u128 = 1 << 14;
    const F_LT: u128 = 1 << 15;
    const F_LE: u128 = 1 << 16;
    const F_GT: u128 = 1 << 17;
    const F_GE: u128 = 1 << 18;
    const F_AND: u128 = 1 << 19;
    const F_OR: u128 = 1 << 20;
    const F_NOT: u128 = 1 << 21;
    const F_NEG: u128 = 1 << 22;
    const F_BIT_AND: u128 = 1 << 23;
    const F_BIT_OR: u128 = 1 << 24;
    const F_BIT_XOR: u128 = 1 << 25;
    const F_BIT_NOT: u128 = 1 << 26;
    const F_SHL: u128 = 1 << 27;
    const F_SHR: u128 = 1 << 28;
    const F_STR_CONCAT: u128 = 1 << 29;
    const F_TO_STR: u128 = 1 << 30;
    const F_CALL: u128 = 1 << 31;
    const F_BUILTIN: u128 = 1 << 32;
    const F_NATIVE_MODULE: u128 = 1 << 33;
    const F_ARRAY_NEW: u128 = 1 << 34;
    const F_ARRAY_NEW_LIT: u128 = 1 << 35;
    const F_ARRAY_GET: u128 = 1 << 36;
    const F_ARRAY_SET: u128 = 1 << 37;
    const F_ARRAY_LEN: u128 = 1 << 38;
    const F_OBJ_NEW: u128 = 1 << 39;
    const F_TYPEOF: u128 = 1 << 40;
    const F_FIELD_GET: u128 = 1 << 41;
    const F_FIELD_SET: u128 = 1 << 42;
    const F_VCALL: u128 = 1 << 43;
    const F_IS_INSTANCE: u128 = 1 << 44;
    const F_AS_CAST: u128 = 1 << 45;
    const F_STATIC_GET: u128 = 1 << 46;
    const F_STATIC_SET: u128 = 1 << 47;
    const F_STRUCT_ALLOC: u128 = 1 << 48;
    const F_STRUCT_COPY: u128 = 1 << 49;
    const F_STRUCT_COPY_DYN: u128 = 1 << 50;
    const F_STRUCT_GET_PRIM: u128 = 1 << 51;
    const F_STRUCT_SET_PRIM: u128 = 1 << 52;
    const F_LOAD_FN: u128 = 1 << 53;
    const F_MK_CLOS: u128 = 1 << 54;
    const F_CALL_INDIRECT: u128 = 1 << 55;
    const F_DEFAULT_OF: u128 = 1 << 56;
    const F_METHOD_TYPE_ARG: u128 = 1 << 57;
    const F_LOAD_WITNESS: u128 = 1 << 58;
    const F_METHOD_STRUCT: u128 = 1 << 59;
    const F_METHOD_DEFAULT: u128 = 1 << 60;
    const F_CONVERT: u128 = 1 << 61;
    const F_GET_BOOL: u128 = 1 << 62;
    const F_THROW: u128 = 1 << 63;
    const F_EXCEPTIONS: u128 = 1 << 64;

    if !exceptions.is_empty() {
        need |= F_EXCEPTIONS;
    }
    for b in blocks {
        match b.terminator {
            z42_rs::engine::ir::IrTerm::BrCond { cond, .. } => {
                if reg_types.get(cond as usize).copied() != Some(IrType::Bool) {
                    need |= F_GET_BOOL;
                }
            }
            z42_rs::engine::ir::IrTerm::Throw { .. } => need |= F_THROW | F_EXCEPTIONS,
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
            _ => 0,
        };
    }

    // Sentinel placeholder for helpers unreachable in this function (must stay < u32::MAX,
    // which Cranelift reserves as the PackedOption None tag).
    let unused_ref = cranelift_codegen::ir::FuncRef::from_u32(u32::MAX - 1);
    macro_rules! imp {
        ($id:expr) => {
            jit.declare_func_in_func($id, builder.func)
        };
    }
    macro_rules! imp_if {
        ($mask:expr, $id:expr) => {
            if (need & ($mask)) != 0 {
                jit.declare_func_in_func($id, builder.func)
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
    let mut direct_call_candidates = 0usize;
    let mut max_calls_in_block = 0usize;
    let mut has_hot_direct_call = false;
    if (need & (F_CALL | F_VCALL | F_OBJ_NEW)) != 0 && cfg!(target_pointer_width = "64") {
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
                            && dst <= func.max_reg
                            && args_slice.iter().all(|&r| r <= func.max_reg)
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
                            && dst <= func.max_reg
                            && obj <= func.max_reg
                            && args_slice.iter().all(|&r| r <= func.max_reg)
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
                                && dst <= func.max_reg
                                && args_slice.iter().all(|&r| r <= func.max_reg)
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
    let allow_non_loop_direct_calls = direct_call_candidates <= 4
        || (direct_call_candidates <= 12 && max_calls_in_block <= 2);
    let enable_direct_call_ic = cfg!(target_pointer_width = "64")
        && (has_hot_direct_call || (allow_non_loop_direct_calls && direct_call_candidates > 0));

    let hr_call = imp_if!(F_CALL, helper_ids.call);
    let hr_call_append = imp_if!(F_CALL, helper_ids.call_append);
    let hr_call_direct = if enable_direct_call_ic {
        jit.declare_func_in_func(helper_ids.call_direct, builder.func)
    } else {
        hr_stack_overflow
    };
    let hr_call_mta = imp_if!(F_CALL, helper_ids.call_mta);
    let hr_direct_call_post_cold = if enable_direct_call_ic {
        jit.declare_func_in_func(helper_ids.direct_call_post_cold, builder.func)
    } else {
        hr_stack_overflow
    };
    let (sig_jit_fn, direct_call_frame_slot) = if enable_direct_call_ic {
        let mut s = jit.make_signature();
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
    let first_local = (func.param_count as usize)
        .saturating_add(usize::from((func.method_flags & z42_rs::engine::ir::IR_METHOD_FLAG_SRET) != 0));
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
        blocks,
        insns,
        call_sites,
        vcall_sites,
        aux_sites,
    );
    let (reg_defs, reg_uses) = compute_reg_counts(
        func.max_reg as usize,
        blocks,
        insns,
        exceptions,
        call_sites,
        vcall_sites,
        aux_sites,
    );
    let allow_vcall_br_forward = entry_mode != EntryMode::AsyncResume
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
        Some(jit.declare_func_in_func(helper_ids.null_locals, builder.func))
    } else {
        None
    };
    let hr_builtin = imp_if!(F_BUILTIN, helper_ids.builtin);
    let hr_capture_direct_suspend = imp_if!(F_CALL | F_VCALL | F_CALL_INDIRECT | F_BUILTIN, helper_ids.capture_direct_suspend);
    let hr_native_module = imp_if!(F_NATIVE_MODULE, helper_ids.native_module);
    let hr_array_new = imp_if!(F_ARRAY_NEW, helper_ids.array_new);
    let hr_array_new_zeroed_fast = imp_if!(F_ARRAY_NEW, helper_ids.array_new_zeroed_fast);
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
        jit.declare_func_in_func(helper_ids.obj_new_plain_alloc_fast, builder.func)
    } else {
        hr_stack_overflow
    };
    let hr_obj_new_direct = if enable_direct_call_ic && (need & F_OBJ_NEW) != 0 {
        jit.declare_func_in_func(helper_ids.obj_new_direct, builder.func)
    } else {
        hr_stack_overflow
    };
    let hr_typeof = imp_if!(F_TYPEOF, helper_ids.typeof_op);
    let hr_field_get = imp_if!(F_FIELD_GET, helper_ids.field_get);
    let hr_field_set = imp_if!(F_FIELD_SET, helper_ids.field_set);
    let hr_vcall = imp_if!(F_VCALL, helper_ids.vcall);
    let hr_vcall_leaf = imp_if!(F_VCALL, helper_ids.vcall_leaf);
    let hr_vcall_direct = if enable_direct_call_ic && (need & F_VCALL) != 0 {
        jit.declare_func_in_func(helper_ids.vcall_direct, builder.func)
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

    emit_stack_check(&mut builder, ptr, layout, ctx_val, frame_val, hr_stack_overflow);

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

    emit_safepoint_check(&mut builder, layout, ctx_val, frame_val, hr_check_safepoint_slow, 0);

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
                if resume_after_blocks.len() == 1 {
                    builder.ins().jump(resume_after_blocks[0], &[]);
                } else {
                    let default_blk = builder.create_block();
                    let mut switch = cranelift_frontend::Switch::new();
                    for (idx, &target_blk) in resume_after_blocks.iter().enumerate() {
                        switch.set_entry(idx as u128, target_blk);
                    }
                    switch.emit(&mut builder, site_val, default_blk);
                    builder.switch_to_block(default_blk);
                    let four = builder.ins().iconst(types::I8, 4);
                    builder.ins().return_(&[four]);
                }
            }
        }
    }

    let pred_counts = term::compute_pred_counts(blocks, entry_mode);
    let mut skipped_blocks = vec![false; blocks.len()];
    let allow_if_convert = exceptions.is_empty() && entry_mode != EntryMode::AsyncResume;
    let (bce_by_pre, bce_by_body) =
        bce::compute_bce_loops(blocks, insns, exceptions, reg_types, &reg_defs, strs, entry_mode);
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
    let mut bce_fast_blocks: std::collections::HashMap<usize, (cranelift_codegen::ir::Block, Vec<u32>)> =
        std::collections::HashMap::new();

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
        let bce_fast_pair = bce_fast_blocks.get(&block_idx).cloned().zip(bce_by_body.get(&block_idx));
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
            let mut cx = TxCtx {
                builder: &mut builder,
                cache: &mut cache,
                func_name,
                reg_types,
                blocks,
                insns,
                pred_counts: &pred_counts,
                skipped_blocks: &mut skipped_blocks,
                allow_if_convert,
                call_sites,
                vcall_sites,
                aux_sites,
                strs,
                layout,
                ics,
                barrier,
                promoted: &promoted,
                reg_reads: &reg_reads,
                reg_defs: &reg_defs,
                first_local: first_local as u32,
                max_reg: func.max_reg,
                // Only internal forward edges use cloned targets. The latch
                // keeps its normal exit and redirects only the backedge.
                cl_blocks: if is_bce_fast && cur_bce_back.is_none() { &fast_targets } else { &cl_blocks },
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

            let early_b0_modes = if cfg!(target_pointer_width = "64")
                && !is_bce_fast
                && block_idx == 0
                && entry_mode == EntryMode::Normal
                && can_hoist_b0
                && hoist_arr_hr.is_some()
            {
                let after_b0_written =
                    hoist::collect_mutated_regs_after_entry(blocks, insns, exceptions);
                hoist::collect_inline_packed_modes(
                    reg_types,
                    blocks,
                    &in_loop,
                    insns,
                    &after_b0_written,
                    cx.hoisted_arrays,
                )
                .into_iter()
                .filter(|&(arr, _)| reg_defs.get(arr as usize).copied() == Some(1))
                .collect::<std::collections::HashMap<_, _>>()
            } else {
                std::collections::HashMap::new()
            };

            let mut local_i = 0usize;
            while local_i < slice.len() {
                let instr = &slice[local_i];
                let next_instr = slice.get(local_i + 1);
                cx.local_i = local_i;
                cx.pending_br_cond = None;
                cx.prev_tagged_reg = cx.pending_tagged_reg.take();
                let early_hoist_dst = instr
                    .written_reg()
                    .filter(|d| early_b0_modes.contains_key(d));
                cx.next_field_obj = early_hoist_dst.or_else(|| match next_instr {
                    Some(
                        IrInsn::FieldGet { obj, .. }
                        | IrInsn::FieldSet { obj, .. }
                        | IrInsn::VCall { obj, .. },
                    ) => Some(*obj),
                    _ => None,
                });
                cx.next_is_legacy_suspend = is_legacy_suspend_follower(next_instr, aux_sites);
                if !instr_uses_int_cache(reg_types, instr) {
                    cx.cache.flush(cx.builder, cx.regs_base);
                }
                // Fuse adjacent `call_dst = Call(2-arg guarded index get)` + `cv_dst = Convert(call_dst, to_tag)`
                // when `call_dst` is single-def, single-use `Unknown` and `to_tag` maps directly to a
                // packed backing array mode (I32 / I64 / F32 / F64 / Char).
                if entry_mode != EntryMode::AsyncResume {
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
                        let cs = call_sites[site as usize];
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
                            && reg_types.get(call_dst as usize).copied() == Some(IrType::Unknown)
                            && reg_defs.get(call_dst as usize).copied() == Some(1)
                            && reg_uses.get(call_dst as usize).copied() == Some(1)
                            && args_slice.len() == 2
                            && cs.mta.len == 0
                            && cs.direct_reader.entry.is_null()
                            && cx
                                .str_intrinsic_of_call(cs.str_intrinsic, cs.mta, args_slice)
                                .is_none();
                        if fusable {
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
                            local_i += 2;
                            continue;
                        }
                    }
                }
                match instr {
                    // Type hints do not reserve frame slots. Copy has a void helper
                    // and unsigned ToStr forms a slot address directly.
                    IrInsn::Copy { src, .. } | IrInsn::ToStr { src, .. }
                        if *src > func.max_reg =>
                    {
                        return Err(format!(
                            "JIT: source register %{src} outside frame of `{func_name}`"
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
                    | IrInsn::ToStr { .. } => cx.tr_value(instr)?,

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
                    | IrInsn::Shr { .. } => cx.tr_arith(instr)?,

                    IrInsn::Eq { .. }
                    | IrInsn::Ne { .. }
                    | IrInsn::Lt { .. }
                    | IrInsn::Le { .. }
                    | IrInsn::Gt { .. }
                    | IrInsn::Ge { .. } => cx.tr_compare(instr)?,

                    IrInsn::Convert { .. } => cx.tr_convert(instr)?,

                    IrInsn::Call { .. }
                    | IrInsn::Builtin { .. }
                    | IrInsn::CallNative { .. }
                    | IrInsn::LoadFn { .. }
                    | IrInsn::MkClos { .. }
                    | IrInsn::CallIndirect { .. } => cx.tr_call(instr)?,

                    IrInsn::ArrayNew { .. }
                    | IrInsn::ArrayNewLit { .. }
                    | IrInsn::ArrayGet { .. }
                    | IrInsn::ArraySet { .. }
                    | IrInsn::ArrayLen { .. } => cx.tr_array(instr)?,

                    IrInsn::ObjNew { .. }
                    | IrInsn::Typeof { .. }
                    | IrInsn::FieldGet { .. }
                    | IrInsn::FieldSet { .. }
                    | IrInsn::VCall { .. }
                    | IrInsn::IsInstance { .. }
                    | IrInsn::AsCast { .. }
                    | IrInsn::StaticGet { .. }
                    | IrInsn::StaticSet { .. } => cx.tr_object(instr)?,

                    IrInsn::StructAlloc { .. }
                    | IrInsn::StructCopy { .. }
                    | IrInsn::StructCopyDynamic { .. }
                    | IrInsn::StructFieldGetPrim { .. }
                    | IrInsn::StructFieldSetPrim { .. }
                    | IrInsn::DefaultOf { .. }
                    | IrInsn::MethodTypeArg { .. }
                    | IrInsn::LoadMethodWitness { .. }
                    | IrInsn::MethodStructAlloc { .. }
                    | IrInsn::MethodDefault { .. } => cx.tr_structs(instr)?,

                    IrInsn::LoadLocalAddr { .. }
                    | IrInsn::LoadElemAddr { .. }
                    | IrInsn::LoadFieldAddr { .. }
                    | IrInsn::CallNativeVtable { .. }
                    | IrInsn::PinPtr { .. }
                    | IrInsn::UnpinPtr { .. } => {
                        return Err(format!(
                            "JIT: unsupported baseline-only opcode in `{func_name}`"
                        ));
                    }
                }
                if let Some(dst) = instr.written_reg() {
                    #[cfg(target_pointer_width = "64")]
                    if let Some(mode) = early_b0_modes.get(&dst).copied() {
                        if !cx.hoisted_arrays.contains_key(&dst) {
                            cx.cache.flush(cx.builder, cx.regs_base);
                            let cached = cx
                                .pending_tagged_reg
                                .take()
                                .filter(|(r, _, _)| *r == dst)
                                .map(|(_, t, p)| (t, p));
                            let vals = hoist::emit_inline_packed_array_mode(
                                cx.builder,
                                layout,
                                ptr,
                                regs_base,
                                dst,
                                mode,
                                cached,
                            );
                            cx.hoisted_arrays.insert(dst, vals);
                        }
                    }
                    let idx = dst as usize;
                    if let Some(slot) = cx.block_int_consts.get_mut(idx) {
                        *slot = if reg_types.get(idx).copied().is_some_and(IrType::is_integer) {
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
                    && is_resume_site(instr, next_instr, aux_sites)
                {
                    let after_blk = resume_after_blocks[next_resume_site];
                    next_resume_site += 1;
                    cx.pending_br_cond = None;
                    cx.block_int_consts.fill(None);
                    cx.cache.flush(cx.builder, cx.regs_base);
                    cx.builder.ins().jump(after_blk, &[]);
                    cx.builder.switch_to_block(after_blk);
                }
                local_i += 1;
            }
            if !is_bce_fast && block_idx == 0 && entry_mode == EntryMode::Normal && can_hoist_b0 {
                cx.cache.flush(cx.builder, cx.regs_base);
                let after_b0_written =
                    hoist::collect_mutated_regs_after_entry(blocks, insns, exceptions);
                hoist::emit_hoists_into(
                    cx.builder,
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
                    &after_b0_written,
                    hoist_arr_hr,
                    hoist_ref_hr,
                    barrier.is_some(),
                    true,
                    cx.hoisted_arrays,
                    cx.hoisted_fields,
                    cx.hoisted_ref_arrays,
                );
                for (_, loop_mask) in &hoist_plan.b0_loops {
                    hoist::emit_pure_loop_index_get_hoist(
                        cx.builder,
                        cx.cache,
                        reg_types,
                        func.max_reg,
                        blocks,
                        loop_mask,
                        insns,
                        call_sites,
                        &reg_reads,
                        &reg_defs,
                        &reg_uses,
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
                        func.max_reg,
                        blocks,
                        loop_mask,
                        insns,
                        call_sites,
                        &reg_reads,
                        exceptions,
                        layout,
                        ptr,
                        regs_base,
                        &mut cx.ics.append_ics,
                        cx.scoped_hoists,
                    );
                }
            }
            if !is_bce_fast && !hoist_plan.by_preheader[block_idx].is_empty() {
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
                    hoist::emit_pure_loop_index_get_hoist(
                        cx.builder,
                        cx.cache,
                        reg_types,
                        func.max_reg,
                        blocks,
                        loop_mask,
                        insns,
                        call_sites,
                        &reg_reads,
                        &reg_defs,
                        &reg_uses,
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
                        func.max_reg,
                        blocks,
                        loop_mask,
                        insns,
                        call_sites,
                        &reg_reads,
                        exceptions,
                        layout,
                        ptr,
                        regs_base,
                        &mut cx.ics.append_ics,
                        cx.scoped_hoists,
                    );
                }
            }
            let bce_pre_owned = if !is_bce_fast {
                bce_by_pre.get(&block_idx).and_then(|bce| {
                    let bound_ok = if bce.bound_is_ref {
                        cx.hoisted_ref_arrays.contains_key(&bce.bound_arr)
                            || cx
                                .scoped_hoists
                                .get_ref_array(bce.bound_arr, bce.body_idx)
                                .is_some()
                    } else {
                        cx.hoisted_arrays.contains_key(&bce.bound_arr)
                            || cx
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
                            cx.hoisted_arrays.contains_key(&a)
                                || cx.scoped_hoists.get_array(a, bce.body_idx).is_some()
                        })
                        .collect();
                    let fast_blk = if bce.body_idx == bce.latch_idx {
                        let target = cx.builder.create_block();
                        bce_fast_blocks.insert(bce.body_idx, (target, active_extra.clone()));
                        target
                    } else {
                        for (offset, &target) in fast_targets[bce.body_idx..=bce.latch_idx].iter().enumerate() {
                            bce_fast_blocks.insert(bce.body_idx + offset, (target, active_extra.clone()));
                        }
                        fast_targets[bce.body_idx]
                    };
                    Some((bce, fast_blk, active_extra))
                })
            } else {
                None
            };
            cx.bce_pre_target = bce_pre_owned
                .as_ref()
                .map(|(bce, fast_blk, extra)| (*bce, *fast_blk, extra.as_slice()));
            cx.local_i = block.insns_len as usize;
            cx.tr_terminator(block.terminator)?;
        }
    }

    builder.seal_all_blocks();
    builder.finalize(jit.target_config());
    Ok((resume_sites, gc_root_mask))
}

#[cfg(test)]
#[path = "translate_tests.rs"]
mod translate_tests;
