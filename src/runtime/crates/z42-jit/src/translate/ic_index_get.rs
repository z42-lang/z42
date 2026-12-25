//! Native inline monomorphic `GuardedIndexGet` IC (`List<T>.get_Item` / array-backed index get).

use super::ctx::TxCtx;
use super::field_ic::FIELD_IC_SUPPORTED;
use super::reg_access::TAG_OBJECT;
use super::*;
use core::ffi::c_void;
use cranelift_codegen::ir::Block;
use z42_rs::engine::ir::{AbiOpaqueSpan, AbiStr, AbiU32Span, IrType};

impl<'a, 'b> TxCtx<'a, 'b> {
    /// Emit inline monomorphic guarded-index-get IC for 2-arg value-producing calls
    /// (e.g. `List<T>.get_Item`). Mirrors `z42_rs::engine::index_get::GuardedIndexGet::try_get_mono`
    /// in native Cranelift IR and falls back to `jit_call_append` on any miss.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn emit_guarded_index_get_ic(
        &mut self,
        dst: u32,
        func: AbiStr,
        args: AbiU32Span,
        method_id: u32,
        token_ptr: *const c_void,
        linear_offset: u32,
        fused_convert: Option<(u32, u8)>,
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
            if let Some((cv_dst, to_tag)) = fused_convert {
                let _ = this.tr_convert(&IrInsn::Convert {
                    dst: cv_dst,
                    src: dst,
                    to_tag,
                });
            }
        };
        let [recv, idx] = *args_slice else {
            return emit_fallback(self);
        };
        let recv_eligible = self
            .reg_types
            .get(recv as usize)
            .copied()
            .is_none_or(|t| matches!(t, IrType::Unknown | IrType::Ref));
        let idx_eligible = self
            .reg_types
            .get(idx as usize)
            .copied()
            .is_none_or(|t| t == IrType::Unknown || t.is_integer());
        let out_reg = fused_convert.map_or(dst, |(cv_dst, _)| cv_dst);
        if !FIELD_IC_SUPPORTED
            || recv > self.max_reg
            || idx > self.max_reg
            || dst > self.max_reg
            || out_reg > self.max_reg
            || !recv_eligible
            || !idx_eligible
        {
            return emit_fallback(self);
        }

        if let Some(h) = self
            .scoped_hoists
            .index_gets
            .get(&(self.block_idx, self.local_i))
            .copied()
        {
            let flags = MemFlagsData::trusted();
            let slow = self.builder.create_block();
            let done = self.builder.create_block();
            self.builder.set_cold_block(slow);

            let idx_s64 = if self.is_promoted(idx) {
                if self.promoted_tag(idx) != TAG_I64 {
                    self.builder.ins().jump(slow, &[]);
                    let dead = self.builder.create_block();
                    self.builder.switch_to_block(dead);
                    self.builder.ins().iconst(types::I64, 0)
                } else {
                    read_promoted(self.builder, idx)
                }
            } else {
                let idx_addr = reg_addr(self.builder, self.regs_base, idx);
                let idx_tag = load_tag(self.builder, idx_addr);
                let is_i64 = self
                    .builder
                    .ins()
                    .icmp_imm_s(IntCC::Equal, idx_tag, TAG_I64 as i64);
                self.continue_if(is_i64, slow);
                load_payload_i64(self.builder, idx_addr)
            };

            let eff_len = self.builder.use_var(h.eff_len_var);
            let in_bounds = self
                .builder
                .ins()
                .icmp(IntCC::UnsignedLessThan, idx_s64, eff_len);
            self.continue_if(in_bounds, slow);

            let ready = self.builder.ins().atomic_load(types::I32, flags, h.ready_ptr);
            let epoch = self.builder.ins().atomic_load(types::I32, flags, h.epoch_ptr);
            let settled = self.builder.ins().icmp(IntCC::Equal, ready, epoch);
            self.continue_if(settled, slow);

            let out_int_prom = self.is_promoted(out_reg) && self.promoted_tag(out_reg) == TAG_I64;
            if h.arr_mode == self.layout.arr_mode_i32 {
                let off = self.builder.ins().ishl_imm_u(idx_s64, 2);
                let addr = self.builder.ins().iadd(h.data, off);
                let raw = self.builder.ins().load(types::I32, flags, addr, 0);
                let val = self.builder.ins().sextend(types::I64, raw);
                if out_int_prom {
                    write_promoted(self.builder, self.reg_types, out_reg, val);
                } else {
                    let dst_addr = reg_addr(self.builder, self.regs_base, out_reg);
                    store_const_tag(self.builder, dst_addr, TAG_I64, val);
                }
            } else if h.arr_mode == self.layout.arr_mode_i64 {
                let off = self.builder.ins().ishl_imm_u(idx_s64, 3);
                let addr = self.builder.ins().iadd(h.data, off);
                let val = self.builder.ins().load(types::I64, flags, addr, 0);
                if out_int_prom {
                    write_promoted(self.builder, self.reg_types, out_reg, val);
                } else {
                    let dst_addr = reg_addr(self.builder, self.regs_base, out_reg);
                    store_const_tag(self.builder, dst_addr, TAG_I64, val);
                }
            } else if h.arr_mode == self.layout.arr_mode_f64 {
                let off = self.builder.ins().ishl_imm_u(idx_s64, 3);
                let addr = self.builder.ins().iadd(h.data, off);
                if self.is_promoted(out_reg) && is_typed(self.reg_types, out_reg, IrType::F64) {
                    let valf = self.builder.ins().load(types::F64, flags, addr, 0);
                    write_promoted(self.builder, self.reg_types, out_reg, valf);
                } else {
                    let valf = self.builder.ins().load(types::I64, flags, addr, 0);
                    let dst_addr = reg_addr(self.builder, self.regs_base, out_reg);
                    store_const_tag(self.builder, dst_addr, TAG_F64, valf);
                }
            } else {
                let off = self.builder.ins().ishl_imm_u(idx_s64, 2);
                let addr = self.builder.ins().iadd(h.data, off);
                let valc = self.builder.ins().uload32(flags, addr, 0);
                let dst_addr = reg_addr(self.builder, self.regs_base, out_reg);
                store_const_tag(self.builder, dst_addr, TAG_CHAR, valc);
            }
            self.builder.ins().jump(done, &[]);

            self.builder.switch_to_block(slow);
            let zero = self.builder.ins().iconst(types::I64, 0);
            self.builder.def_var(h.eff_len_var, zero);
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
                    h.ic_ptr,
                );
            } else {
                self.emit_call_append_helper(
                    dst,
                    func,
                    args,
                    method_id,
                    token_ptr,
                    linear_offset,
                    h.ic_ptr,
                );
            }
            if let Some((cv_dst, to_tag)) = fused_convert {
                let _ = self.tr_convert(&IrInsn::Convert {
                    dst: cv_dst,
                    src: dst,
                    to_tag,
                });
            }
            self.in_cold_path = prev_cold;
            self.builder.ins().jump(done, &[]);

            self.builder.switch_to_block(done);
            return;
        }

        let ic_box = Box::new(crate::compiler::JitAppendIc::new(
            crate::compiler::CALL_IC_INDEX_GET,
        ));
        let ic_ptr: *const crate::compiler::JitAppendIc = &*ic_box;
        self.ics.append_ics.push(ic_box);

        let flags = MemFlagsData::trusted();
        let can_direct = self.can_emit_direct_call_ic(dst, args_slice, func);
        let direct_try = can_direct.then(|| self.builder.create_block());
        let slow = self.builder.create_block();
        let done = self.builder.create_block();
        self.builder.set_cold_block(slow);

        // Acquire load of `mono`: paired with Release store in `call_compiled`.
        let ic_addr = self.builder.ins().iconst(self.ptr, ic_ptr as i64);
        let mono = self.builder.ins().atomic_load(types::I64, flags, ic_addr);
        let is_empty = self
            .builder
            .ins()
            .icmp_imm_s(IntCC::Equal, mono, z42_rs::engine::append::MONO_EMPTY as i64);
        self.continue_unless(is_empty, direct_try.unwrap_or(slow));

        // Guard receiver is an Object and (if unpromoted) index is an I64 in one branch.
        const _: () = assert!(TAG_I64 == 0);
        let idx_prom = self.is_promoted(idx);
        let recv_addr = reg_addr(self.builder, self.regs_base, recv);
        let recv_tag = load_tag(self.builder, recv_addr);
        let tags_ok = if idx_prom {
            self.builder
                .ins()
                .icmp_imm_s(IntCC::Equal, recv_tag, TAG_OBJECT as i64)
        } else {
            let idx_addr = reg_addr(self.builder, self.regs_base, idx);
            let idx_tag = load_tag(self.builder, idx_addr);
            let recv_diff = self.builder.ins().bxor_imm_s(recv_tag, TAG_OBJECT as i64);
            let tag_mismatch = self.builder.ins().bor(recv_diff, idx_tag);
            self.builder.ins().icmp_imm_s(IntCC::Equal, tag_mismatch, 0)
        };
        self.continue_if(tags_ok, slow);

        let recv_bits = load_payload_i64(self.builder, recv_addr);
        let hdr = super::object_layout::mask_object_header(self.builder, &self.layout, recv_bits);
        let tid = super::object_layout::load_object_type_id_u64(self.builder, &self.layout, hdr);
        let cached_tid = self.builder.ins().ushr_imm_u(mono, 32);
        let tid_ok = self.builder.ins().icmp(IntCC::Equal, cached_tid, tid);
        self.continue_if(tid_ok, slow);

        // Callee call-barrier guard: `*ready_ptr == *epoch_ptr`.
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
        self.continue_if(settled, slow);

        // Unpack `(count_off, arr_off)` from `mono` and check optional `tag_guard` + `0 <= idx < count`.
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
        self.builder.ins().brif(tag_ok, after_tag, &[], slow, &[]);
        self.builder.switch_to_block(after_tag);

        let count_shift = self.builder.ins().ushr_imm_u(mono, 16);
        let count_off = self.builder.ins().band_imm_u(count_shift, 0xFFFF);
        let arr_off = self.builder.ins().band_imm_u(mono, 0xFFFF);

        let count_addr = self.builder.ins().iadd(fields, count_off);
        let count32 = self.builder.ins().load(types::I32, flags, count_addr, 0);
        let count_s64 = self.builder.ins().sextend(types::I64, count32);
        let idx_s64 = if idx_prom {
            read_promoted(self.builder, idx)
        } else {
            let idx_addr = reg_addr(self.builder, self.regs_base, idx);
            load_payload_i64(self.builder, idx_addr)
        };
        let zero = self.builder.ins().iconst(types::I64, 0);
        let count_neg = self.builder.ins().icmp_imm_s(IntCC::SignedLessThan, count_s64, 0);
        let nonneg_count = self.builder.ins().select(count_neg, zero, count_s64);
        let idx_in_count = self
            .builder
            .ins()
            .icmp(IntCC::UnsignedLessThan, idx_s64, nonneg_count);
        self.continue_if(idx_in_count, slow);

        // Load backing array reference word and verify ref-kind == ref_word_rk_array.
        let arr_field_addr = self.builder.ins().iadd(fields, arr_off);
        let arr_raw = self
            .builder
            .ins()
            .atomic_load(types::I64, flags, arr_field_addr);
        let arr_rk = self
            .builder
            .ins()
            .band_imm_u(arr_raw, self.layout.ref_word_kind_mask as i64);
        let is_arr = self
            .builder
            .ins()
            .icmp_imm_u(IntCC::Equal, arr_rk, self.layout.ref_word_rk_array as i64);
        self.continue_if(is_arr, slow);

        // Unpack array header and validate handle generation.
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
        self.continue_if(gen_ok, slow);

        let kind_word = self
            .builder
            .ins()
            .load(types::I64, flags, arr_hdr, self.layout.arr_kind_offset);
        let mode = self
            .builder
            .ins()
            .band_imm_u(kind_word, self.layout.arr_mode_mask_bits as i64);
        let size = self
            .builder
            .ins()
            .uload32(flags, arr_hdr, self.layout.arr_size_offset);
        let data = self
            .builder
            .ins()
            .iadd_imm_s(arr_hdr, self.layout.arr_data_offset as i64);

        // Type-directed mode dispatch: when fused with a primitive `Convert`, use `to_tag`
        // directly; otherwise use `dst`'s static IR type, falling back to `slow` on mismatch.
        if let Some((_, to_tag)) = fused_convert {
            use z42_abi::types::type_tag;
            match to_tag {
                type_tag::I32 => {
                    let is_m32 = self
                        .builder
                        .ins()
                        .icmp_imm_u(IntCC::Equal, mode, self.layout.arr_mode_i32 as i64);
                    self.continue_if(is_m32, slow);
                    self.emit_index_get_i32(size, data, idx_s64, out_reg, done, slow);
                }
                type_tag::I64 => {
                    let blk_i64 = self.builder.create_block();
                    let chk_i32 = self.builder.create_block();
                    let blk_i32 = self.builder.create_block();
                    self.builder.set_cold_block(chk_i32);
                    self.builder.set_cold_block(blk_i32);
                    let is_m64 = self
                        .builder
                        .ins()
                        .icmp_imm_u(IntCC::Equal, mode, self.layout.arr_mode_i64 as i64);
                    self.builder.ins().brif(is_m64, blk_i64, &[], chk_i32, &[]);
                    self.builder.switch_to_block(blk_i64);
                    self.emit_index_get_i64(size, data, idx_s64, out_reg, done, slow);
                    self.builder.switch_to_block(chk_i32);
                    let is_m32 = self
                        .builder
                        .ins()
                        .icmp_imm_u(IntCC::Equal, mode, self.layout.arr_mode_i32 as i64);
                    self.builder.ins().brif(is_m32, blk_i32, &[], slow, &[]);
                    self.builder.switch_to_block(blk_i32);
                    self.emit_index_get_i32(size, data, idx_s64, out_reg, done, slow);
                }
                type_tag::F64 | type_tag::F32 => {
                    let is_mf64 = self
                        .builder
                        .ins()
                        .icmp_imm_u(IntCC::Equal, mode, self.layout.arr_mode_f64 as i64);
                    self.continue_if(is_mf64, slow);
                    self.emit_index_get_f64(size, data, idx_s64, out_reg, done, slow);
                }
                type_tag::CHAR => {
                    let is_mchar = self
                        .builder
                        .ins()
                        .icmp_imm_u(IntCC::Equal, mode, self.layout.arr_mode_chars as i64);
                    self.continue_if(is_mchar, slow);
                    self.emit_index_get_char(size, data, idx_s64, out_reg, done, slow);
                }
                _ => {
                    self.builder.ins().jump(slow, &[]);
                }
            }
        } else {
            let dst_ty = self.reg_types.get(dst as usize).copied();
            match dst_ty {
                Some(IrType::I32) => {
                    let blk_i32 = self.builder.create_block();
                    let chk_i64 = self.builder.create_block();
                    let blk_i64 = self.builder.create_block();
                    self.builder.set_cold_block(chk_i64);
                    self.builder.set_cold_block(blk_i64);
                    let is_m32 = self
                        .builder
                        .ins()
                        .icmp_imm_u(IntCC::Equal, mode, self.layout.arr_mode_i32 as i64);
                    self.builder.ins().brif(is_m32, blk_i32, &[], chk_i64, &[]);
                    self.builder.switch_to_block(blk_i32);
                    self.emit_index_get_i32(size, data, idx_s64, out_reg, done, slow);
                    self.builder.switch_to_block(chk_i64);
                    let is_m64 = self
                        .builder
                        .ins()
                        .icmp_imm_u(IntCC::Equal, mode, self.layout.arr_mode_i64 as i64);
                    self.builder.ins().brif(is_m64, blk_i64, &[], slow, &[]);
                    self.builder.switch_to_block(blk_i64);
                    self.emit_index_get_i64(size, data, idx_s64, out_reg, done, slow);
                }
                Some(t) if t.is_integer() => {
                    let blk_i64 = self.builder.create_block();
                    let chk_i32 = self.builder.create_block();
                    let blk_i32 = self.builder.create_block();
                    self.builder.set_cold_block(chk_i32);
                    self.builder.set_cold_block(blk_i32);
                    let is_m64 = self
                        .builder
                        .ins()
                        .icmp_imm_u(IntCC::Equal, mode, self.layout.arr_mode_i64 as i64);
                    self.builder.ins().brif(is_m64, blk_i64, &[], chk_i32, &[]);
                    self.builder.switch_to_block(blk_i64);
                    self.emit_index_get_i64(size, data, idx_s64, out_reg, done, slow);
                    self.builder.switch_to_block(chk_i32);
                    let is_m32 = self
                        .builder
                        .ins()
                        .icmp_imm_u(IntCC::Equal, mode, self.layout.arr_mode_i32 as i64);
                    self.builder.ins().brif(is_m32, blk_i32, &[], slow, &[]);
                    self.builder.switch_to_block(blk_i32);
                    self.emit_index_get_i32(size, data, idx_s64, out_reg, done, slow);
                }
                Some(IrType::F64) => {
                    let is_mf64 = self
                        .builder
                        .ins()
                        .icmp_imm_u(IntCC::Equal, mode, self.layout.arr_mode_f64 as i64);
                    self.continue_if(is_mf64, slow);
                    self.emit_index_get_f64(size, data, idx_s64, out_reg, done, slow);
                }
                Some(IrType::Char) => {
                    let is_mchar = self
                        .builder
                        .ins()
                        .icmp_imm_u(IntCC::Equal, mode, self.layout.arr_mode_chars as i64);
                    self.continue_if(is_mchar, slow);
                    self.emit_index_get_char(size, data, idx_s64, out_reg, done, slow);
                }
                Some(IrType::Ref | IrType::Str) => {
                    let is_mref = self
                        .builder
                        .ins()
                        .icmp_imm_u(IntCC::Equal, mode, self.layout.arr_mode_ref as i64);
                    self.continue_if(is_mref, slow);
                    self.emit_index_get_ref(size, data, idx_s64, out_reg, done, slow);
                }
                _ => {
                    // Dynamic mode dispatch: i32 -> i64 -> f64 -> chars -> ref -> slow.
                    let blk_i32 = self.builder.create_block();
                    let chk_i64 = self.builder.create_block();
                    let blk_i64 = self.builder.create_block();
                    let chk_f64 = self.builder.create_block();
                    let blk_f64 = self.builder.create_block();
                    let chk_char = self.builder.create_block();
                    let blk_char = self.builder.create_block();
                    let chk_ref = self.builder.create_block();
                    let blk_ref = self.builder.create_block();

                    let is_m32 = self
                        .builder
                        .ins()
                        .icmp_imm_u(IntCC::Equal, mode, self.layout.arr_mode_i32 as i64);
                    self.builder.ins().brif(is_m32, blk_i32, &[], chk_i64, &[]);
                    self.builder.switch_to_block(blk_i32);
                    self.emit_index_get_i32(size, data, idx_s64, out_reg, done, slow);

                    self.builder.switch_to_block(chk_i64);
                    let is_m64 = self
                        .builder
                        .ins()
                        .icmp_imm_u(IntCC::Equal, mode, self.layout.arr_mode_i64 as i64);
                    self.builder.ins().brif(is_m64, blk_i64, &[], chk_f64, &[]);
                    self.builder.switch_to_block(blk_i64);
                    self.emit_index_get_i64(size, data, idx_s64, out_reg, done, slow);

                    self.builder.switch_to_block(chk_f64);
                    let is_mf64 = self
                        .builder
                        .ins()
                        .icmp_imm_u(IntCC::Equal, mode, self.layout.arr_mode_f64 as i64);
                    self.builder.ins().brif(is_mf64, blk_f64, &[], chk_char, &[]);
                    self.builder.switch_to_block(blk_f64);
                    self.emit_index_get_f64(size, data, idx_s64, out_reg, done, slow);

                    self.builder.switch_to_block(chk_char);
                    let is_mchar = self
                        .builder
                        .ins()
                        .icmp_imm_u(IntCC::Equal, mode, self.layout.arr_mode_chars as i64);
                    self.builder.ins().brif(is_mchar, blk_char, &[], chk_ref, &[]);
                    self.builder.switch_to_block(blk_char);
                    self.emit_index_get_char(size, data, idx_s64, out_reg, done, slow);

                    self.builder.switch_to_block(chk_ref);
                    let is_mref = self
                        .builder
                        .ins()
                        .icmp_imm_u(IntCC::Equal, mode, self.layout.arr_mode_ref as i64);
                    self.builder.ins().brif(is_mref, blk_ref, &[], slow, &[]);
                    self.builder.switch_to_block(blk_ref);
                    self.emit_index_get_ref(size, data, idx_s64, out_reg, done, slow);
                }
            }
        }

        // Cold slow path: delegates to `jit_call_append` which publishes `ic_ptr` once warmed.
        self.builder.switch_to_block(slow);
        self.emit_call_append_helper(dst, func, args, method_id, token_ptr, linear_offset, ic_ptr);
        if let Some((cv_dst, to_tag)) = fused_convert {
            let _ = self.tr_convert(&IrInsn::Convert {
                dst: cv_dst,
                src: dst,
                to_tag,
            });
        }
        self.builder.ins().jump(done, &[]);

        if let Some(dt) = direct_try {
            self.builder.switch_to_block(dt);
            self.emit_direct_call_ic_with_append(
                dst,
                func,
                args,
                method_id,
                token_ptr,
                linear_offset,
                ic_ptr,
            );
            if let Some((cv_dst, to_tag)) = fused_convert {
                let _ = self.tr_convert(&IrInsn::Convert {
                    dst: cv_dst,
                    src: dst,
                    to_tag,
                });
            }
            self.builder.ins().jump(done, &[]);
        }

        self.builder.switch_to_block(done);
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_index_get_i32(
        &mut self,
        size: cranelift_codegen::ir::Value,
        data: cranelift_codegen::ir::Value,
        idx_s64: cranelift_codegen::ir::Value,
        out_reg: u32,
        done: Block,
        slow: Block,
    ) {
        let flags = MemFlagsData::trusted();
        let cap32 = self.builder.ins().ushr_imm_u(size, 2);
        let ok32 = self
            .builder
            .ins()
            .icmp(IntCC::UnsignedLessThan, idx_s64, cap32);
        self.continue_if(ok32, slow);
        let off32 = self.builder.ins().ishl_imm_u(idx_s64, 2);
        let addr32 = self.builder.ins().iadd(data, off32);
        let raw32 = self.builder.ins().load(types::I32, flags, addr32, 0);
        let val32 = self.builder.ins().sextend(types::I64, raw32);
        if self.promoted.get(out_reg as usize).copied().unwrap_or(false)
            && self
                .reg_types
                .get(out_reg as usize)
                .copied()
                .is_some_and(IrType::is_integer)
        {
            write_promoted(self.builder, self.reg_types, out_reg, val32);
        } else {
            let dst_addr = reg_addr(self.builder, self.regs_base, out_reg);
            store_const_tag(self.builder, dst_addr, TAG_I64, val32);
        }
        self.builder.ins().jump(done, &[]);
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_index_get_i64(
        &mut self,
        size: cranelift_codegen::ir::Value,
        data: cranelift_codegen::ir::Value,
        idx_s64: cranelift_codegen::ir::Value,
        out_reg: u32,
        done: Block,
        slow: Block,
    ) {
        let flags = MemFlagsData::trusted();
        let cap64 = self.builder.ins().ushr_imm_u(size, 3);
        let ok64 = self
            .builder
            .ins()
            .icmp(IntCC::UnsignedLessThan, idx_s64, cap64);
        self.continue_if(ok64, slow);
        let off64 = self.builder.ins().ishl_imm_u(idx_s64, 3);
        let addr64 = self.builder.ins().iadd(data, off64);
        let val64 = self.builder.ins().load(types::I64, flags, addr64, 0);
        if self.promoted.get(out_reg as usize).copied().unwrap_or(false)
            && self
                .reg_types
                .get(out_reg as usize)
                .copied()
                .is_some_and(IrType::is_integer)
        {
            write_promoted(self.builder, self.reg_types, out_reg, val64);
        } else {
            let dst_addr = reg_addr(self.builder, self.regs_base, out_reg);
            store_const_tag(self.builder, dst_addr, TAG_I64, val64);
        }
        self.builder.ins().jump(done, &[]);
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_index_get_f64(
        &mut self,
        size: cranelift_codegen::ir::Value,
        data: cranelift_codegen::ir::Value,
        idx_s64: cranelift_codegen::ir::Value,
        out_reg: u32,
        done: Block,
        slow: Block,
    ) {
        let flags = MemFlagsData::trusted();
        let capf = self.builder.ins().ushr_imm_u(size, 3);
        let okf = self
            .builder
            .ins()
            .icmp(IntCC::UnsignedLessThan, idx_s64, capf);
        self.continue_if(okf, slow);
        let offf = self.builder.ins().ishl_imm_u(idx_s64, 3);
        let addrf = self.builder.ins().iadd(data, offf);
        if self.promoted.get(out_reg as usize).copied().unwrap_or(false)
            && is_typed(self.reg_types, out_reg, IrType::F64)
        {
            let valf = self.builder.ins().load(types::F64, flags, addrf, 0);
            write_promoted(self.builder, self.reg_types, out_reg, valf);
        } else {
            let valf = self.builder.ins().load(types::I64, flags, addrf, 0);
            let dst_addr = reg_addr(self.builder, self.regs_base, out_reg);
            store_const_tag(self.builder, dst_addr, TAG_F64, valf);
        }
        self.builder.ins().jump(done, &[]);
    }

    fn emit_index_get_char(
        &mut self,
        size: cranelift_codegen::ir::Value,
        data: cranelift_codegen::ir::Value,
        idx_s64: cranelift_codegen::ir::Value,
        out_reg: u32,
        done: Block,
        slow: Block,
    ) {
        let flags = MemFlagsData::trusted();
        let capc = self.builder.ins().ushr_imm_u(size, 2);
        let okc = self
            .builder
            .ins()
            .icmp(IntCC::UnsignedLessThan, idx_s64, capc);
        self.continue_if(okc, slow);
        let offc = self.builder.ins().ishl_imm_u(idx_s64, 2);
        let addrc = self.builder.ins().iadd(data, offc);
        let valc = self.builder.ins().uload32(flags, addrc, 0);
        let dst_addr = reg_addr(self.builder, self.regs_base, out_reg);
        store_const_tag(self.builder, dst_addr, TAG_CHAR, valc);
        self.builder.ins().jump(done, &[]);
    }

    pub(super) fn emit_index_get_ref(
        &mut self,
        size: cranelift_codegen::ir::Value,
        data: cranelift_codegen::ir::Value,
        idx_s64: cranelift_codegen::ir::Value,
        out_reg: u32,
        done: Block,
        slow: Block,
    ) {
        let flags = MemFlagsData::trusted();
        let capr = self.builder.ins().ushr_imm_u(size, 3);
        let okr = self
            .builder
            .ins()
            .icmp(IntCC::UnsignedLessThan, idx_s64, capr);
        self.continue_if(okr, slow);
        let offr = self.builder.ins().ishl_imm_u(idx_s64, 3);
        let addrr = self.builder.ins().iadd(data, offr);
        let raw_ref = self.builder.ins().atomic_load(types::I64, flags, addrr);
        let rk = self
            .builder
            .ins()
            .band_imm_u(raw_ref, self.layout.ref_word_kind_mask as i64);
        let table = self
            .builder
            .ins()
            .iconst(self.ptr, self.layout.kind_to_value_tag_ptr as i64);
        let tag_addr = self.builder.ins().iadd(table, rk);
        let elem_tag = self.builder.ins().load(types::I8, flags, tag_addr, 0);
        let is_slow_tag = self.builder.ins().icmp_imm_u(
            IntCC::Equal,
            elem_tag,
            self.layout.ref_word_slow_path_tag as i64,
        );
        self.continue_unless(is_slow_tag, slow);
        let elem_payload = self
            .builder
            .ins()
            .band_imm_s(raw_ref, !(self.layout.ref_word_kind_mask as i64));
        let dst_addr = reg_addr(self.builder, self.regs_base, out_reg);
        self.builder
            .ins()
            .store(flags, elem_tag, dst_addr, self.layout.value_tag_offset);
        self.builder
            .ins()
            .store(flags, elem_payload, dst_addr, self.layout.value_payload_offset);
        self.builder.ins().jump(done, &[]);
    }

    /// Emit inline monomorphic 1-arg tag-guarded field getter / tag predicate IC
    /// (e.g. `JsonValue.AsLong`, `AsBool`, `AsString`, `Length`, `Is*`).
    #[allow(clippy::too_many_arguments)]
    pub(super) fn emit_guarded_field_get_ic(
        &mut self,
        dst: u32,
        func: AbiStr,
        args: AbiU32Span,
        method_id: u32,
        token_ptr: *const c_void,
        linear_offset: u32,
    ) {
        use z42_rs::engine::guarded_field::{
            GUARDED_FIELD_OP_LOAD, GUARDED_FIELD_OP_LOAD_NE_ZERO, GUARDED_FIELD_OP_TAG_EQ,
            GUARDED_FIELD_OP_TAG_NE,
        };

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
        let [recv] = *args_slice else {
            return emit_fallback(self);
        };
        let dst_ty = self
            .reg_types
            .get(dst as usize)
            .copied()
            .unwrap_or(IrType::Unknown);
        let dst_supported = matches!(
            dst_ty,
            IrType::Bool | IrType::I32 | IrType::I64 | IrType::F64 | IrType::Ref | IrType::Str
        );
        let recv_eligible = self
            .reg_types
            .get(recv as usize)
            .copied()
            .is_none_or(|t| matches!(t, IrType::Unknown | IrType::Ref));
        if !FIELD_IC_SUPPORTED
            || recv > self.max_reg
            || dst > self.max_reg
            || !recv_eligible
            || !dst_supported
        {
            return emit_fallback(self);
        }

        let ic_box = Box::new(crate::compiler::JitAppendIc::new(
            crate::compiler::CALL_IC_GUARDED_FIELD,
        ));
        let ic_ptr: *const crate::compiler::JitAppendIc = &*ic_box;
        self.ics.append_ics.push(ic_box);

        let flags = MemFlagsData::trusted();
        let can_direct = self.can_emit_direct_call_ic(dst, args_slice, func);
        let direct_try = can_direct.then(|| self.builder.create_block());
        let slow = self.builder.create_block();
        let done = self.builder.create_block();
        self.builder.set_cold_block(slow);

        // Acquire load of `mono`: paired with Release store in `call_compiled`.
        let ic_addr = self.builder.ins().iconst(self.ptr, ic_ptr as i64);
        let mono = self.builder.ins().atomic_load(types::I64, flags, ic_addr);
        let is_empty = self.builder.ins().icmp_imm_s(
            IntCC::Equal,
            mono,
            z42_rs::engine::append::MONO_EMPTY as i64,
        );
        self.continue_unless(is_empty, direct_try.unwrap_or(slow));

        let recv_addr = reg_addr(self.builder, self.regs_base, recv);
        let recv_tag = load_tag(self.builder, recv_addr);
        let is_obj = self
            .builder
            .ins()
            .icmp_imm_s(IntCC::Equal, recv_tag, TAG_OBJECT as i64);
        self.continue_if(is_obj, slow);

        let recv_bits = load_payload_i64(self.builder, recv_addr);
        let hdr = super::object_layout::mask_object_header(self.builder, &self.layout, recv_bits);
        let tid = super::object_layout::load_object_type_id_u64(self.builder, &self.layout, hdr);
        let cached_tid = self.builder.ins().ushr_imm_u(mono, 32);
        let tid_ok = self.builder.ins().icmp(IntCC::Equal, cached_tid, tid);
        self.continue_if(tid_ok, slow);

        // Callee call-barrier guard: `*ready_ptr == *epoch_ptr`.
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
        self.continue_if(settled, slow);

        let fields = self
            .builder
            .ins()
            .iadd_imm_s(hdr, self.layout.obj_fields_offset as i64);
        let meta = self.builder.ins().load(
            types::I64,
            flags,
            ic_addr,
            crate::compiler::JitAppendIc::TAG_GUARD_OFFSET,
        );
        let tag_shift = self.builder.ins().ushr_imm_u(mono, 16);
        let tag_off = self.builder.ins().band_imm_u(tag_shift, 0xFFFF);
        let val_off = self.builder.ins().band_imm_u(mono, 0xFFFF);
        let tag_addr = self.builder.ins().iadd(fields, tag_off);
        let actual_tag = self.builder.ins().load(types::I32, flags, tag_addr, 0);
        let expected_tag = self.builder.ins().ireduce(types::I32, meta);
        let tag_eq = self
            .builder
            .ins()
            .icmp(IntCC::Equal, actual_tag, expected_tag);
        let op = self.builder.ins().ushr_imm_u(meta, 40);
        let vk_shift = self.builder.ins().ushr_imm_u(meta, 32);
        let val_kind = self.builder.ins().band_imm_u(vk_shift, 0xFF);

        match dst_ty {
            IrType::Bool => {
                let dst_addr = reg_addr(self.builder, self.regs_base, dst);
                let is_tag_eq = self.builder.ins().icmp_imm_u(
                    IntCC::Equal,
                    op,
                    GUARDED_FIELD_OP_TAG_EQ as i64,
                );
                let blk_tag_eq = self.builder.create_block();
                let chk_tag_ne = self.builder.create_block();
                self.builder
                    .ins()
                    .brif(is_tag_eq, blk_tag_eq, &[], chk_tag_ne, &[]);

                self.builder.switch_to_block(blk_tag_eq);
                store_const_tag(self.builder, dst_addr, TAG_BOOL, tag_eq);
                self.builder.ins().jump(done, &[]);

                self.builder.switch_to_block(chk_tag_ne);
                let is_tag_ne = self.builder.ins().icmp_imm_u(
                    IntCC::Equal,
                    op,
                    GUARDED_FIELD_OP_TAG_NE as i64,
                );
                let blk_tag_ne = self.builder.create_block();
                let chk_guarded = self.builder.create_block();
                self.builder
                    .ins()
                    .brif(is_tag_ne, blk_tag_ne, &[], chk_guarded, &[]);

                self.builder.switch_to_block(blk_tag_ne);
                let tag_ne = self.builder.ins().bxor_imm_u(tag_eq, 1);
                store_const_tag(self.builder, dst_addr, TAG_BOOL, tag_ne);
                self.builder.ins().jump(done, &[]);

                self.builder.switch_to_block(chk_guarded);
                self.continue_if(tag_eq, slow);
                let val_addr = self.builder.ins().iadd(fields, val_off);
                let is_ne0 = self.builder.ins().icmp_imm_u(
                    IntCC::Equal,
                    op,
                    GUARDED_FIELD_OP_LOAD_NE_ZERO as i64,
                );
                let blk_ne0 = self.builder.create_block();
                let blk_load_bool = self.builder.create_block();
                self.builder
                    .ins()
                    .brif(is_ne0, blk_ne0, &[], blk_load_bool, &[]);

                self.builder.switch_to_block(blk_ne0);
                let iv = self.builder.ins().load(types::I32, flags, val_addr, 0);
                let ne0 = self.builder.ins().icmp_imm_s(IntCC::NotEqual, iv, 0);
                store_const_tag(self.builder, dst_addr, TAG_BOOL, ne0);
                self.builder.ins().jump(done, &[]);

                self.builder.switch_to_block(blk_load_bool);
                let is_load = self.builder.ins().icmp_imm_u(
                    IntCC::Equal,
                    op,
                    GUARDED_FIELD_OP_LOAD as i64,
                );
                let is_bkind = self.builder.ins().icmp_imm_u(
                    IntCC::Equal,
                    val_kind,
                    self.layout.field_tag_bool as i64,
                );
                let ok_b = self.builder.ins().band(is_load, is_bkind);
                self.continue_if(ok_b, slow);
                let bv = self.builder.ins().load(types::I8, flags, val_addr, 0);
                let b = self.builder.ins().icmp_imm_u(IntCC::NotEqual, bv, 0);
                store_const_tag(self.builder, dst_addr, TAG_BOOL, b);
                self.builder.ins().jump(done, &[]);
            }
            IrType::I32 | IrType::I64 => {
                let is_load = self.builder.ins().icmp_imm_u(
                    IntCC::Equal,
                    op,
                    GUARDED_FIELD_OP_LOAD as i64,
                );
                let ok = self.builder.ins().band(tag_eq, is_load);
                self.continue_if(ok, slow);
                let val_addr = self.builder.ins().iadd(fields, val_off);
                let is_i64 = self.builder.ins().icmp_imm_u(
                    IntCC::Equal,
                    val_kind,
                    self.layout.field_tag_i64 as i64,
                );
                let blk_i64 = self.builder.create_block();
                let chk_i32 = self.builder.create_block();
                self.builder
                    .ins()
                    .brif(is_i64, blk_i64, &[], chk_i32, &[]);

                self.builder.switch_to_block(blk_i64);
                let v64 = self.builder.ins().load(types::I64, flags, val_addr, 0);
                if self.is_promoted(dst) && !self.in_cold_path {
                    write_promoted(self.builder, self.reg_types, dst, v64);
                } else {
                    let dst_addr = reg_addr(self.builder, self.regs_base, dst);
                    store_const_tag(self.builder, dst_addr, TAG_I64, v64);
                }
                self.builder.ins().jump(done, &[]);

                self.builder.switch_to_block(chk_i32);
                let is_i32 = self.builder.ins().icmp_imm_u(
                    IntCC::Equal,
                    val_kind,
                    self.layout.field_tag_i32 as i64,
                );
                self.continue_if(is_i32, slow);
                let v32 = self.builder.ins().sload32(flags, val_addr, 0);
                if self.is_promoted(dst) && !self.in_cold_path {
                    write_promoted(self.builder, self.reg_types, dst, v32);
                } else {
                    let dst_addr = reg_addr(self.builder, self.regs_base, dst);
                    store_const_tag(self.builder, dst_addr, TAG_I64, v32);
                }
                self.builder.ins().jump(done, &[]);
            }
            IrType::F64 => {
                let is_load = self.builder.ins().icmp_imm_u(
                    IntCC::Equal,
                    op,
                    GUARDED_FIELD_OP_LOAD as i64,
                );
                let is_f64 = self.builder.ins().icmp_imm_u(
                    IntCC::Equal,
                    val_kind,
                    self.layout.field_tag_f64 as i64,
                );
                let ok1 = self.builder.ins().band(tag_eq, is_load);
                let ok = self.builder.ins().band(ok1, is_f64);
                self.continue_if(ok, slow);
                let val_addr = self.builder.ins().iadd(fields, val_off);
                if self.is_promoted(dst) && !self.in_cold_path {
                    let vf = self.builder.ins().load(types::F64, flags, val_addr, 0);
                    write_promoted(self.builder, self.reg_types, dst, vf);
                } else {
                    let vf = self.builder.ins().load(types::I64, flags, val_addr, 0);
                    let dst_addr = reg_addr(self.builder, self.regs_base, dst);
                    store_const_tag(self.builder, dst_addr, TAG_F64, vf);
                }
                self.builder.ins().jump(done, &[]);
            }
            IrType::Ref | IrType::Str => {
                let is_load = self.builder.ins().icmp_imm_u(
                    IntCC::Equal,
                    op,
                    GUARDED_FIELD_OP_LOAD as i64,
                );
                let is_ref = self.builder.ins().icmp_imm_u(
                    IntCC::Equal,
                    val_kind,
                    self.layout.field_loc_kind_ref as i64,
                );
                let ok1 = self.builder.ins().band(tag_eq, is_load);
                let ok = self.builder.ins().band(ok1, is_ref);
                self.continue_if(ok, slow);
                let val_addr = self.builder.ins().iadd(fields, val_off);
                let raw_ref = self.builder.ins().atomic_load(types::I64, flags, val_addr);
                let rk = self
                    .builder
                    .ins()
                    .band_imm_u(raw_ref, self.layout.ref_word_kind_mask as i64);
                let table = self
                    .builder
                    .ins()
                    .iconst(self.ptr, self.layout.kind_to_value_tag_ptr as i64);
                let t_addr = self.builder.ins().iadd(table, rk);
                let elem_tag = self.builder.ins().load(types::I8, flags, t_addr, 0);
                let is_slow_tag = self.builder.ins().icmp_imm_u(
                    IntCC::Equal,
                    elem_tag,
                    self.layout.ref_word_slow_path_tag as i64,
                );
                self.continue_unless(is_slow_tag, slow);
                let elem_payload = self
                    .builder
                    .ins()
                    .band_imm_s(raw_ref, !(self.layout.ref_word_kind_mask as i64));
                let dst_addr = reg_addr(self.builder, self.regs_base, dst);
                self.builder
                    .ins()
                    .store(flags, elem_tag, dst_addr, self.layout.value_tag_offset);
                self.builder.ins().store(
                    flags,
                    elem_payload,
                    dst_addr,
                    self.layout.value_payload_offset,
                );
                self.builder.ins().jump(done, &[]);
            }
            _ => {
                self.builder.ins().jump(slow, &[]);
            }
        }

        // Cold slow path: delegates to `jit_call_append` which publishes `ic_ptr` once warmed.
        self.builder.switch_to_block(slow);
        self.emit_call_append_helper(dst, func, args, method_id, token_ptr, linear_offset, ic_ptr);
        self.builder.ins().jump(done, &[]);

        if let Some(dt) = direct_try {
            self.builder.switch_to_block(dt);
            self.emit_direct_call_ic_with_append(
                dst,
                func,
                args,
                method_id,
                token_ptr,
                linear_offset,
                ic_ptr,
            );
            self.builder.ins().jump(done, &[]);
        }

        self.builder.switch_to_block(done);
    }

    /// Emit an inline `GuardedFieldGet` probe given already-loaded `(hdr, tid64)` for a 0-arg `VCall`.
    /// Branches to `done` on hit, or `miss` on any IC/tid/barrier/tag miss.
    pub(super) fn emit_guarded_field_probe_from_hdr(
        &mut self,
        dst: u32,
        hdr: cranelift_codegen::ir::Value,
        tid64: cranelift_codegen::ir::Value,
        miss: Block,
        done: Block,
    ) -> *const crate::compiler::JitAppendIc {
        use z42_rs::engine::guarded_field::{
            GUARDED_FIELD_OP_LOAD, GUARDED_FIELD_OP_LOAD_NE_ZERO, GUARDED_FIELD_OP_TAG_EQ,
            GUARDED_FIELD_OP_TAG_NE,
        };

        let ic_box = Box::new(crate::compiler::JitAppendIc::new(
            crate::compiler::CALL_IC_GUARDED_FIELD,
        ));
        let ic_ptr: *const crate::compiler::JitAppendIc = &*ic_box;
        self.ics.append_ics.push(ic_box);

        let flags = MemFlagsData::trusted();
        let ic_addr = self.builder.ins().iconst(self.ptr, ic_ptr as i64);
        let mono = self.builder.ins().atomic_load(types::I64, flags, ic_addr);
        let is_empty = self.builder.ins().icmp_imm_s(
            IntCC::Equal,
            mono,
            z42_rs::engine::append::MONO_EMPTY as i64,
        );
        self.continue_unless(is_empty, miss);

        let cached_tid = self.builder.ins().ushr_imm_u(mono, 32);
        let tid_ok = self.builder.ins().icmp(IntCC::Equal, cached_tid, tid64);
        self.continue_if(tid_ok, miss);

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
        self.continue_if(settled, miss);

        let fields = self
            .builder
            .ins()
            .iadd_imm_s(hdr, self.layout.obj_fields_offset as i64);
        let meta = self.builder.ins().load(
            types::I64,
            flags,
            ic_addr,
            crate::compiler::JitAppendIc::TAG_GUARD_OFFSET,
        );
        let tag_shift = self.builder.ins().ushr_imm_u(mono, 16);
        let tag_off = self.builder.ins().band_imm_u(tag_shift, 0xFFFF);
        let val_off = self.builder.ins().band_imm_u(mono, 0xFFFF);
        let tag_addr = self.builder.ins().iadd(fields, tag_off);
        let actual_tag = self.builder.ins().load(types::I32, flags, tag_addr, 0);
        let expected_tag = self.builder.ins().ireduce(types::I32, meta);
        let tag_eq = self
            .builder
            .ins()
            .icmp(IntCC::Equal, actual_tag, expected_tag);
        let op = self.builder.ins().ushr_imm_u(meta, 40);
        let vk_shift = self.builder.ins().ushr_imm_u(meta, 32);
        let val_kind = self.builder.ins().band_imm_u(vk_shift, 0xFF);

        let dst_ty = self
            .reg_types
            .get(dst as usize)
            .copied()
            .unwrap_or(IrType::Unknown);
        match dst_ty {
            IrType::Bool => {
                let dst_addr = reg_addr(self.builder, self.regs_base, dst);
                let is_tag_eq = self.builder.ins().icmp_imm_u(
                    IntCC::Equal,
                    op,
                    GUARDED_FIELD_OP_TAG_EQ as i64,
                );
                let blk_tag_eq = self.builder.create_block();
                let chk_tag_ne = self.builder.create_block();
                self.builder
                    .ins()
                    .brif(is_tag_eq, blk_tag_eq, &[], chk_tag_ne, &[]);

                self.builder.switch_to_block(blk_tag_eq);
                store_const_tag(self.builder, dst_addr, TAG_BOOL, tag_eq);
                self.builder.ins().jump(done, &[]);

                self.builder.switch_to_block(chk_tag_ne);
                let is_tag_ne = self.builder.ins().icmp_imm_u(
                    IntCC::Equal,
                    op,
                    GUARDED_FIELD_OP_TAG_NE as i64,
                );
                let blk_tag_ne = self.builder.create_block();
                let chk_guarded = self.builder.create_block();
                self.builder
                    .ins()
                    .brif(is_tag_ne, blk_tag_ne, &[], chk_guarded, &[]);

                self.builder.switch_to_block(blk_tag_ne);
                let tag_ne = self.builder.ins().bxor_imm_u(tag_eq, 1);
                store_const_tag(self.builder, dst_addr, TAG_BOOL, tag_ne);
                self.builder.ins().jump(done, &[]);

                self.builder.switch_to_block(chk_guarded);
                self.continue_if(tag_eq, miss);
                let val_addr = self.builder.ins().iadd(fields, val_off);
                let is_ne0 = self.builder.ins().icmp_imm_u(
                    IntCC::Equal,
                    op,
                    GUARDED_FIELD_OP_LOAD_NE_ZERO as i64,
                );
                let blk_ne0 = self.builder.create_block();
                let blk_load_bool = self.builder.create_block();
                self.builder
                    .ins()
                    .brif(is_ne0, blk_ne0, &[], blk_load_bool, &[]);

                self.builder.switch_to_block(blk_ne0);
                let iv = self.builder.ins().load(types::I32, flags, val_addr, 0);
                let ne0 = self.builder.ins().icmp_imm_s(IntCC::NotEqual, iv, 0);
                store_const_tag(self.builder, dst_addr, TAG_BOOL, ne0);
                self.builder.ins().jump(done, &[]);

                self.builder.switch_to_block(blk_load_bool);
                let is_load = self.builder.ins().icmp_imm_u(
                    IntCC::Equal,
                    op,
                    GUARDED_FIELD_OP_LOAD as i64,
                );
                let is_bkind = self.builder.ins().icmp_imm_u(
                    IntCC::Equal,
                    val_kind,
                    self.layout.field_tag_bool as i64,
                );
                let ok_b = self.builder.ins().band(is_load, is_bkind);
                self.continue_if(ok_b, miss);
                let bv = self.builder.ins().load(types::I8, flags, val_addr, 0);
                let b = self.builder.ins().icmp_imm_u(IntCC::NotEqual, bv, 0);
                store_const_tag(self.builder, dst_addr, TAG_BOOL, b);
                self.builder.ins().jump(done, &[]);
            }
            IrType::I32 | IrType::I64 => {
                let is_load = self.builder.ins().icmp_imm_u(
                    IntCC::Equal,
                    op,
                    GUARDED_FIELD_OP_LOAD as i64,
                );
                let ok = self.builder.ins().band(tag_eq, is_load);
                self.continue_if(ok, miss);
                let val_addr = self.builder.ins().iadd(fields, val_off);
                let is_i64 = self.builder.ins().icmp_imm_u(
                    IntCC::Equal,
                    val_kind,
                    self.layout.field_tag_i64 as i64,
                );
                let blk_i64 = self.builder.create_block();
                let chk_i32 = self.builder.create_block();
                self.builder
                    .ins()
                    .brif(is_i64, blk_i64, &[], chk_i32, &[]);

                self.builder.switch_to_block(blk_i64);
                let v64 = self.builder.ins().load(types::I64, flags, val_addr, 0);
                if self.is_promoted(dst) && !self.in_cold_path {
                    write_promoted(self.builder, self.reg_types, dst, v64);
                } else {
                    let dst_addr = reg_addr(self.builder, self.regs_base, dst);
                    store_const_tag(self.builder, dst_addr, TAG_I64, v64);
                }
                self.builder.ins().jump(done, &[]);

                self.builder.switch_to_block(chk_i32);
                let is_i32 = self.builder.ins().icmp_imm_u(
                    IntCC::Equal,
                    val_kind,
                    self.layout.field_tag_i32 as i64,
                );
                self.continue_if(is_i32, miss);
                let v32 = self.builder.ins().sload32(flags, val_addr, 0);
                if self.is_promoted(dst) && !self.in_cold_path {
                    write_promoted(self.builder, self.reg_types, dst, v32);
                } else {
                    let dst_addr = reg_addr(self.builder, self.regs_base, dst);
                    store_const_tag(self.builder, dst_addr, TAG_I64, v32);
                }
                self.builder.ins().jump(done, &[]);
            }
            IrType::F64 => {
                let is_load = self.builder.ins().icmp_imm_u(
                    IntCC::Equal,
                    op,
                    GUARDED_FIELD_OP_LOAD as i64,
                );
                let is_f64 = self.builder.ins().icmp_imm_u(
                    IntCC::Equal,
                    val_kind,
                    self.layout.field_tag_f64 as i64,
                );
                let ok1 = self.builder.ins().band(tag_eq, is_load);
                let ok = self.builder.ins().band(ok1, is_f64);
                self.continue_if(ok, miss);
                let val_addr = self.builder.ins().iadd(fields, val_off);
                if self.is_promoted(dst) && !self.in_cold_path {
                    let vf = self.builder.ins().load(types::F64, flags, val_addr, 0);
                    write_promoted(self.builder, self.reg_types, dst, vf);
                } else {
                    let vf = self.builder.ins().load(types::I64, flags, val_addr, 0);
                    let dst_addr = reg_addr(self.builder, self.regs_base, dst);
                    store_const_tag(self.builder, dst_addr, TAG_F64, vf);
                }
                self.builder.ins().jump(done, &[]);
            }
            IrType::Ref | IrType::Str => {
                let is_load = self.builder.ins().icmp_imm_u(
                    IntCC::Equal,
                    op,
                    GUARDED_FIELD_OP_LOAD as i64,
                );
                let is_ref = self.builder.ins().icmp_imm_u(
                    IntCC::Equal,
                    val_kind,
                    self.layout.field_loc_kind_ref as i64,
                );
                let ok1 = self.builder.ins().band(tag_eq, is_load);
                let ok = self.builder.ins().band(ok1, is_ref);
                self.continue_if(ok, miss);
                let val_addr = self.builder.ins().iadd(fields, val_off);
                let raw_ref = self.builder.ins().atomic_load(types::I64, flags, val_addr);
                let rk = self
                    .builder
                    .ins()
                    .band_imm_u(raw_ref, self.layout.ref_word_kind_mask as i64);
                let table = self
                    .builder
                    .ins()
                    .iconst(self.ptr, self.layout.kind_to_value_tag_ptr as i64);
                let t_addr = self.builder.ins().iadd(table, rk);
                let elem_tag = self.builder.ins().load(types::I8, flags, t_addr, 0);
                let is_slow_tag = self.builder.ins().icmp_imm_u(
                    IntCC::Equal,
                    elem_tag,
                    self.layout.ref_word_slow_path_tag as i64,
                );
                self.continue_unless(is_slow_tag, miss);
                let elem_payload = self
                    .builder
                    .ins()
                    .band_imm_s(raw_ref, !(self.layout.ref_word_kind_mask as i64));
                let dst_addr = reg_addr(self.builder, self.regs_base, dst);
                self.builder
                    .ins()
                    .store(flags, elem_tag, dst_addr, self.layout.value_tag_offset);
                self.builder.ins().store(
                    flags,
                    elem_payload,
                    dst_addr,
                    self.layout.value_payload_offset,
                );
                self.builder.ins().jump(done, &[]);
            }
            _ => {
                self.builder.ins().jump(miss, &[]);
            }
        }
        ic_ptr
    }
}
