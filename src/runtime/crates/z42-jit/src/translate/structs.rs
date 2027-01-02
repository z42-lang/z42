//! Struct value-type and generic method instruction translation.

use super::ctx::TxCtx;
use super::*;
use z42_rs::engine::ir::{IrAuxSite, IrInsn};

impl<'a, 'b> TxCtx<'a, 'b> {
    pub(super) fn tr_structs(&mut self, instr: &IrInsn) -> Result<(), String> {
        match *instr {
            IrInsn::StructAlloc { dst, site } => {
                let IrAuxSite::StructAlloc {
                    type_name,
                    size,
                    site_ptr,
                } = self.aux_sites[site as usize]
                else {
                    return Err("tr_structs: invalid StructAlloc site".to_string());
                };
                if !self.is_aot() && !site_ptr.is_null() {
                    let d = self.ri(dst);
                    let sp = self.builder.ins().iconst(self.ptr, site_ptr as i64);
                    let fast = self.builder.ins().call(
                        self.hr_struct_alloc_fast,
                        &[self.frame_val, self.ctx_val, d, sp],
                    );
                    let fast_rc = self.builder.inst_results(fast)[0];
                    let hit = self.builder.ins().icmp_imm_s(IntCC::Equal, fast_rc, 0);
                    let slow_blk = self.builder.create_block();
                    self.builder.set_cold_block(slow_blk);
                    let done_blk = self.builder.create_block();
                    self.builder.ins().brif(hit, done_blk, &[], slow_blk, &[]);
                    self.builder.switch_to_block(slow_blk);
                    let (tp, tl) = self.span_val(type_name);
                    let sz = self.builder.ins().iconst(types::I32, size as i64);
                    self.builder.ins().call(
                        self.hr_struct_alloc,
                        &[self.frame_val, self.ctx_val, d, tp, tl, sz, sp],
                    );
                    self.builder.ins().jump(done_blk, &[]);
                    self.builder.switch_to_block(done_blk);
                } else {
                    let d = self.ri(dst);
                    let (tp, tl) = self.span_val(type_name);
                    let sz = self.builder.ins().iconst(types::I32, size as i64);
                    let sp = self.builder.ins().iconst(self.ptr, site_ptr as i64);
                    self.builder.ins().call(
                        self.hr_struct_alloc,
                        &[self.frame_val, self.ctx_val, d, tp, tl, sz, sp],
                    );
                }
            }
            IrInsn::StructCopy { dst, src, size } => {
                let d = self.ri(dst);
                let s = self.ri(src);
                let sz = self.builder.ins().iconst(types::I32, size as i64);
                let inst = self.builder.ins().call(
                    self.hr_struct_copy,
                    &[self.frame_val, self.ctx_val, d, s, sz],
                );
                let ret = self.builder.inst_results(inst)[0];
                self.check(ret);
            }
            IrInsn::StructCopyDynamic { dst, src } => {
                let dst = self.ri(dst);
                let src = self.ri(src);
                let call = self.builder.ins().call(
                    self.hr_struct_copy_dynamic,
                    &[self.frame_val, self.ctx_val, dst, src],
                );
                let status = self.builder.inst_results(call)[0];
                self.check(status);
            }
            IrInsn::StructFieldGetPrim { dst, base, site } => {
                let IrAuxSite::StructFieldPrim {
                    root_type,
                    path,
                    cache_ptr,
                    kind,
                } = self.aux_sites[site as usize]
                else {
                    return Err("tr_structs: invalid StructFieldGetPrim site".to_string());
                };
                self.spill_promoted_reg(base);
                let d = self.ri(dst);
                let b = self.ri(base);
                let k = self.builder.ins().iconst(types::I8, kind as i64);
                let cp = self.builder.ins().iconst(self.ptr, cache_ptr as i64);
                if !self.is_aot() && !cache_ptr.is_null() && self.is_promoted(dst) {
                    let slot = self.builder.create_sized_stack_slot(
                        cranelift_codegen::ir::StackSlotData::new(
                            cranelift_codegen::ir::StackSlotKind::ExplicitSlot,
                            8,
                            3,
                        ),
                    );
                    let slot_addr = self.builder.ins().stack_addr(self.ptr, slot, 0);
                    let fast = self.builder.ins().call(
                        self.hr_struct_field_get_scalar,
                        &[self.frame_val, self.ctx_val, b, k, cp, slot_addr],
                    );
                    let fast_rc = self.builder.inst_results(fast)[0];
                    let hit = self.builder.ins().icmp_imm_s(IntCC::Equal, fast_rc, 0);
                    let hit_blk = self.builder.create_block();
                    let slow_blk = self.builder.create_block();
                    self.builder.set_cold_block(slow_blk);
                    let done_blk = self.builder.create_block();
                    self.builder.ins().brif(hit, hit_blk, &[], slow_blk, &[]);
                    self.builder.switch_to_block(hit_blk);
                    let load_ty = if is_typed(self.reg_types, dst, IrType::F64) {
                        types::F64
                    } else {
                        types::I64
                    };
                    let val = self
                        .builder
                        .ins()
                        .load(load_ty, MemFlagsData::trusted(), slot_addr, 0);
                    write_promoted(self.builder, self.reg_types, dst, val);
                    self.builder.ins().jump(done_blk, &[]);
                    self.builder.switch_to_block(slow_blk);
                    let (rp, rl) = self.span_val(root_type);
                    let (pp, pl) = self.path_span_val(path);
                    let inst = self.builder.ins().call(
                        self.hr_struct_field_get_prim,
                        &[self.frame_val, self.ctx_val, d, b, rp, rl, pp, pl, k, cp],
                    );
                    let ret = self.builder.inst_results(inst)[0];
                    self.check(ret);
                    self.reload_promoted_dst(dst);
                    self.builder.ins().jump(done_blk, &[]);
                    self.builder.switch_to_block(done_blk);
                } else if !self.is_aot() && !cache_ptr.is_null() {
                    let fast = self.builder.ins().call(
                        self.hr_struct_field_get_fast,
                        &[self.frame_val, self.ctx_val, d, b, k, cp],
                    );
                    let fast_rc = self.builder.inst_results(fast)[0];
                    let hit = self.builder.ins().icmp_imm_s(IntCC::Equal, fast_rc, 0);
                    let slow_blk = self.builder.create_block();
                    self.builder.set_cold_block(slow_blk);
                    let done_blk = self.builder.create_block();
                    self.builder.ins().brif(hit, done_blk, &[], slow_blk, &[]);
                    self.builder.switch_to_block(slow_blk);
                    let (rp, rl) = self.span_val(root_type);
                    let (pp, pl) = self.path_span_val(path);
                    let inst = self.builder.ins().call(
                        self.hr_struct_field_get_prim,
                        &[self.frame_val, self.ctx_val, d, b, rp, rl, pp, pl, k, cp],
                    );
                    let ret = self.builder.inst_results(inst)[0];
                    self.check(ret);
                    self.builder.ins().jump(done_blk, &[]);
                    self.builder.switch_to_block(done_blk);
                    self.reload_promoted_dst(dst);
                } else {
                    let (rp, rl) = self.span_val(root_type);
                    let (pp, pl) = self.path_span_val(path);
                    let inst = self.builder.ins().call(
                        self.hr_struct_field_get_prim,
                        &[self.frame_val, self.ctx_val, d, b, rp, rl, pp, pl, k, cp],
                    );
                    let ret = self.builder.inst_results(inst)[0];
                    self.check(ret);
                    self.reload_promoted_dst(dst);
                }
            }
            IrInsn::StructFieldSetPrim { base, val, site } => {
                let IrAuxSite::StructFieldPrim {
                    root_type,
                    path,
                    cache_ptr,
                    kind,
                } = self.aux_sites[site as usize]
                else {
                    return Err("tr_structs: invalid StructFieldSetPrim site".to_string());
                };
                self.spill_promoted_reg(base);
                let b = self.ri(base);
                let k = self.builder.ins().iconst(types::I8, kind as i64);
                let cp = self.builder.ins().iconst(self.ptr, cache_ptr as i64);
                if !self.is_aot() && !cache_ptr.is_null() && self.is_promoted(val) {
                    let promoted_val = read_promoted(self.builder, val);
                    let raw_bits = if self.builder.func.dfg.value_type(promoted_val) == types::F64 {
                        self.builder
                            .ins()
                            .bitcast(types::I64, MemFlagsData::new(), promoted_val)
                    } else {
                        promoted_val
                    };
                    let fast = self.builder.ins().call(
                        self.hr_struct_field_set_scalar,
                        &[self.frame_val, self.ctx_val, b, raw_bits, k, cp],
                    );
                    let fast_rc = self.builder.inst_results(fast)[0];
                    let hit = self.builder.ins().icmp_imm_s(IntCC::Equal, fast_rc, 0);
                    let slow_blk = self.builder.create_block();
                    self.builder.set_cold_block(slow_blk);
                    let done_blk = self.builder.create_block();
                    self.builder.ins().brif(hit, done_blk, &[], slow_blk, &[]);
                    self.builder.switch_to_block(slow_blk);
                    self.spill_promoted_reg(val);
                    let v = self.ri(val);
                    let (rp, rl) = self.span_val(root_type);
                    let (pp, pl) = self.path_span_val(path);
                    let inst = self.builder.ins().call(
                        self.hr_struct_field_set_prim,
                        &[self.frame_val, self.ctx_val, b, rp, rl, pp, pl, k, cp, v],
                    );
                    let ret = self.builder.inst_results(inst)[0];
                    self.check(ret);
                    self.builder.ins().jump(done_blk, &[]);
                    self.builder.switch_to_block(done_blk);
                } else {
                    self.spill_promoted_reg(val);
                    let v = self.ri(val);
                    if !self.is_aot() && !cache_ptr.is_null() {
                        let fast = self.builder.ins().call(
                            self.hr_struct_field_set_fast,
                            &[self.frame_val, self.ctx_val, b, v, k, cp],
                        );
                        let fast_rc = self.builder.inst_results(fast)[0];
                        let hit = self.builder.ins().icmp_imm_s(IntCC::Equal, fast_rc, 0);
                        let slow_blk = self.builder.create_block();
                        self.builder.set_cold_block(slow_blk);
                        let done_blk = self.builder.create_block();
                        self.builder.ins().brif(hit, done_blk, &[], slow_blk, &[]);
                        self.builder.switch_to_block(slow_blk);
                        let (rp, rl) = self.span_val(root_type);
                        let (pp, pl) = self.path_span_val(path);
                        let inst = self.builder.ins().call(
                            self.hr_struct_field_set_prim,
                            &[self.frame_val, self.ctx_val, b, rp, rl, pp, pl, k, cp, v],
                        );
                        let ret = self.builder.inst_results(inst)[0];
                        self.check(ret);
                        self.builder.ins().jump(done_blk, &[]);
                        self.builder.switch_to_block(done_blk);
                    } else {
                        let (rp, rl) = self.span_val(root_type);
                        let (pp, pl) = self.path_span_val(path);
                        let inst = self.builder.ins().call(
                            self.hr_struct_field_set_prim,
                            &[self.frame_val, self.ctx_val, b, rp, rl, pp, pl, k, cp, v],
                        );
                        let ret = self.builder.inst_results(inst)[0];
                        self.check(ret);
                    }
                }
            }
            IrInsn::DefaultOf { dst, param_index } => {
                let d = self.ri(dst);
                let pi = self.builder.ins().iconst(types::I32, param_index as i64);
                let inst = self
                    .builder
                    .ins()
                    .call(self.hr_default_of, &[self.frame_val, self.ctx_val, d, pi]);
                let ret = self.builder.inst_results(inst)[0];
                self.check(ret);
            }
            IrInsn::MethodTypeArg { dst, param_index } => {
                let dst = self.ri(dst);
                let index = self.builder.ins().iconst(types::I32, i64::from(param_index));
                self.builder.ins().call(
                    self.hr_method_type_arg,
                    &[self.frame_val, self.ctx_val, dst, index],
                );
            }
            IrInsn::LoadMethodWitness { dst, slot } => {
                let dst = self.ri(dst);
                let slot = self.builder.ins().iconst(types::I32, i64::from(slot));
                let call = self.builder.ins().call(
                    self.hr_load_method_witness,
                    &[self.frame_val, self.ctx_val, dst, slot],
                );
                let status = self.builder.inst_results(call)[0];
                self.check(status);
            }
            IrInsn::MethodStructAlloc { dst, param_index } => {
                let dst = self.ri(dst);
                let index = self.builder.ins().iconst(types::I32, i64::from(param_index));
                let call = self.builder.ins().call(
                    self.hr_method_struct_alloc,
                    &[self.frame_val, self.ctx_val, dst, index],
                );
                let status = self.builder.inst_results(call)[0];
                self.check(status);
            }
            IrInsn::MethodDefault { dst, param_index } => {
                let dst = self.ri(dst);
                let index = self.builder.ins().iconst(types::I32, i64::from(param_index));
                self.builder.ins().call(
                    self.hr_method_default,
                    &[self.frame_val, self.ctx_val, dst, index],
                );
            }
            IrInsn::LoadLocalAddr { dst, slot } => {
                let d = self.ri(dst);
                let s = self.ri(slot);
                let call = self.builder.ins().call(
                    self.hr_load_local_addr,
                    &[self.frame_val, self.ctx_val, d, s],
                );
                let status = self.builder.inst_results(call)[0];
                self.check(status);
            }
            IrInsn::LoadElemAddr { dst, arr, idx } => {
                self.spill_promoted_reg(idx);
                let d = self.ri(dst);
                let a = self.ri(arr);
                let i = self.ri(idx);
                let pc = self.current_linear_offset();
                let off = self.builder.ins().iconst(types::I32, pc as i64);
                let call = self.builder.ins().call(
                    self.hr_load_elem_addr,
                    &[self.frame_val, self.ctx_val, d, a, i, off],
                );
                let status = self.builder.inst_results(call)[0];
                self.check(status);
            }
            IrInsn::LoadFieldAddr { dst, obj, name_idx } => {
                let Some(&field_name) = self.strs.get(name_idx as usize) else {
                    return Err("tr_structs: LoadFieldAddr name_idx out of range".to_string());
                };
                let d = self.ri(dst);
                let o = self.ri(obj);
                let (np, nl) = self.span_val(field_name);
                let pc = self.current_linear_offset();
                let off = self.builder.ins().iconst(types::I32, pc as i64);
                let call = self.builder.ins().call(
                    self.hr_load_field_addr,
                    &[self.frame_val, self.ctx_val, d, o, np, nl, off],
                );
                let status = self.builder.inst_results(call)[0];
                self.check(status);
            }
            IrInsn::PinPtr { dst, src } => {
                self.spill_promoted_reg(src);
                let d = self.ri(dst);
                let s = self.ri(src);
                let pc = self.current_linear_offset();
                let off = self.builder.ins().iconst(types::I32, pc as i64);
                let call = self.builder.ins().call(
                    self.hr_pin_ptr,
                    &[self.frame_val, self.ctx_val, d, s, off],
                );
                let status = self.builder.inst_results(call)[0];
                self.check(status);
            }
            IrInsn::UnpinPtr { view } => {
                self.spill_promoted_reg(view);
                let v = self.ri(view);
                let pc = self.current_linear_offset();
                let off = self.builder.ins().iconst(types::I32, pc as i64);
                let call = self.builder.ins().call(
                    self.hr_unpin_ptr,
                    &[self.frame_val, self.ctx_val, v, off],
                );
                let status = self.builder.inst_results(call)[0];
                self.check(status);
            }
            _ => return Err("tr_structs: unexpected opcode in category dispatch".to_string()),
        }
        Ok(())
    }
}
