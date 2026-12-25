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
    let hdr = super::object_layout::mask_object_header(b, layout, bits);
    let tid = super::object_layout::load_object_type_id_u64(b, layout, hdr);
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

    pub(super) fn emit_ref_field_load(
        &mut self,
        cell_addr: CValue,
        dst: u32,
        slow: Block,
    ) -> (CValue, CValue) {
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
        let pc = self.current_linear_offset();
        emit_safepoint_check(
            self.builder,
            self.layout,
            self.ctx_val,
            self.frame_val,
            self.hr_check_safepoint_slow,
            pc,
        );
        self.builder.ins().jump(done, &[]);

        self.builder.switch_to_block(slow);
        self.emit_call_helper(dst, func, args, mta, method_id, token_ptr, linear_offset);
        self.builder.ins().jump(done, &[]);
        self.builder.switch_to_block(done);
    }

    pub(super) fn emit_primitive_field_load(&mut self, cell: FieldPrim, addr: CValue, dst_reg: u32) {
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
                    self.emit_object_field_ref_store(hdr, cell_addr, val_addr, mode, promo, slow);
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
