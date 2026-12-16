//! Cranelift IR translation: pure C ABI [`IrFunction`] → native machine code.

use core::ffi::c_void;
use cranelift_codegen::ir::condcodes::IntCC;
use cranelift_codegen::ir::types;
use cranelift_codegen::ir::{AbiParam, InstBuilder, MemFlagsData};
use cranelift_codegen::Context;
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext, Variable};
use cranelift_jit::JITModule;
use cranelift_module::{FuncId, Module as CraneliftModule};
use z42_abi::layout::VmLayout;
use z42_abi::ir::{AbiStr, IrFunction, IrInsn, IrType};

pub(crate) use crate::imports::HelperIds;
use reg_access::{
    load_payload, load_payload_i64, load_tag, reg_addr, store_const_tag, store_tag_const,
    store_tagged, RegCache, TAG_BOOL, TAG_CHAR, TAG_F64, TAG_FUNCREF, TAG_I64, TAG_NULL, TAG_STR,
};

mod reg_access;
mod ctx;
mod hoist;
use ctx::TxCtx;
mod value;
mod arith;
mod compare;
mod convert;
mod call;
mod array;
#[cfg(target_pointer_width = "64")]
mod array_layout;
mod object;
mod structs;
mod term;
mod str_intrinsics;
mod field_ic;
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

fn is_suspend_builtin(instr: &IrInsn) -> bool {
    if let IrInsn::Builtin { name, .. } = *instr {
        let s = unsafe { name.as_str() };
        s == "__async_suspend" || s == "__await_task"
    } else {
        false
    }
}

pub(crate) fn translate_function(
    jit: &mut JITModule,
    helper_ids: &HelperIds,
    layout: &VmLayout,
    func: &IrFunction,
    func_id: FuncId,
    entry_mode: EntryMode,
    debug_promote: bool,
    #[cfg(test)] body_len: &mut usize,
) -> Result<Vec<(u32, u32)>, String> {
    debug_assert_eq!(layout.value_stride, reg_access::VALUE_STRIDE);

    let func_name = unsafe { func.name.as_str() };
    let reg_types = unsafe { func.reg_types() };
    let blocks = unsafe { func.blocks() };
    let insns = unsafe { func.insns() };
    let exceptions = unsafe { func.exceptions() };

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
            for (local_i, instr) in insns[start..end].iter().enumerate() {
                if is_suspend_builtin(instr) {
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

    let mut ctx = Context::new();
    ctx.func.signature = cl_sig;

    let mut fb_ctx = FunctionBuilderContext::new();
    let mut builder = FunctionBuilder::new(&mut ctx.func, &mut fb_ctx);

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

    macro_rules! imp {
        ($id:expr) => {
            jit.declare_func_in_func($id, builder.func)
        };
    }
    let hr_const_i32 = imp!(helper_ids.const_i32);
    let hr_const_i64 = imp!(helper_ids.const_i64);
    let hr_const_f64 = imp!(helper_ids.const_f64);
    let hr_const_bool = imp!(helper_ids.const_bool);
    let hr_const_char = imp!(helper_ids.const_char);
    let hr_const_null = imp!(helper_ids.const_null);
    let hr_const_str = imp!(helper_ids.const_str);
    let hr_copy = imp!(helper_ids.copy);
    let hr_add = imp!(helper_ids.arith.add);
    let hr_sub = imp!(helper_ids.arith.sub);
    let hr_mul = imp!(helper_ids.arith.mul);
    let hr_div = imp!(helper_ids.arith.div);
    let hr_rem = imp!(helper_ids.arith.rem);
    let hr_eq = imp!(helper_ids.arith.eq);
    let hr_ne = imp!(helper_ids.arith.ne);
    let hr_lt = imp!(helper_ids.arith.lt);
    let hr_le = imp!(helper_ids.arith.le);
    let hr_gt = imp!(helper_ids.arith.gt);
    let hr_ge = imp!(helper_ids.arith.ge);
    let hr_and = imp!(helper_ids.arith.and);
    let hr_or = imp!(helper_ids.arith.or);
    let hr_not = imp!(helper_ids.arith.not);
    let hr_neg = imp!(helper_ids.arith.neg);
    let hr_bit_and = imp!(helper_ids.arith.bit_and);
    let hr_bit_or = imp!(helper_ids.arith.bit_or);
    let hr_bit_xor = imp!(helper_ids.arith.bit_xor);
    let hr_bit_not = imp!(helper_ids.arith.bit_not);
    let hr_shl = imp!(helper_ids.arith.shl);
    let hr_shr = imp!(helper_ids.arith.shr);
    let hr_eq_str = imp!(helper_ids.arith.eq_str);
    let hr_add_str = imp!(helper_ids.arith.add_str);
    let hr_to_str_u64 = imp!(helper_ids.arith.to_str_u64);
    let hr_add_str_u64 = imp!(helper_ids.arith.add_str_u64);
    let hr_str_concat = imp!(helper_ids.str_concat);
    let hr_to_str = imp!(helper_ids.to_str);
    let hr_call = imp!(helper_ids.call);
    let hr_call_mta = imp!(helper_ids.call_mta);
    let hr_builtin = imp!(helper_ids.builtin);
    let hr_native_module = imp!(helper_ids.native_module);
    let hr_array_new = imp!(helper_ids.array_new);
    let hr_array_new_lit = imp!(helper_ids.array_new_lit);
    let hr_array_get = imp!(helper_ids.array_get);
    let hr_array_data_opt = imp!(helper_ids.array_data_opt);
    let hr_array_data = hr_array_data_opt;
    let hr_array_ref_data = imp!(helper_ids.array_ref_data_opt);
    let hr_array_set = imp!(helper_ids.array_set);
    let hr_array_len = imp!(helper_ids.array_len);
    let hr_obj_new = imp!(helper_ids.obj_new);
    let hr_typeof = imp!(helper_ids.typeof_op);
    let hr_field_get = imp!(helper_ids.field_get);
    let hr_field_set = imp!(helper_ids.field_set);
    let hr_vcall = imp!(helper_ids.vcall);
    let hr_vcall_mta = imp!(helper_ids.vcall_mta);
    let hr_is_instance = imp!(helper_ids.is_instance);
    let hr_as_cast = imp!(helper_ids.as_cast);
    let hr_static_get = imp!(helper_ids.static_get);
    let hr_static_set = imp!(helper_ids.static_set);
    let hr_struct_alloc = imp!(helper_ids.struct_alloc);
    let hr_struct_copy = imp!(helper_ids.struct_copy);
    let hr_struct_copy_dynamic = imp!(helper_ids.struct_copy_dynamic);
    let hr_struct_field_get_prim = imp!(helper_ids.struct_field_get_prim);
    let hr_struct_field_set_prim = imp!(helper_ids.struct_field_set_prim);
    let hr_get_bool = imp!(helper_ids.get_bool);
    let hr_throw = imp!(helper_ids.throw);
    let hr_install_catch = imp!(helper_ids.install_catch);
    let hr_install_local_catch = imp!(helper_ids.install_local_catch);
    let hr_match_catch_type = imp!(helper_ids.match_catch_type);
    let hr_load_fn = imp!(helper_ids.load_fn);
    let hr_mk_clos = imp!(helper_ids.mk_clos);
    let hr_call_indirect = imp!(helper_ids.call_indirect);
    let hr_default_of = imp!(helper_ids.default_of);
    let hr_method_type_arg = imp!(helper_ids.method_type_arg);
    let hr_load_method_witness = imp!(helper_ids.load_method_witness);
    let hr_method_struct_alloc = imp!(helper_ids.method_struct_alloc);
    let hr_method_default = imp!(helper_ids.method_default);
    let hr_convert = imp!(helper_ids.convert);
    let hr_check_safepoint_slow = imp!(helper_ids.check_safepoint_slow);
    let hr_stack_overflow = imp!(helper_ids.stack_overflow);
    let hr_fatal_pending = imp!(helper_ids.fatal_pending);

    emit_stack_check(&mut builder, ptr, layout, ctx_val, frame_val, hr_stack_overflow);
    emit_safepoint_check(&mut builder, layout, ctx_val, frame_val, hr_check_safepoint_slow);

    let regs_base = builder.ins().load(
        ptr,
        MemFlagsData::trusted(),
        frame_val,
        layout.jit_frame_regs_ptr_offset,
    );

    let promoted = compute_promotable_regs(reg_types, func.max_reg as usize, blocks, insns, true);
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
            let var = builder.declare_var(if is_f64 { types::F64 } else { types::I64 });
            debug_assert_eq!(var, Variable::from_u32(reg as u32));
            if p {
                let addr = reg_addr(&mut builder, regs_base, reg as u32);
                let seed = if is_f64 {
                    load_payload(&mut builder, addr, types::F64)
                } else {
                    load_payload_i64(&mut builder, addr)
                };
                builder.def_var(var, seed);
            }
        }
    }

    let (hoisted_arrays, hoisted_fields, hoisted_ref_arrays) = hoist::compute_hoists(
        &mut builder,
        reg_types,
        blocks,
        insns,
        exceptions,
        layout,
        ptr,
        frame_val,
        ctx_val,
        regs_base,
        hr_array_data_opt,
        hr_array_ref_data,
        barrier.is_some(),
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

    let mut next_resume_site = 0usize;
    for (block_idx, block) in blocks.iter().enumerate() {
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

        let mut cache = RegCache::new();
        let mut cx = TxCtx {
            builder: &mut builder,
            cache: &mut cache,
            func_name,
            reg_types,
            layout,
            barrier,
            promoted: &promoted,
            max_reg: func.max_reg,
            cl_blocks: &cl_blocks,
            regs_base,
            frame_val,
            ctx_val,
            ptr,
            block_idx,
            catch_info,
            catch_chain: &catch_chain,
            hoisted_arrays: &hoisted_arrays,
            hoisted_fields: &hoisted_fields,
            hoisted_ref_arrays: &hoisted_ref_arrays,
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
            hr_add_str,
            hr_to_str_u64,
            hr_add_str_u64,
            hr_str_concat,
            hr_to_str,
            hr_call,
            hr_call_mta,
            hr_builtin,
            hr_native_module,
            hr_array_new,
            hr_array_new_lit,
            hr_array_get,
            hr_array_data,
            hr_array_set,
            hr_array_len,
            hr_obj_new,
            hr_typeof,
            hr_field_get,
            hr_field_set,
            hr_vcall,
            hr_vcall_mta,
            hr_is_instance,
            hr_as_cast,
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
        };

        let start = block.insns_start as usize;
        let end = start.saturating_add(block.insns_len as usize);
        if end > insns.len() {
            return Err(format!(
                "JIT: block {block_idx} insns range {start}..{end} exceeds {}",
                insns.len()
            ));
        }

        for instr in &insns[start..end] {
            if !instr_uses_int_cache(reg_types, instr) {
                cx.cache.flush(cx.builder, cx.regs_base);
            }
            match instr {
                // Type hints do not reserve frame slots. Copy has a void helper
                // and unsigned ToStr forms a slot address directly.
                IrInsn::Copy { src, .. } | IrInsn::ToStr { src, .. } if *src > func.max_reg => {
                    return Err(format!("JIT: source register %{src} outside frame of `{func_name}`"));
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
                    return Err(format!("JIT: unsupported baseline-only opcode in `{func_name}`"));
                }
            }
            if entry_mode == EntryMode::AsyncResume && is_suspend_builtin(instr) {
                let after_blk = resume_after_blocks[next_resume_site];
                next_resume_site += 1;
                cx.cache.flush(cx.builder, cx.regs_base);
                cx.builder.ins().jump(after_blk, &[]);
                cx.builder.switch_to_block(after_blk);
            }
        }
        cx.tr_terminator(block.terminator)?;
    }

    builder.seal_all_blocks();
    builder.finalize(jit.target_config());

    jit.define_function(func_id, &mut ctx)
        .map_err(|e| format!("define {func_name}: {e}"))?;
    #[cfg(test)]
    {
        // The emitted buffer excludes backend veneer/GOT reservations and page padding.
        *body_len = ctx.compiled_code().unwrap().code_buffer().len();
    }
    jit.clear_context(&mut ctx);
    Ok(resume_sites)
}
