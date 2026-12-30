//! Array new/get/set/len translation.

use super::ctx::TxCtx;
use super::*;
use z42_rs::engine::ir::{IrAuxSite, IrInsn, IrType};
use z42_rs::engine::layout::PackedArrayMode;

impl<'a, 'b> TxCtx<'a, 'b> {
    pub(super) fn spill_promoted_int(&mut self, reg: u32, val: cranelift_codegen::ir::Value) {
        if self.is_promoted(reg) && !self.is_readonly_param(reg) {
            let addr = reg_addr(self.builder, self.regs_base, reg);
            store_const_tag(self.builder, addr, TAG_I64, val);
        }
    }

    fn spill_promoted_val(&mut self, reg: u32, bits_i64: cranelift_codegen::ir::Value) {
        if self.is_promoted(reg) && !self.is_readonly_param(reg) {
            let addr = reg_addr(self.builder, self.regs_base, reg);
            let tag = if is_typed(self.reg_types, reg, IrType::F64) {
                TAG_F64
            } else {
                TAG_I64
            };
            store_const_tag(self.builder, addr, tag, bits_i64);
        }
    }

    pub(super) fn store_promoted_or_i64(&mut self, dst: u32, val: cranelift_codegen::ir::Value) {
        if self.is_promoted(dst) {
            write_promoted(self.builder, self.reg_types, dst, val);
        } else {
            let dest = reg_addr(self.builder, self.regs_base, dst);
            store_const_tag(self.builder, dest, TAG_I64, val);
        }
    }

    pub(super) fn tr_array(&mut self, instr: &IrInsn) -> Result<(), String> {
        match *instr {
            IrInsn::ArrayNew { dst, size, site } => self.tr_array_new(dst, size, site)?,
            IrInsn::ArrayNewLit { dst, site } => {
                let IrAuxSite::ArrayNewLit {
                    elems,
                    array_type_raw,
                    ..
                } = self.aux_sites[site as usize]
                else {
                    return Err("tr_array: invalid ArrayNewLit site".to_string());
                };
                self.spill_promoted_regs_slice(unsafe { elems.as_slice() });
                let d = self.ri(dst);
                let (ep, el) = self.reg_span_val(elems);
                let et = self.builder.ins().iconst(self.ptr, array_type_raw as i64);
                let inst = self.builder.ins().call(
                    self.hr_array_new_lit,
                    &[self.frame_val, self.ctx_val, d, ep, el, et],
                );
                let ret = self.builder.inst_results(inst)[0];
                self.check(ret);
            }
            IrInsn::ArrayGet {
                dst,
                arr,
                idx,
                erased,
            } => {
                let erased_arg = self.builder.ins().iconst(types::I8, i64::from(erased));
                if let (Some((tag, mode)), true) = (
                    arr_prim_elem(self.reg_types, dst),
                    idx_int_ok(self.reg_types, idx),
                ) {
                    self.tr_array_get_packed(dst, arr, idx, tag, mode, erased_arg);
                } else if cfg!(target_pointer_width = "64")
                    && is_typed(self.reg_types, dst, IrType::Unknown)
                    && idx_int_ok(self.reg_types, idx)
                    && self.lookup_hoisted_ref_array(arr).is_none()
                {
                    self.tr_array_get_unknown(dst, arr, idx, erased_arg);
                } else if arr_ref_elem(self.reg_types, dst) && idx_int_ok(self.reg_types, idx) {
                    self.tr_array_get_ref(dst, arr, idx, erased_arg);
                } else {
                    self.spill_promoted_reg(idx);
                    self.array_get_helper(dst, arr, idx, erased_arg);
                    self.reload_promoted_dst(dst);
                }
            }
            IrInsn::ArraySet { arr, idx, val } => {
                if let (Some((_, mode)), true) = (
                    arr_prim_elem(self.reg_types, val),
                    idx_int_ok(self.reg_types, idx),
                ) {
                    let idx_v = if self.promoted.get(idx as usize).copied().unwrap_or(false) {
                        read_promoted(self.builder, idx)
                    } else {
                        let idx_addr = reg_addr(self.builder, self.regs_base, idx);
                        load_payload_i64(self.builder, idx_addr)
                    };
                    let val_is_promoted_f64 = mode == PackedArrayMode::F64
                        && self.promoted.get(val as usize).copied().unwrap_or(false)
                        && is_typed(self.reg_types, val, IrType::F64);
                    let val_v = if val_is_promoted_f64 {
                        read_promoted(self.builder, val)
                    } else if self.promoted.get(val as usize).copied().unwrap_or(false) {
                        let raw = read_promoted(self.builder, val);
                        if is_typed(self.reg_types, val, IrType::F64) {
                            self.builder
                                .ins()
                                .bitcast(types::I64, MemFlagsData::new(), raw)
                        } else {
                            raw
                        }
                    } else {
                        let val_addr = reg_addr(self.builder, self.regs_base, val);
                        load_payload_i64(self.builder, val_addr)
                    };
                    if self.is_bce_checked(arr, idx) {
                        if let Some((data_ptr, _len, _width)) = self.lookup_hoisted_array(arr) {
                            let off = if mode.shift() == 0 {
                                idx_v
                            } else {
                                self.builder.ins().ishl_imm_u(idx_v, mode.shift() as i64)
                            };
                            let addr = self.builder.ins().iadd(data_ptr, off);
                            match mode.shift() {
                                0 => {
                                    let v8 = self.builder.ins().ireduce(types::I8, val_v);
                                    self.builder
                                        .ins()
                                        .store(MemFlagsData::trusted(), v8, addr, 0);
                                }
                                2 => {
                                    let v32 = self.builder.ins().ireduce(types::I32, val_v);
                                    self.builder
                                        .ins()
                                        .store(MemFlagsData::trusted(), v32, addr, 0);
                                }
                                _ => {
                                    self.builder
                                        .ins()
                                        .store(MemFlagsData::trusted(), val_v, addr, 0);
                                }
                            }
                            return Ok(());
                        }
                    }
                    let helper_blk = self.builder.create_block();
                    let done_blk = self.builder.create_block();
                    self.builder.set_cold_block(helper_blk);

                    if let Some((data_ptr, len, width)) = self.lookup_hoisted_array(arr) {
                        // `jit_packed` returns `len == 0` whenever `width == 0`, so a single
                        // unsigned bounds check guards both non-packed fallback and OOB.
                        let oob = self
                            .builder
                            .ins()
                            .icmp(IntCC::UnsignedGreaterThanOrEqual, idx_v, len);
                        let store_blk = self.builder.create_block();
                        self.builder
                            .ins()
                            .brif(oob, helper_blk, &[], store_blk, &[]);

                        self.builder.switch_to_block(store_blk);
                        if mode.shift() == 0 {
                            let is_w1 = self.builder.ins().icmp_imm_s(IntCC::Equal, width, 1);
                            let store1_blk = self.builder.create_block();
                            self.builder
                                .ins()
                                .brif(is_w1, store1_blk, &[], helper_blk, &[]);
                            self.builder.switch_to_block(store1_blk);
                            let addr1 = self.builder.ins().iadd(data_ptr, idx_v);
                            let v8 = self.builder.ins().ireduce(types::I8, val_v);
                            self.builder
                                .ins()
                                .store(MemFlagsData::trusted(), v8, addr1, 0);
                            self.builder.ins().jump(done_blk, &[]);
                        } else if mode == PackedArrayMode::F64 {
                            let is_w8 = self.builder.ins().icmp_imm_s(IntCC::Equal, width, 8);
                            let store8_blk = self.builder.create_block();
                            self.builder
                                .ins()
                                .brif(is_w8, store8_blk, &[], helper_blk, &[]);
                            self.builder.switch_to_block(store8_blk);
                            let off8 = self.builder.ins().ishl_imm_u(idx_v, 3);
                            let addr8 = self.builder.ins().iadd(data_ptr, off8);
                            self.builder
                                .ins()
                                .store(MemFlagsData::trusted(), val_v, addr8, 0);
                            self.builder.ins().jump(done_blk, &[]);
                        } else {
                            let is_w4 = self.builder.ins().icmp_imm_s(IntCC::Equal, width, 4);
                            let store4_blk = self.builder.create_block();
                            let not_w4_blk = self.builder.create_block();
                            let store8_blk = self.builder.create_block();
                            if mode.shift() == 2 {
                                self.builder.set_cold_block(not_w4_blk);
                                self.builder.set_cold_block(store8_blk);
                            } else {
                                self.builder.set_cold_block(store4_blk);
                            }
                            self.builder
                                .ins()
                                .brif(is_w4, store4_blk, &[], not_w4_blk, &[]);
                            self.builder.switch_to_block(store4_blk);
                            let off4 = self.builder.ins().ishl_imm_u(idx_v, 2);
                            let addr4 = self.builder.ins().iadd(data_ptr, off4);
                            let v32 = self.builder.ins().ireduce(types::I32, val_v);
                            self.builder
                                .ins()
                                .store(MemFlagsData::trusted(), v32, addr4, 0);
                            self.builder.ins().jump(done_blk, &[]);

                            self.builder.switch_to_block(not_w4_blk);
                            let is_w8 = self.builder.ins().icmp_imm_s(IntCC::Equal, width, 8);
                            if matches!(mode, PackedArrayMode::Bytes | PackedArrayMode::I32 | PackedArrayMode::I64) {
                                let store1_blk = self.builder.create_block();
                                self.builder.set_cold_block(store1_blk);
                                self.builder
                                    .ins()
                                    .brif(is_w8, store8_blk, &[], store1_blk, &[]);
                                self.builder.switch_to_block(store1_blk);
                                let is_w1 = self.builder.ins().icmp_imm_s(IntCC::Equal, width, 1);
                                let do_w1_blk = self.builder.create_block();
                                self.builder
                                    .ins()
                                    .brif(is_w1, do_w1_blk, &[], helper_blk, &[]);
                                self.builder.switch_to_block(do_w1_blk);
                                let addr1 = self.builder.ins().iadd(data_ptr, idx_v);
                                let v8 = self.builder.ins().ireduce(types::I8, val_v);
                                self.builder
                                    .ins()
                                    .store(MemFlagsData::trusted(), v8, addr1, 0);
                                self.builder.ins().jump(done_blk, &[]);
                            } else {
                                self.builder
                                    .ins()
                                    .brif(is_w8, store8_blk, &[], helper_blk, &[]);
                            }

                            self.builder.switch_to_block(store8_blk);
                            let off8 = self.builder.ins().ishl_imm_u(idx_v, 3);
                            let addr8 = self.builder.ins().iadd(data_ptr, off8);
                            self.builder
                                .ins()
                                .store(MemFlagsData::trusted(), val_v, addr8, 0);
                            self.builder.ins().jump(done_blk, &[]);
                        }
                    } else {
                        #[cfg(target_pointer_width = "64")]
                        {
                            let header = self.guard_array_header(arr, helper_blk);
                            let actual_mode = self.array_mode(header);
                            let matches = self.builder.ins().icmp_imm_u(
                                IntCC::Equal,
                                actual_mode,
                                self.layout.array_mode_value(mode) as i64,
                            );
                            if mode == PackedArrayMode::I32 {
                                let bytes_chk = self.builder.create_block();
                                self.builder.set_cold_block(bytes_chk);
                                let main_blk = self.builder.create_block();
                                self.builder
                                    .ins()
                                    .brif(matches, main_blk, &[], bytes_chk, &[]);
                                self.builder.switch_to_block(bytes_chk);
                                let is_bytes = self.builder.ins().icmp_imm_u(
                                    IntCC::Equal,
                                    actual_mode,
                                    self.layout.arr_mode_bytes as i64,
                                );
                                self.continue_if(is_bytes, helper_blk);
                                let bsize = self.array_payload_size(header);
                                let bin_bounds = self
                                    .builder
                                    .ins()
                                    .icmp(IntCC::UnsignedLessThan, idx_v, bsize);
                                self.continue_if(bin_bounds, helper_blk);
                                let bdata = self
                                    .builder
                                    .ins()
                                    .iadd_imm_s(header, self.layout.arr_data_offset);
                                let baddr = self.builder.ins().iadd(bdata, idx_v);
                                let v8 = self.builder.ins().ireduce(types::I8, val_v);
                                self.builder
                                    .ins()
                                    .store(MemFlagsData::trusted(), v8, baddr, 0);
                                self.builder.ins().jump(done_blk, &[]);
                                self.builder.switch_to_block(main_blk);
                            } else {
                                self.continue_if(matches, helper_blk);
                            }
                            let size = self.array_payload_size(header);
                            let len = if mode.shift() == 0 {
                                size
                            } else {
                                self.builder.ins().ushr_imm_u(size, mode.shift() as i64)
                            };
                            let data_ptr = self
                                .builder
                                .ins()
                                .iadd_imm_s(header, self.layout.arr_data_offset);
                            let in_bounds = self
                                .builder
                                .ins()
                                .icmp(IntCC::UnsignedLessThan, idx_v, len);
                            self.continue_if(in_bounds, helper_blk);
                            let elem_off = if mode.shift() == 0 {
                                idx_v
                            } else {
                                self.builder
                                    .ins()
                                    .ishl_imm_u(idx_v, mode.shift() as i64)
                            };
                            let elem_addr = self.builder.ins().iadd(data_ptr, elem_off);
                            match mode.shift() {
                                0 => {
                                    let v8 = self.builder.ins().ireduce(types::I8, val_v);
                                    self.builder
                                        .ins()
                                        .store(MemFlagsData::trusted(), v8, elem_addr, 0);
                                }
                                2 => {
                                    let v32 = self.builder.ins().ireduce(types::I32, val_v);
                                    self.builder
                                        .ins()
                                        .store(MemFlagsData::trusted(), v32, elem_addr, 0);
                                }
                                _ => {
                                    self.builder
                                        .ins()
                                        .store(MemFlagsData::trusted(), val_v, elem_addr, 0);
                                }
                            }
                            self.builder.ins().jump(done_blk, &[]);
                        }
                        #[cfg(not(target_pointer_width = "64"))]
                        {
                            let (data_ptr, len, width) = self.packed_array_data(arr);
                            let oob = self
                                .builder
                                .ins()
                                .icmp(IntCC::UnsignedGreaterThanOrEqual, idx_v, len);
                            let store_blk = self.builder.create_block();
                            self.builder
                                .ins()
                                .brif(oob, helper_blk, &[], store_blk, &[]);
                            self.builder.switch_to_block(store_blk);
                            let elem_off = self.builder.ins().imul(idx_v, width);
                            let elem_addr = self.builder.ins().iadd(data_ptr, elem_off);
                            let is_w4 = self.builder.ins().icmp_imm_s(IntCC::Equal, width, 4);
                            let store4_blk = self.builder.create_block();
                            let not_w4_blk = self.builder.create_block();
                            let store8_blk = self.builder.create_block();
                            self.builder
                                .ins()
                                .brif(is_w4, store4_blk, &[], not_w4_blk, &[]);
                            self.builder.switch_to_block(store4_blk);
                            let store_val = if val_is_promoted_f64 {
                                self.builder
                                    .ins()
                                    .bitcast(types::I64, MemFlagsData::new(), val_v)
                            } else {
                                val_v
                            };
                            let v32 = self.builder.ins().ireduce(types::I32, store_val);
                            self.builder
                                .ins()
                                .store(MemFlagsData::trusted(), v32, elem_addr, 0);
                            self.builder.ins().jump(done_blk, &[]);
                            self.builder.switch_to_block(not_w4_blk);
                            let is_w8 = self.builder.ins().icmp_imm_s(IntCC::Equal, width, 8);
                            if matches!(
                                mode,
                                PackedArrayMode::Bytes | PackedArrayMode::I32 | PackedArrayMode::I64
                            ) {
                                let store1_blk = self.builder.create_block();
                                self.builder
                                    .ins()
                                    .brif(is_w8, store8_blk, &[], store1_blk, &[]);
                                self.builder.switch_to_block(store1_blk);
                                let is_w1 = self.builder.ins().icmp_imm_s(IntCC::Equal, width, 1);
                                let do_w1_blk = self.builder.create_block();
                                self.builder
                                    .ins()
                                    .brif(is_w1, do_w1_blk, &[], helper_blk, &[]);
                                self.builder.switch_to_block(do_w1_blk);
                                let v8 = self.builder.ins().ireduce(types::I8, store_val);
                                self.builder
                                    .ins()
                                    .store(MemFlagsData::trusted(), v8, elem_addr, 0);
                                self.builder.ins().jump(done_blk, &[]);
                            } else {
                                self.builder
                                    .ins()
                                    .brif(is_w8, store8_blk, &[], helper_blk, &[]);
                            }
                            self.builder.switch_to_block(store8_blk);
                            self.builder
                                .ins()
                                .store(MemFlagsData::trusted(), val_v, elem_addr, 0);
                            self.builder.ins().jump(done_blk, &[]);
                        }
                    }

                    self.builder.switch_to_block(helper_blk);
                    self.spill_promoted_int(idx, idx_v);
                    let spill_v = if val_is_promoted_f64 {
                        self.builder
                            .ins()
                            .bitcast(types::I64, MemFlagsData::new(), val_v)
                    } else {
                        val_v
                    };
                    self.spill_promoted_val(val, spill_v);
                    let a = self.ri(arr);
                    let i = self.ri(idx);
                    let v = self.ri(val);
                    let hinst = self
                        .builder
                        .ins()
                        .call(self.hr_array_set, &[self.frame_val, self.ctx_val, a, i, v]);
                    let hret = self.builder.inst_results(hinst)[0];
                    self.check(hret);
                    self.builder.ins().jump(done_blk, &[]);
                    self.builder.switch_to_block(done_blk);
                } else if cfg!(target_pointer_width = "64")
                    && idx_int_ok(self.reg_types, idx)
                    && !self.promoted.get(val as usize).copied().unwrap_or(false)
                    && self.barrier.is_some()
                {
                    let (mode_ptr, promo_ptr) = self.barrier.unwrap();
                    let idx_v = if self.promoted.get(idx as usize).copied().unwrap_or(false) {
                        read_promoted(self.builder, idx)
                    } else {
                        let idx_addr = reg_addr(self.builder, self.regs_base, idx);
                        load_payload_i64(self.builder, idx_addr)
                    };
                    let helper_blk = self.builder.create_block();
                    let done_blk = self.builder.create_block();
                    self.builder.set_cold_block(helper_blk);

                    let header = self.guard_array_header(arr, helper_blk);
                    let actual_mode = self.array_mode(header);
                    let is_ref = self.builder.ins().icmp_imm_u(
                        IntCC::Equal,
                        actual_mode,
                        self.layout.arr_mode_ref as i64,
                    );
                    self.continue_if(is_ref, helper_blk);
                    let size = self.array_payload_size(header);
                    let len = self.builder.ins().ushr_imm_u(size, 3);
                    let in_bounds = self
                        .builder
                        .ins()
                        .icmp(IntCC::UnsignedLessThan, idx_v, len);
                    self.continue_if(in_bounds, helper_blk);

                    let val_addr = reg_addr(self.builder, self.regs_base, val);
                    let packed = self.emit_pack_ref_word_and_satb(val_addr, true, helper_blk);
                    // Large carded arrays require per-card dirtying on old->young writes,
                    // so do not elide the barrier on REMEMBERED_BIT (`allow_remembered_elision = false`).
                    self.emit_generational_ref_barrier(
                        header,
                        &packed,
                        mode_ptr,
                        promo_ptr,
                        false,
                        helper_blk,
                    );
                    let data_ptr = self
                        .builder
                        .ins()
                        .iadd_imm_s(header, self.layout.arr_data_offset);
                    let elem_off = self.builder.ins().ishl_imm_u(idx_v, 3);
                    let elem_addr = self.builder.ins().iadd(data_ptr, elem_off);
                    self.emit_ref_word_release_store(packed.word, elem_addr);
                    self.builder.ins().jump(done_blk, &[]);

                    self.builder.switch_to_block(helper_blk);
                    self.spill_promoted_int(idx, idx_v);
                    let a = self.ri(arr);
                    let i = self.ri(idx);
                    let v = self.ri(val);
                    let hinst = self
                        .builder
                        .ins()
                        .call(self.hr_array_set, &[self.frame_val, self.ctx_val, a, i, v]);
                    let hret = self.builder.inst_results(hinst)[0];
                    self.check(hret);
                    self.builder.ins().jump(done_blk, &[]);
                    self.builder.switch_to_block(done_blk);
                } else {
                    self.spill_promoted_regs_slice(&[idx, val]);
                    let a = self.ri(arr);
                    let i = self.ri(idx);
                    let v = self.ri(val);
                    let inst = self
                        .builder
                        .ins()
                        .call(self.hr_array_set, &[self.frame_val, self.ctx_val, a, i, v]);
                    let ret = self.builder.inst_results(inst)[0];
                    self.check(ret);
                }
            }
            IrInsn::ArrayLen { dst, arr } => {
                #[cfg(target_pointer_width = "64")]
                self.emit_array_length(dst, arr, |cx| cx.array_len_helper(dst, arr));
                #[cfg(not(target_pointer_width = "64"))]
                {
                    self.array_len_helper(dst, arr);
                    self.reload_promoted_dst(dst);
                }
            }
            _ => return Err("tr_array: unexpected opcode in category dispatch".to_string()),
        }
        Ok(())
    }

    fn tr_array_get_packed(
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
    fn packed_array_data(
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

    fn array_len_helper(&mut self, dst: u32, arr: u32) {
        let dst = self.ri(dst);
        let arr = self.ri(arr);
        let call = self
            .builder
            .ins()
            .call(self.hr_array_len, &[self.frame_val, self.ctx_val, dst, arr]);
        let status = self.builder.inst_results(call)[0];
        self.check(status);
    }
}

#[cfg(test)]
#[path = "array_tests.rs"]
mod array_tests;

