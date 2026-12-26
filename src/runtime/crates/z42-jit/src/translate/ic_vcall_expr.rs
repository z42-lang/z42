//! Specialized 2-slot bimorphic inline PICs for 1-arg `VCall` expression methods.

use super::ctx::TxCtx;
use super::reg_access::TAG_OBJECT;
use super::*;
use core::ffi::c_void;
use z42_rs::engine::ir::{AbiOpaqueSpan, AbiStr, AbiU32Span};

pub(super) enum VCallExprKind {
    F64Leaf,
    ArgFieldConst,
    StrLenConst,
}

impl<'a, 'b> TxCtx<'a, 'b> {
    /// Emit a specialized 2-slot bimorphic inline PIC for 1-arg `F64`, `Str.Length`, or
    /// `arg.field <op> const` virtual methods, falling back to `emit_vcall_direct_ic_with_tid`
    /// on miss while reusing the same `JitVCallFieldExprPic` and `jit_vcall_direct` helper.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn emit_vcall_expr_specialized_pic(
        &mut self,
        dst: u32,
        obj: u32,
        arg0: u32,
        method: AbiStr,
        args: AbiU32Span,
        ic_ptr: *const c_void,
        linear_offset: u32,
        kind: VCallExprKind,
    ) {
        use z42_rs::engine::scalar::{
            FieldExprOp, FIELD_EXPR_ARG_FIELD_BIT, FIELD_EXPR_F64_BIT, FIELD_EXPR_KIND0_SHIFT,
            FIELD_EXPR_KIND_U32, FIELD_EXPR_OP_SHIFT, FIELD_EXPR_STR_LEN_BIT,
        };
        let pic_box = Box::new(crate::compiler::JitVCallFieldExprPic::new());
        let pic_ptr: *const crate::compiler::JitVCallFieldExprPic = &*pic_box;
        self.ics.vcall_field_expr_pics.push(pic_box);

        let flags = MemFlagsData::trusted();
        let slow_tag = self.builder.create_block();
        let direct_miss = self.builder.create_block();
        let done = self.builder.create_block();
        self.builder.set_cold_block(slow_tag);
        self.builder.set_cold_block(direct_miss);
        if self.in_cold_path {
            self.builder.set_cold_block(done);
        }

        // Verify receiver is `TAG_OBJECT` and load `(hdr, tid32)`.
        let forwarded = self.prev_tagged_reg.filter(|&(r, _, _)| r == obj);
        let (obj_tag, fwd_payload, obj_addr_opt) = if let Some((_, fwd_tag, fwd_pay)) = forwarded {
            (fwd_tag, Some(fwd_pay), None)
        } else {
            let obj_addr = reg_addr(self.builder, self.regs_base, obj);
            (load_tag(self.builder, obj_addr), None, Some(obj_addr))
        };
        let is_obj = self
            .builder
            .ins()
            .icmp_imm_s(IntCC::Equal, obj_tag, TAG_OBJECT as i64);
        self.continue_if(is_obj, slow_tag);
        let bits = match fwd_payload {
            Some(pay) => pay,
            None => load_payload_i64(
                self.builder,
                obj_addr_opt.expect("obj_addr loaded when not forwarded"),
            ),
        };
        let hdr = super::object_layout::mask_object_header(self.builder, &self.layout, bits);
        let tid32 =
            super::object_layout::load_object_type_id_i32(self.builder, &self.layout, hdr);

        // 2-slot bimorphic probe on `meta.tid == tid32`.
        let pic_addr = self.builder.ins().iconst(self.ptr, pic_ptr as i64);
        let hit_blk = self.builder.create_block();
        self.builder.append_block_param(hit_blk, self.ptr);
        self.builder.append_block_param(hit_blk, types::I64);
        let s1_blk = self.builder.create_block();

        let meta0 = self.builder.ins().atomic_load(types::I64, flags, pic_addr);
        let tid0 = self.builder.ins().ireduce(types::I32, meta0);
        let m0 = self.builder.ins().icmp(IntCC::Equal, tid32, tid0);
        self.builder.ins().brif(
            m0,
            hit_blk,
            &[
                cranelift_codegen::ir::BlockArg::Value(pic_addr),
                cranelift_codegen::ir::BlockArg::Value(meta0),
            ],
            s1_blk,
            &[],
        );

        self.builder.switch_to_block(s1_blk);
        let s1_addr = self.builder.ins().iadd_imm_s(
            pic_addr,
            crate::compiler::JitVCallFieldExprSlot::STRIDE as i64,
        );
        let meta1 = self.builder.ins().atomic_load(types::I64, flags, s1_addr);
        let tid1 = self.builder.ins().ireduce(types::I32, meta1);
        let m1 = self.builder.ins().icmp(IntCC::Equal, tid32, tid1);
        self.builder.ins().brif(
            m1,
            hit_blk,
            &[
                cranelift_codegen::ir::BlockArg::Value(s1_addr),
                cranelift_codegen::ir::BlockArg::Value(meta1),
            ],
            direct_miss,
            &[],
        );

        self.builder.switch_to_block(hit_blk);
        let slot_addr = self.builder.block_params(hit_blk)[0];
        let meta = self.builder.block_params(hit_blk)[1];
        let req_bit = match kind {
            VCallExprKind::F64Leaf => FIELD_EXPR_F64_BIT,
            VCallExprKind::ArgFieldConst => FIELD_EXPR_ARG_FIELD_BIT,
            VCallExprKind::StrLenConst => FIELD_EXPR_STR_LEN_BIT,
        };
        let has_mode = self.builder.ins().band_imm_u(meta, req_bit as i64);
        self.continue_if(has_mode, direct_miss);
        let payload = self.builder.ins().load(
            types::I64,
            flags,
            slot_addr,
            crate::compiler::JitVCallFieldExprSlot::OFFSETS_OFFSET,
        );
        let op_shift = self.builder.ins().ushr_imm_u(meta, FIELD_EXPR_OP_SHIFT as i64);
        let op = self.builder.ins().band_imm_u(op_shift, 0xF);

        match kind {
            VCallExprKind::F64Leaf => {
                let x = if self.is_promoted(arg0) {
                    read_promoted(self.builder, arg0)
                } else {
                    let arg_addr = reg_addr(self.builder, self.regs_base, arg0);
                    let arg_tag = load_tag(self.builder, arg_addr);
                    let is_f64 = self
                        .builder
                        .ins()
                        .icmp_imm_s(IntCC::Equal, arg_tag, TAG_F64 as i64);
                    self.continue_if(is_f64, direct_miss);
                    load_payload(self.builder, arg_addr, types::F64)
                };
                let imm = self
                    .builder
                    .ins()
                    .bitcast(types::F64, MemFlagsData::new(), payload);
                let res_blk = self.builder.create_block();
                self.builder.append_block_param(res_blk, types::F64);
                let b_add = self.builder.create_block();
                let b_not_add = self.builder.create_block();
                let b_sub = self.builder.create_block();
                let b_other = self.builder.create_block();
                let b_rsub = self.builder.create_block();
                let b_mul = self.builder.create_block();
                self.builder.set_cold_block(b_other);
                self.builder.set_cold_block(b_rsub);
                self.builder.set_cold_block(b_mul);

                let is_add = self
                    .builder
                    .ins()
                    .icmp_imm_u(IntCC::Equal, op, FieldExprOp::Add as i64);
                self.builder.ins().brif(is_add, b_add, &[], b_not_add, &[]);
                self.builder.switch_to_block(b_add);
                let r_add = self.builder.ins().fadd(x, imm);
                self.builder
                    .ins()
                    .jump(res_blk, &[cranelift_codegen::ir::BlockArg::Value(r_add)]);

                self.builder.switch_to_block(b_not_add);
                let is_sub = self
                    .builder
                    .ins()
                    .icmp_imm_u(IntCC::Equal, op, FieldExprOp::Sub as i64);
                self.builder.ins().brif(is_sub, b_sub, &[], b_other, &[]);
                self.builder.switch_to_block(b_sub);
                let r_sub = self.builder.ins().fsub(x, imm);
                self.builder
                    .ins()
                    .jump(res_blk, &[cranelift_codegen::ir::BlockArg::Value(r_sub)]);

                self.builder.switch_to_block(b_other);
                let is_rsub = self
                    .builder
                    .ins()
                    .icmp_imm_u(IntCC::Equal, op, FieldExprOp::ReverseSub as i64);
                self.builder.ins().brif(is_rsub, b_rsub, &[], b_mul, &[]);
                self.builder.switch_to_block(b_rsub);
                let r_rsub = self.builder.ins().fsub(imm, x);
                self.builder
                    .ins()
                    .jump(res_blk, &[cranelift_codegen::ir::BlockArg::Value(r_rsub)]);

                self.builder.switch_to_block(b_mul);
                let r_mul = self.builder.ins().fmul(x, imm);
                self.builder
                    .ins()
                    .jump(res_blk, &[cranelift_codegen::ir::BlockArg::Value(r_mul)]);

                self.builder.switch_to_block(res_blk);
                let fval = self.builder.block_params(res_blk)[0];
                if self.is_promoted(dst) {
                    write_promoted(self.builder, self.reg_types, dst, fval);
                } else {
                    let dst_addr = reg_addr(self.builder, self.regs_base, dst);
                    store_const_tag(self.builder, dst_addr, TAG_F64, fval);
                }
                self.builder.ins().jump(done, &[]);
            }
            VCallExprKind::ArgFieldConst => {
                let arg_addr = reg_addr(self.builder, self.regs_base, arg0);
                let (arg_hdr, arg_tid) =
                    self.guard_object_header_and_tid_i32(arg_addr, direct_miss);
                let want_tid = self.builder.ins().ireduce(types::I32, payload);
                let tid_ok = self.builder.ins().icmp(IntCC::Equal, arg_tid, want_tid);
                self.continue_if(tid_ok, direct_miss);

                let off_s = self.builder.ins().ushr_imm_u(payload, 32);
                let off = self.builder.ins().band_imm_u(off_s, 0xFFFF);
                let fields_base = self
                    .builder
                    .ins()
                    .iadd_imm_s(arg_hdr, self.layout.obj_fields_offset as i64);
                let faddr = self.builder.ins().iadd(fields_base, off);
                let imm = self.builder.ins().sshr_imm_s(payload, 48);

                let k_shift = self
                    .builder
                    .ins()
                    .ushr_imm_u(meta, FIELD_EXPR_KIND0_SHIFT as i64);
                let k0 = self.builder.ins().band_imm_u(k_shift, 0x3);
                let is_i32 = self.builder.ins().icmp_imm_u(IntCC::Equal, k0, 0);
                let b_i32 = self.builder.create_block();
                let b_other = self.builder.create_block();
                let b_u32 = self.builder.create_block();
                let b_i64 = self.builder.create_block();
                let b_val = self.builder.create_block();
                self.builder.set_cold_block(b_other);
                self.builder.set_cold_block(b_u32);
                self.builder.set_cold_block(b_i64);
                self.builder.append_block_param(b_val, types::I64);
                self.builder.ins().brif(is_i32, b_i32, &[], b_other, &[]);
                self.builder.switch_to_block(b_i32);
                let v32 = self.builder.ins().sload32(flags, faddr, 0);
                self.builder
                    .ins()
                    .jump(b_val, &[cranelift_codegen::ir::BlockArg::Value(v32)]);
                self.builder.switch_to_block(b_other);
                let is_u32 = self
                    .builder
                    .ins()
                    .icmp_imm_u(IntCC::Equal, k0, FIELD_EXPR_KIND_U32 as i64);
                self.builder.ins().brif(is_u32, b_u32, &[], b_i64, &[]);
                self.builder.switch_to_block(b_u32);
                let vu32 = self.builder.ins().uload32(flags, faddr, 0);
                self.builder
                    .ins()
                    .jump(b_val, &[cranelift_codegen::ir::BlockArg::Value(vu32)]);
                self.builder.switch_to_block(b_i64);
                let v64 = self.builder.ins().load(types::I64, flags, faddr, 0);
                self.builder
                    .ins()
                    .jump(b_val, &[cranelift_codegen::ir::BlockArg::Value(v64)]);
                self.builder.switch_to_block(b_val);
                let lhs = self.builder.block_params(b_val)[0];
                self.emit_vcall_expr_int_binop_finish(dst, op, lhs, imm, meta, done);
            }
            VCallExprKind::StrLenConst => {
                let arg_addr = reg_addr(self.builder, self.regs_base, arg0);
                let arg_tag = load_tag(self.builder, arg_addr);
                let is_str = self
                    .builder
                    .ins()
                    .icmp_imm_s(IntCC::Equal, arg_tag, TAG_STR as i64);
                self.continue_if(is_str, direct_miss);
                let arg_bits = load_payload_i64(self.builder, arg_addr);
                let str_hdr = self
                    .builder
                    .ins()
                    .band_imm_s(arg_bits, self.layout.str_handle_addr_mask as i64);
                let tflags = self
                    .builder
                    .ins()
                    .uload8(types::I32, flags, str_hdr, self.layout.str_flags_offset);
                let ascii = self
                    .builder
                    .ins()
                    .band_imm_s(tflags, self.layout.str_ascii_bit as i64);
                self.continue_if(ascii, direct_miss);
                let lhs = self
                    .builder
                    .ins()
                    .uload32(flags, str_hdr, self.layout.str_len_offset);
                self.emit_vcall_expr_int_binop_finish(dst, op, lhs, payload, meta, done);
            }
        }

        // Cold fallback to bimorphic direct JIT-to-JIT IC (warms `pic_ptr`).
        self.builder.switch_to_block(direct_miss);
        self.emit_vcall_direct_ic_with_tid(
            dst,
            obj,
            method,
            args,
            ic_ptr,
            linear_offset,
            tid32,
            core::ptr::null(),
            pic_ptr,
            core::ptr::null(),
            done,
            true,
        );

        self.builder.switch_to_block(slow_tag);
        self.emit_vcall_helper(dst, obj, method, args, AbiOpaqueSpan::EMPTY, ic_ptr, linear_offset);
        self.builder.ins().jump(done, &[]);
        self.builder.switch_to_block(done);
    }

    fn emit_vcall_expr_int_binop_finish(
        &mut self,
        dst: u32,
        op: cranelift_codegen::ir::Value,
        lhs: cranelift_codegen::ir::Value,
        rhs: cranelift_codegen::ir::Value,
        meta: cranelift_codegen::ir::Value,
        done: cranelift_codegen::ir::Block,
    ) {
        use z42_rs::engine::scalar::{FieldExprOp, FIELD_EXPR_I32_RESULT_BIT};
        let res_blk = self.builder.create_block();
        self.builder.append_block_param(res_blk, types::I64);
        let add_blk = self.builder.create_block();
        let not_add = self.builder.create_block();
        let sub_blk = self.builder.create_block();
        let other_op = self.builder.create_block();
        let b_rsub = self.builder.create_block();
        let b_chk_mul = self.builder.create_block();
        let b_mul = self.builder.create_block();
        let b_chk_and = self.builder.create_block();
        let b_and = self.builder.create_block();
        let b_chk_or = self.builder.create_block();
        let b_or = self.builder.create_block();
        let b_xor = self.builder.create_block();
        for b in [other_op, b_rsub, b_chk_mul, b_mul, b_chk_and, b_and, b_chk_or, b_or, b_xor] {
            self.builder.set_cold_block(b);
        }

        let is_add = self
            .builder
            .ins()
            .icmp_imm_u(IntCC::Equal, op, FieldExprOp::Add as i64);
        self.builder.ins().brif(is_add, add_blk, &[], not_add, &[]);
        self.builder.switch_to_block(add_blk);
        let r_add = self.builder.ins().iadd(lhs, rhs);
        self.builder
            .ins()
            .jump(res_blk, &[cranelift_codegen::ir::BlockArg::Value(r_add)]);

        self.builder.switch_to_block(not_add);
        let is_sub = self
            .builder
            .ins()
            .icmp_imm_u(IntCC::Equal, op, FieldExprOp::Sub as i64);
        self.builder.ins().brif(is_sub, sub_blk, &[], other_op, &[]);
        self.builder.switch_to_block(sub_blk);
        let r_sub = self.builder.ins().isub(lhs, rhs);
        self.builder
            .ins()
            .jump(res_blk, &[cranelift_codegen::ir::BlockArg::Value(r_sub)]);

        self.builder.switch_to_block(other_op);
        let is_rsub = self
            .builder
            .ins()
            .icmp_imm_u(IntCC::Equal, op, FieldExprOp::ReverseSub as i64);
        self.builder.ins().brif(is_rsub, b_rsub, &[], b_chk_mul, &[]);
        self.builder.switch_to_block(b_rsub);
        let r_rsub = self.builder.ins().isub(rhs, lhs);
        self.builder
            .ins()
            .jump(res_blk, &[cranelift_codegen::ir::BlockArg::Value(r_rsub)]);

        self.builder.switch_to_block(b_chk_mul);
        let is_mul = self
            .builder
            .ins()
            .icmp_imm_u(IntCC::Equal, op, FieldExprOp::Mul as i64);
        self.builder.ins().brif(is_mul, b_mul, &[], b_chk_and, &[]);
        self.builder.switch_to_block(b_mul);
        let r_mul = self.builder.ins().imul(lhs, rhs);
        self.builder
            .ins()
            .jump(res_blk, &[cranelift_codegen::ir::BlockArg::Value(r_mul)]);

        self.builder.switch_to_block(b_chk_and);
        let is_and = self
            .builder
            .ins()
            .icmp_imm_u(IntCC::Equal, op, FieldExprOp::BitAnd as i64);
        self.builder.ins().brif(is_and, b_and, &[], b_chk_or, &[]);
        self.builder.switch_to_block(b_and);
        let r_and = self.builder.ins().band(lhs, rhs);
        self.builder
            .ins()
            .jump(res_blk, &[cranelift_codegen::ir::BlockArg::Value(r_and)]);

        self.builder.switch_to_block(b_chk_or);
        let is_or = self
            .builder
            .ins()
            .icmp_imm_u(IntCC::Equal, op, FieldExprOp::BitOr as i64);
        self.builder.ins().brif(is_or, b_or, &[], b_xor, &[]);
        self.builder.switch_to_block(b_or);
        let r_or = self.builder.ins().bor(lhs, rhs);
        self.builder
            .ins()
            .jump(res_blk, &[cranelift_codegen::ir::BlockArg::Value(r_or)]);

        self.builder.switch_to_block(b_xor);
        let r_xor = self.builder.ins().bxor(lhs, rhs);
        self.builder
            .ins()
            .jump(res_blk, &[cranelift_codegen::ir::BlockArg::Value(r_xor)]);

        self.builder.switch_to_block(res_blk);
        let raw_res = self.builder.block_params(res_blk)[0];
        let is_i32_res = self
            .builder
            .ins()
            .band_imm_u(meta, FIELD_EXPR_I32_RESULT_BIT as i64);
        let res32 = self.builder.ins().ireduce(types::I32, raw_res);
        let res32_sext = self.builder.ins().sextend(types::I64, res32);
        let final_res = self.builder.ins().select(is_i32_res, res32_sext, raw_res);
        self.emit_store_i64_dst(dst, final_res);
        self.builder.ins().jump(done, &[]);
    }

    /// Emit the inline monomorphic/bimorphic field-expression probe for a `VCall` whose
    /// receiver is already verified to be `TAG_OBJECT` with header pointer `hdr` and runtime
    /// `TypeId` in `tid32`. Returns the allocated PIC pointer to pass on the slow path.
    ///
    /// On a slot hit, loads 1 (`UnaryFieldBinOp`) or 2 (`NullaryFieldBinOp`) integer fields
    /// directly from `hdr + obj_fields_offset + off`, executes the binary op, wraps to `i32`
    /// if required, stores to `dst`, and jumps to `done`. On miss, branches to `miss_blk`.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn emit_vcall_field_expr_pic_probe(
        &mut self,
        dst: u32,
        hdr: cranelift_codegen::ir::Value,
        tid32: cranelift_codegen::ir::Value,
        arg0_val: Option<cranelift_codegen::ir::Value>,
        miss_blk: cranelift_codegen::ir::Block,
        done: cranelift_codegen::ir::Block,
    ) -> *const crate::compiler::JitVCallFieldExprPic {
        use z42_rs::engine::scalar::{
            FIELD_EXPR_KIND0_SHIFT, FIELD_EXPR_KIND1_SHIFT, FIELD_EXPR_KIND_U32,
            FIELD_EXPR_OP_SHIFT,
        };
        let pic_box = Box::new(crate::compiler::JitVCallFieldExprPic::new());
        let pic_ptr: *const crate::compiler::JitVCallFieldExprPic = &*pic_box;
        self.ics.vcall_field_expr_pics.push(pic_box);

        let flags = MemFlagsData::trusted();
        let pic_addr = self.builder.ins().iconst(self.ptr, pic_ptr as i64);
        let hit_blk = self.builder.create_block();
        self.builder.append_block_param(hit_blk, self.ptr);
        self.builder.append_block_param(hit_blk, types::I64);

        let s1_blk = self.builder.create_block();
        self.builder.set_cold_block(s1_blk);
        let meta0 = self.builder.ins().atomic_load(types::I64, flags, pic_addr);
        let tid0 = self.builder.ins().ireduce(types::I32, meta0);
        let m0 = self.builder.ins().icmp(IntCC::Equal, tid32, tid0);
        self.builder.ins().brif(
            m0,
            hit_blk,
            &[
                cranelift_codegen::ir::BlockArg::Value(pic_addr),
                cranelift_codegen::ir::BlockArg::Value(meta0),
            ],
            s1_blk,
            &[],
        );

        self.builder.switch_to_block(s1_blk);
        let s1_addr = self.builder.ins().iadd_imm_s(
            pic_addr,
            crate::compiler::JitVCallFieldExprSlot::STRIDE as i64,
        );
        let meta1 = self.builder.ins().atomic_load(types::I64, flags, s1_addr);
        let tid1 = self.builder.ins().ireduce(types::I32, meta1);
        let m1 = self.builder.ins().icmp(IntCC::Equal, tid32, tid1);
        self.builder.ins().brif(
            m1,
            hit_blk,
            &[
                cranelift_codegen::ir::BlockArg::Value(s1_addr),
                cranelift_codegen::ir::BlockArg::Value(meta1),
            ],
            miss_blk,
            &[],
        );

        self.builder.switch_to_block(hit_blk);
        let slot_addr = self.builder.block_params(hit_blk)[0];
        let meta = self.builder.block_params(hit_blk)[1];
        let offsets = self.builder.ins().load(
            types::I64,
            flags,
            slot_addr,
            crate::compiler::JitVCallFieldExprSlot::OFFSETS_OFFSET,
        );
        let fields_base = self
            .builder
            .ins()
            .iadd_imm_s(hdr, self.layout.obj_fields_offset as i64);

        let load_field_slow = |cx: &mut Self,
                               addr: cranelift_codegen::ir::Value,
                               kind: cranelift_codegen::ir::Value| {
            let b_i32 = cx.builder.create_block();
            let b_other = cx.builder.create_block();
            let b_u32 = cx.builder.create_block();
            let b_i64 = cx.builder.create_block();
            let merge = cx.builder.create_block();
            for b in [b_i32, b_other, b_u32, b_i64, merge] {
                cx.builder.set_cold_block(b);
            }
            cx.builder.append_block_param(merge, types::I64);
            let is_i32 = cx.builder.ins().icmp_imm_u(IntCC::Equal, kind, 0);
            cx.builder.ins().brif(is_i32, b_i32, &[], b_other, &[]);
            cx.builder.switch_to_block(b_i32);
            let v32 = cx.builder.ins().sload32(flags, addr, 0);
            cx.builder
                .ins()
                .jump(merge, &[cranelift_codegen::ir::BlockArg::Value(v32)]);
            cx.builder.switch_to_block(b_other);
            let is_u32 = cx
                .builder
                .ins()
                .icmp_imm_u(IntCC::Equal, kind, FIELD_EXPR_KIND_U32 as i64);
            cx.builder.ins().brif(is_u32, b_u32, &[], b_i64, &[]);
            cx.builder.switch_to_block(b_u32);
            let vu32 = cx.builder.ins().uload32(flags, addr, 0);
            cx.builder
                .ins()
                .jump(merge, &[cranelift_codegen::ir::BlockArg::Value(vu32)]);
            cx.builder.switch_to_block(b_i64);
            let v64 = cx.builder.ins().load(types::I64, flags, addr, 0);
            cx.builder
                .ins()
                .jump(merge, &[cranelift_codegen::ir::BlockArg::Value(v64)]);
            cx.builder.switch_to_block(merge);
            cx.builder.block_params(merge)[0]
        };

        let off0 = self.builder.ins().band_imm_u(offsets, 0xFFFF);
        let addr0 = self.builder.ins().iadd(fields_base, off0);
        let kinds_mask = if arg0_val.is_some() { 0x3i64 } else { 0xFi64 };
        let kinds_shift = self
            .builder
            .ins()
            .ushr_imm_u(meta, FIELD_EXPR_KIND0_SHIFT as i64);
        let kinds = self.builder.ins().band_imm_u(kinds_shift, kinds_mask);
        let all_i32 = self.builder.ins().icmp_imm_u(IntCC::Equal, kinds, 0);

        let b_fast = self.builder.create_block();
        let b_slow = self.builder.create_block();
        let b_ops = self.builder.create_block();
        self.builder.set_cold_block(b_slow);
        self.builder.append_block_param(b_ops, types::I64);
        self.builder.append_block_param(b_ops, types::I64);
        self.builder.ins().brif(all_i32, b_fast, &[], b_slow, &[]);

        self.builder.switch_to_block(b_fast);
        let fv0 = self.builder.ins().sload32(flags, addr0, 0);
        let (fl, fr) = if let Some(x) = arg0_val {
            (x, fv0)
        } else {
            let off1_s = self.builder.ins().ushr_imm_u(offsets, 16);
            let off1 = self.builder.ins().band_imm_u(off1_s, 0xFFFF);
            let addr1 = self.builder.ins().iadd(fields_base, off1);
            let fv1 = self.builder.ins().sload32(flags, addr1, 0);
            (fv0, fv1)
        };
        self.builder.ins().jump(
            b_ops,
            &[
                cranelift_codegen::ir::BlockArg::Value(fl),
                cranelift_codegen::ir::BlockArg::Value(fr),
            ],
        );

        self.builder.switch_to_block(b_slow);
        let k0 = self.builder.ins().band_imm_u(kinds, 0x3);
        let sv0 = load_field_slow(self, addr0, k0);
        let (sl, sr) = if let Some(x) = arg0_val {
            (x, sv0)
        } else {
            let off1_s = self.builder.ins().ushr_imm_u(offsets, 16);
            let off1 = self.builder.ins().band_imm_u(off1_s, 0xFFFF);
            let addr1 = self.builder.ins().iadd(fields_base, off1);
            let k1_shift = self
                .builder
                .ins()
                .ushr_imm_u(meta, FIELD_EXPR_KIND1_SHIFT as i64);
            let k1 = self.builder.ins().band_imm_u(k1_shift, 0x3);
            let sv1 = load_field_slow(self, addr1, k1);
            (sv0, sv1)
        };
        self.builder.ins().jump(
            b_ops,
            &[
                cranelift_codegen::ir::BlockArg::Value(sl),
                cranelift_codegen::ir::BlockArg::Value(sr),
            ],
        );

        self.builder.switch_to_block(b_ops);
        let lhs = self.builder.block_params(b_ops)[0];
        let rhs = self.builder.block_params(b_ops)[1];

        let op_shift = self.builder.ins().ushr_imm_u(meta, FIELD_EXPR_OP_SHIFT as i64);
        let op = self.builder.ins().band_imm_u(op_shift, 0xF);
        self.emit_vcall_expr_int_binop_finish(dst, op, lhs, rhs, meta, done);

        pic_ptr
    }
}
