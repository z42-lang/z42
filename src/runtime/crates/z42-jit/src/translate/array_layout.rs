//! Guarded reads of heap array headers for native length and element access.

use super::*;
use super::reg_access::TAG_ARRAY;
use z42_rs::engine::layout::PackedArrayMode;

impl TxCtx<'_, '_> {
    pub(super) fn emit_array_length(
        &mut self, dst: u32, arr: u32, fallback: impl FnOnce(&mut Self),
    ) {
        let slow = self.builder.create_block();
        let done = self.builder.create_block();
        if let Some((_, len, width)) = self.lookup_hoisted_array(arr) {
            let fast_hoist = self.builder.create_block();
            let check_hdr = self.builder.create_block();
            let has_hoist = self.builder.ins().icmp_imm_s(IntCC::NotEqual, width, 0);
            self.builder
                .ins()
                .brif(has_hoist, fast_hoist, &[], check_hdr, &[]);
            self.builder.switch_to_block(fast_hoist);
            self.store_promoted_or_i64(dst, len);
            self.builder.ins().jump(done, &[]);
            self.builder.switch_to_block(check_hdr);
        }
        let header = self.guard_array_header(arr, slow);
        let mode = self.array_mode(header);
        let fixed_width = self.builder.ins().icmp_imm_u(
            IntCC::UnsignedLessThan, mode, self.layout.arr_struct_mode,
        );
        self.continue_if(fixed_width, slow);

        let shifts = self.builder.ins().iconst(types::I64, self.layout.arr_packed_shifts);
        let nibble = self.builder.ins().ishl_imm_u(mode, 2);
        let shift = self.builder.ins().ushr(shifts, nibble);
        let shift = self.builder.ins().band_imm_u(shift, 15);
        let size = self.array_payload_size(header);
        let length = self.builder.ins().ushr(size, shift);
        self.store_promoted_or_i64(dst, length);
        self.builder.ins().jump(done, &[]);

        self.builder.switch_to_block(slow);
        fallback(self);
        self.reload_promoted_dst(dst);
        self.builder.ins().jump(done, &[]);
        self.builder.switch_to_block(done);
    }

    /// Decode the shape for a per-access packed read or write. The array's actual
    /// storage mode must match `mode` before that mode can determine the slot width
    /// (and, for reads, value tag); `Frozen` and non-packed modes fail the check and
    /// fall back to `slow`.
    pub(super) fn packed_read_data(
        &mut self, arr: u32, mode: PackedArrayMode, slow: cranelift_codegen::ir::Block,
    ) -> (cranelift_codegen::ir::Value, cranelift_codegen::ir::Value) {
        let header = self.guard_array_header(arr, slow);
        let actual_mode = self.array_mode(header);
        let matches = self.builder.ins().icmp_imm_u(
            IntCC::Equal, actual_mode, self.layout.array_mode_value(mode) as i64,
        );
        self.continue_if(matches, slow);

        let size = self.array_payload_size(header);
        let len = self.builder.ins().ushr_imm_u(size, mode.shift() as i64);
        let data = self.builder.ins().iadd_imm_s(header, self.layout.arr_data_offset);
        (data, len)
    }

    /// Decode `(data_ptr, len)` for a per-access `ArrayMode::Ref` read.
    /// Non-`Ref` arrays (e.g. `Mixed` or `Struct`) branch to `slow`.
    pub(super) fn ref_read_data(
        &mut self,
        arr: u32,
        slow: cranelift_codegen::ir::Block,
    ) -> (cranelift_codegen::ir::Value, cranelift_codegen::ir::Value) {
        let header = self.guard_array_header(arr, slow);
        let actual_mode = self.array_mode(header);
        let matches = self.builder.ins().icmp_imm_u(
            IntCC::Equal,
            actual_mode,
            self.layout.arr_mode_ref as i64,
        );
        self.continue_if(matches, slow);

        let size = self.array_payload_size(header);
        let len = self.builder.ins().ushr_imm_u(size, 3);
        let data = self
            .builder
            .ins()
            .iadd_imm_s(header, self.layout.arr_data_offset);
        (data, len)
    }

    pub(super) fn guard_array_header(
        &mut self, arr: u32, slow: cranelift_codegen::ir::Block,
    ) -> cranelift_codegen::ir::Value {
        let flags = MemFlagsData::trusted();
        let receiver = reg_addr(self.builder, self.regs_base, arr);
        let tag = load_tag(self.builder, receiver);
        let is_array = self.builder.ins().icmp_imm_u(IntCC::Equal, tag, TAG_ARRAY as i64);
        self.continue_if(is_array, slow);

        // The frame keeps the receiver rooted, and there is no safepoint between the
        // guard and the array access. Keep ArrRef::borrow's stale-generation check.
        let handle = load_payload_i64(self.builder, receiver);
        let header = self.builder.ins().band_imm_s(handle, self.layout.arr_handle_addr_mask as i64);
        let expected_gen = self.builder.ins().ushr_imm_u(handle, self.layout.arr_handle_gen_shift as i64);
        let generation = self.builder.ins().uload16(types::I64, flags, header, self.layout.arr_gen_offset);
        let is_live = self.builder.ins().icmp(IntCC::Equal, generation, expected_gen);
        self.continue_if(is_live, slow);
        header
    }

    pub(super) fn array_mode(&mut self, header: cranelift_codegen::ir::Value) -> cranelift_codegen::ir::Value {
        let kind = self.builder.ins().load(types::I64, MemFlagsData::trusted(), header, self.layout.arr_kind_offset);
        self.builder.ins().band_imm_u(kind, self.layout.arr_mode_mask_bits)
    }

    pub(super) fn array_payload_size(&mut self, header: cranelift_codegen::ir::Value) -> cranelift_codegen::ir::Value {
        self.builder.ins().uload32(MemFlagsData::trusted(), header, self.layout.arr_size_offset)
    }
}
