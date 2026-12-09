//! Numeric cast (Convert) translation.

use super::ctx::TxCtx;
use super::*;
use z42_abi::jit_ir::{JitInsn, JitIrType};

impl<'a, 'b> TxCtx<'a, 'b> {
    pub(super) fn tr_convert(&mut self, instr: &JitInsn) -> Result<(), String> {
        match *instr {
            JitInsn::Convert { dst, src, to_tag } => {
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
                    .unwrap_or(JitIrType::Unknown);
                let src_is_int = src_ty.is_integer();
                let inline_int = src_is_int
                    && matches!(
                        to_tag,
                        T_I8 | T_I16 | T_I32 | T_I64 | T_U8 | T_U16 | T_U32 | T_U64
                    );
                let inline_f64_to_int = src_ty == JitIrType::F64
                    && matches!(
                        to_tag,
                        T_I8 | T_I16 | T_I32 | T_I64 | T_U8 | T_U16 | T_U32 | T_U64
                    );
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
                } else if src_is_int && matches!(to_tag, T_F32 | T_F64) {
                    let src_signed = matches!(
                        src_ty,
                        JitIrType::I8 | JitIrType::I16 | JitIrType::I32 | JitIrType::I64
                    );
                    emit_int_to_f64(self.builder, self.regs_base, dst, src, src_signed);
                } else {
                    let d = self.ri(dst);
                    let s = self.ri(src);
                    let t = self.builder.ins().iconst(types::I32, to_tag as i64);
                    let inst = self
                        .builder
                        .ins()
                        .call(self.hr_convert, &[self.frame_val, self.ctx_val, d, s, t]);
                    let ret = self.builder.inst_results(inst)[0];
                    self.check(ret);
                }
            }
            _ => return Err("tr_convert: unexpected opcode in category dispatch".to_string()),
        }
        Ok(())
    }
}
