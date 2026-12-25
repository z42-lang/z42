//! Native inline monomorphic `GuardedAppend` IC (`List<T>.Add` / array-backed append).

use super::ctx::TxCtx;
use super::field_ic::FIELD_IC_SUPPORTED;
use super::reg_access::TAG_OBJECT;
use super::*;
use core::ffi::c_void;
use cranelift_codegen::ir::{Block, Value as CValue};
use z42_rs::engine::ir::{AbiOpaqueSpan, AbiStr, AbiU32Span, IrType};

impl<'a, 'b> TxCtx<'a, 'b> {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn emit_guarded_append_ic(
        &mut self,
        dst: u32,
        func: AbiStr,
        args: AbiU32Span,
        method_id: u32,
        token_ptr: *const c_void,
        linear_offset: u32,
    ) {
        let args_slice = unsafe { args.as_slice() };
        let [recv, item] = *args_slice else {
            return self.emit_call_helper(
                dst,
                func,
                args,
                AbiOpaqueSpan::EMPTY,
                method_id,
                token_ptr,
                linear_offset,
            );
        };
        let recv_eligible = self
            .reg_types
            .get(recv as usize)
            .copied()
            .is_none_or(|t| matches!(t, IrType::Unknown | IrType::Ref));
        let item_ty = self.reg_types.get(item as usize).copied();
        let item_eligible = item_ty.is_none_or(|t| {
            t == IrType::Unknown || t.is_integer() || matches!(t, IrType::F64 | IrType::Char)
        });
        if !FIELD_IC_SUPPORTED
            || recv > self.max_reg
            || item > self.max_reg
            || dst > self.max_reg
            || !recv_eligible
            || !item_eligible
        {
            if self.can_emit_direct_call_ic(dst, args_slice, func) {
                return self.emit_direct_call_ic(
                    dst,
                    func,
                    args,
                    method_id,
                    token_ptr,
                    linear_offset,
                );
            }
            return self.emit_call_helper(
                dst,
                func,
                args,
                AbiOpaqueSpan::EMPTY,
                method_id,
                token_ptr,
                linear_offset,
            );
        }

        if let Some(h) = self
            .scoped_hoists
            .appends
            .get(&(self.block_idx, self.local_i))
            .copied()
        {
            let flags = MemFlagsData::trusted();
            let slow = self.builder.create_block();
            let done = self.builder.create_block();
            self.builder.set_cold_block(slow);

            let count_s64 = self.builder.use_var(h.count_var);
            let eff_limit = self.builder.use_var(h.eff_limit_var);
            let has_cap = self
                .builder
                .ins()
                .icmp(IntCC::UnsignedLessThan, count_s64, eff_limit);
            self.continue_if(has_cap, slow);

            let ic_addr = self.builder.ins().iconst(self.ptr, h.ic_ptr as i64);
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

            let item_payload = if h.arr_mode == self.layout.arr_mode_i32
                || h.arr_mode == self.layout.arr_mode_i64
            {
                if self.is_promoted(item) {
                    if self.promoted_tag(item) != TAG_I64 {
                        self.builder.ins().jump(slow, &[]);
                        let dead = self.builder.create_block();
                        self.builder.switch_to_block(dead);
                        self.builder.ins().iconst(types::I64, 0)
                    } else {
                        read_promoted(self.builder, item)
                    }
                } else {
                    let item_addr = reg_addr(self.builder, self.regs_base, item);
                    let item_tag = load_tag(self.builder, item_addr);
                    let is_i64 = self
                        .builder
                        .ins()
                        .icmp_imm_s(IntCC::Equal, item_tag, TAG_I64 as i64);
                    self.continue_if(is_i64, slow);
                    load_payload_i64(self.builder, item_addr)
                }
            } else if h.arr_mode == self.layout.arr_mode_f64 {
                if self.is_promoted(item) {
                    if self.promoted_tag(item) != TAG_F64 {
                        self.builder.ins().jump(slow, &[]);
                        let dead = self.builder.create_block();
                        self.builder.switch_to_block(dead);
                        self.builder.ins().iconst(types::I64, 0)
                    } else {
                        let raw = read_promoted(self.builder, item);
                        self.builder
                            .ins()
                            .bitcast(types::I64, MemFlagsData::new(), raw)
                    }
                } else {
                    let item_addr = reg_addr(self.builder, self.regs_base, item);
                    let item_tag = load_tag(self.builder, item_addr);
                    let is_f64 = self
                        .builder
                        .ins()
                        .icmp_imm_s(IntCC::Equal, item_tag, TAG_F64 as i64);
                    self.continue_if(is_f64, slow);
                    load_payload_i64(self.builder, item_addr)
                }
            } else {
                let item_addr = reg_addr(self.builder, self.regs_base, item);
                let item_tag = load_tag(self.builder, item_addr);
                let is_char = self
                    .builder
                    .ins()
                    .icmp_imm_s(IntCC::Equal, item_tag, TAG_CHAR as i64);
                self.continue_if(is_char, slow);
                load_payload_i64(self.builder, item_addr)
            };

            let data = self.builder.use_var(h.data_var);
            let byte_off = self.builder.ins().ishl_imm_u(count_s64, h.elem_shift as i64);
            let elem_addr = self.builder.ins().iadd(data, byte_off);
            let store_val = if h.narrow_u32 {
                self.builder.ins().ireduce(types::I32, item_payload)
            } else {
                item_payload
            };
            self.builder.ins().store(flags, store_val, elem_addr, 0);
            let next_count = self.builder.ins().iadd_imm_s(count_s64, 1);
            let next_count32 = self.builder.ins().ireduce(types::I32, next_count);
            let count_addr = self.builder.use_var(h.count_addr_var);
            self.builder.ins().store(flags, next_count32, count_addr, 0);
            self.builder.def_var(h.count_var, next_count);
            if self.reg_reads.get(dst as usize).copied().unwrap_or(true) {
                let dst_addr = reg_addr(self.builder, self.regs_base, dst);
                let zero = self.builder.ins().iconst(types::I64, 0);
                store_const_tag(self.builder, dst_addr, TAG_NULL, zero);
            }
            self.builder.ins().jump(done, &[]);

            self.builder.switch_to_block(slow);
            let zero = self.builder.ins().iconst(types::I64, 0);
            self.builder.def_var(h.count_var, zero);
            self.builder.def_var(h.eff_limit_var, zero);
            self.builder.def_var(h.count_addr_var, self.regs_base);
            if self.can_emit_direct_call_ic(dst, args_slice, func) {
                let prev_cold = self.in_cold_path;
                self.in_cold_path = true;
                self.emit_direct_call_ic_with_append(
                    dst,
                    func,
                    args,
                    method_id,
                    token_ptr,
                    linear_offset,
                    h.ic_ptr,
                );
                self.in_cold_path = prev_cold;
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
            super::hoist::emit_append_guard_probe(
                self.builder,
                self.layout,
                self.ptr,
                self.regs_base,
                recv,
                h.ic_ptr,
                h.arr_mode,
                h.elem_shift,
                h.count_var,
                h.count_addr_var,
                h.data_var,
                h.eff_limit_var,
            );
            self.builder.ins().jump(done, &[]);

            self.builder.switch_to_block(done);
            return;
        }

        let ic_box = Box::new(crate::compiler::JitAppendIc::new(
            crate::compiler::CALL_IC_APPEND,
        ));
        let ic_ptr: *const crate::compiler::JitAppendIc = &*ic_box;
        self.ics.append_ics.push(ic_box);

        let flags = MemFlagsData::trusted();
        let can_direct = self.can_emit_direct_call_ic(dst, args_slice, func);
        let direct_try = can_direct.then(|| self.builder.create_block());
        let slow = self.builder.create_block();
        let commit = self.builder.create_block();
        let done = self.builder.create_block();
        self.builder.set_cold_block(slow);

        // Acquire load of `mono`: paired with Release store in `jit_call_append` so
        // `ready_ptr` and `epoch_ptr` are guaranteed initialized whenever `mono != MONO_EMPTY`.
        // Checking `MONO_EMPTY` first also prevents `tid == unresolved_token (u32::MAX)` from
        // colliding with the empty sentinel and fast-exits non-append 2-arg calls in one branch.
        let ic_addr = self.builder.ins().iconst(self.ptr, ic_ptr as i64);
        let mono = self.builder.ins().atomic_load(types::I64, flags, ic_addr);
        let is_empty = self
            .builder
            .ins()
            .icmp_imm_s(IntCC::Equal, mono, z42_rs::engine::append::MONO_EMPTY as i64);
        self.continue_unless(is_empty, direct_try.unwrap_or(slow));

        // Guard receiver is an Object and extract its type_id.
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

        // Unpack `(count_off, limit_off, arr_off)` from `mono`.
        let fields = self
            .builder
            .ins()
            .iadd_imm_s(hdr, self.layout.obj_fields_offset as i64);
        let count_shift = self.builder.ins().ushr_imm_u(mono, 20);
        let count_off = self.builder.ins().band_imm_u(count_shift, 0xFFF);
        let limit_shift = self.builder.ins().ushr_imm_u(mono, 10);
        let limit_off = self.builder.ins().band_imm_u(limit_shift, 0x3FF);
        let arr_off = self.builder.ins().band_imm_u(mono, 0x3FF);

        // Compare `(count as i32 as i64) as u64 < (limit as i32 as i64) as u64`
        // matching `z42_rs::engine::append::append_at_offsets` bit-for-bit.
        let count_addr = self.builder.ins().iadd(fields, count_off);
        let limit_addr = self.builder.ins().iadd(fields, limit_off);
        let count32 = self.builder.ins().load(types::I32, flags, count_addr, 0);
        let limit32 = self.builder.ins().load(types::I32, flags, limit_addr, 0);
        let count_s64 = self.builder.ins().sextend(types::I64, count32);
        let limit_s64 = self.builder.ins().sextend(types::I64, limit32);
        let has_cap = self
            .builder
            .ins()
            .icmp(IntCC::UnsignedLessThan, count_s64, limit_s64);
        self.continue_if(has_cap, slow);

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
        let hdr_mask = (self.layout.arr_handle_addr_mask & !self.layout.ref_word_kind_mask) as i64;
        let arr_hdr = self.builder.ins().band_imm_s(arr_raw, hdr_mask);
        let exp_gen_raw = self
            .builder
            .ins()
            .ushr_imm_u(arr_raw, self.layout.arr_handle_gen_shift as i64);
        let exp_gen = if self.layout.arr_handle_gen_shift == 48 {
            exp_gen_raw
        } else {
            self.builder.ins().band_imm_u(exp_gen_raw, 0xFFFF)
        };
        let act_gen =
            self.builder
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

        let item_prom = self.is_promoted(item);
        match item_ty {
            Some(t) if t.is_integer() => {
                let item_payload = if item_prom {
                    read_promoted(self.builder, item)
                } else {
                    let item_addr = reg_addr(self.builder, self.regs_base, item);
                    let item_tag = load_tag(self.builder, item_addr);
                    let is_i64 = self
                        .builder
                        .ins()
                        .icmp_imm_s(IntCC::Equal, item_tag, TAG_I64 as i64);
                    self.continue_if(is_i64, slow);
                    load_payload_i64(self.builder, item_addr)
                };
                self.emit_append_int_store(
                    mode,
                    size,
                    data,
                    count_s64,
                    item_payload,
                    commit,
                    slow,
                );
            }
            Some(IrType::F64) => {
                let item_payload = if item_prom {
                    let raw = read_promoted(self.builder, item);
                    self.builder.ins().bitcast(types::I64, MemFlagsData::new(), raw)
                } else {
                    let item_addr = reg_addr(self.builder, self.regs_base, item);
                    let item_tag = load_tag(self.builder, item_addr);
                    let is_f64 = self
                        .builder
                        .ins()
                        .icmp_imm_s(IntCC::Equal, item_tag, TAG_F64 as i64);
                    self.continue_if(is_f64, slow);
                    load_payload_i64(self.builder, item_addr)
                };
                self.emit_append_prim_store(
                    mode,
                    self.layout.arr_mode_f64,
                    3,
                    false,
                    size,
                    data,
                    count_s64,
                    item_payload,
                    commit,
                    slow,
                );
            }
            Some(IrType::Char) => {
                let item_addr = reg_addr(self.builder, self.regs_base, item);
                let item_tag = load_tag(self.builder, item_addr);
                let item_payload = load_payload_i64(self.builder, item_addr);
                let is_char = self
                    .builder
                    .ins()
                    .icmp_imm_s(IntCC::Equal, item_tag, TAG_CHAR as i64);
                self.continue_if(is_char, slow);
                self.emit_append_prim_store(
                    mode,
                    self.layout.arr_mode_chars,
                    2,
                    true,
                    size,
                    data,
                    count_s64,
                    item_payload,
                    commit,
                    slow,
                );
            }
            _ => {
                let item_addr = reg_addr(self.builder, self.regs_base, item);
                let item_tag = load_tag(self.builder, item_addr);
                let item_payload = load_payload_i64(self.builder, item_addr);
                let blk_int = self.builder.create_block();
                let chk_f64 = self.builder.create_block();
                let blk_f64 = self.builder.create_block();
                let chk_char = self.builder.create_block();
                let blk_char = self.builder.create_block();

                let is_i64 = self
                    .builder
                    .ins()
                    .icmp_imm_s(IntCC::Equal, item_tag, TAG_I64 as i64);
                self.builder.ins().brif(is_i64, blk_int, &[], chk_f64, &[]);

                self.builder.switch_to_block(blk_int);
                self.emit_append_int_store(
                    mode,
                    size,
                    data,
                    count_s64,
                    item_payload,
                    commit,
                    slow,
                );

                self.builder.switch_to_block(chk_f64);
                let is_f64 = self
                    .builder
                    .ins()
                    .icmp_imm_s(IntCC::Equal, item_tag, TAG_F64 as i64);
                self.builder.ins().brif(is_f64, blk_f64, &[], chk_char, &[]);

                self.builder.switch_to_block(blk_f64);
                self.emit_append_prim_store(
                    mode,
                    self.layout.arr_mode_f64,
                    3,
                    false,
                    size,
                    data,
                    count_s64,
                    item_payload,
                    commit,
                    slow,
                );

                self.builder.switch_to_block(chk_char);
                let is_char = self
                    .builder
                    .ins()
                    .icmp_imm_s(IntCC::Equal, item_tag, TAG_CHAR as i64);
                self.builder.ins().brif(is_char, blk_char, &[], slow, &[]);

                self.builder.switch_to_block(blk_char);
                self.emit_append_prim_store(
                    mode,
                    self.layout.arr_mode_chars,
                    2,
                    true,
                    size,
                    data,
                    count_s64,
                    item_payload,
                    commit,
                    slow,
                );
            }
        }

        // Commit block: increment count (`i32`) and materialize `Value::Null` into `dst` if read.
        self.builder.switch_to_block(commit);
        let next_count32 = self.builder.ins().iadd_imm_s(count32, 1);
        self.builder.ins().store(flags, next_count32, count_addr, 0);
        if self.reg_reads.get(dst as usize).copied().unwrap_or(true) {
            let dst_addr = reg_addr(self.builder, self.regs_base, dst);
            let zero = self.builder.ins().iconst(types::I64, 0);
            store_const_tag(self.builder, dst_addr, TAG_NULL, zero);
        }
        self.builder.ins().jump(done, &[]);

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

    #[allow(clippy::too_many_arguments)]
    fn emit_append_int_store(
        &mut self,
        mode: CValue,
        size: CValue,
        data: CValue,
        count_s64: CValue,
        item_payload: CValue,
        commit: Block,
        slow: Block,
    ) {
        let blk_i32 = self.builder.create_block();
        let chk_i64 = self.builder.create_block();
        let is_m32 = self
            .builder
            .ins()
            .icmp_imm_u(IntCC::Equal, mode, self.layout.arr_mode_i32 as i64);
        self.builder.ins().brif(is_m32, blk_i32, &[], chk_i64, &[]);

        self.builder.switch_to_block(blk_i32);
        let cap32 = self.builder.ins().ushr_imm_u(size, 2);
        let ok32 = self
            .builder
            .ins()
            .icmp(IntCC::UnsignedLessThan, count_s64, cap32);
        self.continue_if(ok32, slow);
        let byte_off32 = self.builder.ins().ishl_imm_u(count_s64, 2);
        let elem_addr32 = self.builder.ins().iadd(data, byte_off32);
        let v32 = self.builder.ins().ireduce(types::I32, item_payload);
        self.builder
            .ins()
            .store(MemFlagsData::trusted(), v32, elem_addr32, 0);
        self.builder.ins().jump(commit, &[]);

        self.builder.switch_to_block(chk_i64);
        self.emit_append_prim_store(
            mode,
            self.layout.arr_mode_i64,
            3,
            false,
            size,
            data,
            count_s64,
            item_payload,
            commit,
            slow,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_append_prim_store(
        &mut self,
        mode: CValue,
        expected_mode: u8,
        shift: i64,
        narrow_u32: bool,
        size: CValue,
        data: CValue,
        count_s64: CValue,
        item_payload: CValue,
        commit: Block,
        slow: Block,
    ) {
        let mode_ok = self
            .builder
            .ins()
            .icmp_imm_u(IntCC::Equal, mode, expected_mode as i64);
        self.continue_if(mode_ok, slow);
        let cap = self.builder.ins().ushr_imm_u(size, shift);
        let ok = self
            .builder
            .ins()
            .icmp(IntCC::UnsignedLessThan, count_s64, cap);
        self.continue_if(ok, slow);
        let byte_off = self.builder.ins().ishl_imm_u(count_s64, shift);
        let elem_addr = self.builder.ins().iadd(data, byte_off);
        let val = if narrow_u32 {
            self.builder.ins().ireduce(types::I32, item_payload)
        } else {
            item_payload
        };
        self.builder
            .ins()
            .store(MemFlagsData::trusted(), val, elem_addr, 0);
        self.builder.ins().jump(commit, &[]);
    }
}
