//! Inline `ArrayGet` translation for packed primitive, reference/mixed, and unknown arrays.

use cranelift_codegen::ir::BlockArg;
use z42_rs::engine::ir::IrType;
use z42_rs::engine::layout::PackedArrayMode;

use super::ctx::TxCtx;
use super::*;

impl<'a, 'b> TxCtx<'a, 'b> {
    pub(super) fn tr_array_get_packed(
        &mut self,
        dst: u32,
        arr: u32,
        idx: u32,
        tag: u8,
        mode: PackedArrayMode,
        erased_arg: cranelift_codegen::ir::Value,
    ) {
        let index = if self.promoted.get(idx as usize).copied().unwrap_or(false) {
            read_promoted(self.builder, idx)
        } else {
            let idx_addr = reg_addr(self.builder, self.regs_base, idx);
            load_payload_i64(self.builder, idx_addr)
        };
        if self.is_bce_checked(arr, idx) {
            if let Some((data, _len, _width)) = self.lookup_hoisted_array(arr) {
                let offset = if mode.shift() == 0 {
                    index
                } else {
                    self.builder.ins().ishl_imm_u(index, mode.shift() as i64)
                };
                let address = self.builder.ins().iadd(data, offset);
                let flags = MemFlagsData::trusted();
                let dst_promoted = self.promoted.get(dst as usize).copied().unwrap_or(false);
                if dst_promoted && is_typed(self.reg_types, dst, IrType::F64) && mode.shift() == 3 {
                    let val = self.builder.ins().load(types::F64, flags, address, 0);
                    write_promoted(self.builder, self.reg_types, dst, val);
                } else {
                    let element = match mode.shift() {
                        0 => self.builder.ins().uload8(types::I64, flags, address, 0),
                        2 => {
                            let raw = self.builder.ins().load(types::I32, flags, address, 0);
                            self.builder.ins().sextend(types::I64, raw)
                        }
                        _ => self.builder.ins().load(types::I64, flags, address, 0),
                    };
                    if dst_promoted {
                        let val = if is_typed(self.reg_types, dst, IrType::F64) {
                            self.builder
                                .ins()
                                .bitcast(types::F64, MemFlagsData::new(), element)
                        } else {
                            element
                        };
                        write_promoted(self.builder, self.reg_types, dst, val);
                    } else {
                        let dest = reg_addr(self.builder, self.regs_base, dst);
                        store_const_tag(self.builder, dest, tag, element);
                    }
                }
                return;
            }
        }
        let slow = self.builder.create_block();
        let done = self.builder.create_block();
        let (data, len) = if let Some((data, len, _width)) = self.lookup_hoisted_array(arr) {
            // Preheader clamping ensures `len == 0` on non-packed or mismatched width, so the
            // unsigned bounds check below catches both without per-iteration width branches.
            (data, len)
        } else {
            #[cfg(target_pointer_width = "64")]
            {
                self.packed_read_data(arr, mode, slow)
            }
            #[cfg(not(target_pointer_width = "64"))]
            {
                let (data, len, _width) = self.packed_array_data(arr);
                (data, len)
            }
        };

        let in_bounds = self.builder.ins().icmp(IntCC::UnsignedLessThan, index, len);
        self.continue_if(in_bounds, slow);

        let offset = if mode.shift() == 0 {
            index
        } else {
            self.builder.ins().ishl_imm_u(index, mode.shift() as i64)
        };
        let address = self.builder.ins().iadd(data, offset);
        let flags = MemFlagsData::trusted();
        let dst_promoted = self.promoted.get(dst as usize).copied().unwrap_or(false);
        if dst_promoted && is_typed(self.reg_types, dst, IrType::F64) && mode.shift() == 3 {
            let val = self.builder.ins().load(types::F64, flags, address, 0);
            write_promoted(self.builder, self.reg_types, dst, val);
        } else {
            let element = match mode.shift() {
                0 => self.builder.ins().uload8(types::I64, flags, address, 0),
                2 => {
                    let raw = self.builder.ins().load(types::I32, flags, address, 0);
                    self.builder.ins().sextend(types::I64, raw)
                }
                _ => self.builder.ins().load(types::I64, flags, address, 0),
            };
            if dst_promoted {
                let val = if is_typed(self.reg_types, dst, IrType::F64) {
                    self.builder
                        .ins()
                        .bitcast(types::F64, MemFlagsData::new(), element)
                } else {
                    element
                };
                write_promoted(self.builder, self.reg_types, dst, val);
            } else {
                let dest = reg_addr(self.builder, self.regs_base, dst);
                store_const_tag(self.builder, dest, tag, element);
            }
        }
        self.builder.ins().jump(done, &[]);

        self.builder.switch_to_block(slow);
        self.spill_promoted_int(idx, index);
        self.array_get_helper(dst, arr, idx, erased_arg);
        self.reload_promoted_dst(dst);
        self.builder.ins().jump(done, &[]);
        self.builder.switch_to_block(done);
    }

    pub(super) fn array_get_helper(
        &mut self,
        dst: u32,
        arr: u32,
        idx: u32,
        erased_arg: cranelift_codegen::ir::Value,
    ) {
        let dst = self.ri(dst);
        let arr = self.ri(arr);
        let idx = self.ri(idx);
        let call = self.builder.ins().call(
            self.hr_array_get,
            &[self.frame_val, self.ctx_val, dst, arr, idx, erased_arg],
        );
        let status = self.builder.inst_results(call)[0];
        self.check(status);
    }

    #[cfg(not(target_pointer_width = "64"))]
    pub(super) fn packed_array_data(
        &mut self,
        arr: u32,
    ) -> (
        cranelift_codegen::ir::Value,
        cranelift_codegen::ir::Value,
        cranelift_codegen::ir::Value,
    ) {
        use cranelift_codegen::ir::{StackSlotData, StackSlotKind};
        let mut slot = || {
            self.builder
                .create_sized_stack_slot(StackSlotData::new(StackSlotKind::ExplicitSlot, 8, 3))
        };
        let ptr_slot = slot();
        let len_slot = slot();
        let width_slot = slot();
        let ptr_out = self.builder.ins().stack_addr(self.ptr, ptr_slot, 0);
        let len_out = self.builder.ins().stack_addr(self.ptr, len_slot, 0);
        let width_out = self.builder.ins().stack_addr(self.ptr, width_slot, 0);
        let arr = self.ri(arr);
        self.builder.ins().call(
            self.hr_array_data,
            &[
                self.frame_val,
                self.ctx_val,
                arr,
                ptr_out,
                len_out,
                width_out,
            ],
        );
        (
            self.builder.ins().stack_load(self.ptr, self.ptr, ptr_slot, 0),
            self.builder.ins().stack_load(self.ptr, types::I64, len_slot, 0),
            self.builder.ins().stack_load(self.ptr, types::I64, width_slot, 0),
        )
    }

    pub(super) fn array_len_helper(&mut self, dst: u32, arr: u32) {
        let dst = self.ri(dst);
        let arr = self.ri(arr);
        let call = self
            .builder
            .ins()
            .call(self.hr_array_len, &[self.frame_val, self.ctx_val, dst, arr]);
        let status = self.builder.inst_results(call)[0];
        self.check(status);
    }

    /// Inline `ArrayGet` when `dst` is statically `IrType::Unknown` (generic erased `T[]`,
    /// e.g. `Dictionary<K, V>._keys[i]` / `_values[i]`). Handles packed `I32`, `Ref`, `I64`,
    /// `F64`, and `Chars` inline and falls back to `array_get_helper` (preserving `erased_arg`)
    /// for `Struct` / other modes / OOB. Supports `next_field_obj` forwarding so adjacent
    /// `arr[i].Method(...)` consumes `(tag, payload)` directly in registers.
    pub(super) fn tr_array_get_unknown(
        &mut self,
        dst: u32,
        arr: u32,
        idx: u32,
        erased_arg: cranelift_codegen::ir::Value,
    ) {
        let flags = MemFlagsData::trusted();
        let idx_v = if self.promoted.get(idx as usize).copied().unwrap_or(false) {
            read_promoted(self.builder, idx)
        } else {
            let idx_addr = reg_addr(self.builder, self.regs_base, idx);
            load_payload_i64(self.builder, idx_addr)
        };

        let helper_blk = self.builder.create_block();
        let done_blk = self.builder.create_block();
        self.builder.set_cold_block(helper_blk);
        let forward_ref = self.next_field_obj == Some(dst);
        if forward_ref {
            self.builder.append_block_param(done_blk, types::I8);
            self.builder.append_block_param(done_blk, types::I64);
        }

        let header = self.guard_array_header(arr, helper_blk);
        let mode = self.array_mode(header);
        let size = self.array_payload_size(header);
        let data_ptr = self
            .builder
            .ins()
            .iadd_imm_s(header, self.layout.arr_data_offset);

        let blk_i32 = self.builder.create_block();
        let chk_ref = self.builder.create_block();
        let blk_ref = self.builder.create_block();
        let chk_i64 = self.builder.create_block();
        let blk_i64 = self.builder.create_block();
        let chk_f64 = self.builder.create_block();
        let blk_f64 = self.builder.create_block();
        let chk_char = self.builder.create_block();
        let blk_char = self.builder.create_block();

        let is_i32 = self
            .builder
            .ins()
            .icmp_imm_u(IntCC::Equal, mode, self.layout.arr_mode_i32 as i64);
        self.builder.ins().brif(is_i32, blk_i32, &[], chk_ref, &[]);

        // I32 packed array
        self.builder.switch_to_block(blk_i32);
        let len32 = self.builder.ins().ushr_imm_u(size, 2);
        let ok32 = self.builder.ins().icmp(IntCC::UnsignedLessThan, idx_v, len32);
        self.continue_if(ok32, helper_blk);
        let off32 = self.builder.ins().ishl_imm_u(idx_v, 2);
        let addr32 = self.builder.ins().iadd(data_ptr, off32);
        let raw32 = self.builder.ins().load(types::I32, flags, addr32, 0);
        let val32 = self.builder.ins().sextend(types::I64, raw32);
        let dst_addr32 = reg_addr(self.builder, self.regs_base, dst);
        store_const_tag(self.builder, dst_addr32, TAG_I64, val32);
        if forward_ref {
            let tag_i64 = self.builder.ins().iconst(types::I8, TAG_I64 as i64);
            self.builder
                .ins()
                .jump(done_blk, &[BlockArg::Value(tag_i64), BlockArg::Value(val32)]);
        } else {
            self.builder.ins().jump(done_blk, &[]);
        }

        // Ref array
        self.builder.switch_to_block(chk_ref);
        let is_ref = self
            .builder
            .ins()
            .icmp_imm_u(IntCC::Equal, mode, self.layout.arr_mode_ref as i64);
        self.builder.ins().brif(is_ref, blk_ref, &[], chk_i64, &[]);

        self.builder.switch_to_block(blk_ref);
        let len_ref = self.builder.ins().ushr_imm_u(size, 3);
        let ok_ref = self
            .builder
            .ins()
            .icmp(IntCC::UnsignedLessThan, idx_v, len_ref);
        self.continue_if(ok_ref, helper_blk);
        let off_ref = self.builder.ins().ishl_imm_u(idx_v, 3);
        let addr_ref = self.builder.ins().iadd(data_ptr, off_ref);
        let raw_ref = self
            .builder
            .ins()
            .atomic_load(types::I64, flags, addr_ref);
        let kind = self
            .builder
            .ins()
            .band_imm_u(raw_ref, self.layout.ref_word_kind_mask as i64);
        let table = self
            .builder
            .ins()
            .iconst(self.ptr, self.layout.kind_to_value_tag_ptr as i64);
        let tag_addr = self.builder.ins().iadd(table, kind);
        let tag_i8 = self.builder.ins().load(types::I8, flags, tag_addr, 0);
        let is_slow = self.builder.ins().icmp_imm_u(
            IntCC::Equal,
            tag_i8,
            self.layout.ref_word_slow_path_tag as i64,
        );
        self.continue_unless(is_slow, helper_blk);
        let payload = self
            .builder
            .ins()
            .band_imm_s(raw_ref, !(self.layout.ref_word_kind_mask as i64));
        let dst_addr_ref = reg_addr(self.builder, self.regs_base, dst);
        store_tagged(self.builder, dst_addr_ref, tag_i8, payload);
        if forward_ref {
            self.builder
                .ins()
                .jump(done_blk, &[BlockArg::Value(tag_i8), BlockArg::Value(payload)]);
        } else {
            self.builder.ins().jump(done_blk, &[]);
        }

        // I64 packed array
        self.builder.switch_to_block(chk_i64);
        let is_i64 = self
            .builder
            .ins()
            .icmp_imm_u(IntCC::Equal, mode, self.layout.arr_mode_i64 as i64);
        self.builder.ins().brif(is_i64, blk_i64, &[], chk_f64, &[]);

        self.builder.switch_to_block(blk_i64);
        let len64 = self.builder.ins().ushr_imm_u(size, 3);
        let ok64 = self.builder.ins().icmp(IntCC::UnsignedLessThan, idx_v, len64);
        self.continue_if(ok64, helper_blk);
        let off64 = self.builder.ins().ishl_imm_u(idx_v, 3);
        let addr64 = self.builder.ins().iadd(data_ptr, off64);
        let val64 = self.builder.ins().load(types::I64, flags, addr64, 0);
        let dst_addr64 = reg_addr(self.builder, self.regs_base, dst);
        store_const_tag(self.builder, dst_addr64, TAG_I64, val64);
        if forward_ref {
            let tag_i64 = self.builder.ins().iconst(types::I8, TAG_I64 as i64);
            self.builder
                .ins()
                .jump(done_blk, &[BlockArg::Value(tag_i64), BlockArg::Value(val64)]);
        } else {
            self.builder.ins().jump(done_blk, &[]);
        }

        // F64 packed array
        self.builder.switch_to_block(chk_f64);
        let is_f64 = self
            .builder
            .ins()
            .icmp_imm_u(IntCC::Equal, mode, self.layout.arr_mode_f64 as i64);
        self.builder.ins().brif(is_f64, blk_f64, &[], chk_char, &[]);

        self.builder.switch_to_block(blk_f64);
        let lenf = self.builder.ins().ushr_imm_u(size, 3);
        let okf = self.builder.ins().icmp(IntCC::UnsignedLessThan, idx_v, lenf);
        self.continue_if(okf, helper_blk);
        let offf = self.builder.ins().ishl_imm_u(idx_v, 3);
        let addrf = self.builder.ins().iadd(data_ptr, offf);
        let valf = self.builder.ins().load(types::I64, flags, addrf, 0);
        let dst_addrf = reg_addr(self.builder, self.regs_base, dst);
        store_const_tag(self.builder, dst_addrf, TAG_F64, valf);
        if forward_ref {
            let tag_f64 = self.builder.ins().iconst(types::I8, TAG_F64 as i64);
            self.builder
                .ins()
                .jump(done_blk, &[BlockArg::Value(tag_f64), BlockArg::Value(valf)]);
        } else {
            self.builder.ins().jump(done_blk, &[]);
        }

        // Chars packed array
        self.builder.switch_to_block(chk_char);
        let is_char = self
            .builder
            .ins()
            .icmp_imm_u(IntCC::Equal, mode, self.layout.arr_mode_chars as i64);
        self.builder
            .ins()
            .brif(is_char, blk_char, &[], helper_blk, &[]);

        self.builder.switch_to_block(blk_char);
        let lenc = self.builder.ins().ushr_imm_u(size, 2);
        let okc = self.builder.ins().icmp(IntCC::UnsignedLessThan, idx_v, lenc);
        self.continue_if(okc, helper_blk);
        let offc = self.builder.ins().ishl_imm_u(idx_v, 2);
        let addrc = self.builder.ins().iadd(data_ptr, offc);
        let valc = self.builder.ins().uload32(flags, addrc, 0);
        let dst_addrc = reg_addr(self.builder, self.regs_base, dst);
        store_const_tag(self.builder, dst_addrc, TAG_CHAR, valc);
        if forward_ref {
            let tag_ch = self.builder.ins().iconst(types::I8, TAG_CHAR as i64);
            self.builder
                .ins()
                .jump(done_blk, &[BlockArg::Value(tag_ch), BlockArg::Value(valc)]);
        } else {
            self.builder.ins().jump(done_blk, &[]);
        }

        // Fallback (Struct / Mixed / Frozen / Bools / Bytes / OOB / stale handle)
        self.builder.switch_to_block(helper_blk);
        self.spill_promoted_int(idx, idx_v);
        self.array_get_helper(dst, arr, idx, erased_arg);
        if forward_ref {
            let h_addr = reg_addr(self.builder, self.regs_base, dst);
            let h_tag = load_tag(self.builder, h_addr);
            let h_pay = load_payload_i64(self.builder, h_addr);
            self.builder
                .ins()
                .jump(done_blk, &[BlockArg::Value(h_tag), BlockArg::Value(h_pay)]);
        } else {
            self.builder.ins().jump(done_blk, &[]);
        }

        self.builder.switch_to_block(done_blk);
        if forward_ref {
            let params = self.builder.block_params(done_blk);
            self.pending_tagged_reg = Some((dst, params[0], params[1]));
        }
    }

    pub(super) fn tr_array_get_ref(
        &mut self,
        dst: u32,
        arr: u32,
        idx: u32,
        erased_arg: cranelift_codegen::ir::Value,
    ) {
        let idx_v = if self.promoted.get(idx as usize).copied().unwrap_or(false) {
            read_promoted(self.builder, idx)
        } else {
            let idx_addr = reg_addr(self.builder, self.regs_base, idx);
            load_payload_i64(self.builder, idx_addr)
        };
        let hoisted_ref = self.lookup_hoisted_ref_array(arr);
        #[cfg(target_pointer_width = "64")]
        if hoisted_ref.is_none() {
            let helper_blk = self.builder.create_block();
            let done_blk = self.builder.create_block();
            self.builder.set_cold_block(helper_blk);

            let (data_ptr, len) = self.ref_read_data(arr, helper_blk);
            let in_bounds = self
                .builder
                .ins()
                .icmp(IntCC::UnsignedLessThan, idx_v, len);
            self.continue_if(in_bounds, helper_blk);
            let elem_off = self.builder.ins().ishl_imm_u(idx_v, 3);
            let elem_addr = self.builder.ins().iadd(data_ptr, elem_off);
            let raw = self
                .builder
                .ins()
                .atomic_load(types::I64, MemFlagsData::trusted(), elem_addr);
            let kind = self
                .builder
                .ins()
                .band_imm_u(raw, self.layout.ref_word_kind_mask as i64);
            let table = self
                .builder
                .ins()
                .iconst(self.ptr, self.layout.kind_to_value_tag_ptr as i64);
            let tag_addr = self.builder.ins().iadd(table, kind);
            let tag_i8 = self
                .builder
                .ins()
                .load(types::I8, MemFlagsData::trusted(), tag_addr, 0);
            let is_slow = self.builder.ins().icmp_imm_u(
                IntCC::Equal,
                tag_i8,
                self.layout.ref_word_slow_path_tag as i64,
            );
            self.continue_unless(is_slow, helper_blk);
            let payload = self
                .builder
                .ins()
                .band_imm_s(raw, !(self.layout.ref_word_kind_mask as i64));
            let dst_addr = reg_addr(self.builder, self.regs_base, dst);
            store_tagged(self.builder, dst_addr, tag_i8, payload);
            let forward_ref = self.next_field_obj == Some(dst);
            if forward_ref {
                self.builder.append_block_param(done_blk, types::I8);
                self.builder.append_block_param(done_blk, types::I64);
                self.builder.ins().jump(
                    done_blk,
                    &[BlockArg::Value(tag_i8), BlockArg::Value(payload)],
                );
            } else {
                self.builder.ins().jump(done_blk, &[]);
            }

            self.builder.switch_to_block(helper_blk);
            self.spill_promoted_int(idx, idx_v);
            self.array_get_helper(dst, arr, idx, erased_arg);
            if forward_ref {
                let h_addr = reg_addr(self.builder, self.regs_base, dst);
                let h_tag = load_tag(self.builder, h_addr);
                let h_pay = load_payload_i64(self.builder, h_addr);
                self.builder.ins().jump(
                    done_blk,
                    &[BlockArg::Value(h_tag), BlockArg::Value(h_pay)],
                );
            } else {
                self.builder.ins().jump(done_blk, &[]);
            }
            self.builder.switch_to_block(done_blk);
            if forward_ref {
                let params = self.builder.block_params(done_blk);
                self.pending_tagged_reg = Some((dst, params[0], params[1]));
            }
            return;
        }

        if self.is_bce_checked(arr, idx) {
            if let Some((data_ptr, _len, _info)) = hoisted_ref {
                let helper_blk = self.builder.create_block();
                let store_ref_blk = self.builder.create_block();
                let done_blk = self.builder.create_block();
                let forward_ref = self.next_field_obj == Some(dst);
                if forward_ref {
                    self.builder.append_block_param(done_blk, types::I8);
                    self.builder.append_block_param(done_blk, types::I64);
                }
                let ref_off = self.builder.ins().ishl_imm_u(idx_v, 3);
                let ref_addr = self.builder.ins().iadd(data_ptr, ref_off);
                let ref_raw = self
                    .builder
                    .ins()
                    .atomic_load(types::I64, MemFlagsData::trusted(), ref_addr);
                let ref_kind = self
                    .builder
                    .ins()
                    .band_imm_u(ref_raw, self.layout.ref_word_kind_mask as i64);
                let ref_table = self
                    .builder
                    .ins()
                    .iconst(self.ptr, self.layout.kind_to_value_tag_ptr as i64);
                let ref_tag_addr = self.builder.ins().iadd(ref_table, ref_kind);
                let ref_tag_i8 = self
                    .builder
                    .ins()
                    .load(types::I8, MemFlagsData::trusted(), ref_tag_addr, 0);
                let ref_boxed = self.builder.ins().icmp_imm_u(
                    IntCC::Equal,
                    ref_tag_i8,
                    self.layout.ref_word_slow_path_tag as i64,
                );
                self.builder
                    .ins()
                    .brif(ref_boxed, helper_blk, &[], store_ref_blk, &[]);

                self.builder.switch_to_block(store_ref_blk);
                let ref_payload = self
                    .builder
                    .ins()
                    .band_imm_s(ref_raw, !(self.layout.ref_word_kind_mask as i64));
                let ref_dst_addr = reg_addr(self.builder, self.regs_base, dst);
                store_tagged(self.builder, ref_dst_addr, ref_tag_i8, ref_payload);
                if forward_ref {
                    self.builder.ins().jump(
                        done_blk,
                        &[BlockArg::Value(ref_tag_i8), BlockArg::Value(ref_payload)],
                    );
                } else {
                    self.builder.ins().jump(done_blk, &[]);
                }

                self.builder.switch_to_block(helper_blk);
                self.spill_promoted_int(idx, idx_v);
                self.array_get_helper(dst, arr, idx, erased_arg);
                if forward_ref {
                    let h_addr = reg_addr(self.builder, self.regs_base, dst);
                    let h_tag = load_tag(self.builder, h_addr);
                    let h_pay = load_payload_i64(self.builder, h_addr);
                    self.builder.ins().jump(
                        done_blk,
                        &[BlockArg::Value(h_tag), BlockArg::Value(h_pay)],
                    );
                } else {
                    self.builder.ins().jump(done_blk, &[]);
                }

                self.builder.switch_to_block(done_blk);
                if forward_ref {
                    let params = self.builder.block_params(done_blk);
                    self.pending_tagged_reg = Some((dst, params[0], params[1]));
                }
                return;
            }
        }

        let (data_ptr, len, info) = match hoisted_ref {
            Some(h) => h,
            None => super::hoist::ref_array_data(
                self.builder,
                self.ptr,
                self.frame_val,
                self.ctx_val,
                self.hr_array_ref_data,
                arr,
            ),
        };
        let stride = self.builder.ins().band_imm_s(info, 0xFF);
        let [helper_blk, load_blk, ref_only_blk, store_ref_blk, mixed_blk, mixed_ref_blk, store_mixed_ref_blk, marker_blk, zero_blk, prim_blk, val_blk, done_blk] =
            std::array::from_fn(|_| self.builder.create_block());
        // Keep `helper_blk` un-marked (`self.check(status)` creates non-cold blocks that
        // fragment hot loop layout when `helper_blk` is marked cold), and mark the entire
        // `ArrayMode::Mixed` sub-graph cold consistently.
        self.builder.set_cold_block(mixed_blk);
        self.builder.set_cold_block(mixed_ref_blk);
        self.builder.set_cold_block(store_mixed_ref_blk);
        self.builder.set_cold_block(marker_blk);
        self.builder.set_cold_block(zero_blk);
        self.builder.set_cold_block(prim_blk);
        self.builder.set_cold_block(val_blk);
        let forward_ref = self.next_field_obj == Some(dst);
        if forward_ref {
            self.builder.append_block_param(done_blk, types::I8);
            self.builder.append_block_param(done_blk, types::I64);
        }
        let null_tag = self.builder.ins().iconst(types::I8, 5);
        // `jit_refs` returns `len == 0` whenever `stride == 0`, so `idx_v >=u len`
        // handles both non-fast arrays and out-of-bounds indices in one branch.
        let oob = self
            .builder
            .ins()
            .icmp(IntCC::UnsignedGreaterThanOrEqual, idx_v, len);
        self.builder.ins().brif(oob, helper_blk, &[], load_blk, &[]);

        self.builder.switch_to_block(load_blk);
        let is_ref_stride = self.builder.ins().icmp_imm_u(IntCC::Equal, stride, 8);
        self.builder
            .ins()
            .brif(is_ref_stride, ref_only_blk, &[], mixed_blk, &[]);

        // Fast path: ArrayMode::Ref (stride == 8). Straight-line with zero block params:
        // every slot is an 8-byte RefWord (`0` = Null -> KIND_TO_VALUE_TAG[0] == NULL).
        self.builder.switch_to_block(ref_only_blk);
        let ref_off = self.builder.ins().ishl_imm_u(idx_v, 3);
        let ref_addr = self.builder.ins().iadd(data_ptr, ref_off);
        let ref_raw = self
            .builder
            .ins()
            .atomic_load(types::I64, MemFlagsData::trusted(), ref_addr);
        let ref_kind = self
            .builder
            .ins()
            .band_imm_u(ref_raw, self.layout.ref_word_kind_mask as i64);
        let ref_table = self
            .builder
            .ins()
            .iconst(self.ptr, self.layout.kind_to_value_tag_ptr as i64);
        let ref_tag_addr = self.builder.ins().iadd(ref_table, ref_kind);
        let ref_tag_i8 = self
            .builder
            .ins()
            .load(types::I8, MemFlagsData::trusted(), ref_tag_addr, 0);
        let ref_boxed = self.builder.ins().icmp_imm_u(
            IntCC::Equal,
            ref_tag_i8,
            self.layout.ref_word_slow_path_tag as i64,
        );
        self.builder
            .ins()
            .brif(ref_boxed, helper_blk, &[], store_ref_blk, &[]);
        self.builder.switch_to_block(store_ref_blk);
        let ref_payload = self
            .builder
            .ins()
            .band_imm_s(ref_raw, !(self.layout.ref_word_kind_mask as i64));
        let ref_dst_addr = reg_addr(self.builder, self.regs_base, dst);
        store_tagged(self.builder, ref_dst_addr, ref_tag_i8, ref_payload);
        if forward_ref {
            self.builder.ins().jump(
                done_blk,
                &[BlockArg::Value(ref_tag_i8), BlockArg::Value(ref_payload)],
            );
        } else {
            self.builder.ins().jump(done_blk, &[]);
        }

        // Cold path: ArrayMode::Mixed (stride == 16).
        self.builder.switch_to_block(mixed_blk);
        let mixed_off = self.builder.ins().ishl_imm_u(idx_v, 4);
        let elem_addr = self.builder.ins().iadd(data_ptr, mixed_off);
        let raw = self
            .builder
            .ins()
            .atomic_load(types::I64, MemFlagsData::trusted(), elem_addr);
        let kind = self
            .builder
            .ins()
            .band_imm_u(raw, self.layout.ref_word_kind_mask as i64);
        let is_word = self.builder.ins().icmp_imm_u(IntCC::NotEqual, kind, 0);
        self.builder
            .ins()
            .brif(is_word, mixed_ref_blk, &[], marker_blk, &[]);

        self.builder.switch_to_block(mixed_ref_blk);
        let table = self
            .builder
            .ins()
            .iconst(self.ptr, self.layout.kind_to_value_tag_ptr as i64);
        let tag_addr = self.builder.ins().iadd(table, kind);
        let tag_i8 = self
            .builder
            .ins()
            .load(types::I8, MemFlagsData::trusted(), tag_addr, 0);
        let boxed = self.builder.ins().icmp_imm_u(
            IntCC::Equal,
            tag_i8,
            self.layout.ref_word_slow_path_tag as i64,
        );
        self.builder
            .ins()
            .brif(boxed, helper_blk, &[], store_mixed_ref_blk, &[]);
        self.builder.switch_to_block(store_mixed_ref_blk);
        let payload = self
            .builder
            .ins()
            .band_imm_s(raw, !(self.layout.ref_word_kind_mask as i64));
        let mixed_ref_dst_addr = reg_addr(self.builder, self.regs_base, dst);
        store_tagged(self.builder, mixed_ref_dst_addr, tag_i8, payload);
        if forward_ref {
            self.builder.ins().jump(
                done_blk,
                &[BlockArg::Value(tag_i8), BlockArg::Value(payload)],
            );
        } else {
            self.builder.ins().jump(done_blk, &[]);
        }

        self.builder.switch_to_block(marker_blk);
        let mixed_dst_addr = reg_addr(self.builder, self.regs_base, dst);
        let ptable = self
            .builder
            .ins()
            .iconst(self.ptr, self.layout.prim_kind_to_value_tag_ptr as i64);
        let is_zero = self.builder.ins().icmp_imm_u(IntCC::Equal, raw, 0);
        self.builder
            .ins()
            .brif(is_zero, zero_blk, &[], prim_blk, &[]);
        self.builder.switch_to_block(zero_blk);
        let zk = self.builder.ins().ushr_imm_s(info, 8);
        let zk = self.builder.ins().band_imm_u(zk, 0xF);
        let ztag_addr = self.builder.ins().iadd(ptable, zk);
        let ztag = self
            .builder
            .ins()
            .load(types::I8, MemFlagsData::trusted(), ztag_addr, 0);
        let zero_payload = self.builder.ins().iconst(types::I64, 0);
        store_tagged(self.builder, mixed_dst_addr, ztag, zero_payload);
        if forward_ref {
            self.builder.ins().jump(
                done_blk,
                &[BlockArg::Value(ztag), BlockArg::Value(zero_payload)],
            );
        } else {
            self.builder.ins().jump(done_blk, &[]);
        }
        self.builder.switch_to_block(prim_blk);
        let null_flag = self
            .builder
            .ins()
            .band_imm_u(raw, self.layout.tparam_null_flag as i64);
        let is_null = self.builder.ins().icmp_imm_u(IntCC::NotEqual, null_flag, 0);
        let null_blk = self.builder.create_block();
        self.builder.set_cold_block(null_blk);
        self.builder.ins().brif(is_null, null_blk, &[], val_blk, &[]);
        self.builder.switch_to_block(null_blk);
        let zp = self.builder.ins().iconst(types::I64, 0);
        store_tagged(self.builder, mixed_dst_addr, null_tag, zp);
        if forward_ref {
            self.builder.ins().jump(
                done_blk,
                &[BlockArg::Value(null_tag), BlockArg::Value(zp)],
            );
        } else {
            self.builder.ins().jump(done_blk, &[]);
        }
        self.builder.switch_to_block(val_blk);
        let k = self.builder.ins().ushr_imm_s(raw, 4);
        let k = self.builder.ins().band_imm_u(k, 0xF);
        let ptag_addr = self.builder.ins().iadd(ptable, k);
        let ptag = self
            .builder
            .ins()
            .load(types::I8, MemFlagsData::trusted(), ptag_addr, 0);
        let bits = self
            .builder
            .ins()
            .load(types::I64, MemFlagsData::trusted(), elem_addr, 8);
        store_tagged(self.builder, mixed_dst_addr, ptag, bits);
        if forward_ref {
            self.builder.ins().jump(
                done_blk,
                &[BlockArg::Value(ptag), BlockArg::Value(bits)],
            );
        } else {
            self.builder.ins().jump(done_blk, &[]);
        }

        self.builder.switch_to_block(helper_blk);
        self.spill_promoted_int(idx, idx_v);
        self.array_get_helper(dst, arr, idx, erased_arg);
        if forward_ref {
            let h_addr = reg_addr(self.builder, self.regs_base, dst);
            let h_tag = load_tag(self.builder, h_addr);
            let h_pay = load_payload_i64(self.builder, h_addr);
            self.builder.ins().jump(
                done_blk,
                &[BlockArg::Value(h_tag), BlockArg::Value(h_pay)],
            );
        } else {
            self.builder.ins().jump(done_blk, &[]);
        }
        self.builder.switch_to_block(done_blk);
        if forward_ref {
            let params = self.builder.block_params(done_blk);
            self.pending_tagged_reg = Some((dst, params[0], params[1]));
        }
    }
}
