//! Const*/Copy/StrConcat/ToStr instruction translation.

use super::ctx::TxCtx;
use super::*;
use z42_rs::engine::ir::{IrInsn, IrType};

impl<'a, 'b> TxCtx<'a, 'b> {
    pub(super) fn tr_value(&mut self, instr: &IrInsn) -> Result<(), String> {
        match *instr {
            IrInsn::ConstI32 { dst, val } => {
                if self
                    .reg_types
                    .get(dst as usize)
                    .copied()
                    .is_some_and(IrType::is_integer)
                {
                    let v = self.builder.ins().iconst(types::I64, val as i64);
                    store_int(self.builder, self.cache, self.promoted, dst, v);
                } else {
                    let d = self.ri(dst);
                    let v = self.builder.ins().iconst(types::I32, val as i64);
                    self.builder
                        .ins()
                        .call(self.hr_const_i32, &[self.frame_val, self.ctx_val, d, v]);
                }
            }
            IrInsn::ConstI64 { dst, val } => {
                if self
                    .reg_types
                    .get(dst as usize)
                    .copied()
                    .is_some_and(IrType::is_integer)
                {
                    let v = self.builder.ins().iconst(types::I64, val);
                    store_int(self.builder, self.cache, self.promoted, dst, v);
                } else {
                    let d = self.ri(dst);
                    let v = self.builder.ins().iconst(types::I64, val);
                    self.builder
                        .ins()
                        .call(self.hr_const_i64, &[self.frame_val, self.ctx_val, d, v]);
                }
            }
            IrInsn::ConstF64 { dst, val } => {
                if self.promoted.get(dst as usize).copied().unwrap_or(false) {
                    let v = self.builder.ins().f64const(val);
                    write_promoted(self.builder, self.reg_types, dst, v);
                } else if is_typed(self.reg_types, dst, IrType::F64)
                    || is_typed(self.reg_types, dst, IrType::F32)
                {
                    emit_const_f64(self.builder, self.regs_base, dst, val);
                } else {
                    let d = self.ri(dst);
                    let v = self.builder.ins().f64const(val);
                    self.builder
                        .ins()
                        .call(self.hr_const_f64, &[self.frame_val, self.ctx_val, d, v]);
                }
            }
            IrInsn::ConstBool { dst, val } => {
                let b = val != 0;
                if is_typed(self.reg_types, dst, IrType::Bool) {
                    emit_const_bool(self.builder, self.regs_base, dst, b);
                } else {
                    let d = self.ri(dst);
                    let v = self.builder.ins().iconst(types::I8, if b { 1 } else { 0 });
                    self.builder
                        .ins()
                        .call(self.hr_const_bool, &[self.frame_val, self.ctx_val, d, v]);
                }
            }
            IrInsn::ConstChar { dst, val } => {
                if is_typed(self.reg_types, dst, IrType::Char) {
                    if let Some(ch) = char::from_u32(val) {
                        emit_const_char(self.builder, self.regs_base, dst, ch);
                    } else {
                        let d = self.ri(dst);
                        let v = self.builder.ins().iconst(types::I32, val as i32 as i64);
                        self.builder
                            .ins()
                            .call(self.hr_const_char, &[self.frame_val, self.ctx_val, d, v]);
                    }
                } else {
                    let d = self.ri(dst);
                    let v = self.builder.ins().iconst(types::I32, val as i32 as i64);
                    self.builder
                        .ins()
                        .call(self.hr_const_char, &[self.frame_val, self.ctx_val, d, v]);
                }
            }
            IrInsn::ConstNull { dst } => {
                if is_drop_free_primitive(self.reg_types, dst) {
                    emit_const_null(self.builder, self.regs_base, dst);
                } else {
                    let d = self.ri(dst);
                    self.builder
                        .ins()
                        .call(self.hr_const_null, &[self.frame_val, self.ctx_val, d]);
                }
            }
            IrInsn::ConstStr { dst, idx } => {
                let d = self.ri(dst);
                let i = self.ri(idx);
                let inst = self
                    .builder
                    .ins()
                    .call(self.hr_const_str, &[self.frame_val, self.ctx_val, d, i]);
                let ret = self.builder.inst_results(inst)[0];
                self.check(ret);
            }
            IrInsn::Copy { dst, src } => {
                let dt = self.reg_types.get(dst as usize).copied().unwrap_or(IrType::Unknown);
                let st = self.reg_types.get(src as usize).copied().unwrap_or(IrType::Unknown);
                if dt.is_integer() && st.is_integer() {
                    let narrow = native_i32(self.cache, self.promoted, dst);
                    let v = load_int_as(self.builder, self.cache, self.promoted, self.regs_base, src, narrow);
                    store_int(self.builder, self.cache, self.promoted, dst, v);
                } else if dt == IrType::F64
                    && st == IrType::F64
                    && (self.is_promoted(dst) || self.is_promoted(src))
                {
                    let v = load_f64(self.builder, self.promoted, self.regs_base, src);
                    store_f64(self.builder, self.promoted, self.regs_base, dst, v);
                } else if self.is_promoted(src) && dst <= self.max_reg {
                    let v = read_promoted(self.builder, src);
                    let dst_addr = reg_addr(self.builder, self.regs_base, dst);
                    let tag = self.promoted_tag(src);
                    store_const_tag(self.builder, dst_addr, tag, v);
                } else if dst <= self.max_reg && src <= self.max_reg {
                    emit_value_copy(self.builder, self.regs_base, dst, src);
                } else {
                    self.spill_promoted_reg(src);
                    let d = self.ri(dst);
                    let s = self.ri(src);
                    self.builder
                        .ins()
                        .call(self.hr_copy, &[self.frame_val, self.ctx_val, d, s]);
                }
            }
            IrInsn::StrConcat { dst, a, b } => {
                self.spill_promoted_reg(a);
                if b != a {
                    self.spill_promoted_reg(b);
                }
                let (d, av, bv) = (self.ri(dst), self.ri(a), self.ri(b));
                let inst = self.builder.ins().call(
                    self.hr_str_concat,
                    &[self.frame_val, self.ctx_val, d, av, bv],
                );
                let ret = self.builder.inst_results(inst)[0];
                self.check(ret);
            }
            IrInsn::ToStr { dst, src } => {
                self.spill_promoted_reg(src);
                if reg_is_u64(self.reg_types, src) {
                    let a_src = reg_addr(self.builder, self.regs_base, src);
                    let d_addr = reg_addr(self.builder, self.regs_base, dst);
                    let inst = self
                        .builder
                        .ins()
                        .call(self.hr_to_str_u64, &[self.ctx_val, a_src, d_addr]);
                    let ret = self.builder.inst_results(inst)[0];
                    self.check(ret);
                } else {
                    let d = self.ri(dst);
                    let s = self.ri(src);
                    let inst = self
                        .builder
                        .ins()
                        .call(self.hr_to_str, &[self.frame_val, self.ctx_val, d, s]);
                    let ret = self.builder.inst_results(inst)[0];
                    self.check(ret);
                }
            }
            _ => return Err("tr_value: unexpected opcode in category dispatch".to_string()),
        }
        Ok(())
    }
}
