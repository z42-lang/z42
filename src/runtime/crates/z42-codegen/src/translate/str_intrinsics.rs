//! Inline string `Length` / `ByteLength` / `CharAt` intrinsics.

use super::ctx::TxCtx;
use super::reg_access::TAG_ARRAY;
use super::*;
use z42_rs::engine::ir::{IrType, AbiOpaqueSpan, IrStrIntrinsic};

const STR_INTRINSICS_SUPPORTED: bool = cfg!(target_pointer_width = "64");

fn intrinsic_argc(k: IrStrIntrinsic) -> usize {
    match k {
        IrStrIntrinsic::Length | IrStrIntrinsic::ByteLength => 1,
        IrStrIntrinsic::CharAt | IrStrIntrinsic::IndexOf | IrStrIntrinsic::ByteAt => 2,
        IrStrIntrinsic::FromUtf8 => 3,
        IrStrIntrinsic::None => 0,
    }
}

impl<'a, 'b> TxCtx<'a, 'b> {
    pub(super) fn str_intrinsic_of_call(
        &self,
        k: IrStrIntrinsic,
        mta: AbiOpaqueSpan,
        args: &[u32],
    ) -> Option<IrStrIntrinsic> {
        if !STR_INTRINSICS_SUPPORTED || k == IrStrIntrinsic::None || mta.len != 0 {
            return None;
        }
        let ok = args.len() == intrinsic_argc(k)
            && (k != IrStrIntrinsic::CharAt || idx_int_ok(self.reg_types, args[1]))
            && (k != IrStrIntrinsic::FromUtf8
                || (idx_int_ok(self.reg_types, args[1]) && idx_int_ok(self.reg_types, args[2])));
        ok.then_some(k)
    }

    pub(super) fn str_intrinsic_of_vcall(
        &self,
        k: IrStrIntrinsic,
        obj: u32,
        mta: AbiOpaqueSpan,
        args: &[u32],
    ) -> Option<IrStrIntrinsic> {
        if !STR_INTRINSICS_SUPPORTED
            || k == IrStrIntrinsic::None
            || k == IrStrIntrinsic::FromUtf8
            || mta.len != 0
            || !is_typed(self.reg_types, obj, IrType::Str)
        {
            return None;
        }
        let ok = args.len() + 1 == intrinsic_argc(k)
            && (k != IrStrIntrinsic::CharAt
                || args.first().is_none_or(|&i| idx_int_ok(self.reg_types, i)));
        ok.then_some(k)
    }

    fn emit_str_from_utf8_intrinsic(
        &mut self,
        dst: u32,
        operands: &[u32],
        gated: bool,
        slow: impl FnOnce(&mut Self),
    ) {
        let slow_blk = self.builder.create_block();
        let done_blk = self.builder.create_block();
        self.builder.set_cold_block(slow_blk);

        let arr_addr = reg_addr(self.builder, self.regs_base, operands[0]);
        let tag = load_tag(self.builder, arr_addr);
        let is_arr = self
            .builder
            .ins()
            .icmp_imm_s(IntCC::Equal, tag, TAG_ARRAY as i64);
        self.continue_if(is_arr, slow_blk);

        if gated {
            self.emit_module_init_gate(slow_blk);
        }

        let arr_payload = load_payload_i64(self.builder, arr_addr);
        let off = if self.is_promoted(operands[1]) {
            read_promoted(self.builder, operands[1])
        } else {
            let a = reg_addr(self.builder, self.regs_base, operands[1]);
            load_payload_i64(self.builder, a)
        };
        let cnt = if self.is_promoted(operands[2]) {
            read_promoted(self.builder, operands[2])
        } else {
            let a = reg_addr(self.builder, self.regs_base, operands[2]);
            load_payload_i64(self.builder, a)
        };
        let dst_addr = reg_addr(self.builder, self.regs_base, dst);
        let inst = self.builder.ins().call(
            self.hr_str_from_utf8_fast,
            &[self.ctx_val, arr_payload, off, cnt, dst_addr],
        );
        let rc = self.builder.inst_results(inst)[0];
        let ok = self.builder.ins().icmp_imm_u(IntCC::Equal, rc, 0);
        self.builder.ins().brif(ok, done_blk, &[], slow_blk, &[]);

        self.builder.switch_to_block(slow_blk);
        slow(self);
        self.builder.ins().jump(done_blk, &[]);
        self.builder.switch_to_block(done_blk);
    }

    pub(super) fn emit_str_intrinsic(
        &mut self,
        k: IrStrIntrinsic,
        dst: u32,
        operands: &[u32],
        gated: bool,
        slow: impl FnOnce(&mut Self),
    ) {
        if k == IrStrIntrinsic::FromUtf8 {
            return self.emit_str_from_utf8_intrinsic(dst, operands, gated, slow);
        }
        let flags = MemFlagsData::trusted();
        let slow_blk = self.builder.create_block();
        let done_blk = self.builder.create_block();

        let recv_addr = reg_addr(self.builder, self.regs_base, operands[0]);
        let tag = load_tag(self.builder, recv_addr);
        let is_str = self
            .builder
            .ins()
            .icmp_imm_s(IntCC::Equal, tag, TAG_STR as i64);
        self.continue_if(is_str, slow_blk);

        if gated {
            self.emit_module_init_gate(slow_blk);
        }

        let bits = load_payload_i64(self.builder, recv_addr);
        let hdr = self
            .builder
            .ins()
            .band_imm_s(bits, self.layout.str_handle_addr_mask as i64);
        if !matches!(k, IrStrIntrinsic::ByteLength | IrStrIntrinsic::ByteAt) {
            let tflags = self
                .builder
                .ins()
                .uload8(types::I32, flags, hdr, self.layout.str_flags_offset);
            let ascii = self
                .builder
                .ins()
                .band_imm_s(tflags, self.layout.str_ascii_bit as i64);
            self.continue_if(ascii, slow_blk);
        }

        let len = self
            .builder
            .ins()
            .uload32(flags, hdr, self.layout.str_len_offset);
        match k {
            IrStrIntrinsic::Length | IrStrIntrinsic::ByteLength => {
                self.store_promoted_or_i64(dst, len)
            }
            IrStrIntrinsic::CharAt => {
                let idx_reg = operands[1];
                let idx = if self.is_promoted(idx_reg) {
                    read_promoted(self.builder, idx_reg)
                } else {
                    let idx_addr = reg_addr(self.builder, self.regs_base, idx_reg);
                    load_payload_i64(self.builder, idx_addr)
                };
                let in_range = self.builder.ins().icmp(IntCC::UnsignedLessThan, idx, len);
                self.continue_if(in_range, slow_blk);
                let at = self.builder.ins().iadd(hdr, idx);
                let byte = self
                    .builder
                    .ins()
                    .uload8(types::I32, flags, at, self.layout.str_data_offset);
                let dst_addr = reg_addr(self.builder, self.regs_base, dst);
                store_const_tag(self.builder, dst_addr, TAG_CHAR, byte);
            }
            IrStrIntrinsic::ByteAt => {
                let idx_reg = operands[1];
                let idx = if self.is_promoted(idx_reg) {
                    read_promoted(self.builder, idx_reg)
                } else {
                    let idx_addr = reg_addr(self.builder, self.regs_base, idx_reg);
                    load_payload_i64(self.builder, idx_addr)
                };
                let in_range = self.builder.ins().icmp(IntCC::UnsignedLessThan, idx, len);
                self.continue_if(in_range, slow_blk);
                let at = self.builder.ins().iadd(hdr, idx);
                let byte = self
                    .builder
                    .ins()
                    .uload8(types::I64, flags, at, self.layout.str_data_offset);
                self.store_promoted_or_i64(dst, byte);
            }
            IrStrIntrinsic::IndexOf => {
                let needle_addr = reg_addr(self.builder, self.regs_base, operands[1]);
                let n_tag = load_tag(self.builder, needle_addr);
                let n_is_str = self
                    .builder
                    .ins()
                    .icmp_imm_s(IntCC::Equal, n_tag, TAG_STR as i64);
                self.continue_if(n_is_str, slow_blk);
                let n_bits = load_payload_i64(self.builder, needle_addr);
                let n_hdr = self
                    .builder
                    .ins()
                    .band_imm_s(n_bits, self.layout.str_handle_addr_mask as i64);
                let n_len = self
                    .builder
                    .ins()
                    .load(types::I32, flags, n_hdr, self.layout.str_len_offset);
                let h_len32 = self.builder.ins().ireduce(types::I32, len);
                let h_data = self
                    .builder
                    .ins()
                    .iadd_imm_s(hdr, self.layout.str_data_offset as i64);
                let n_data = self
                    .builder
                    .ins()
                    .iadd_imm_s(n_hdr, self.layout.str_data_offset as i64);
                let call = self
                    .builder
                    .ins()
                    .call(self.hr_str_index_of, &[h_data, h_len32, n_data, n_len]);
                let res = self.builder.inst_results(call)[0];
                self.store_promoted_or_i64(dst, res);
            }
            IrStrIntrinsic::None | IrStrIntrinsic::FromUtf8 => {}
        }
        self.builder.ins().jump(done_blk, &[]);

        self.builder.switch_to_block(slow_blk);
        slow(self);
        self.builder.ins().jump(done_blk, &[]);
        self.builder.switch_to_block(done_blk);
    }

    fn emit_module_init_gate(&mut self, slow_blk: cranelift_codegen::ir::Block) {
        let flags = MemFlagsData::trusted();
        let reg = self
            .builder
            .ins()
            .load(self.ptr, flags, self.ctx_val, self.layout.vm_cctors_offset);
        let pending = self.builder.ins().load(
            types::I64,
            flags,
            reg,
            self.layout.cctor_module_pending_offset,
        );
        let failed = self.builder.ins().load(
            types::I64,
            flags,
            reg,
            self.layout.cctor_module_failed_offset,
        );
        let any = self.builder.ins().bor(pending, failed);
        let next = self.builder.create_block();
        self.builder.ins().brif(any, slow_blk, &[], next, &[]);
        self.builder.switch_to_block(next);
    }
}
