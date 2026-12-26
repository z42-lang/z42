//! Native inline monomorphic `GuardedFieldGet` IC (tag-guarded field getter / tag predicate).

use super::ctx::TxCtx;
use super::field_ic::FIELD_IC_SUPPORTED;
use super::reg_access::TAG_OBJECT;
use super::*;
use core::ffi::c_void;
use cranelift_codegen::ir::Block;
use z42_rs::engine::ir::{AbiOpaqueSpan, AbiStr, AbiU32Span, IrType};

impl<'a, 'b> TxCtx<'a, 'b> {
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
