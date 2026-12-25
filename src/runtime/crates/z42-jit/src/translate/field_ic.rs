//! Native monomorphic field IC: `FieldGet` / `FieldSet`, direct scalar getters,
//! and virtual scalar field readers.

use super::ctx::TxCtx;
use super::reg_access::TAG_OBJECT;
use super::*;
use core::ffi::c_void;
use cranelift_codegen::ir::{Block, BlockArg, Value as CValue};
use z42_rs::engine::layout::VmLayout;
use z42_rs::engine::ir::{
    AbiStr, IrDirectFieldReader, IrType, AbiOpaqueSpan, AbiU32Span,
};

pub(super) const FIELD_IC_SUPPORTED: bool = cfg!(target_pointer_width = "64");

#[derive(Clone, Copy)]
pub(super) enum InlineCell {
    Prim(FieldPrim),
    Ref,
}

impl InlineCell {
    pub(super) fn ic_kind(self, layout: &VmLayout) -> u8 {
        match self {
            InlineCell::Prim(p) => p.field_tag,
            InlineCell::Ref => layout.field_loc_kind_ref,
        }
    }

    pub(super) fn of_reg(
        rt: &[IrType],
        reg: u32,
        layout: &VmLayout,
    ) -> Option<InlineCell> {
        if !FIELD_IC_SUPPORTED {
            return None;
        }
        if let Some(p) = field_prim_kind(rt, reg, layout) {
            return Some(InlineCell::Prim(p));
        }
        (is_typed(rt, reg, IrType::Ref)
            || is_typed(rt, reg, IrType::Str)
            || is_typed(rt, reg, IrType::Unknown))
            .then_some(InlineCell::Ref)
    }
}

pub(super) type HoistedFields = std::collections::HashMap<(u32, String, u8), (CValue, CValue)>;

#[allow(clippy::too_many_arguments)]
pub(super) fn emit_guard(
    b: &mut FunctionBuilder,
    layout: &VmLayout,
    ptr: cranelift_codegen::ir::Type,
    regs_base: CValue,
    obj: u32,
    entry: *const c_void,
    kind: u8,
    pic_slots: usize,
    hit: Block,
    miss: Block,
) {
    emit_guard_with_cached(b, layout, ptr, regs_base, obj, None, entry, kind, pic_slots, hit, miss);
}

#[allow(clippy::too_many_arguments)]
pub(super) fn emit_guard_with_cached(
    b: &mut FunctionBuilder,
    layout: &VmLayout,
    ptr: cranelift_codegen::ir::Type,
    regs_base: CValue,
    obj: u32,
    cached_obj: Option<(CValue, CValue)>,
    entry: *const c_void,
    kind: u8,
    pic_slots: usize,
    hit: Block,
    miss: Block,
) {
    let flags = MemFlagsData::trusted();
    let (tag, cached_bits) = match cached_obj {
        Some((t, p)) => (t, Some(p)),
        None => {
            let addr = reg_addr(b, regs_base, obj);
            (load_tag(b, addr), None)
        }
    };
    let is_obj = b
        .ins()
        .icmp_imm_s(IntCC::Equal, tag, TAG_OBJECT as i64);
    let next = b.create_block();
    b.ins().brif(is_obj, next, &[], miss, &[]);
    b.switch_to_block(next);
    let bits = match cached_bits {
        Some(p) => p,
        None => {
            let addr = reg_addr(b, regs_base, obj);
            load_payload_i64(b, addr)
        }
    };
    let hdr = b
        .ins()
        .band_imm_s(bits, layout.obj_handle_addr_mask as i64);
    let td = b
        .ins()
        .load(types::I64, flags, hdr, layout.obj_type_desc_offset);
    let tid = b.ins().uload32(flags, td, layout.obj_type_id_offset);
    let icp = b.ins().iconst(ptr, entry as i64);
    let tid_hi = b.ins().ishl_imm_u(tid, 32);
    let want = b.ins().bor_imm_u(tid_hi, kind as i64);
    let slots = pic_slots.max(1);
    for slot in 0..slots {
        let entry_word = b.ins().load(types::I64, flags, icp, (slot * 8) as i32);
        let masked = b
            .ins()
            .band_imm_s(entry_word, layout.field_ic_guard_mask as i64);
        let ok = b.ins().icmp(IntCC::Equal, masked, want);
        let shifted = b
            .ins()
            .ushr_imm_u(entry_word, layout.field_loc_offset_shift as i64);
        let off = b.ins().band_imm_u(shifted, 0xFFFF);
        if slot + 1 < slots {
            let next_slot = b.create_block();
            b.set_cold_block(next_slot);
            b.ins().brif(
                ok,
                hit,
                &[BlockArg::Value(hdr), BlockArg::Value(off)],
                next_slot,
                &[],
            );
            b.switch_to_block(next_slot);
        } else {
            b.ins().brif(
                ok,
                hit,
                &[BlockArg::Value(hdr), BlockArg::Value(off)],
                miss,
                &[],
            );
        }
    }
}

fn cell_block(b: &mut FunctionBuilder) -> Block {
    let blk = b.create_block();
    b.append_block_param(blk, types::I64);
    b.append_block_param(blk, types::I64);
    blk
}

impl<'a, 'b> TxCtx<'a, 'b> {
    pub(super) fn emit_field_get(
        &mut self,
        dst: u32,
        obj: u32,
        field_name: AbiStr,
        ic: *const c_void,
    ) {
        let name_str = unsafe { field_name.as_str() };
        if cfg!(target_pointer_width = "64")
            && matches!(name_str, "Length" | "Count")
            && self.lookup_hoisted_array(obj).is_some()
            && self
                .reg_types
                .get(dst as usize)
                .copied()
                .is_none_or(|t| t == IrType::Unknown || t.is_integer())
        {
            return self.field_get_slow(dst, obj, field_name, ic);
        }
        let cell = InlineCell::of_reg(self.reg_types, dst, self.layout).filter(|_| !ic.is_null());
        let Some(cell) = cell else {
            return self.field_get_slow(dst, obj, field_name, ic);
        };

        let fast = cell_block(self.builder);
        let slow = self.builder.create_block();
        let done = self.builder.create_block();
        let forward_ref = matches!(cell, InlineCell::Ref) && self.next_field_obj == Some(dst);
        if forward_ref {
            self.builder.append_block_param(done, types::I8);
            self.builder.append_block_param(done, types::I64);
        }
        self.enter_cell(obj, name_str, cell, ic, fast, slow);

        self.builder.switch_to_block(fast);
        let hdr = self.builder.block_params(fast)[0];
        let off = self.builder.block_params(fast)[1];
        let cell_addr = self.builder.ins().iadd(hdr, off);
        match cell {
            InlineCell::Prim(fk) => {
                self.emit_primitive_field_load(fk, cell_addr, dst);
                self.builder.ins().jump(done, &[]);
            }
            InlineCell::Ref => {
                let (tag, payload) = self.emit_ref_field_load(cell_addr, dst, slow);
                if forward_ref {
                    self.builder.ins().jump(
                        done,
                        &[BlockArg::Value(tag), BlockArg::Value(payload)],
                    );
                } else {
                    self.builder.ins().jump(done, &[]);
                }
            }
        }

        self.builder.switch_to_block(slow);
        self.field_get_slow(dst, obj, field_name, ic);
        if forward_ref {
            let s_addr = reg_addr(self.builder, self.regs_base, dst);
            let s_tag = load_tag(self.builder, s_addr);
            let s_pay = load_payload_i64(self.builder, s_addr);
            self.builder.ins().jump(
                done,
                &[BlockArg::Value(s_tag), BlockArg::Value(s_pay)],
            );
        } else {
            self.builder.ins().jump(done, &[]);
        }
        self.builder.switch_to_block(done);
        if forward_ref {
            let params = self.builder.block_params(done);
            self.pending_tagged_reg = Some((dst, params[0], params[1]));
        }
    }

    fn emit_ref_field_load(&mut self, cell_addr: CValue, dst: u32, slow: Block) -> (CValue, CValue) {
        let flags = MemFlagsData::trusted();
        let fields_off = self.layout.obj_fields_offset;
        let dst_addr = reg_addr(self.builder, self.regs_base, dst);
        let word_addr = self.builder.ins().iadd_imm_s(cell_addr, fields_off as i64);
        let raw = self.builder.ins().atomic_load(types::I64, flags, word_addr);
        let kind = self
            .builder
            .ins()
            .band_imm_u(raw, self.layout.ref_word_kind_mask as i64);
        let table = self
            .builder
            .ins()
            .iconst(self.ptr, self.layout.kind_to_value_tag_ptr as i64);
        let tag_addr = self.builder.ins().iadd(table, kind);
        let tag = self.builder.ins().load(types::I8, flags, tag_addr, 0);
        let tag_w = self.builder.ins().uextend(types::I32, tag);
        let boxed = self.builder.ins().icmp_imm_u(
            IntCC::Equal,
            tag_w,
            self.layout.ref_word_slow_path_tag as i64,
        );
        let store_blk = self.builder.create_block();
        self.builder
            .ins()
            .brif(boxed, slow, &[], store_blk, &[]);
        self.builder.switch_to_block(store_blk);
        let payload = self
            .builder
            .ins()
            .band_imm_s(raw, !(self.layout.ref_word_kind_mask as i64));
        store_tagged(self.builder, dst_addr, tag, payload);
        (tag, payload)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn emit_direct_field_read(
        &mut self,
        dst: u32,
        func: AbiStr,
        args: AbiU32Span,
        mta: AbiOpaqueSpan,
        method_id: u32,
        token_ptr: *const c_void,
        linear_offset: u32,
        reader: IrDirectFieldReader,
    ) {
        let args_slice = unsafe { args.as_slice() };
        let [obj] = args_slice else {
            return self.emit_call_helper(dst, func, args, mta, method_id, token_ptr, linear_offset);
        };
        if !FIELD_IC_SUPPORTED || mta.len != 0 || reader.entry.is_null() {
            return self.emit_call_helper(dst, func, args, mta, method_id, token_ptr, linear_offset);
        }
        let Some(cell) = InlineCell::of_reg(self.reg_types, dst, self.layout) else {
            return self.emit_call_helper(dst, func, args, mta, method_id, token_ptr, linear_offset);
        };
        let fast = cell_block(self.builder);
        let slow = self.builder.create_block();
        let done = self.builder.create_block();
        let flags = MemFlagsData::trusted();
        let ambiguity_addr = self
            .builder
            .ins()
            .iconst(self.ptr, reader.ambiguous as i64);
        let ambiguous = self
            .builder
            .ins()
            .atomic_load(types::I8, flags, ambiguity_addr);
        self.continue_unless(ambiguous, slow);
        let ready_addr = self.builder.ins().iconst(self.ptr, reader.ready as i64);
        let epoch_addr = self.builder.ins().iconst(self.ptr, reader.epoch as i64);
        let ready = self
            .builder
            .ins()
            .atomic_load(types::I32, flags, ready_addr);
        let current = self
            .builder
            .ins()
            .atomic_load(types::I32, flags, epoch_addr);
        let stale = self.builder.ins().icmp(IntCC::NotEqual, ready, current);
        self.continue_unless(stale, slow);

        emit_guard(
            self.builder,
            self.layout,
            self.ptr,
            self.regs_base,
            *obj,
            reader.entry,
            cell.ic_kind(self.layout),
            1,
            fast,
            slow,
        );
        self.builder.switch_to_block(fast);
        let hdr = self.builder.block_params(fast)[0];
        let off = self.builder.block_params(fast)[1];
        let addr = self.builder.ins().iadd(hdr, off);
        match cell {
            InlineCell::Prim(fk) => self.emit_primitive_field_load(fk, addr, dst),
            InlineCell::Ref => {
                let _ = self.emit_ref_field_load(addr, dst, slow);
            }
        }
        emit_safepoint_check(
            self.builder,
            self.layout,
            self.ctx_val,
            self.frame_val,
            self.hr_check_safepoint_slow,
        );
        self.builder.ins().jump(done, &[]);

        self.builder.switch_to_block(slow);
        self.emit_call_helper(dst, func, args, mta, method_id, token_ptr, linear_offset);
        self.builder.ins().jump(done, &[]);
        self.builder.switch_to_block(done);
    }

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
        self.append_ics.push(ic_box);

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
        let hdr = self
            .builder
            .ins()
            .band_imm_s(recv_bits, self.layout.obj_handle_addr_mask as i64);
        let td = self
            .builder
            .ins()
            .load(types::I64, flags, hdr, self.layout.obj_type_desc_offset);
        let tid = self
            .builder
            .ins()
            .uload32(flags, td, self.layout.obj_type_id_offset);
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
        self.append_ics.push(ic_box);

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
        let hdr = self
            .builder
            .ins()
            .band_imm_s(recv_bits, self.layout.obj_handle_addr_mask as i64);
        let td = self
            .builder
            .ins()
            .load(types::I64, flags, hdr, self.layout.obj_type_desc_offset);
        let tid = self
            .builder
            .ins()
            .uload32(flags, td, self.layout.obj_type_id_offset);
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

        // Unpack `(count_off, arr_off)` from `mono` and check `0 <= idx < count` in one branch.
        let fields = self
            .builder
            .ins()
            .iadd_imm_s(hdr, self.layout.obj_fields_offset as i64);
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
            const T_I32: u8 = 0x04;
            const T_I64: u8 = 0x05;
            const T_F32: u8 = 0x0A;
            const T_F64: u8 = 0x0B;
            const T_CHAR: u8 = 0x0C;
            match to_tag {
                T_I32 => {
                    let is_m32 = self
                        .builder
                        .ins()
                        .icmp_imm_u(IntCC::Equal, mode, self.layout.arr_mode_i32 as i64);
                    self.continue_if(is_m32, slow);
                    self.emit_index_get_i32(size, data, idx_s64, out_reg, done, slow);
                }
                T_I64 => {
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
                T_F64 | T_F32 => {
                    let is_mf64 = self
                        .builder
                        .ins()
                        .icmp_imm_u(IntCC::Equal, mode, self.layout.arr_mode_f64 as i64);
                    self.continue_if(is_mf64, slow);
                    self.emit_index_get_f64(size, data, idx_s64, out_reg, done, slow);
                }
                T_CHAR => {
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

    fn emit_index_get_ref(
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

    /// Emit inline monomorphic field-reader and/or 4-slot scalar-leaf PIC for `VCall`.
    ///
    /// - 0-arg (`args.len == 0`): checks the monomorphic field reader first (zero extra cost
    ///   for field getters), then probes the 4-slot `Const` leaf PIC reusing the loaded `tid`.
    /// - 1-arg (`args.len == 1`): probes the 4-slot unary integer leaf PIC (`Add`/normalized `Sub`
    ///   on the fast branch, other pure integer ops out-of-line) without entering `jit_vcall`.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn emit_virtual_call_ic(
        &mut self,
        dst: u32,
        obj: u32,
        method: AbiStr,
        args: AbiU32Span,
        mta: AbiOpaqueSpan,
        ic_ptr: *const c_void,
        field_reader_entry_ptr: *const c_void,
        linear_offset: u32,
    ) {
        if !FIELD_IC_SUPPORTED || mta.len != 0 {
            return self.emit_vcall_helper(dst, obj, method, args, mta, ic_ptr, linear_offset);
        }
        let args_slice = unsafe { args.as_slice() };
        match args_slice {
            [] => self.emit_nullary_vcall_ic(
                dst,
                obj,
                method,
                args,
                mta,
                ic_ptr,
                field_reader_entry_ptr,
                linear_offset,
            ),
            [arg0] => self.emit_unary_vcall_leaf_pic(
                dst,
                obj,
                *arg0,
                method,
                args,
                mta,
                ic_ptr,
                linear_offset,
            ),
            _ => {
                if !ic_ptr.is_null() && self.can_emit_vcall_direct_ic(dst, obj, args_slice) {
                    self.emit_vcall_direct_ic(dst, obj, method, args, ic_ptr, linear_offset);
                } else {
                    self.emit_vcall_helper(dst, obj, method, args, mta, ic_ptr, linear_offset);
                }
            }
        }
    }

    fn alloc_vcall_leaf_pic(&mut self) -> *const core::sync::atomic::AtomicU64 {
        use core::sync::atomic::AtomicU64;
        use z42_rs::engine::scalar::{VCALL_LEAF_PIC_EMPTY, VCALL_LEAF_PIC_SLOTS};
        let pic = Box::new([const { AtomicU64::new(VCALL_LEAF_PIC_EMPTY) }; VCALL_LEAF_PIC_SLOTS]);
        let ptr = pic.as_ptr();
        self.vcall_leaf_pics.push(pic);
        ptr
    }

    pub(super) fn emit_store_i64_dst(&mut self, dst_reg: u32, payload: CValue) {
        if self.promoted.get(dst_reg as usize).copied().unwrap_or(false) {
            write_promoted(self.builder, self.reg_types, dst_reg, payload);
        } else {
            let dst_addr = reg_addr(self.builder, self.regs_base, dst_reg);
            store_const_tag(self.builder, dst_addr, TAG_I64, payload);
        }
    }

    fn emit_vcall_leaf_pic_probe(
        &mut self,
        tid32: CValue,
        pic_ptr: *const core::sync::atomic::AtomicU64,
        hit_blk: Block,
        miss_blk: Block,
    ) {
        use z42_rs::engine::scalar::VCALL_LEAF_PIC_SLOTS;
        const _: () = assert!(VCALL_LEAF_PIC_SLOTS == 4);
        let flags = MemFlagsData::trusted();
        let pic_val = self.builder.ins().iconst(self.ptr, pic_ptr as i64);
        let check_23 = self.builder.create_block();
        self.builder.set_cold_block(check_23);

        // Hot fast path covers 1-type (monomorphic) and 2-type (bimorphic) sites with
        // a single branchless `select` over slots 0..2 (same 16B line, zero per-slot
        // branch mispredictions on 2-type sites). Slots are populated 0→1→2→3 and every
        // populated word has a non-zero opcode in bits 32..35, so `w != 0` guards against
        // `tid32 == 0` matching an empty slot (`VCALL_LEAF_PIC_EMPTY == 0`).
        let w0 = self.builder.ins().load(types::I64, flags, pic_val, 0);
        let w1 = self.builder.ins().load(types::I64, flags, pic_val, 8);
        let t0 = self.builder.ins().ireduce(types::I32, w0);
        let t1 = self.builder.ins().ireduce(types::I32, w1);
        let m0 = self.builder.ins().icmp(IntCC::Equal, t0, tid32);
        let m1 = self.builder.ins().icmp(IntCC::Equal, t1, tid32);
        let w01 = self.builder.ins().select(m0, w0, w1);
        let any01 = self.builder.ins().bor(m0, m1);
        let nz01 = self.builder.ins().icmp_imm_u(IntCC::NotEqual, w01, 0);
        let hit01 = self.builder.ins().band(any01, nz01);
        self.builder
            .ins()
            .brif(hit01, hit_blk, &[BlockArg::Value(w01)], check_23, &[]);

        // Cold 3-4 type polymorphic path: branchless `select` over slots 2..4.
        self.builder.switch_to_block(check_23);
        let w2 = self.builder.ins().load(types::I64, flags, pic_val, 16);
        let w3 = self.builder.ins().load(types::I64, flags, pic_val, 24);
        let t2 = self.builder.ins().ireduce(types::I32, w2);
        let t3 = self.builder.ins().ireduce(types::I32, w3);
        let m2 = self.builder.ins().icmp(IntCC::Equal, t2, tid32);
        let m3 = self.builder.ins().icmp(IntCC::Equal, t3, tid32);
        let w23 = self.builder.ins().select(m2, w2, w3);
        let any23 = self.builder.ins().bor(m2, m3);
        let nz23 = self.builder.ins().icmp_imm_u(IntCC::NotEqual, w23, 0);
        let hit23 = self.builder.ins().band(any23, nz23);
        self.builder
            .ins()
            .brif(hit23, hit_blk, &[BlockArg::Value(w23)], miss_blk, &[]);
    }

    /// Fast 1-compare 4-slot PIC probe when the expected 64-bit packed PIC word is a
    /// compile-time constant (e.g. primitive `i64` `PIC_OP_IDENTITY` or `PIC_OP_EQ_I64`,
    /// both with `literal == 0`). Checks slot 0 inline and falls back to a cold polymorphic
    /// scan over slots `1..4` before branching to `miss_blk`.
    fn emit_vcall_leaf_pic_exact_word(
        &mut self,
        want_word: u64,
        pic_ptr: *const core::sync::atomic::AtomicU64,
        hit_blk: Block,
        miss_blk: Block,
    ) {
        use z42_rs::engine::scalar::VCALL_LEAF_PIC_SLOTS;
        const _: () = assert!(VCALL_LEAF_PIC_SLOTS == 4);
        let flags = MemFlagsData::trusted();
        let pic_val = self.builder.ins().iconst(self.ptr, pic_ptr as i64);
        let want = self.builder.ins().iconst(types::I64, want_word as i64);
        let poly_blk = self.builder.create_block();
        self.builder.set_cold_block(poly_blk);

        let w0 = self.builder.ins().load(types::I64, flags, pic_val, 0);
        let m0 = self.builder.ins().icmp(IntCC::Equal, w0, want);
        self.builder.ins().brif(m0, hit_blk, &[], poly_blk, &[]);

        self.builder.switch_to_block(poly_blk);
        let w1 = self.builder.ins().load(types::I64, flags, pic_val, 8);
        let w2 = self.builder.ins().load(types::I64, flags, pic_val, 16);
        let w3 = self.builder.ins().load(types::I64, flags, pic_val, 24);
        let m1 = self.builder.ins().icmp(IntCC::Equal, w1, want);
        let m2 = self.builder.ins().icmp(IntCC::Equal, w2, want);
        let m3 = self.builder.ins().icmp(IntCC::Equal, w3, want);
        let m12 = self.builder.ins().bor(m1, m2);
        let any_poly = self.builder.ins().bor(m12, m3);
        self.builder
            .ins()
            .brif(any_poly, hit_blk, &[], miss_blk, &[]);
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_nullary_vcall_ic(
        &mut self,
        dst: u32,
        obj: u32,
        method: AbiStr,
        args: AbiU32Span,
        mta: AbiOpaqueSpan,
        ic_ptr: *const c_void,
        field_reader_entry_ptr: *const c_void,
        linear_offset: u32,
    ) {
        let cell = InlineCell::of_reg(self.reg_types, dst, self.layout);
        let has_field_ic = !field_reader_entry_ptr.is_null() && cell.is_some();
        let has_const_pic = !ic_ptr.is_null()
            && self
                .reg_types
                .get(dst as usize)
                .copied()
                .is_some_and(IrType::is_integer);
        if !has_field_ic && !has_const_pic {
            return self.emit_vcall_helper(dst, obj, method, args, mta, ic_ptr, linear_offset);
        }
        let pic_ptr = has_const_pic.then(|| self.alloc_vcall_leaf_pic());

        let prim_tid = self.layout.vcall_prim_i64_id;
        let has_prim_i64_pic =
            pic_ptr.is_some() && prim_tid != 0 && prim_tid != self.layout.unresolved_token;
        let prim_id_word =
            (prim_tid as u64) | (z42_rs::engine::scalar::PIC_OP_IDENTITY << 32);

        let slow = self.builder.create_block();
        let done = self.builder.create_block();
        let flags = MemFlagsData::trusted();

        let obj_prom_int = self.is_promoted(obj)
            && self
                .reg_types
                .get(obj as usize)
                .copied()
                .is_some_and(IrType::is_integer);
        if obj_prom_int {
            if let Some(pic_ptr) = pic_ptr.filter(|_| has_prim_i64_pic) {
                let recv_pay = read_promoted(self.builder, obj);
                let hit_blk = self.builder.create_block();
                self.emit_vcall_leaf_pic_exact_word(prim_id_word, pic_ptr, hit_blk, slow);

                self.builder.switch_to_block(hit_blk);
                self.emit_store_i64_dst(dst, recv_pay);
                self.builder.ins().jump(done, &[]);

                self.builder.switch_to_block(slow);
                self.builder.set_cold_block(slow);
                self.emit_vcall_leaf_helper(dst, obj, method, args, ic_ptr, linear_offset, pic_ptr);
                self.builder.ins().jump(done, &[]);
                self.builder.switch_to_block(done);
                return;
            }
            return self.emit_vcall_helper(dst, obj, method, args, mta, ic_ptr, linear_offset);
        }

        let forwarded = self.prev_tagged_reg.filter(|&(r, _, _)| r == obj);
        let (tag, fwd_payload) = if let Some((_, fwd_tag, fwd_pay)) = forwarded {
            (fwd_tag, Some(fwd_pay))
        } else {
            let obj_addr = reg_addr(self.builder, self.regs_base, obj);
            (load_tag(self.builder, obj_addr), None)
        };
        let is_obj = self
            .builder
            .ins()
            .icmp_imm_s(IntCC::Equal, tag, TAG_OBJECT as i64);
        let obj_blk = self.builder.create_block();
        let non_obj_blk = if has_prim_i64_pic {
            self.builder.create_block()
        } else {
            slow
        };
        self.builder
            .ins()
            .brif(is_obj, obj_blk, &[], non_obj_blk, &[]);
        self.builder.switch_to_block(obj_blk);

        let bits = match fwd_payload {
            Some(pay) => pay,
            None => {
                let obj_addr = reg_addr(self.builder, self.regs_base, obj);
                load_payload_i64(self.builder, obj_addr)
            }
        };
        let hdr = self
            .builder
            .ins()
            .band_imm_s(bits, self.layout.obj_handle_addr_mask as i64);
        let td = self
            .builder
            .ins()
            .load(types::I64, flags, hdr, self.layout.obj_type_desc_offset);
        let tid64 = self
            .builder
            .ins()
            .uload32(flags, td, self.layout.obj_type_id_offset);

        if let (true, Some(cell)) = (has_field_ic, cell) {
            let icp = self
                .builder
                .ins()
                .iconst(self.ptr, field_reader_entry_ptr as i64);
            let entry_word = self.builder.ins().load(types::I64, flags, icp, 0);
            let masked = self
                .builder
                .ins()
                .band_imm_s(entry_word, self.layout.field_ic_guard_mask as i64);
            let tid_hi = self.builder.ins().ishl_imm_u(tid64, 32);
            let want = self
                .builder
                .ins()
                .bor_imm_u(tid_hi, cell.ic_kind(self.layout) as i64);
            let ok = self.builder.ins().icmp(IntCC::Equal, masked, want);
            let field_hit = self.builder.create_block();
            let field_miss = if pic_ptr.is_some() {
                self.builder.create_block()
            } else {
                slow
            };
            self.builder
                .ins()
                .brif(ok, field_hit, &[], field_miss, &[]);

            self.builder.switch_to_block(field_hit);
            let shifted = self
                .builder
                .ins()
                .ushr_imm_u(entry_word, self.layout.field_loc_offset_shift as i64);
            let off = self.builder.ins().band_imm_u(shifted, 0xFFFF);
            let addr = self.builder.ins().iadd(hdr, off);
            match cell {
                InlineCell::Prim(fk) => self.emit_primitive_field_load(fk, addr, dst),
                InlineCell::Ref => {
                    let _ = self.emit_ref_field_load(addr, dst, slow);
                }
            }
            self.builder.ins().jump(done, &[]);

            if pic_ptr.is_some() {
                self.builder.switch_to_block(field_miss);
            }
        }

        if let Some(pic_ptr) = pic_ptr {
            let tid32 = self.builder.ins().ireduce(types::I32, tid64);
            let hit_blk = self.builder.create_block();
            self.builder.append_block_param(hit_blk, types::I64);
            let use_direct_ic = !ic_ptr.is_null() && self.can_emit_vcall_direct_ic(dst, obj, &[]);
            let leaf_miss = if use_direct_ic {
                self.builder.create_block()
            } else {
                slow
            };
            self.emit_vcall_leaf_pic_probe(tid32, pic_ptr, hit_blk, leaf_miss);
            if use_direct_ic {
                self.builder.set_cold_block(leaf_miss);
                self.builder.switch_to_block(leaf_miss);
                let dst_int = self
                    .reg_types
                    .get(dst as usize)
                    .copied()
                    .is_some_and(IrType::is_integer);
                let (expr_pic_ptr, direct_miss) = if dst_int {
                    let dm = self.builder.create_block();
                    let ep = self.emit_vcall_field_expr_pic_probe(dst, hdr, tid32, None, dm, done);
                    (ep, dm)
                } else {
                    (core::ptr::null(), leaf_miss)
                };
                if dst_int {
                    self.builder.set_cold_block(direct_miss);
                    self.builder.switch_to_block(direct_miss);
                }
                self.emit_vcall_direct_ic_with_tid(
                    dst,
                    obj,
                    method,
                    args,
                    ic_ptr,
                    linear_offset,
                    tid32,
                    pic_ptr,
                    expr_pic_ptr,
                    done,
                    true,
                );
            }

            self.builder.switch_to_block(hit_blk);
            let w = self.builder.block_params(hit_blk)[0];
            let lit = self.builder.ins().sshr_imm_s(w, 36);
            self.emit_store_i64_dst(dst, lit);
            self.builder.ins().jump(done, &[]);

            if has_prim_i64_pic {
                self.builder.switch_to_block(non_obj_blk);
                let is_i64 = self
                    .builder
                    .ins()
                    .icmp_imm_s(IntCC::Equal, tag, TAG_I64 as i64);
                self.continue_if(is_i64, slow);
                let recv_pay = match fwd_payload {
                    Some(pay) => pay,
                    None => {
                        let obj_addr = reg_addr(self.builder, self.regs_base, obj);
                        load_payload_i64(self.builder, obj_addr)
                    }
                };
                let prim_hit = self.builder.create_block();
                self.emit_vcall_leaf_pic_exact_word(prim_id_word, pic_ptr, prim_hit, slow);

                self.builder.switch_to_block(prim_hit);
                self.emit_store_i64_dst(dst, recv_pay);
                self.builder.ins().jump(done, &[]);
            }
        }

        self.builder.switch_to_block(slow);
        self.builder.set_cold_block(slow);
        if let Some(pic_ptr) = pic_ptr {
            self.emit_vcall_leaf_helper(dst, obj, method, args, ic_ptr, linear_offset, pic_ptr);
        } else {
            self.emit_vcall_helper(dst, obj, method, args, mta, ic_ptr, linear_offset);
        }
        self.builder.ins().jump(done, &[]);
        self.builder.switch_to_block(done);
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_unary_vcall_eq_pic(
        &mut self,
        dst: u32,
        obj: u32,
        arg0: u32,
        method: AbiStr,
        args: AbiU32Span,
        ic_ptr: *const c_void,
        linear_offset: u32,
    ) {
        let forward = self.local_i + 1 == self.slice_len
            && is_typed(self.reg_types, dst, IrType::Bool);
        let store_mem = !forward
            || self
                .bool_mem_needed
                .get(dst as usize)
                .copied()
                .unwrap_or(true);

        let prim_tid = self.layout.vcall_prim_i64_id;
        let prim_eq_word = (prim_tid as u64) | (z42_rs::engine::scalar::PIC_OP_EQ_I64 << 32);
        let pic_ptr = self.alloc_vcall_leaf_pic();
        let slow = self.builder.create_block();
        let done = self.builder.create_block();
        if forward {
            self.builder.append_block_param(done, types::I8);
        }

        const _: () = assert!(TAG_I64 == 0);
        let obj_prom_int = self.is_promoted(obj)
            && self
                .reg_types
                .get(obj as usize)
                .copied()
                .is_some_and(IrType::is_integer);
        let arg_prom_int = self.is_promoted(arg0)
            && self
                .reg_types
                .get(arg0 as usize)
                .copied()
                .is_some_and(IrType::is_integer);

        let (obj_tag_opt, obj_pay) = if obj_prom_int {
            (None, read_promoted(self.builder, obj))
        } else if let Some((_, fwd_tag, fwd_pay)) = self.prev_tagged_reg.filter(|&(r, _, _)| r == obj)
        {
            (Some(fwd_tag), fwd_pay)
        } else {
            let addr = reg_addr(self.builder, self.regs_base, obj);
            (Some(load_tag(self.builder, addr)), load_payload_i64(self.builder, addr))
        };

        let (arg_tag_opt, arg_pay) = if arg_prom_int {
            (None, read_promoted(self.builder, arg0))
        } else {
            let addr = reg_addr(self.builder, self.regs_base, arg0);
            (Some(load_tag(self.builder, addr)), load_payload_i64(self.builder, addr))
        };

        match (obj_tag_opt, arg_tag_opt) {
            (Some(ot), Some(at)) => {
                let both = self.builder.ins().bor(ot, at);
                let ok = self.builder.ins().icmp_imm_s(IntCC::Equal, both, 0);
                self.continue_if(ok, slow);
            }
            (Some(t), None) | (None, Some(t)) => {
                let ok = self.builder.ins().icmp_imm_s(IntCC::Equal, t, 0);
                self.continue_if(ok, slow);
            }
            (None, None) => {}
        }

        let hit_blk = self.builder.create_block();
        self.emit_vcall_leaf_pic_exact_word(prim_eq_word, pic_ptr, hit_blk, slow);

        self.builder.switch_to_block(hit_blk);
        let eq = self.builder.ins().icmp(IntCC::Equal, obj_pay, arg_pay);
        if store_mem {
            let eq64 = self.builder.ins().uextend(types::I64, eq);
            let dst_addr = reg_addr(self.builder, self.regs_base, dst);
            store_const_tag(self.builder, dst_addr, TAG_BOOL, eq64);
        }
        if forward {
            self.builder.ins().jump(done, &[BlockArg::Value(eq)]);
        } else {
            self.builder.ins().jump(done, &[]);
        }

        self.builder.switch_to_block(slow);
        self.builder.set_cold_block(slow);
        self.emit_vcall_leaf_helper(dst, obj, method, args, ic_ptr, linear_offset, pic_ptr);
        if forward {
            let dst_addr = reg_addr(self.builder, self.regs_base, dst);
            let slow_b = load_payload(self.builder, dst_addr, types::I8);
            self.builder.ins().jump(done, &[BlockArg::Value(slow_b)]);
        } else {
            self.builder.ins().jump(done, &[]);
        }
        self.builder.switch_to_block(done);
        if forward {
            let res = self.builder.block_params(done)[0];
            self.pending_br_cond = Some((dst, res));
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_unary_vcall_leaf_pic(
        &mut self,
        dst: u32,
        obj: u32,
        arg0: u32,
        method: AbiStr,
        args: AbiU32Span,
        mta: AbiOpaqueSpan,
        ic_ptr: *const c_void,
        linear_offset: u32,
    ) {
        use z42_rs::engine::scalar::{
            PIC_OP_ADD, PIC_OP_BIT_AND, PIC_OP_BIT_OR, PIC_OP_BIT_XOR, PIC_OP_MUL,
            PIC_OP_REVERSE_SUB,
        };
        let dst_ty = self.reg_types.get(dst as usize).copied();
        let arg_ty = self.reg_types.get(arg0 as usize).copied();
        if !ic_ptr.is_null()
            && dst_ty == Some(IrType::Bool)
            && arg_ty.is_some_and(|t| t.is_integer() || t == IrType::Unknown)
            && self.layout.vcall_prim_i64_id != 0
            && self.layout.vcall_prim_i64_id != self.layout.unresolved_token
        {
            return self.emit_unary_vcall_eq_pic(
                dst,
                obj,
                arg0,
                method,
                args,
                ic_ptr,
                linear_offset,
            );
        }
        let args_slice = unsafe { args.as_slice() };
        if !ic_ptr.is_null() && self.can_emit_vcall_direct_ic(dst, obj, args_slice) {
            if dst_ty == Some(IrType::F64) && arg_ty == Some(IrType::F64) {
                return self.emit_vcall_expr_specialized_pic(
                    dst,
                    obj,
                    arg0,
                    method,
                    args,
                    ic_ptr,
                    linear_offset,
                    super::call::VCallExprKind::F64Leaf,
                );
            }
            if dst_ty.is_some_and(IrType::is_integer) && arg_ty == Some(IrType::Str) {
                return self.emit_vcall_expr_specialized_pic(
                    dst,
                    obj,
                    arg0,
                    method,
                    args,
                    ic_ptr,
                    linear_offset,
                    super::call::VCallExprKind::StrLenConst,
                );
            }
            if dst_ty.is_some_and(IrType::is_integer)
                && matches!(arg_ty, Some(IrType::Ref | IrType::Unknown))
            {
                return self.emit_vcall_expr_specialized_pic(
                    dst,
                    obj,
                    arg0,
                    method,
                    args,
                    ic_ptr,
                    linear_offset,
                    super::call::VCallExprKind::ArgFieldConst,
                );
            }
        }
        if ic_ptr.is_null()
            || !dst_ty.is_some_and(IrType::is_integer)
            || !arg_ty.is_some_and(IrType::is_integer)
        {
            if !ic_ptr.is_null() && self.can_emit_vcall_direct_ic(dst, obj, args_slice) {
                return self.emit_vcall_direct_ic(dst, obj, method, args, ic_ptr, linear_offset);
            }
            return self.emit_vcall_helper(dst, obj, method, args, mta, ic_ptr, linear_offset);
        }

        let pic_ptr = self.alloc_vcall_leaf_pic();
        let slow = self.builder.create_block();
        let done = self.builder.create_block();
        let flags = MemFlagsData::trusted();

        const _: () = assert!(TAG_I64 == 0);
        let arg_prom = self.is_promoted(arg0);
        let forwarded = self.prev_tagged_reg.filter(|&(r, _, _)| r == obj);
        let (obj_tag, fwd_payload, obj_addr_opt) = if let Some((_, fwd_tag, fwd_pay)) = forwarded {
            (fwd_tag, Some(fwd_pay), None)
        } else {
            let obj_addr = reg_addr(self.builder, self.regs_base, obj);
            (load_tag(self.builder, obj_addr), None, Some(obj_addr))
        };
        let (tags_ok, x) = if arg_prom {
            let ok = self
                .builder
                .ins()
                .icmp_imm_s(IntCC::Equal, obj_tag, TAG_OBJECT as i64);
            self.continue_if(ok, slow);
            (ok, read_promoted(self.builder, arg0))
        } else {
            let arg_addr = reg_addr(self.builder, self.regs_base, arg0);
            let arg_tag = load_tag(self.builder, arg_addr);
            let obj_diff = self.builder.ins().bxor_imm_s(obj_tag, TAG_OBJECT as i64);
            let tag_mismatch = self.builder.ins().bor(obj_diff, arg_tag);
            let ok = self.builder.ins().icmp_imm_s(IntCC::Equal, tag_mismatch, 0);
            self.continue_if(ok, slow);
            (ok, load_payload_i64(self.builder, arg_addr))
        };
        let _ = tags_ok;

        let bits = match fwd_payload {
            Some(pay) => pay,
            None => load_payload_i64(
                self.builder,
                obj_addr_opt.expect("obj_addr loaded when not forwarded"),
            ),
        };
        let hdr = self
            .builder
            .ins()
            .band_imm_s(bits, self.layout.obj_handle_addr_mask as i64);
        let td = self
            .builder
            .ins()
            .load(types::I64, flags, hdr, self.layout.obj_type_desc_offset);
        let tid32 = self
            .builder
            .ins()
            .load(types::I32, flags, td, self.layout.obj_type_id_offset);

        let hit_blk = self.builder.create_block();
        self.builder.append_block_param(hit_blk, types::I64);
        let use_direct_ic = self.can_emit_vcall_direct_ic(dst, obj, args_slice);
        let leaf_miss = if use_direct_ic {
            self.builder.create_block()
        } else {
            slow
        };
        self.emit_vcall_leaf_pic_probe(tid32, pic_ptr, hit_blk, leaf_miss);
        if use_direct_ic {
            self.builder.set_cold_block(leaf_miss);
            self.builder.switch_to_block(leaf_miss);
            let direct_miss = self.builder.create_block();
            let expr_pic_ptr =
                self.emit_vcall_field_expr_pic_probe(dst, hdr, tid32, Some(x), direct_miss, done);
            self.builder.set_cold_block(direct_miss);
            self.builder.switch_to_block(direct_miss);
            self.emit_vcall_direct_ic_with_tid(
                dst,
                obj,
                method,
                args,
                ic_ptr,
                linear_offset,
                tid32,
                pic_ptr,
                expr_pic_ptr,
                done,
                true,
            );
        }

        self.builder.switch_to_block(hit_blk);
        let w = self.builder.block_params(hit_blk)[0];
        let lit = self.builder.ins().sshr_imm_s(w, 36);
        let op_shifted = self.builder.ins().ushr_imm_u(w, 32);
        let width = z42_rs::engine::scalar::PIC_ARITH_I32 as i64;
        let op = self.builder.ins().band_imm_u(op_shifted, width - 1);
        let is_add = self
            .builder
            .ins()
            .icmp_imm_u(IntCC::Equal, op, PIC_OP_ADD as i64);
        let add_blk = self.builder.create_block();
        let other_blk = self.builder.create_block();
        let store_blk = self.builder.create_block();
        self.builder.append_block_param(store_blk, types::I64);
        self.builder
            .ins()
            .brif(is_add, add_blk, &[], other_blk, &[]);

        self.builder.switch_to_block(add_blk);
        let sum = self.builder.ins().iadd(x, lit);
        self.builder
            .ins()
            .jump(store_blk, &[BlockArg::Value(sum)]);

        self.builder.switch_to_block(other_blk);
        self.builder.set_cold_block(other_blk);
        let is_rsub = self
            .builder
            .ins()
            .icmp_imm_u(IntCC::Equal, op, PIC_OP_REVERSE_SUB as i64);
        let rsub_blk = self.builder.create_block();
        let chk_mul = self.builder.create_block();
        self.builder.set_cold_block(rsub_blk);
        self.builder.set_cold_block(chk_mul);
        self.builder
            .ins()
            .brif(is_rsub, rsub_blk, &[], chk_mul, &[]);
        self.builder.switch_to_block(rsub_blk);
        let rsub_v = self.builder.ins().isub(lit, x);
        self.builder
            .ins()
            .jump(store_blk, &[BlockArg::Value(rsub_v)]);

        self.builder.switch_to_block(chk_mul);
        let is_mul = self
            .builder
            .ins()
            .icmp_imm_u(IntCC::Equal, op, PIC_OP_MUL as i64);
        let mul_blk = self.builder.create_block();
        let chk_and = self.builder.create_block();
        self.builder.set_cold_block(mul_blk);
        self.builder.set_cold_block(chk_and);
        self.builder
            .ins()
            .brif(is_mul, mul_blk, &[], chk_and, &[]);
        self.builder.switch_to_block(mul_blk);
        let mul_v = self.builder.ins().imul(x, lit);
        self.builder
            .ins()
            .jump(store_blk, &[BlockArg::Value(mul_v)]);

        self.builder.switch_to_block(chk_and);
        let is_and = self
            .builder
            .ins()
            .icmp_imm_u(IntCC::Equal, op, PIC_OP_BIT_AND as i64);
        let and_blk = self.builder.create_block();
        let chk_or = self.builder.create_block();
        self.builder.set_cold_block(and_blk);
        self.builder.set_cold_block(chk_or);
        self.builder
            .ins()
            .brif(is_and, and_blk, &[], chk_or, &[]);
        self.builder.switch_to_block(and_blk);
        let and_v = self.builder.ins().band(x, lit);
        self.builder
            .ins()
            .jump(store_blk, &[BlockArg::Value(and_v)]);

        self.builder.switch_to_block(chk_or);
        let is_or = self
            .builder
            .ins()
            .icmp_imm_u(IntCC::Equal, op, PIC_OP_BIT_OR as i64);
        let or_blk = self.builder.create_block();
        let chk_xor = self.builder.create_block();
        self.builder.set_cold_block(or_blk);
        self.builder.set_cold_block(chk_xor);
        self.builder
            .ins()
            .brif(is_or, or_blk, &[], chk_xor, &[]);
        self.builder.switch_to_block(or_blk);
        let or_v = self.builder.ins().bor(x, lit);
        self.builder
            .ins()
            .jump(store_blk, &[BlockArg::Value(or_v)]);

        self.builder.switch_to_block(chk_xor);
        let is_xor = self
            .builder
            .ins()
            .icmp_imm_u(IntCC::Equal, op, PIC_OP_BIT_XOR as i64);
        let xor_blk = self.builder.create_block();
        self.builder.set_cold_block(xor_blk);
        self.builder
            .ins()
            .brif(is_xor, xor_blk, &[], slow, &[]);
        self.builder.switch_to_block(xor_blk);
        let xor_v = self.builder.ins().bxor(x, lit);
        self.builder
            .ins()
            .jump(store_blk, &[BlockArg::Value(xor_v)]);

        self.builder.switch_to_block(store_blk);
        let res = self.builder.block_params(store_blk)[0];
        let narrow = self.builder.ins().band_imm_u(op_shifted, width);
        let lo = sign_extend_int32(self.builder, res);
        let res = self.builder.ins().select(narrow, lo, res);
        self.emit_store_i64_dst(dst, res);
        self.builder.ins().jump(done, &[]);

        self.builder.switch_to_block(slow);
        self.builder.set_cold_block(slow);
        self.emit_vcall_leaf_helper(dst, obj, method, args, ic_ptr, linear_offset, pic_ptr);
        self.builder.ins().jump(done, &[]);
        self.builder.switch_to_block(done);
    }

    fn emit_primitive_field_load(&mut self, cell: FieldPrim, addr: CValue, dst_reg: u32) {
        let flags = MemFlagsData::trusted();
        let offset = self.layout.obj_fields_offset;
        let raw = self.builder.ins().load(cell.load_ty, flags, addr, offset);
        let payload = match cell.ext {
            FieldExt::Sext => self.builder.ins().sextend(types::I64, raw),
            FieldExt::Uext => self.builder.ins().uextend(types::I64, raw),
            FieldExt::Keep | FieldExt::Float => raw,
        };
        if self.promoted.get(dst_reg as usize).copied().unwrap_or(false) {
            write_promoted(self.builder, self.reg_types, dst_reg, payload);
        } else {
            let dst = reg_addr(self.builder, self.regs_base, dst_reg);
            let tag = self.builder.ins().iconst(types::I8, cell.reg_tag);
            store_tagged(self.builder, dst, tag, payload);
        }
    }

    fn field_get_slow(
        &mut self,
        dst: u32,
        obj: u32,
        field_name: AbiStr,
        ic: *const c_void,
    ) {
        #[cfg(target_pointer_width = "64")]
        if matches!(unsafe { field_name.as_str() }, "Length" | "Count")
            && self
                .reg_types
                .get(dst as usize)
                .copied()
                .is_none_or(|t| t == IrType::Unknown || t.is_integer())
        {
            return self.emit_array_length(dst, obj, |cx| {
                cx.field_get_helper(dst, obj, field_name, ic)
            });
        }
        self.field_get_helper(dst, obj, field_name, ic);
        self.reload_promoted_dst(dst);
    }

    pub(super) fn emit_field_set(
        &mut self,
        obj: u32,
        val: u32,
        field_name: AbiStr,
        ic: *const c_void,
    ) {
        let barrier = self.barrier;
        let cell = InlineCell::of_reg(self.reg_types, val, self.layout)
            .filter(|_| !ic.is_null())
            .filter(|c| matches!(c, InlineCell::Prim(_)) || barrier.is_some());
        let Some(cell) = cell else {
            self.spill_promoted_reg(val);
            return self.field_set_helper(obj, val, field_name, ic);
        };

        let fast = cell_block(self.builder);
        let slow = self.builder.create_block();
        let done = self.builder.create_block();
        let name_str = unsafe { field_name.as_str() };
        self.enter_cell(obj, name_str, cell, ic, fast, slow);

        self.builder.switch_to_block(fast);
        let hdr = self.builder.block_params(fast)[0];
        let off = self.builder.block_params(fast)[1];
        let cell_addr = self.builder.ins().iadd(hdr, off);
        let flags = MemFlagsData::trusted();
        let fields_off = self.layout.obj_fields_offset;
        match cell {
            InlineCell::Prim(fk) => {
                if fk.ext == FieldExt::Float {
                    let v = load_f64(self.builder, self.promoted, self.regs_base, val);
                    self.builder.ins().store(flags, v, cell_addr, fields_off);
                } else {
                    let v64 = if self.is_promoted(val) {
                        read_promoted(self.builder, val)
                    } else {
                        let val_addr = reg_addr(self.builder, self.regs_base, val);
                        load_payload_i64(self.builder, val_addr)
                    };
                    let v = if fk.load_ty == types::I64 {
                        v64
                    } else {
                        self.builder.ins().ireduce(fk.load_ty, v64)
                    };
                    self.builder.ins().store(flags, v, cell_addr, fields_off);
                }
            }
            InlineCell::Ref => {
                if let Some((mode, promo)) = barrier {
                    let val_addr = reg_addr(self.builder, self.regs_base, val);
                    self.emit_ref_store(hdr, cell_addr, val_addr, mode, promo, slow);
                } else {
                    self.builder.ins().jump(slow, &[]);
                    self.builder.switch_to_block(slow);
                    self.field_set_helper(obj, val, field_name, ic);
                    self.builder.ins().jump(done, &[]);
                    self.builder.switch_to_block(done);
                    return;
                }
            }
        }
        self.builder.ins().jump(done, &[]);

        self.builder.switch_to_block(slow);
        self.spill_promoted_reg(val);
        self.field_set_helper(obj, val, field_name, ic);
        self.builder.ins().jump(done, &[]);
        self.builder.switch_to_block(done);
    }

    fn enter_cell(
        &mut self,
        obj: u32,
        field_name: &str,
        cell: InlineCell,
        ic: *const c_void,
        fast: Block,
        slow: Block,
    ) {
        let kind = cell.ic_kind(self.layout);
        if let Some(&(hdr, off)) = self.hoisted_fields.get(&(obj, field_name.to_string(), kind)) {
            let guard = self.builder.create_block();
            let missed = self.builder.ins().icmp_imm_s(IntCC::SignedLessThan, off, 0);
            self.builder.ins().brif(
                missed,
                guard,
                &[],
                fast,
                &[BlockArg::Value(hdr), BlockArg::Value(off)],
            );
            self.builder.switch_to_block(guard);
        }
        let cached_obj = self
            .prev_tagged_reg
            .filter(|(r, _, _)| *r == obj)
            .map(|(_, t, p)| (t, p));
        emit_guard_with_cached(
            self.builder,
            self.layout,
            self.ptr,
            self.regs_base,
            obj,
            cached_obj,
            ic,
            kind,
            4,
            fast,
            slow,
        );
    }

    fn emit_ref_store(
        &mut self,
        hdr: CValue,
        cell_addr: CValue,
        val_addr: CValue,
        mode: *const c_void,
        promo: *const c_void,
        slow: Block,
    ) {
        let flags = MemFlagsData::trusted();
        let vtag = load_tag(self.builder, val_addr);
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
        self.continue_unless(bad, slow);
        let payload = load_payload_i64(self.builder, val_addr);
        let tagged = self.builder.ins().bor(payload, kind);
        let zero = self.builder.ins().iconst(types::I64, 0);
        let word = self.builder.ins().select(kind, tagged, zero);
        let marking_addr = self
            .builder
            .ins()
            .iconst(self.ptr, self.layout.satb_marking_heaps_addr as i64);
        let marking = self.builder.ins().load(self.ptr, flags, marking_addr, 0);
        self.continue_unless(marking, slow);

        let store = self.builder.create_block();
        let check = self.builder.create_block();
        self.builder.ins().brif(kind, check, &[], store, &[]);
        self.builder.switch_to_block(check);
        let mode_addr = self.builder.ins().iconst(self.ptr, mode as i64);
        let mode_v = self.builder.ins().uload8(types::I32, flags, mode_addr, 0);
        let generational = self.builder.ins().icmp_imm_u(
            IntCC::Equal,
            mode_v,
            self.layout.gc_mode_generational as i64,
        );
        let owner_chk = self.builder.create_block();
        self.builder
            .ins()
            .brif(generational, owner_chk, &[], store, &[]);
        self.builder.switch_to_block(owner_chk);
        let promo_addr = self.builder.ins().iconst(self.ptr, promo as i64);
        let promo_v = self.builder.ins().uload8(types::I32, flags, promo_addr, 0);
        let tt = self
            .builder
            .ins()
            .uload8(types::I32, flags, hdr, self.layout.obj_type_tag_offset);
        let age = self.age_of(tt);
        let old = self
            .builder
            .ins()
            .icmp(IntCC::UnsignedGreaterThanOrEqual, age, promo_v);
        let remembered = self
            .builder
            .ins()
            .band_imm_u(tt, self.layout.obj_remembered_bit);
        let not_remembered = self.builder.ins().icmp_imm_u(IntCC::Equal, remembered, 0);
        let needs_value = self.builder.ins().band(old, not_remembered);
        let value_chk = self.builder.create_block();
        self.builder
            .ins()
            .brif(needs_value, value_chk, &[], store, &[]);

        self.builder.switch_to_block(value_chk);
        let is_array = self.builder.ins().icmp_imm_u(
            IntCC::Equal,
            kind,
            self.layout.ref_word_rk_array as i64,
        );
        self.continue_unless(is_array, slow);
        let vhdr = self
            .builder
            .ins()
            .band_imm_s(payload, self.layout.obj_handle_addr_mask as i64);
        let vtt = self
            .builder
            .ins()
            .uload8(types::I32, flags, vhdr, self.layout.obj_type_tag_offset);
        let vage = self.age_of(vtt);
        let young = self
            .builder
            .ins()
            .icmp(IntCC::UnsignedLessThan, vage, promo_v);
        self.builder.ins().brif(young, slow, &[], store, &[]);

        self.builder.switch_to_block(store);
        let addr = self
            .builder
            .ins()
            .iadd_imm_s(cell_addr, self.layout.obj_fields_offset as i64);
        if cfg!(target_arch = "x86_64") {
            self.builder.ins().store(flags, word, addr, 0);
        } else {
            self.builder.ins().atomic_store(flags, word, addr);
        }
    }

    pub(super) fn age_of(&mut self, tt: CValue) -> CValue {
        let shifted = self.builder.ins().ushr_imm_u(tt, self.layout.obj_age_shift);
        self.builder
            .ins()
            .band_imm_u(shifted, self.layout.obj_age_mask)
    }

    pub(super) fn continue_unless(&mut self, cond: CValue, otherwise: Block) {
        let next = self.builder.create_block();
        if self.in_cold_path {
            self.builder.set_cold_block(next);
        }
        self.builder.ins().brif(cond, otherwise, &[], next, &[]);
        self.builder.switch_to_block(next);
    }

    fn field_get_helper(
        &mut self,
        dst: u32,
        obj: u32,
        field_name: AbiStr,
        ic: *const c_void,
    ) {
        let d = self.ri(dst);
        let o = self.ri(obj);
        let (fp, fl) = self.span_val(field_name);
        let ic_val = self.builder.ins().iconst(self.ptr, ic as i64);
        let inst = self.builder.ins().call(
            self.hr_field_get,
            &[self.frame_val, self.ctx_val, d, o, fp, fl, ic_val],
        );
        let ret = self.builder.inst_results(inst)[0];
        self.check(ret);
    }

    fn field_set_helper(
        &mut self,
        obj: u32,
        val: u32,
        field_name: AbiStr,
        ic: *const c_void,
    ) {
        self.spill_promoted_reg(val);
        let o = self.ri(obj);
        let (fp, fl) = self.span_val(field_name);
        let v = self.ri(val);
        let ic_val = self.builder.ins().iconst(self.ptr, ic as i64);
        let inst = self.builder.ins().call(
            self.hr_field_set,
            &[self.frame_val, self.ctx_val, o, fp, fl, v, ic_val],
        );
        let ret = self.builder.inst_results(inst)[0];
        self.check(ret);
    }
}
