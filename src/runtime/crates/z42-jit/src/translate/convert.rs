//! Numeric cast (Convert) translation.

use super::ctx::TxCtx;
use super::*;
use z42_rs::engine::ir::{IrInsn, IrType};

impl<'a, 'b> TxCtx<'a, 'b> {
    pub(super) fn tr_convert(&mut self, instr: &IrInsn) -> Result<(), String> {
        match *instr {
            IrInsn::Convert { dst, src, to_tag } => {
                const T_CHAR: u8 = 0x01;
                const T_I8: u8 = 0x02;
                const T_I16: u8 = 0x03;
                const T_I32: u8 = 0x04;
                const T_I64: u8 = 0x05;
                const T_U8: u8 = 0x06;
                const T_U16: u8 = 0x07;
                const T_U32: u8 = 0x08;
                const T_U64: u8 = 0x09;
                const T_F32: u8 = 0x0A;
                const T_F64: u8 = 0x0B;
                let src_ty = self
                    .reg_types
                    .get(src as usize)
                    .copied()
                    .unwrap_or(IrType::Unknown);
                let src_is_int = src_ty.is_integer();
                let to_int = matches!(
                    to_tag,
                    T_I8 | T_I16 | T_I32 | T_I64 | T_U8 | T_U16 | T_U32 | T_U64
                );
                let to_float = matches!(to_tag, T_F32 | T_F64);
                let inline_int = src_is_int && to_int;
                let inline_f64_to_int = src_ty == IrType::F64 && to_int;
                if inline_int {
                    emit_i64_convert(
                        self.builder,
                        self.regs_base,
                        self.cache,
                        self.promoted,
                        dst,
                        src,
                        to_tag,
                    );
                } else if inline_f64_to_int {
                    emit_f64_to_int(
                        self.builder,
                        self.regs_base,
                        self.cache,
                        self.promoted,
                        dst,
                        src,
                        to_tag,
                    );
                } else if src_is_int && to_float {
                    let src_signed = matches!(
                        src_ty,
                        IrType::I8 | IrType::I16 | IrType::I32 | IrType::I64
                    );
                    emit_int_to_f64(
                        self.builder,
                        self.regs_base,
                        self.cache,
                        self.promoted,
                        dst,
                        src,
                        src_signed,
                    );
                } else if src_is_int && to_tag == T_CHAR {
                    let fast_blk = self.builder.create_block();
                    let slow_blk = self.builder.create_block();
                    let done_blk = self.builder.create_block();
                    self.builder.set_cold_block(slow_blk);
                    if self.in_cold_path {
                        self.builder.set_cold_block(fast_blk);
                        self.builder.set_cold_block(done_blk);
                    }
                    let si = load_int(self.builder, self.cache, self.promoted, self.regs_base, src);
                    let u = self.builder.ins().band_imm_u(si, 0xFFFF_FFFF);
                    let in_range = self
                        .builder
                        .ins()
                        .icmp_imm_u(IntCC::UnsignedLessThanOrEqual, u, 0x10_FFFF);
                    let high = self.builder.ins().band_imm_u(u, 0xFFFF_F800);
                    let not_surrogate =
                        self.builder.ins().icmp_imm_u(IntCC::NotEqual, high, 0xD800);
                    let valid = self.builder.ins().band(in_range, not_surrogate);
                    self.builder.ins().brif(valid, fast_blk, &[], slow_blk, &[]);

                    self.builder.switch_to_block(fast_blk);
                    let dst_addr = reg_addr(self.builder, self.regs_base, dst);
                    store_const_tag(self.builder, dst_addr, TAG_CHAR, u);
                    self.builder.ins().jump(done_blk, &[]);

                    self.builder.switch_to_block(slow_blk);
                    self.spill_promoted_reg(src);
                    let d = self.ri(dst);
                    let s = self.ri(src);
                    let t = self.builder.ins().iconst(types::I32, to_tag as i64);
                    let inst = self
                        .builder
                        .ins()
                        .call(self.hr_convert, &[self.frame_val, self.ctx_val, d, s, t]);
                    let ret = self.builder.inst_results(inst)[0];
                    self.check(ret);
                    self.builder.ins().jump(done_blk, &[]);

                    self.builder.switch_to_block(done_blk);
                } else if (src_ty == IrType::Unknown || src_ty == IrType::Char) && to_int {
                    // Generic/erased container reads (`List<T>.get_Item`) return `Unknown`, and
                    // `char -> int` casts carry `TAG_CHAR`; guard on the expected runtime tag
                    // inline and fall back to `hr_convert` only for boxed/other tags.
                    let expected_tag = if src_ty == IrType::Char { TAG_CHAR } else { TAG_I64 };
                    let fast_blk = self.builder.create_block();
                    let slow_blk = self.builder.create_block();
                    let done_blk = self.builder.create_block();
                    self.builder.set_cold_block(slow_blk);
                    if self.in_cold_path {
                        self.builder.set_cold_block(fast_blk);
                        self.builder.set_cold_block(done_blk);
                    }

                    let src_addr = reg_addr(self.builder, self.regs_base, src);
                    let src_tag = load_tag(self.builder, src_addr);
                    let tag_ok = self
                        .builder
                        .ins()
                        .icmp_imm_s(IntCC::Equal, src_tag, expected_tag as i64);
                    self.builder
                        .ins()
                        .brif(tag_ok, fast_blk, &[], slow_blk, &[]);

                    self.builder.switch_to_block(fast_blk);
                    let si = load_payload_i64(self.builder, src_addr);
                    let result = emit_i64_narrow_bits(self.builder, si, to_tag);
                    if self.is_promoted(dst) {
                        write_promoted(self.builder, self.reg_types, dst, result);
                    } else {
                        let dst_addr = reg_addr(self.builder, self.regs_base, dst);
                        store_const_tag(self.builder, dst_addr, TAG_I64, result);
                    }
                    self.builder.ins().jump(done_blk, &[]);

                    self.builder.switch_to_block(slow_blk);
                    let d = self.ri(dst);
                    let s = self.ri(src);
                    let t = self.builder.ins().iconst(types::I32, to_tag as i64);
                    let inst = self
                        .builder
                        .ins()
                        .call(self.hr_convert, &[self.frame_val, self.ctx_val, d, s, t]);
                    let ret = self.builder.inst_results(inst)[0];
                    self.check(ret);
                    self.reload_promoted_dst(dst);
                    self.builder.ins().jump(done_blk, &[]);

                    self.builder.switch_to_block(done_blk);
                } else if src_ty == IrType::Unknown && to_float {
                    let fast_blk = self.builder.create_block();
                    let slow_blk = self.builder.create_block();
                    let done_blk = self.builder.create_block();
                    self.builder.set_cold_block(slow_blk);
                    if self.in_cold_path {
                        self.builder.set_cold_block(fast_blk);
                        self.builder.set_cold_block(done_blk);
                    }

                    let src_addr = reg_addr(self.builder, self.regs_base, src);
                    let src_tag = load_tag(self.builder, src_addr);
                    let is_f64 = self
                        .builder
                        .ins()
                        .icmp_imm_s(IntCC::Equal, src_tag, TAG_F64 as i64);
                    self.builder
                        .ins()
                        .brif(is_f64, fast_blk, &[], slow_blk, &[]);

                    self.builder.switch_to_block(fast_blk);
                    if self.is_promoted(dst) {
                        let f = load_payload(self.builder, src_addr, types::F64);
                        write_promoted(self.builder, self.reg_types, dst, f);
                    } else {
                        let fbits = load_payload_i64(self.builder, src_addr);
                        let dst_addr = reg_addr(self.builder, self.regs_base, dst);
                        store_const_tag(self.builder, dst_addr, TAG_F64, fbits);
                    }
                    self.builder.ins().jump(done_blk, &[]);

                    self.builder.switch_to_block(slow_blk);
                    let d = self.ri(dst);
                    let s = self.ri(src);
                    let t = self.builder.ins().iconst(types::I32, to_tag as i64);
                    let inst = self
                        .builder
                        .ins()
                        .call(self.hr_convert, &[self.frame_val, self.ctx_val, d, s, t]);
                    let ret = self.builder.inst_results(inst)[0];
                    self.check(ret);
                    self.reload_promoted_dst(dst);
                    self.builder.ins().jump(done_blk, &[]);

                    self.builder.switch_to_block(done_blk);
                } else {
                    self.spill_promoted_reg(src);
                    let d = self.ri(dst);
                    let s = self.ri(src);
                    let t = self.builder.ins().iconst(types::I32, to_tag as i64);
                    let inst = self
                        .builder
                        .ins()
                        .call(self.hr_convert, &[self.frame_val, self.ctx_val, d, s, t]);
                    let ret = self.builder.inst_results(inst)[0];
                    self.check(ret);
                    self.reload_promoted_dst(dst);
                }
            }
            _ => return Err("tr_convert: unexpected opcode in category dispatch".to_string()),
        }
        Ok(())
    }
}
