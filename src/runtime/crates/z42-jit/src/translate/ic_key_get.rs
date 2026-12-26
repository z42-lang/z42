//! Native inline monomorphic `GuardedKeyGet` IC (`JsonValue.Get(string key)` and
//! similar small-object linear key-lookup methods).

use super::ctx::TxCtx;
use super::field_ic::FIELD_IC_SUPPORTED;
use super::reg_access::{TAG_OBJECT, TAG_STR};
use super::*;
use core::ffi::c_void;
use cranelift_codegen::ir::{Block, BlockArg, Value as CValue};
use z42_rs::engine::ir::{AbiOpaqueSpan, AbiStr, AbiU32Span};

impl<'a, 'b> TxCtx<'a, 'b> {
    /// Emit inline monomorphic guarded-key-get IC for 2-arg (`this`, `key: Str`) direct calls.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn emit_guarded_key_get_ic(
        &mut self,
        dst: u32,
        func: AbiStr,
        args: AbiU32Span,
        method_id: u32,
        token_ptr: *const c_void,
        linear_offset: u32,
    ) {
        let args_slice = unsafe { args.as_slice() };
        let emit_fallback = |this: &mut Self| {
            if this.can_emit_direct_call_ic(dst, args_slice, func) {
                this.emit_direct_call_ic(dst, func, args, method_id, token_ptr, linear_offset);
            } else {
                this.emit_call_helper(
                    dst,
                    func,
                    args,
                    AbiOpaqueSpan::EMPTY,
                    method_id,
                    token_ptr,
                    linear_offset,
                );
            }
        };
        let [recv, key_reg] = *args_slice else {
            return emit_fallback(self);
        };
        if !FIELD_IC_SUPPORTED
            || self.layout.str_handle_addr_mask == 0
            || self.layout.str_data_offset < 0
            || recv > self.max_reg
            || key_reg > self.max_reg
            || dst > self.max_reg
        {
            return emit_fallback(self);
        }

        let slow = self.builder.create_block();
        let done = self.builder.create_block();
        self.builder.set_cold_block(slow);

        let recv_addr = reg_addr(self.builder, self.regs_base, recv);
        let recv_tag = load_tag(self.builder, recv_addr);
        let is_obj = self
            .builder
            .ins()
            .icmp_imm_s(IntCC::Equal, recv_tag, TAG_OBJECT as i64);
        self.continue_if(is_obj, slow);

        let recv_bits = load_payload_i64(self.builder, recv_addr);
        let hdr = super::object_layout::mask_object_header(self.builder, &self.layout, recv_bits);
        let tid64 = super::object_layout::load_object_type_id_u64(self.builder, &self.layout, hdr);

        let ic_ptr = self.emit_guarded_key_probe_from_hdr(dst, key_reg, hdr, tid64, slow, done);

        self.builder.switch_to_block(slow);
        let prev_cold = self.in_cold_path;
        self.in_cold_path = true;
        if self.can_emit_direct_call_ic(dst, args_slice, func) {
            self.emit_direct_call_ic_with_append(
                dst,
                func,
                args,
                method_id,
                token_ptr,
                linear_offset,
                ic_ptr,
            );
        } else {
            self.emit_call_append_helper(
                dst,
                func,
                args,
                method_id,
                token_ptr,
                linear_offset,
                ic_ptr,
            );
        }
        self.in_cold_path = prev_cold;
        self.builder.ins().jump(done, &[]);

        self.builder.switch_to_block(done);
    }

    /// Emit inline monomorphic guarded-key-get IC for 1-arg (`obj.Get(key: Str)`) `VCall`s,
    /// falling back to `emit_vcall_direct_ic_with_tid` on miss.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn emit_guarded_key_vcall_ic(
        &mut self,
        dst: u32,
        obj: u32,
        arg0: u32,
        method: AbiStr,
        args: AbiU32Span,
        ic_ptr: *const c_void,
        linear_offset: u32,
    ) {
        let slow_tag = self.builder.create_block();
        let miss = self.builder.create_block();
        let done = self.builder.create_block();
        self.builder.set_cold_block(slow_tag);
        self.builder.set_cold_block(miss);

        let obj_addr = reg_addr(self.builder, self.regs_base, obj);
        let obj_tag = load_tag(self.builder, obj_addr);
        let is_obj = self
            .builder
            .ins()
            .icmp_imm_s(IntCC::Equal, obj_tag, TAG_OBJECT as i64);
        self.continue_if(is_obj, slow_tag);

        let bits = load_payload_i64(self.builder, obj_addr);
        let hdr = super::object_layout::mask_object_header(self.builder, &self.layout, bits);
        let tid64 = super::object_layout::load_object_type_id_u64(self.builder, &self.layout, hdr);
        let tid32 = self.builder.ins().ireduce(types::I32, tid64);

        let guarded_ic_ptr =
            self.emit_guarded_key_probe_from_hdr(dst, arg0, hdr, tid64, miss, done);

        self.builder.switch_to_block(miss);
        self.emit_vcall_direct_ic_with_tid(
            dst,
            obj,
            method,
            args,
            ic_ptr,
            linear_offset,
            tid32,
            core::ptr::null(),
            core::ptr::null(),
            guarded_ic_ptr,
            done,
            true,
        );

        self.builder.switch_to_block(slow_tag);
        let prev_cold = self.in_cold_path;
        self.in_cold_path = true;
        self.emit_vcall_helper(
            dst,
            obj,
            method,
            args,
            AbiOpaqueSpan::EMPTY,
            ic_ptr,
            linear_offset,
        );
        self.in_cold_path = prev_cold;
        self.builder.ins().jump(done, &[]);

        self.builder.switch_to_block(done);
    }

    /// Emit an inline `GuardedKeyGet` probe reusing an already-validated object header `hdr`
    /// and `tid64`. On hit, writes `dst` and jumps to `done`; on any miss, jumps to `miss`.
    pub(super) fn emit_guarded_key_probe_from_hdr(
        &mut self,
        dst: u32,
        key_reg: u32,
        hdr: CValue,
        tid64: CValue,
        miss: Block,
        done: Block,
    ) -> *const crate::compiler::JitAppendIc {
        let ic_box = Box::new(crate::compiler::JitAppendIc::new(
            crate::compiler::CALL_IC_GUARDED_KEY,
        ));
        let ic_ptr: *const crate::compiler::JitAppendIc = &*ic_box;
        self.ics.append_ics.push(ic_box);

        let flags = MemFlagsData::trusted();
        let ic_val = self.builder.ins().iconst(self.ptr, ic_ptr as i64);
        let mono = self.builder.ins().atomic_load(types::I64, flags, ic_val);
        let populated = self.builder.ins().icmp_imm_u(
            IntCC::NotEqual,
            mono,
            z42_rs::engine::append::MONO_EMPTY as i64,
        );
        self.continue_if(populated, miss);

        let exp_tid = self.builder.ins().ushr_imm_u(mono, 32);
        let tid_ok = self.builder.ins().icmp(IntCC::Equal, tid64, exp_tid);
        self.continue_if(tid_ok, miss);

        // Verify callee call-init barrier is settled.
        let rptr = self.builder.ins().load(
            self.ptr,
            flags,
            ic_val,
            crate::compiler::JitAppendIc::READY_PTR_OFFSET,
        );
        let eptr = self.builder.ins().load(
            self.ptr,
            flags,
            ic_val,
            crate::compiler::JitAppendIc::EPOCH_PTR_OFFSET,
        );
        let ready = self.builder.ins().atomic_load(types::I32, flags, rptr);
        let epoch = self.builder.ins().atomic_load(types::I32, flags, eptr);
        let settled = self.builder.ins().icmp(IntCC::Equal, ready, epoch);
        self.continue_if(settled, miss);

        let fields = self
            .builder
            .ins()
            .iadd_imm_s(hdr, self.layout.obj_fields_offset as i64);

        // Optional leading i32 tag guard (`this.tag == expected`).
        let tag_word = self.builder.ins().load(
            types::I64,
            flags,
            ic_val,
            crate::compiler::JitAppendIc::TAG_GUARD_OFFSET,
        );
        let has_tag = self.builder.ins().icmp_imm_u(IntCC::NotEqual, tag_word, 0);
        let check_tag = self.builder.create_block();
        let after_tag = self.builder.create_block();
        self.builder
            .ins()
            .brif(has_tag, check_tag, &[], after_tag, &[]);

        self.builder.switch_to_block(check_tag);
        let tag_off_shift = self.builder.ins().ushr_imm_u(tag_word, 32);
        let tag_off = self.builder.ins().band_imm_u(tag_off_shift, 0xFFFF);
        let tag_addr = self.builder.ins().iadd(fields, tag_off);
        let actual_tag = self.builder.ins().load(types::I32, flags, tag_addr, 0);
        let expected_tag = self.builder.ins().ireduce(types::I32, tag_word);
        let tag_ok = self.builder.ins().icmp(IntCC::Equal, actual_tag, expected_tag);
        self.builder.ins().brif(tag_ok, after_tag, &[], miss, &[]);
        self.builder.switch_to_block(after_tag);

        // Unpack count_off, keys_off, items_off, max_linear.
        let count_shift = self.builder.ins().ushr_imm_u(mono, 16);
        let count_off = self.builder.ins().band_imm_u(count_shift, 0xFFFF);
        let keys_off = self.builder.ins().band_imm_u(mono, 0xFFFF);
        let extra = self.builder.ins().load(
            types::I64,
            flags,
            ic_val,
            crate::compiler::JitAppendIc::EXTRA_OFFSET,
        );
        let items_off_shift = self.builder.ins().ushr_imm_u(extra, 32);
        let items_off = self.builder.ins().band_imm_u(items_off_shift, 0xFFFF);
        let max_linear = self.builder.ins().band_imm_u(extra, 0xFFFF_FFFF);

        let count_addr = self.builder.ins().iadd(fields, count_off);
        let count32 = self.builder.ins().load(types::I32, flags, count_addr, 0);
        let count_s64 = self.builder.ins().sextend(types::I64, count32);
        let count_pos = self.builder.ins().icmp_imm_s(IntCC::SignedGreaterThan, count_s64, 0);
        self.continue_if(count_pos, miss);
        // Bound inline scan to <= 16 entries (no safepoint needed) and <= max_linear when set.
        let count_small = self
            .builder
            .ins()
            .icmp_imm_u(IntCC::UnsignedLessThanOrEqual, count_s64, 16);
        self.continue_if(count_small, miss);
        let has_max = self.builder.ins().icmp_imm_u(IntCC::NotEqual, max_linear, 0);
        let chk_max = self.builder.create_block();
        let after_max = self.builder.create_block();
        self.builder.ins().brif(has_max, chk_max, &[], after_max, &[]);
        self.builder.switch_to_block(chk_max);
        let in_max = self
            .builder
            .ins()
            .icmp(IntCC::UnsignedLessThanOrEqual, count_s64, max_linear);
        self.builder.ins().brif(in_max, after_max, &[], miss, &[]);
        self.builder.switch_to_block(after_max);

        // Validate key argument is a string and hoist its header, byte length, and data ptr.
        let key_addr = reg_addr(self.builder, self.regs_base, key_reg);
        let key_tag = load_tag(self.builder, key_addr);
        let key_is_str = self
            .builder
            .ins()
            .icmp_imm_s(IntCC::Equal, key_tag, TAG_STR as i64);
        self.continue_if(key_is_str, miss);
        let key_payload = load_payload_i64(self.builder, key_addr);
        let str_mask = self.layout.str_handle_addr_mask as i64;
        let hb = self.builder.ins().band_imm_s(key_payload, str_mask);
        let lb = self
            .builder
            .ins()
            .uload32(flags, hb, self.layout.str_len_offset);
        let data_off = self.layout.str_data_offset as i64;
        let db = self.builder.ins().iadd_imm_s(hb, data_off);

        // Load and validate `keys` and `items` ref arrays.
        let (keys_size, keys_data) = self.emit_load_ref_array_field(fields, keys_off, count_s64, miss);
        let _ = keys_size;
        let (items_size, items_data) =
            self.emit_load_ref_array_field(fields, items_off, count_s64, miss);

        // Bounded linear scan: i = 0..count_s64.
        let loop_hdr = self.builder.create_block();
        self.builder.append_block_param(loop_hdr, types::I64);
        let loop_body = self.builder.create_block();
        let loop_step = self.builder.create_block();
        let found_blk = self.builder.create_block();
        self.builder.append_block_param(found_blk, types::I64);

        let zero = self.builder.ins().iconst(types::I64, 0);
        self.builder
            .ins()
            .jump(loop_hdr, &[BlockArg::Value(zero)]);

        self.builder.switch_to_block(loop_hdr);
        let idx = self.builder.block_params(loop_hdr)[0];
        let in_loop = self.builder.ins().icmp(IntCC::UnsignedLessThan, idx, count_s64);
        self.builder.ins().brif(in_loop, loop_body, &[], miss, &[]);

        self.builder.switch_to_block(loop_body);
        let koff = self.builder.ins().ishl_imm_u(idx, 3);
        let kaddr = self.builder.ins().iadd(keys_data, koff);
        let raw_k = self.builder.ins().atomic_load(types::I64, flags, kaddr);
        let rk = self
            .builder
            .ins()
            .band_imm_u(raw_k, self.layout.ref_word_kind_mask as i64);
        let table = self
            .builder
            .ins()
            .iconst(self.ptr, self.layout.kind_to_value_tag_ptr as i64);
        let tag_ptr = self.builder.ins().iadd(table, rk);
        let k_tag = self.builder.ins().load(types::I8, flags, tag_ptr, 0);
        let k_is_str = self
            .builder
            .ins()
            .icmp_imm_u(IntCC::Equal, k_tag, TAG_STR as i64);
        self.continue_if(k_is_str, miss);

        let k_payload = self
            .builder
            .ins()
            .band_imm_s(raw_k, !(self.layout.ref_word_kind_mask as i64));
        let same_handle = self.builder.ins().icmp(IntCC::Equal, k_payload, key_payload);
        let cmp_bytes = self.builder.create_block();
        self.builder
            .ins()
            .brif(same_handle, found_blk, &[BlockArg::Value(idx)], cmp_bytes, &[]);

        self.builder.switch_to_block(cmp_bytes);
        let ha = self.builder.ins().band_imm_s(k_payload, str_mask);
        let la = self
            .builder
            .ins()
            .uload32(flags, ha, self.layout.str_len_offset);
        let same_len = self.builder.ins().icmp(IntCC::Equal, la, lb);
        let same_len_blk = self.builder.create_block();
        self.builder
            .ins()
            .brif(same_len, same_len_blk, &[], loop_step, &[]);

        self.builder.switch_to_block(same_len_blk);
        let len_zero = self.builder.ins().icmp_imm_u(IntCC::Equal, lb, 0);
        let non_empty = self.builder.create_block();
        self.builder
            .ins()
            .brif(len_zero, found_blk, &[BlockArg::Value(idx)], non_empty, &[]);

        self.builder.switch_to_block(non_empty);
        let le8 = self
            .builder
            .ins()
            .icmp_imm_u(IntCC::UnsignedLessThanOrEqual, lb, 8);
        let le8_blk = self.builder.create_block();
        self.builder.ins().brif(le8, le8_blk, &[], miss, &[]);

        self.builder.switch_to_block(le8_blk);
        let unaligned = MemFlagsData::new().with_notrap();
        let da = self.builder.ins().iadd_imm_s(ha, data_off);
        let ge4 = self
            .builder
            .ins()
            .icmp_imm_u(IntCC::UnsignedGreaterThanOrEqual, lb, 4);
        let b4_8 = self.builder.create_block();
        let b1_3 = self.builder.create_block();
        self.builder.ins().brif(ge4, b4_8, &[], b1_3, &[]);

        // 4..=8 bytes via two overlapping u32 loads.
        self.builder.switch_to_block(b4_8);
        let a0 = self.builder.ins().uload32(unaligned, da, 0);
        let b0 = self.builder.ins().uload32(unaligned, db, 0);
        let tail_off4 = self.builder.ins().iadd_imm_s(lb, -4);
        let da_t4 = self.builder.ins().iadd(da, tail_off4);
        let db_t4 = self.builder.ins().iadd(db, tail_off4);
        let a1 = self.builder.ins().uload32(unaligned, da_t4, 0);
        let b1 = self.builder.ins().uload32(unaligned, db_t4, 0);
        let x0 = self.builder.ins().bxor(a0, b0);
        let x1 = self.builder.ins().bxor(a1, b1);
        let diff4 = self.builder.ins().bor(x0, x1);
        let eq4 = self.builder.ins().icmp_imm_u(IntCC::Equal, diff4, 0);
        self.builder
            .ins()
            .brif(eq4, found_blk, &[BlockArg::Value(idx)], loop_step, &[]);

        // 1..=3 bytes via overlapping u16 loads (2..=3) or single u8 load (1).
        self.builder.switch_to_block(b1_3);
        let ge2 = self
            .builder
            .ins()
            .icmp_imm_u(IntCC::UnsignedGreaterThanOrEqual, lb, 2);
        let b2_3 = self.builder.create_block();
        let b1_only = self.builder.create_block();
        self.builder.ins().brif(ge2, b2_3, &[], b1_only, &[]);

        self.builder.switch_to_block(b2_3);
        let a0_2 = self.builder.ins().uload16(types::I64, unaligned, da, 0);
        let b0_2 = self.builder.ins().uload16(types::I64, unaligned, db, 0);
        let tail_off2 = self.builder.ins().iadd_imm_s(lb, -2);
        let da_t2 = self.builder.ins().iadd(da, tail_off2);
        let db_t2 = self.builder.ins().iadd(db, tail_off2);
        let a1_2 = self.builder.ins().uload16(types::I64, unaligned, da_t2, 0);
        let b1_2 = self.builder.ins().uload16(types::I64, unaligned, db_t2, 0);
        let x0_2 = self.builder.ins().bxor(a0_2, b0_2);
        let x1_2 = self.builder.ins().bxor(a1_2, b1_2);
        let diff2 = self.builder.ins().bor(x0_2, x1_2);
        let eq2 = self.builder.ins().icmp_imm_u(IntCC::Equal, diff2, 0);
        self.builder
            .ins()
            .brif(eq2, found_blk, &[BlockArg::Value(idx)], loop_step, &[]);

        self.builder.switch_to_block(b1_only);
        let c0 = self.builder.ins().uload8(types::I64, unaligned, da, 0);
        let c1 = self.builder.ins().uload8(types::I64, unaligned, db, 0);
        let eq1 = self.builder.ins().icmp(IntCC::Equal, c0, c1);
        self.builder
            .ins()
            .brif(eq1, found_blk, &[BlockArg::Value(idx)], loop_step, &[]);

        self.builder.switch_to_block(loop_step);
        let next_idx = self.builder.ins().iadd_imm_s(idx, 1);
        self.builder
            .ins()
            .jump(loop_hdr, &[BlockArg::Value(next_idx)]);

        self.builder.switch_to_block(found_blk);
        let found_idx = self.builder.block_params(found_blk)[0];
        self.emit_index_get_ref(items_size, items_data, found_idx, dst, done, miss);
        self.builder.ins().jump(done, &[]);

        ic_ptr
    }

    fn emit_load_ref_array_field(
        &mut self,
        fields: CValue,
        field_off: CValue,
        min_len: CValue,
        miss: Block,
    ) -> (CValue, CValue) {
        let flags = MemFlagsData::trusted();
        let field_addr = self.builder.ins().iadd(fields, field_off);
        let arr_raw = self.builder.ins().atomic_load(types::I64, flags, field_addr);
        let arr_rk = self
            .builder
            .ins()
            .band_imm_u(arr_raw, self.layout.ref_word_kind_mask as i64);
        let is_arr = self
            .builder
            .ins()
            .icmp_imm_u(IntCC::Equal, arr_rk, self.layout.ref_word_rk_array as i64);
        self.continue_if(is_arr, miss);

        let arr_hdr_mask =
            (self.layout.arr_handle_addr_mask & !self.layout.ref_word_kind_mask) as i64;
        let arr_hdr = self.builder.ins().band_imm_s(arr_raw, arr_hdr_mask);
        let exp_gen_raw = self
            .builder
            .ins()
            .ushr_imm_u(arr_raw, self.layout.arr_handle_gen_shift as i64);
        let exp_gen = if self.layout.arr_handle_gen_shift == 48 {
            exp_gen_raw
        } else {
            self.builder.ins().band_imm_u(exp_gen_raw, 0xFFFF)
        };
        let act_gen = self
            .builder
            .ins()
            .uload16(types::I64, flags, arr_hdr, self.layout.arr_gen_offset);
        let gen_ok = self.builder.ins().icmp(IntCC::Equal, act_gen, exp_gen);
        self.continue_if(gen_ok, miss);

        let kind_word = self
            .builder
            .ins()
            .load(types::I64, flags, arr_hdr, self.layout.arr_kind_offset);
        let mode = self
            .builder
            .ins()
            .band_imm_u(kind_word, self.layout.arr_mode_mask_bits as i64);
        let is_ref_mode = self
            .builder
            .ins()
            .icmp_imm_u(IntCC::Equal, mode, self.layout.arr_mode_ref as i64);
        self.continue_if(is_ref_mode, miss);

        let size = self
            .builder
            .ins()
            .uload32(flags, arr_hdr, self.layout.arr_size_offset);
        let cap = self.builder.ins().ushr_imm_u(size, 3);
        let has_cap = self
            .builder
            .ins()
            .icmp(IntCC::UnsignedLessThanOrEqual, min_len, cap);
        self.continue_if(has_cap, miss);

        let data = self
            .builder
            .ins()
            .iadd_imm_s(arr_hdr, self.layout.arr_data_offset as i64);
        (size, data)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn emit_vcall_direct_helper_raw(
        &mut self,
        dst: u32,
        obj: u32,
        method: z42_abi::types::AbiStr,
        args: z42_abi::types::AbiU32Span,
        ic_ptr: *const core::ffi::c_void,
        linear_offset: u32,
        leaf_pic_ptr: *const core::sync::atomic::AtomicU64,
        direct_ic_ptr: *const crate::compiler::JitVCallDirectIc,
        field_expr_pic_ptr: *const crate::compiler::JitVCallFieldExprPic,
        guarded_ic_ptr: *const crate::compiler::JitAppendIc,
    ) -> cranelift_codegen::ir::Value {
        self.spill_promoted_reg(obj);
        self.spill_promoted_regs_slice(unsafe { args.as_slice() });
        let d = self.ri(dst);
        let o = self.ri(obj);
        let (mp, ml) = self.span_val(method);
        let (ap, al) = self.reg_span_val(args);
        let ic_val = self.builder.ins().iconst(self.ptr, ic_ptr as i64);
        let off_val = self.builder.ins().iconst(types::I32, linear_offset as i64);
        let pic_val = self.builder.ins().iconst(self.ptr, leaf_pic_ptr as i64);
        let dic_val = self.builder.ins().iconst(self.ptr, direct_ic_ptr as i64);
        let epic_val = self
            .builder
            .ins()
            .iconst(self.ptr, field_expr_pic_ptr as i64);
        let gic_val = self.builder.ins().iconst(self.ptr, guarded_ic_ptr as i64);
        let inst = self.builder.ins().call(
            self.hr_vcall_direct,
            &[
                self.frame_val,
                self.ctx_val,
                d,
                o,
                mp,
                ml,
                ap,
                al,
                ic_val,
                off_val,
                pic_val,
                dic_val,
                epic_val,
                gic_val,
            ],
        );
        self.builder.inst_results(inst)[0]
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn emit_call_direct_helper_raw(
        &mut self,
        dst: u32,
        func: z42_abi::types::AbiStr,
        args: z42_abi::types::AbiU32Span,
        method_id: u32,
        token_ptr: *const core::ffi::c_void,
        linear_offset: u32,
        direct_ic_ptr: *const crate::compiler::JitDirectCallIc,
    ) -> cranelift_codegen::ir::Value {
        self.spill_promoted_regs_slice(unsafe { args.as_slice() });
        let d = self.ri(dst);
        let (np, nl) = self.span_val(func);
        let (ap, al) = self.reg_span_val(args);
        let mid_val = self.builder.ins().iconst(types::I32, method_id as i64);
        let ic_val = self.builder.ins().iconst(self.ptr, token_ptr as i64);
        let off_val = self.builder.ins().iconst(types::I32, linear_offset as i64);
        let dic_val = self.builder.ins().iconst(self.ptr, direct_ic_ptr as i64);
        let inst = self.builder.ins().call(
            self.hr_call_direct,
            &[
                self.frame_val,
                self.ctx_val,
                d,
                mid_val,
                np,
                nl,
                ap,
                al,
                ic_val,
                off_val,
                dic_val,
            ],
        );
        self.builder.inst_results(inst)[0]
    }
}
