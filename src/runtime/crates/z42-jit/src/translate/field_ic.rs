//! Native monomorphic field IC: `FieldGet` / `FieldSet`, direct scalar getters,
//! and virtual scalar field readers.

use super::ctx::TxCtx;
use super::reg_access::TAG_OBJECT;
use super::*;
use core::ffi::c_void;
use cranelift_codegen::ir::{Block, BlockArg, Value as CValue};
use z42_abi::layout::VmLayout;
use z42_abi::ir::{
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
        (is_typed(rt, reg, IrType::Ref) || is_typed(rt, reg, IrType::Str))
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
    hit: Block,
    miss: Block,
) {
    let flags = MemFlagsData::trusted();
    let addr = reg_addr(b, regs_base, obj);
    let tag = load_tag(b, addr);
    let is_obj = b
        .ins()
        .icmp_imm_s(IntCC::Equal, tag, TAG_OBJECT as i64);
    let next = b.create_block();
    b.ins().brif(is_obj, next, &[], miss, &[]);
    b.switch_to_block(next);
    let bits = load_payload_i64(b, addr);
    let hdr = b
        .ins()
        .band_imm_s(bits, layout.obj_handle_addr_mask as i64);
    let td = b
        .ins()
        .load(types::I64, flags, hdr, layout.obj_type_desc_offset);
    let tid = b.ins().uload32(flags, td, layout.obj_type_id_offset);
    let icp = b.ins().iconst(ptr, entry as i64);
    let entry_word = b.ins().load(types::I64, flags, icp, 0);
    let masked = b
        .ins()
        .band_imm_s(entry_word, layout.field_ic_guard_mask as i64);
    let tid_hi = b.ins().ishl_imm_u(tid, 32);
    let want = b.ins().bor_imm_u(tid_hi, kind as i64);
    let ok = b.ins().icmp(IntCC::Equal, masked, want);
    let shifted = b
        .ins()
        .ushr_imm_u(entry_word, layout.field_loc_offset_shift as i64);
    let off = b.ins().band_imm_u(shifted, 0xFFFF);
    b.ins().brif(
        ok,
        hit,
        &[BlockArg::Value(hdr), BlockArg::Value(off)],
        miss,
        &[],
    );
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
            && self.hoisted_arrays.contains_key(&obj)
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
        self.enter_cell(obj, name_str, cell, ic, fast, slow);

        self.builder.switch_to_block(fast);
        let hdr = self.builder.block_params(fast)[0];
        let off = self.builder.block_params(fast)[1];
        let cell_addr = self.builder.ins().iadd(hdr, off);
        let flags = MemFlagsData::trusted();
        let fields_off = self.layout.obj_fields_offset;
        match cell {
            InlineCell::Prim(fk) => self.emit_primitive_field_load(fk, cell_addr, dst),
            InlineCell::Ref => {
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
            }
        }
        self.builder.ins().jump(done, &[]);

        self.builder.switch_to_block(slow);
        self.field_get_slow(dst, obj, field_name, ic);
        self.builder.ins().jump(done, &[]);
        self.builder.switch_to_block(done);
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
        let Some(cell) = field_prim_kind(self.reg_types, dst, self.layout) else {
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
            cell.field_tag,
            fast,
            slow,
        );
        self.builder.switch_to_block(fast);
        let hdr = self.builder.block_params(fast)[0];
        let off = self.builder.block_params(fast)[1];
        let addr = self.builder.ins().iadd(hdr, off);
        self.emit_primitive_field_load(cell, addr, dst);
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
    pub(super) fn emit_virtual_field_read(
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
        if !FIELD_IC_SUPPORTED
            || args.len != 0
            || mta.len != 0
            || field_reader_entry_ptr.is_null()
        {
            return self.emit_vcall_helper(dst, obj, method, args, mta, ic_ptr, linear_offset);
        }
        let Some(cell) = field_prim_kind(self.reg_types, dst, self.layout) else {
            return self.emit_vcall_helper(dst, obj, method, args, mta, ic_ptr, linear_offset);
        };
        let fast = cell_block(self.builder);
        let slow = self.builder.create_block();
        let done = self.builder.create_block();
        emit_guard(
            self.builder,
            self.layout,
            self.ptr,
            self.regs_base,
            obj,
            field_reader_entry_ptr,
            cell.field_tag,
            fast,
            slow,
        );
        self.builder.switch_to_block(fast);
        let hdr = self.builder.block_params(fast)[0];
        let off = self.builder.block_params(fast)[1];
        let addr = self.builder.ins().iadd(hdr, off);
        self.emit_primitive_field_load(cell, addr, dst);
        self.builder.ins().jump(done, &[]);

        self.builder.switch_to_block(slow);
        self.emit_vcall_helper(dst, obj, method, args, mta, ic_ptr, linear_offset);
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
            self.builder.def_var(Variable::from_u32(dst_reg), payload);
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
        let val_addr = reg_addr(self.builder, self.regs_base, val);
        let flags = MemFlagsData::trusted();
        let fields_off = self.layout.obj_fields_offset;
        match cell {
            InlineCell::Prim(fk) => {
                if fk.ext == FieldExt::Float {
                    let v = load_payload(self.builder, val_addr, types::F64);
                    self.builder.ins().store(flags, v, cell_addr, fields_off);
                } else {
                    let v64 = load_payload_i64(self.builder, val_addr);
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
        emit_guard(
            self.builder,
            self.layout,
            self.ptr,
            self.regs_base,
            obj,
            ic,
            kind,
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

    fn age_of(&mut self, tt: CValue) -> CValue {
        let shifted = self.builder.ins().ushr_imm_u(tt, self.layout.obj_age_shift);
        self.builder
            .ins()
            .band_imm_u(shifted, self.layout.obj_age_mask)
    }

    pub(super) fn continue_unless(&mut self, cond: CValue, otherwise: Block) {
        let next = self.builder.create_block();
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
