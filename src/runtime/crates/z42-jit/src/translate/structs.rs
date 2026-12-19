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
                let d = self.ri(dst);
                let (tp, tl) = self.span_val(type_name);
                let sz = self.builder.ins().iconst(types::I32, size as i64);
                let sp = self.builder.ins().iconst(self.ptr, site_ptr as i64);
                self.builder.ins().call(
                    self.hr_struct_alloc,
                    &[self.frame_val, self.ctx_val, d, tp, tl, sz, sp],
                );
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
                let d = self.ri(dst);
                let b = self.ri(base);
                let (rp, rl) = self.span_val(root_type);
                let (pp, pl) = self.path_span_val(path);
                let k = self.builder.ins().iconst(types::I8, kind as i64);
                let cp = self.builder.ins().iconst(self.ptr, cache_ptr as i64);
                let inst = self.builder.ins().call(
                    self.hr_struct_field_get_prim,
                    &[self.frame_val, self.ctx_val, d, b, rp, rl, pp, pl, k, cp],
                );
                let ret = self.builder.inst_results(inst)[0];
                self.check(ret);
                self.reload_promoted_dst(dst);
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
                self.spill_promoted_reg(val);
                let b = self.ri(base);
                let v = self.ri(val);
                let (rp, rl) = self.span_val(root_type);
                let (pp, pl) = self.path_span_val(path);
                let k = self.builder.ins().iconst(types::I8, kind as i64);
                let cp = self.builder.ins().iconst(self.ptr, cache_ptr as i64);
                let inst = self.builder.ins().call(
                    self.hr_struct_field_set_prim,
                    &[self.frame_val, self.ctx_val, b, rp, rl, pp, pl, k, cp, v],
                );
                let ret = self.builder.inst_results(inst)[0];
                self.check(ret);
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
            _ => return Err("tr_structs: unexpected opcode in category dispatch".to_string()),
        }
        Ok(())
    }
}
