//! Array new/get/set/len translation.

use super::ctx::TxCtx;
use super::*;
use cranelift_codegen::ir::BlockArg;
use z42_rs::engine::ir::{IrAuxSite, IrInsn, IrType};
use z42_rs::engine::layout::PackedArrayMode;

impl<'a, 'b> TxCtx<'a, 'b> {
    fn spill_promoted_int(&mut self, reg: u32, val: cranelift_codegen::ir::Value) {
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
            IrInsn::ArrayNew { dst, size, site } => {
                let IrAuxSite::ArrayNew {
                    elem_tag,
                    type_param_kind,
                    type_param_index,
                    array_type_raw,
                    ..
                } = self.aux_sites[site as usize]
                else {
                    return Err("tr_array: invalid ArrayNew site".to_string());
                };
                self.spill_promoted_reg(size);
                let d = self.ri(dst);
                let s = self.ri(size);
                let t = self.builder.ins().iconst(types::I8, elem_tag as i64);
                let et = self.builder.ins().iconst(self.ptr, array_type_raw as i64);
                let tp = self
                    .builder
                    .ins()
                    .iconst(types::I32, type_param_index as i64);
                let tpk = self
                    .builder
                    .ins()
                    .iconst(types::I8, type_param_kind as i64);
                let owner = if type_param_kind == 2 && type_param_index >= 0 {
                    owner_type(self.func_name).unwrap_or("")
                } else {
                    ""
                };
                let owner_ptr = self.builder.ins().iconst(self.ptr, owner.as_ptr() as i64);
                let owner_len = self.builder.ins().iconst(types::I64, owner.len() as i64);
                let inst = self.builder.ins().call(
                    self.hr_array_new,
                    &[
                        self.frame_val,
                        self.ctx_val,
                        d,
                        s,
                        t,
                        et,
                        tp,
                        tpk,
                        owner_ptr,
                        owner_len,
                    ],
                );
                let ret = self.builder.inst_results(inst)[0];
                self.check(ret);
            }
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
                    let val_v = if self.promoted.get(val as usize).copied().unwrap_or(false) {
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
                            let v32 = self.builder.ins().ireduce(types::I32, val_v);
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
                                let v8 = self.builder.ins().ireduce(types::I8, val_v);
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
                    self.spill_promoted_val(val, val_v);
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
                    let vtag = load_tag(self.builder, val_addr);
                    let tag_ok = self.builder.ins().icmp_imm_u(IntCC::UnsignedLessThan, vtag, 32);
                    self.continue_if(tag_ok, helper_blk);
                    let vtag_w = self.builder.ins().uextend(types::I64, vtag);
                    let table = self
                        .builder
                        .ins()
                        .iconst(self.ptr, self.layout.value_tag_to_kind_ptr as i64);
                    let kaddr = self.builder.ins().iadd(table, vtag_w);
                    let kind = self.builder.ins().uload8(types::I64, flags, kaddr, 0);
                    let bad = self.builder.ins().icmp_imm_u(
                        IntCC::Equal,
                        kind,
                        self.layout.ref_word_slow_path_kind as i64,
                    );
                    self.continue_unless(bad, helper_blk);
                    let payload = load_payload_i64(self.builder, val_addr);
                    let tagged = self.builder.ins().bor(payload, kind);
                    let zero = self.builder.ins().iconst(types::I64, 0);
                    let word = self.builder.ins().select(kind, tagged, zero);

                    let marking_addr = self
                        .builder
                        .ins()
                        .iconst(self.ptr, self.layout.satb_marking_heaps_addr as i64);
                    let marking = self.builder.ins().load(self.ptr, flags, marking_addr, 0);
                    self.continue_unless(marking, helper_blk);

                    let store_blk = self.builder.create_block();
                    let gen_chk = self.builder.create_block();
                    self.builder.ins().brif(kind, gen_chk, &[], store_blk, &[]);

                    self.builder.switch_to_block(gen_chk);
                    let mode_addr = self.builder.ins().iconst(self.ptr, mode_ptr as i64);
                    let mode_v = self.builder.ins().uload8(types::I32, flags, mode_addr, 0);
                    let generational = self.builder.ins().icmp_imm_u(
                        IntCC::Equal,
                        mode_v,
                        self.layout.gc_mode_generational as i64,
                    );
                    let owner_chk = self.builder.create_block();
                    self.builder
                        .ins()
                        .brif(generational, owner_chk, &[], store_blk, &[]);

                    // Young array -> no barrier needed. Old array -> must not elide on
                    // REMEMBERED_BIT because large carded arrays require per-card dirtying;
                    // only skip barrier when stored value is also old and non-array.
                    self.builder.switch_to_block(owner_chk);
                    let promo_addr = self.builder.ins().iconst(self.ptr, promo_ptr as i64);
                    let promo_v = self.builder.ins().uload8(types::I32, flags, promo_addr, 0);
                    let tt = self.builder.ins().uload8(
                        types::I32,
                        flags,
                        header,
                        self.layout.obj_type_tag_offset,
                    );
                    let owner_age = self.age_of(tt);
                    let old_owner = self
                        .builder
                        .ins()
                        .icmp(IntCC::UnsignedGreaterThanOrEqual, owner_age, promo_v);
                    let value_chk = self.builder.create_block();
                    self.builder.set_cold_block(value_chk);
                    self.builder
                        .ins()
                        .brif(old_owner, value_chk, &[], store_blk, &[]);

                    self.builder.switch_to_block(value_chk);
                    let is_array = self.builder.ins().icmp_imm_u(
                        IntCC::Equal,
                        kind,
                        self.layout.ref_word_rk_array as i64,
                    );
                    self.continue_unless(is_array, helper_blk);
                    let vhdr = self
                        .builder
                        .ins()
                        .band_imm_s(payload, self.layout.obj_handle_addr_mask as i64);
                    let vtt = self.builder.ins().uload8(
                        types::I32,
                        flags,
                        vhdr,
                        self.layout.obj_type_tag_offset,
                    );
                    let vage = self.age_of(vtt);
                    let young_val = self
                        .builder
                        .ins()
                        .icmp(IntCC::UnsignedLessThan, vage, promo_v);
                    self.builder
                        .ins()
                        .brif(young_val, helper_blk, &[], store_blk, &[]);

                    self.builder.switch_to_block(store_blk);
                    let data_ptr = self
                        .builder
                        .ins()
                        .iadd_imm_s(header, self.layout.arr_data_offset);
                    let elem_off = self.builder.ins().ishl_imm_u(idx_v, 3);
                    let elem_addr = self.builder.ins().iadd(data_ptr, elem_off);
                    if cfg!(target_arch = "x86_64") {
                        self.builder.ins().store(flags, word, elem_addr, 0);
                    } else {
                        self.builder.ins().atomic_store(flags, word, elem_addr);
                    }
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
                let element = match mode.shift() {
                    0 => self.builder.ins().uload8(types::I64, flags, address, 0),
                    2 => {
                        let raw = self.builder.ins().load(types::I32, flags, address, 0);
                        self.builder.ins().sextend(types::I64, raw)
                    }
                    _ => self.builder.ins().load(types::I64, flags, address, 0),
                };
                if self.promoted.get(dst as usize).copied().unwrap_or(false) {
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
        let element = match mode.shift() {
            0 => self.builder.ins().uload8(types::I64, flags, address, 0),
            2 => {
                let raw = self.builder.ins().load(types::I32, flags, address, 0);
                self.builder.ins().sextend(types::I64, raw)
            }
            _ => self.builder.ins().load(types::I64, flags, address, 0),
        };
        if self.promoted.get(dst as usize).copied().unwrap_or(false) {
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
        self.builder.ins().jump(done, &[]);

        self.builder.switch_to_block(slow);
        self.spill_promoted_int(idx, index);
        self.array_get_helper(dst, arr, idx, erased_arg);
        self.reload_promoted_dst(dst);
        self.builder.ins().jump(done, &[]);
        self.builder.switch_to_block(done);
    }

    fn array_get_helper(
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

    /// Inline `ArrayGet` when `dst` is statically `IrType::Unknown` (generic erased `T[]`,
    /// e.g. `Dictionary<K, V>._keys[i]` / `_values[i]`). Handles packed `I32`, `Ref`, `I64`,
    /// `F64`, and `Chars` inline and falls back to `array_get_helper` (preserving `erased_arg`)
    /// for `Struct` / other modes / OOB. Supports `next_field_obj` forwarding so adjacent
    /// `arr[i].Method(...)` consumes `(tag, payload)` directly in registers.
    fn tr_array_get_unknown(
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

    fn tr_array_get_ref(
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
