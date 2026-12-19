//! Integer/float arithmetic, bitwise, shift, logical, unary translation.

use super::ctx::TxCtx;
use super::*;
use z42_rs::engine::ir::{IrInsn, IrType};

impl<'a, 'b> TxCtx<'a, 'b> {
    pub(super) fn tr_arith(&mut self, instr: &IrInsn) -> Result<(), String> {
        match *instr {
            IrInsn::Add { dst, a, b } => {
                if is_int_typed(self.reg_types, dst, a, b) {
                    emit_i64_binop(
                        self.builder,
                        self.regs_base,
                        self.cache,
                        self.promoted,
                        dst,
                        a,
                        b,
                        BinopKind::Add,
                    );
                } else if is_f64_typed(self.reg_types, dst, a, b) {
                    emit_f64_binop(
                        self.builder,
                        self.regs_base,
                        self.promoted,
                        dst,
                        a,
                        b,
                        F64BinopKind::Add,
                    );
                } else if self.try_add_str_u64(dst, a, b) {
                } else {
                    self.emit_arith_guarded_binop(dst, a, b, self.hr_add, BinopKind::Add, true);
                }
            }
            IrInsn::Sub { dst, a, b } => {
                if is_int_typed(self.reg_types, dst, a, b) {
                    emit_i64_binop(
                        self.builder,
                        self.regs_base,
                        self.cache,
                        self.promoted,
                        dst,
                        a,
                        b,
                        BinopKind::Sub,
                    );
                } else if is_f64_typed(self.reg_types, dst, a, b) {
                    emit_f64_binop(
                        self.builder,
                        self.regs_base,
                        self.promoted,
                        dst,
                        a,
                        b,
                        F64BinopKind::Sub,
                    );
                } else {
                    self.emit_arith_guarded_binop(dst, a, b, self.hr_sub, BinopKind::Sub, false);
                }
            }
            IrInsn::Mul { dst, a, b } => {
                if is_int_typed(self.reg_types, dst, a, b) {
                    emit_i64_binop(
                        self.builder,
                        self.regs_base,
                        self.cache,
                        self.promoted,
                        dst,
                        a,
                        b,
                        BinopKind::Mul,
                    );
                } else if is_f64_typed(self.reg_types, dst, a, b) {
                    emit_f64_binop(
                        self.builder,
                        self.regs_base,
                        self.promoted,
                        dst,
                        a,
                        b,
                        F64BinopKind::Mul,
                    );
                } else {
                    self.emit_arith_guarded_binop(dst, a, b, self.hr_mul, BinopKind::Mul, false);
                }
            }
            IrInsn::Div { dst, a, b } => {
                if is_f64_typed(self.reg_types, dst, a, b) {
                    emit_f64_binop(
                        self.builder,
                        self.regs_base,
                        self.promoted,
                        dst,
                        a,
                        b,
                        F64BinopKind::Div,
                    );
                } else if is_int_typed(self.reg_types, dst, a, b) {
                    let u64dom = pair_u64(self.reg_types, a, b);
                    let emitted_pow2 = self.known_int_const(b).is_some_and(|c| {
                        emit_i64_divrem_pow2(
                            self.builder,
                            self.regs_base,
                            self.cache,
                            self.promoted,
                            dst,
                            a,
                            c,
                            true,
                            u64dom,
                        )
                    });
                    if !emitted_pow2 {
                        self.emit_int_divrem(dst, a, b, self.hr_div, true, u64dom);
                    }
                } else {
                    self.spill_promoted_regs_slice(&[a, b]);
                    let (d, av, bv) = (self.ri(dst), self.ri(a), self.ri(b));
                    let inst = self
                        .builder
                        .ins()
                        .call(self.hr_div, &[self.frame_val, self.ctx_val, d, av, bv]);
                    let ret = self.builder.inst_results(inst)[0];
                    self.check(ret);
                }
            }
            IrInsn::Rem { dst, a, b } => {
                if is_int_typed(self.reg_types, dst, a, b) {
                    let u64dom = pair_u64(self.reg_types, a, b);
                    let emitted_pow2 = self.known_int_const(b).is_some_and(|c| {
                        emit_i64_divrem_pow2(
                            self.builder,
                            self.regs_base,
                            self.cache,
                            self.promoted,
                            dst,
                            a,
                            c,
                            false,
                            u64dom,
                        )
                    });
                    if !emitted_pow2 {
                        self.emit_int_divrem(dst, a, b, self.hr_rem, false, u64dom);
                    }
                } else {
                    self.spill_promoted_regs_slice(&[a, b]);
                    let (d, av, bv) = (self.ri(dst), self.ri(a), self.ri(b));
                    let inst = self
                        .builder
                        .ins()
                        .call(self.hr_rem, &[self.frame_val, self.ctx_val, d, av, bv]);
                    let ret = self.builder.inst_results(inst)[0];
                    self.check(ret);
                }
            }
            IrInsn::And { dst, a, b } => {
                if is_bool_typed(self.reg_types, dst, a, b) {
                    emit_bool_binop(self.builder, self.regs_base, dst, a, b, BoolBinopKind::And);
                } else {
                    self.spill_promoted_regs_slice(&[a, b]);
                    let (d, av, bv) = (self.ri(dst), self.ri(a), self.ri(b));
                    let inst = self
                        .builder
                        .ins()
                        .call(self.hr_and, &[self.frame_val, self.ctx_val, d, av, bv]);
                    let ret = self.builder.inst_results(inst)[0];
                    self.check(ret);
                }
            }
            IrInsn::Or { dst, a, b } => {
                if is_bool_typed(self.reg_types, dst, a, b) {
                    emit_bool_binop(self.builder, self.regs_base, dst, a, b, BoolBinopKind::Or);
                } else {
                    self.spill_promoted_regs_slice(&[a, b]);
                    let (d, av, bv) = (self.ri(dst), self.ri(a), self.ri(b));
                    let inst = self
                        .builder
                        .ins()
                        .call(self.hr_or, &[self.frame_val, self.ctx_val, d, av, bv]);
                    let ret = self.builder.inst_results(inst)[0];
                    self.check(ret);
                }
            }
            IrInsn::Not { dst, src } => {
                if is_bool_typed_unary(self.reg_types, dst, src) {
                    emit_bool_not(self.builder, self.regs_base, dst, src);
                } else {
                    self.spill_promoted_reg(src);
                    let d = self.ri(dst);
                    let s = self.ri(src);
                    let inst = self
                        .builder
                        .ins()
                        .call(self.hr_not, &[self.frame_val, self.ctx_val, d, s]);
                    let ret = self.builder.inst_results(inst)[0];
                    self.check(ret);
                }
            }
            IrInsn::Neg { dst, src } => {
                if is_int_typed_unary(self.reg_types, dst, src) {
                    emit_i64_neg(
                        self.builder,
                        self.regs_base,
                        self.cache,
                        self.promoted,
                        dst,
                        src,
                    );
                } else if is_f64_typed_unary(self.reg_types, dst, src) {
                    emit_f64_neg(self.builder, self.regs_base, self.promoted, dst, src);
                } else {
                    self.spill_promoted_reg(src);
                    let d = self.ri(dst);
                    let s = self.ri(src);
                    let inst = self
                        .builder
                        .ins()
                        .call(self.hr_neg, &[self.frame_val, self.ctx_val, d, s]);
                    let ret = self.builder.inst_results(inst)[0];
                    self.check(ret);
                }
            }
            IrInsn::BitAnd { dst, a, b } => {
                if is_int_typed(self.reg_types, dst, a, b) {
                    emit_i64_binop(
                        self.builder,
                        self.regs_base,
                        self.cache,
                        self.promoted,
                        dst,
                        a,
                        b,
                        BinopKind::BitAnd,
                    );
                } else {
                    self.spill_promoted_regs_slice(&[a, b]);
                    let (d, av, bv) = (self.ri(dst), self.ri(a), self.ri(b));
                    let inst = self
                        .builder
                        .ins()
                        .call(self.hr_bit_and, &[self.frame_val, self.ctx_val, d, av, bv]);
                    let ret = self.builder.inst_results(inst)[0];
                    self.check(ret);
                }
            }
            IrInsn::BitOr { dst, a, b } => {
                if is_int_typed(self.reg_types, dst, a, b) {
                    emit_i64_binop(
                        self.builder,
                        self.regs_base,
                        self.cache,
                        self.promoted,
                        dst,
                        a,
                        b,
                        BinopKind::BitOr,
                    );
                } else {
                    self.spill_promoted_regs_slice(&[a, b]);
                    let (d, av, bv) = (self.ri(dst), self.ri(a), self.ri(b));
                    let inst = self
                        .builder
                        .ins()
                        .call(self.hr_bit_or, &[self.frame_val, self.ctx_val, d, av, bv]);
                    let ret = self.builder.inst_results(inst)[0];
                    self.check(ret);
                }
            }
            IrInsn::BitXor { dst, a, b } => {
                if is_int_typed(self.reg_types, dst, a, b) {
                    emit_i64_binop(
                        self.builder,
                        self.regs_base,
                        self.cache,
                        self.promoted,
                        dst,
                        a,
                        b,
                        BinopKind::BitXor,
                    );
                } else {
                    self.spill_promoted_regs_slice(&[a, b]);
                    let (d, av, bv) = (self.ri(dst), self.ri(a), self.ri(b));
                    let inst = self
                        .builder
                        .ins()
                        .call(self.hr_bit_xor, &[self.frame_val, self.ctx_val, d, av, bv]);
                    let ret = self.builder.inst_results(inst)[0];
                    self.check(ret);
                }
            }
            IrInsn::BitNot { dst, src } => {
                if is_int_typed_unary(self.reg_types, dst, src) {
                    emit_i64_bit_not(
                        self.builder,
                        self.regs_base,
                        self.cache,
                        self.promoted,
                        dst,
                        src,
                    );
                } else {
                    self.spill_promoted_reg(src);
                    let d = self.ri(dst);
                    let s = self.ri(src);
                    let inst = self
                        .builder
                        .ins()
                        .call(self.hr_bit_not, &[self.frame_val, self.ctx_val, d, s]);
                    let ret = self.builder.inst_results(inst)[0];
                    self.check(ret);
                }
            }
            IrInsn::Shl { dst, a, b } => {
                if is_int_typed(self.reg_types, dst, a, b) {
                    emit_i64_binop(
                        self.builder,
                        self.regs_base,
                        self.cache,
                        self.promoted,
                        dst,
                        a,
                        b,
                        BinopKind::Shl,
                    );
                } else {
                    self.spill_promoted_regs_slice(&[a, b]);
                    let (d, av, bv) = (self.ri(dst), self.ri(a), self.ri(b));
                    let inst = self
                        .builder
                        .ins()
                        .call(self.hr_shl, &[self.frame_val, self.ctx_val, d, av, bv]);
                    let ret = self.builder.inst_results(inst)[0];
                    self.check(ret);
                }
            }
            IrInsn::Shr { dst, a, b } => {
                if is_int_typed(self.reg_types, dst, a, b) {
                    let kind = if reg_is_u64(self.reg_types, a) {
                        BinopKind::UShr
                    } else {
                        BinopKind::Shr
                    };
                    emit_i64_binop(
                        self.builder,
                        self.regs_base,
                        self.cache,
                        self.promoted,
                        dst,
                        a,
                        b,
                        kind,
                    );
                } else {
                    self.spill_promoted_regs_slice(&[a, b]);
                    let (d, av, bv) = (self.ri(dst), self.ri(a), self.ri(b));
                    let inst = self
                        .builder
                        .ins()
                        .call(self.hr_shr, &[self.frame_val, self.ctx_val, d, av, bv]);
                    let ret = self.builder.inst_results(inst)[0];
                    self.check(ret);
                }
            }
            _ => return Err("tr_arith: unexpected opcode in category dispatch".to_string()),
        }
        Ok(())
    }

    fn try_add_str_u64(&mut self, dst: u32, a: u32, b: u32) -> bool {
        let (u64_reg, str_reg, u64_first) =
            if reg_is_u64(self.reg_types, a) && is_typed(self.reg_types, b, IrType::Str) {
                (a, b, true)
            } else if reg_is_u64(self.reg_types, b) && is_typed(self.reg_types, a, IrType::Str) {
                (b, a, false)
            } else {
                return false;
            };
        self.spill_promoted_reg(u64_reg);
        let pu = reg_addr(self.builder, self.regs_base, u64_reg);
        let ps = reg_addr(self.builder, self.regs_base, str_reg);
        let pd = reg_addr(self.builder, self.regs_base, dst);
        let first = self.builder.ins().iconst(types::I8, u64_first as i64);
        let inst = self
            .builder
            .ins()
            .call(self.hr_add_str_u64, &[self.ctx_val, pu, ps, pd, first]);
        let ret = self.builder.inst_results(inst)[0];
        self.check(ret);
        true
    }

    fn emit_arith_guarded_binop(
        &mut self,
        dst: u32,
        a: u32,
        b: u32,
        hr: cranelift_codegen::ir::FuncRef,
        op: BinopKind,
        with_str: bool,
    ) {
        self.spill_promoted_regs_slice(&[a, b]);
        let a_addr = reg_addr(self.builder, self.regs_base, a);
        let b_addr = reg_addr(self.builder, self.regs_base, b);
        let d_addr = reg_addr(self.builder, self.regs_base, dst);
        let ta = load_tag(self.builder, a_addr);
        let tb = load_tag(self.builder, b_addr);
        let done_blk = self.builder.create_block();

        let fast_i64 = self.builder.create_block();
        let next_blk = self.builder.create_block();
        let a_i64 = self.builder.ins().icmp_imm_s(IntCC::Equal, ta, TAG_I64 as i64);
        let b_i64 = self.builder.ins().icmp_imm_s(IntCC::Equal, tb, TAG_I64 as i64);
        let both_i64 = self.builder.ins().band(a_i64, b_i64);
        self.builder.ins().brif(both_i64, fast_i64, &[], next_blk, &[]);
        self.builder.switch_to_block(fast_i64);
        let ai = load_payload_i64(self.builder, a_addr);
        let bi = load_payload_i64(self.builder, b_addr);
        let r = match op {
            BinopKind::Add => self.builder.ins().iadd(ai, bi),
            BinopKind::Sub => self.builder.ins().isub(ai, bi),
            BinopKind::Mul => self.builder.ins().imul(ai, bi),
            _ => unreachable!("guarded binop is Add/Sub/Mul only"),
        };
        store_const_tag(self.builder, d_addr, TAG_I64, r);
        self.builder.ins().jump(done_blk, &[]);

        self.builder.switch_to_block(next_blk);
        let slow_blk = if with_str {
            let fast_str = self.builder.create_block();
            let slow_blk = self.builder.create_block();
            let a_str = self.builder.ins().icmp_imm_s(IntCC::Equal, ta, TAG_STR as i64);
            let b_str = self.builder.ins().icmp_imm_s(IntCC::Equal, tb, TAG_STR as i64);
            let both_str = self.builder.ins().band(a_str, b_str);
            self.builder.ins().brif(both_str, fast_str, &[], slow_blk, &[]);
            self.builder.switch_to_block(fast_str);
            let inst = self
                .builder
                .ins()
                .call(self.hr_add_str, &[self.ctx_val, a_addr, b_addr, d_addr]);
            let ret = self.builder.inst_results(inst)[0];
            self.check(ret);
            self.builder.ins().jump(done_blk, &[]);
            slow_blk
        } else {
            next_blk
        };

        self.builder.switch_to_block(slow_blk);
        let (d, av, bv) = (self.ri(dst), self.ri(a), self.ri(b));
        let inst = self
            .builder
            .ins()
            .call(hr, &[self.frame_val, self.ctx_val, d, av, bv]);
        let ret = self.builder.inst_results(inst)[0];
        self.check(ret);
        self.builder.ins().jump(done_blk, &[]);
        self.builder.switch_to_block(done_blk);
    }
}
