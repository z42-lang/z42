//! Inline string `Length` / `CharAt` intrinsics.

use super::ctx::TxCtx;
use super::*;
use z42_abi::jit_ir::{JitIrType, JitOpaqueSpan, JitStrIntrinsic};

const STR_INTRINSICS_SUPPORTED: bool = cfg!(target_pointer_width = "64");

fn intrinsic_argc(k: JitStrIntrinsic) -> usize {
    match k {
        JitStrIntrinsic::Length => 1,
        JitStrIntrinsic::CharAt => 2,
        JitStrIntrinsic::None => 0,
    }
}

impl<'a, 'b> TxCtx<'a, 'b> {
    pub(super) fn str_intrinsic_of_call(
        &self,
        k: JitStrIntrinsic,
        mta: JitOpaqueSpan,
        args: &[u32],
    ) -> Option<JitStrIntrinsic> {
        if !STR_INTRINSICS_SUPPORTED || k == JitStrIntrinsic::None || mta.len != 0 {
            return None;
        }
        let ok = args.len() == intrinsic_argc(k)
            && (k == JitStrIntrinsic::Length || idx_int_ok(self.reg_types, args[1]));
        ok.then_some(k)
    }

    pub(super) fn str_intrinsic_of_vcall(
        &self,
        k: JitStrIntrinsic,
        obj: u32,
        mta: JitOpaqueSpan,
        args: &[u32],
    ) -> Option<JitStrIntrinsic> {
        if !STR_INTRINSICS_SUPPORTED
            || k == JitStrIntrinsic::None
            || mta.len != 0
            || !is_typed(self.reg_types, obj, JitIrType::Str)
        {
            return None;
        }
        let ok = args.len() + 1 == intrinsic_argc(k)
            && args.first().is_none_or(|&i| idx_int_ok(self.reg_types, i));
        ok.then_some(k)
    }

    pub(super) fn emit_str_intrinsic(
        &mut self,
        k: JitStrIntrinsic,
        dst: u32,
        operands: &[u32],
        gated: bool,
        slow: impl FnOnce(&mut Self),
    ) {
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
        let tflags = self
            .builder
            .ins()
            .uload8(types::I32, flags, hdr, self.layout.str_flags_offset);
        let ascii = self
            .builder
            .ins()
            .band_imm_s(tflags, self.layout.str_ascii_bit as i64);
        self.continue_if(ascii, slow_blk);

        let len = self
            .builder
            .ins()
            .uload32(flags, hdr, self.layout.str_len_offset);
        let dst_addr = reg_addr(self.builder, self.regs_base, dst);
        match k {
            JitStrIntrinsic::Length => store_const_tag(self.builder, dst_addr, TAG_I64, len),
            JitStrIntrinsic::CharAt => {
                let idx_addr = reg_addr(self.builder, self.regs_base, operands[1]);
                let idx = load_payload_i64(self.builder, idx_addr);
                let in_range = self.builder.ins().icmp(IntCC::UnsignedLessThan, idx, len);
                self.continue_if(in_range, slow_blk);
                let at = self.builder.ins().iadd(hdr, idx);
                let byte = self
                    .builder
                    .ins()
                    .uload8(types::I32, flags, at, self.layout.str_data_offset);
                store_const_tag(self.builder, dst_addr, TAG_CHAR, byte);
            }
            JitStrIntrinsic::None => {}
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
