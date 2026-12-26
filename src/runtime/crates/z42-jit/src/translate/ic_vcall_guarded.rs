//! Native inline guarded-index-get `VCall` IC (e.g. `JsonValue.At(i)`).

use super::ctx::TxCtx;
use super::reg_access::TAG_OBJECT;
use super::*;
use core::ffi::c_void;
use z42_rs::engine::ir::{AbiOpaqueSpan, AbiStr, AbiU32Span};

impl<'a, 'b> TxCtx<'a, 'b> {
    /// Inline monomorphic `GuardedIndexGet` (with optional `tag_guard`) for 1-arg `VCall`
    /// methods returning `Ref` or `Str` (e.g. `JsonValue.At(i)`), falling through to
    /// `emit_vcall_direct_ic_with_tid` on miss.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn emit_vcall_guarded_index_get_ref_ic(
        &mut self,
        dst: u32,
        obj: u32,
        idx: u32,
        method: AbiStr,
        args: AbiU32Span,
        ic_ptr: *const c_void,
        linear_offset: u32,
    ) {
        let gic_box = Box::new(crate::compiler::JitAppendIc::new(
            crate::compiler::CALL_IC_INDEX_GET,
        ));
        let gic_ptr: *const crate::compiler::JitAppendIc = &*gic_box;
        self.ics.append_ics.push(gic_box);

        let flags = MemFlagsData::trusted();
        let slow_tag = self.builder.create_block();
        let direct_miss = self.builder.create_block();
        let done = self.builder.create_block();
        self.builder.set_cold_block(slow_tag);

        const _: () = assert!(TAG_I64 == 0);
        let idx_prom = self.is_promoted(idx);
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

        let ic_addr = self.builder.ins().iconst(self.ptr, gic_ptr as i64);
        let mono = self.builder.ins().atomic_load(types::I64, flags, ic_addr);
        let is_empty = self.builder.ins().icmp_imm_s(
            IntCC::Equal,
            mono,
            z42_rs::engine::append::MONO_EMPTY as i64,
        );
        self.continue_unless(is_empty, direct_miss);

        let idx_s64 = if idx_prom {
            read_promoted(self.builder, idx)
        } else {
            let idx_addr = reg_addr(self.builder, self.regs_base, idx);
            let idx_tag = load_tag(self.builder, idx_addr);
            let is_i64 = self
                .builder
                .ins()
                .icmp_imm_s(IntCC::Equal, idx_tag, TAG_I64 as i64);
            self.continue_if(is_i64, direct_miss);
            load_payload_i64(self.builder, idx_addr)
        };

        let cached_tid = self.builder.ins().ushr_imm_u(mono, 32);
        let tid_ok = self.builder.ins().icmp(IntCC::Equal, cached_tid, tid64);
        self.continue_if(tid_ok, direct_miss);

        let ready_ptr = self.builder.ins().load(
            self.ptr,
            flags,
            ic_addr,
            crate::compiler::JitAppendIc::READY_PTR_OFFSET,
        );
        let epoch_ptr = self.builder.ins().load(
            self.ptr,
            flags,
            ic_addr,
            crate::compiler::JitAppendIc::EPOCH_PTR_OFFSET,
        );
        let ready = self.builder.ins().atomic_load(types::I32, flags, ready_ptr);
        let epoch = self.builder.ins().atomic_load(types::I32, flags, epoch_ptr);
        let settled = self.builder.ins().icmp(IntCC::Equal, ready, epoch);
        self.continue_if(settled, direct_miss);

        let fields = self
            .builder
            .ins()
            .iadd_imm_s(hdr, self.layout.obj_fields_offset as i64);
        let tag_word = self.builder.ins().load(
            types::I64,
            flags,
            ic_addr,
            crate::compiler::JitAppendIc::TAG_GUARD_OFFSET,
        );
        let has_tag = self.builder.ins().icmp_imm_u(IntCC::NotEqual, tag_word, 0);
        let chk_tag = self.builder.create_block();
        let after_tag = self.builder.create_block();
        self.builder
            .ins()
            .brif(has_tag, chk_tag, &[], after_tag, &[]);
        self.builder.switch_to_block(chk_tag);
        let tag_shift = self.builder.ins().ushr_imm_u(tag_word, 32);
        let tag_off = self.builder.ins().band_imm_u(tag_shift, 0xFFFF);
        let tag_addr = self.builder.ins().iadd(fields, tag_off);
        let actual_tag = self.builder.ins().load(types::I32, flags, tag_addr, 0);
        let expected_tag = self.builder.ins().ireduce(types::I32, tag_word);
        let tag_ok = self
            .builder
            .ins()
            .icmp(IntCC::Equal, actual_tag, expected_tag);
        self.builder
            .ins()
            .brif(tag_ok, after_tag, &[], direct_miss, &[]);
        self.builder.switch_to_block(after_tag);

        let count_shift = self.builder.ins().ushr_imm_u(mono, 16);
        let count_off = self.builder.ins().band_imm_u(count_shift, 0xFFFF);
        let arr_off = self.builder.ins().band_imm_u(mono, 0xFFFF);
        let count_addr = self.builder.ins().iadd(fields, count_off);
        let count_s64 = self.builder.ins().sload32(flags, count_addr, 0);
        let count_nonneg = self
            .builder
            .ins()
            .icmp_imm_s(IntCC::SignedGreaterThanOrEqual, count_s64, 0);
        let in_range = self
            .builder
            .ins()
            .icmp(IntCC::UnsignedLessThan, idx_s64, count_s64);
        let bounds_ok = self.builder.ins().band(count_nonneg, in_range);
        self.continue_if(bounds_ok, direct_miss);

        let arr_field_addr = self.builder.ins().iadd(fields, arr_off);
        let arr_raw = self
            .builder
            .ins()
            .atomic_load(types::I64, flags, arr_field_addr);
        let arr_rk = self
            .builder
            .ins()
            .band_imm_u(arr_raw, self.layout.ref_word_kind_mask as i64);
        let is_arr = self.builder.ins().icmp_imm_u(
            IntCC::Equal,
            arr_rk,
            self.layout.ref_word_rk_array as i64,
        );
        self.continue_if(is_arr, direct_miss);

        let arr_handle = self
            .builder
            .ins()
            .band_imm_s(arr_raw, !(self.layout.ref_word_kind_mask as i64));
        let arr_hdr = self
            .builder
            .ins()
            .band_imm_s(arr_handle, self.layout.arr_handle_addr_mask as i64);
        let expected_gen = self
            .builder
            .ins()
            .ushr_imm_u(arr_handle, self.layout.arr_handle_gen_shift as i64);
        let actual_gen = self
            .builder
            .ins()
            .uload16(types::I64, flags, arr_hdr, self.layout.arr_gen_offset);
        let gen_ok = self.builder.ins().icmp(IntCC::Equal, actual_gen, expected_gen);
        self.continue_if(gen_ok, direct_miss);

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
        self.continue_if(is_ref_mode, direct_miss);

        let size = self
            .builder
            .ins()
            .uload32(flags, arr_hdr, self.layout.arr_size_offset);
        let data = self
            .builder
            .ins()
            .iadd_imm_s(arr_hdr, self.layout.arr_data_offset as i64);
        self.emit_index_get_ref(size, data, idx_s64, dst, done, direct_miss);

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
            core::ptr::null(),
            gic_ptr,
            done,
            false,
        );

        self.builder.switch_to_block(slow_tag);
        self.emit_vcall_helper(dst, obj, method, args, AbiOpaqueSpan::EMPTY, ic_ptr, linear_offset);
        self.builder.ins().jump(done, &[]);
        self.builder.switch_to_block(done);
    }
}
