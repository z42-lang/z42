//! Struct value-type and generic method instruction translation.

use super::ctx::TxCtx;
use super::*;
use z42_abi::jit_ir::JitInsn;

impl<'a, 'b> TxCtx<'a, 'b> {
    pub(super) fn tr_structs(&mut self, instr: &JitInsn) -> Result<(), String> {
        match *instr {
            JitInsn::StructAlloc {
                dst,
                type_name,
                size,
                site_ptr,
            } => {
                let d = self.ri(dst);
                let (tp, tl) = self.span_val(type_name);
                let sz = self.builder.ins().iconst(types::I32, size as i64);
                let sp = self.builder.ins().iconst(self.ptr, site_ptr as i64);
                self.builder.ins().call(
                    self.hr_struct_alloc,
                    &[self.frame_val, self.ctx_val, d, tp, tl, sz, sp],
                );
            }
            JitInsn::StructCopy { dst, src, size } => {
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
            JitInsn::StructCopyDynamic { dst, src } => {
                let dst = self.ri(dst);
                let src = self.ri(src);
                let call = self.builder.ins().call(
                    self.hr_struct_copy_dynamic,
                    &[self.frame_val, self.ctx_val, dst, src],
                );
                let status = self.builder.inst_results(call)[0];
                self.check(status);
            }
            JitInsn::StructFieldGetPrim {
                dst,
                base,
                root_type,
                path,
                kind,
            } => {
                let d = self.ri(dst);
                let b = self.ri(base);
                let (rp, rl) = self.span_val(root_type);
                let (pp, pl) = self.path_span_val(path);
                let k = self.builder.ins().iconst(types::I8, kind as i64);
                let inst = self.builder.ins().call(
                    self.hr_struct_field_get_prim,
                    &[self.frame_val, self.ctx_val, d, b, rp, rl, pp, pl, k],
                );
                let ret = self.builder.inst_results(inst)[0];
                self.check(ret);
            }
            JitInsn::StructFieldSetPrim {
                base,
                val,
                root_type,
                path,
                kind,
            } => {
                let b = self.ri(base);
                let v = self.ri(val);
                let (rp, rl) = self.span_val(root_type);
                let (pp, pl) = self.path_span_val(path);
                let k = self.builder.ins().iconst(types::I8, kind as i64);
                let inst = self.builder.ins().call(
                    self.hr_struct_field_set_prim,
                    &[self.frame_val, self.ctx_val, b, rp, rl, pp, pl, k, v],
                );
                let ret = self.builder.inst_results(inst)[0];
                self.check(ret);
            }
            JitInsn::DefaultOf { dst, param_index } => {
                let d = self.ri(dst);
                let pi = self.builder.ins().iconst(types::I32, param_index as i64);
                let inst = self
                    .builder
                    .ins()
                    .call(self.hr_default_of, &[self.frame_val, self.ctx_val, d, pi]);
                let ret = self.builder.inst_results(inst)[0];
                self.check(ret);
            }
            JitInsn::MethodTypeArg { dst, param_index } => {
                let dst = self.ri(dst);
                let index = self.builder.ins().iconst(types::I32, i64::from(param_index));
                self.builder.ins().call(
                    self.hr_method_type_arg,
                    &[self.frame_val, self.ctx_val, dst, index],
                );
            }
            JitInsn::LoadMethodWitness { dst, slot } => {
                let dst = self.ri(dst);
                let slot = self.builder.ins().iconst(types::I32, i64::from(slot));
                let call = self.builder.ins().call(
                    self.hr_load_method_witness,
                    &[self.frame_val, self.ctx_val, dst, slot],
                );
                let status = self.builder.inst_results(call)[0];
                self.check(status);
            }
            JitInsn::MethodStructAlloc { dst, param_index } => {
                let dst = self.ri(dst);
                let index = self.builder.ins().iconst(types::I32, i64::from(param_index));
                let call = self.builder.ins().call(
                    self.hr_method_struct_alloc,
                    &[self.frame_val, self.ctx_val, dst, index],
                );
                let status = self.builder.inst_results(call)[0];
                self.check(status);
            }
            JitInsn::MethodDefault { dst, param_index } => {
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
