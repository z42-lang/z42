//! Native `StaticGet` / `StaticSet`: barrier epoch check + direct cell access.

use super::ctx::TxCtx;
use super::*;
use core::ffi::c_void;
use cranelift_codegen::ir::{Block, Value as CValue};
use z42_rs::engine::ir::{AbiStr, IrType};

const STATIC_INLINE_SUPPORTED: bool = cfg!(target_pointer_width = "64");

#[derive(Clone, Copy)]
enum StaticStore {
    Prim {
        reg_tag: u8,
        kind: u64,
        payload_ty: types::Type,
    },
    Ref,
}

impl StaticStore {
    fn of_reg(rt: &[IrType], reg: u32) -> Option<StaticStore> {
        let (reg_tag, kind, payload_ty) = match rt.get(reg as usize)? {
            IrType::I8
            | IrType::I16
            | IrType::I32
            | IrType::I64
            | IrType::U8
            | IrType::U16
            | IrType::U32
            | IrType::U64 => (TAG_I64, 1, types::I64),
            IrType::F64 => (TAG_F64, 2, types::I64),
            IrType::Bool => (TAG_BOOL, 3, types::I8),
            IrType::Char => (TAG_CHAR, 4, types::I32),
            IrType::Ref | IrType::Str => return Some(StaticStore::Ref),
            _ => return None,
        };
        Some(StaticStore::Prim {
            reg_tag,
            kind,
            payload_ty,
        })
    }
}

impl<'a, 'b> TxCtx<'a, 'b> {
    fn static_site(
        &self,
        field_id: u32,
        cell_ptr: *const c_void,
        epoch_ptr: *const c_void,
    ) -> Option<(*const c_void, *const c_void)> {
        if !STATIC_INLINE_SUPPORTED
            || field_id == self.layout.unresolved_token
            || cell_ptr.is_null()
            || epoch_ptr.is_null()
        {
            return None;
        }
        Some((cell_ptr, epoch_ptr))
    }

    fn emit_static_gate(&mut self, cell: CValue, epoch: *const c_void, slow: Block) {
        let flags = MemFlagsData::trusted();
        let epoch_addr = self.builder.ins().iconst(self.ptr, epoch as i64);
        let current = self.builder.ins().load(types::I32, flags, epoch_addr, 0);
        let ready_addr = self
            .builder
            .ins()
            .iadd_imm_s(cell, self.layout.static_ready_offset as i64);
        let ready = self.builder.ins().atomic_load(types::I32, flags, ready_addr);
        let stale = self.builder.ins().icmp(IntCC::NotEqual, ready, current);
        self.continue_unless(stale, slow);
    }

    pub(super) fn emit_static_get(
        &mut self,
        dst: u32,
        field: AbiStr,
        field_id: u32,
        cell_ptr: *const c_void,
        epoch_ptr: *const c_void,
    ) {
        let Some((cell, epoch)) = self.static_site(field_id, cell_ptr, epoch_ptr) else {
            return self.static_get_helper(dst, field, field_id);
        };
        let flags = MemFlagsData::trusted();
        let [slow, ref_blk, marker_blk, prim_blk, done] =
            std::array::from_fn(|_| self.builder.create_block());
        let cell_v = self.builder.ins().iconst(self.ptr, cell as i64);
        self.emit_static_gate(cell_v, epoch, slow);

        let tag_addr = self
            .builder
            .ins()
            .iadd_imm_s(cell_v, self.layout.static_tag_offset as i64);
        let raw = self.builder.ins().atomic_load(types::I64, flags, tag_addr);
        let dst_addr = reg_addr(self.builder, self.regs_base, dst);
        let kind = self
            .builder
            .ins()
            .band_imm_u(raw, self.layout.ref_word_kind_mask as i64);
        self.builder.ins().brif(kind, ref_blk, &[], marker_blk, &[]);

        self.builder.switch_to_block(ref_blk);
        if self.is_promoted(dst) {
            self.builder.ins().jump(slow, &[]);
        } else {
            let table = self
                .builder
                .ins()
                .iconst(self.ptr, self.layout.kind_to_value_tag_ptr as i64);
            let tag_at = self.builder.ins().iadd(table, kind);
            let tag = self.builder.ins().load(types::I8, flags, tag_at, 0);
            let tag_w = self.builder.ins().uextend(types::I32, tag);
            let slow_tag = self.builder.ins().icmp_imm_u(
                IntCC::Equal,
                tag_w,
                self.layout.ref_word_slow_path_tag as i64,
            );
            self.continue_unless(slow_tag, slow);
            let payload = self
                .builder
                .ins()
                .band_imm_s(raw, !(self.layout.ref_word_kind_mask as i64));
            store_tagged(self.builder, dst_addr, tag, payload);
            self.builder.ins().jump(done, &[]);
        }

        self.builder.switch_to_block(marker_blk);
        let unset = self.builder.ins().icmp_imm_u(IntCC::Equal, raw, 0);
        let null_flag = self
            .builder
            .ins()
            .band_imm_u(raw, self.layout.tparam_null_flag as i64);
        let unset_w = self.builder.ins().uextend(types::I64, unset);
        let nullish = self.builder.ins().bor(unset_w, null_flag);
        self.builder.ins().brif(nullish, slow, &[], prim_blk, &[]);
        self.builder.switch_to_block(prim_blk);
        let k = self.builder.ins().ushr_imm_u(raw, 4);
        let k = self.builder.ins().band_imm_u(k, 0xF);
        let ptable = self
            .builder
            .ins()
            .iconst(self.ptr, self.layout.prim_kind_to_value_tag_ptr as i64);
        let ptag_at = self.builder.ins().iadd(ptable, k);
        let ptag = self.builder.ins().load(types::I8, flags, ptag_at, 0);
        if self.is_promoted(dst) {
            let expected_tag = self.promoted_tag(dst);
            let wrong_tag = self
                .builder
                .ins()
                .icmp_imm_u(IntCC::NotEqual, ptag, expected_tag as i64);
            self.continue_unless(wrong_tag, slow);
            let load_ty = if expected_tag == TAG_F64 {
                types::F64
            } else {
                types::I64
            };
            let val = self
                .builder
                .ins()
                .load(load_ty, flags, cell_v, self.layout.static_payload_offset);
            self.builder.def_var(Variable::from_u32(dst), val);
        } else {
            let bits = self
                .builder
                .ins()
                .load(types::I64, flags, cell_v, self.layout.static_payload_offset);
            store_tagged(self.builder, dst_addr, ptag, bits);
        }
        self.builder.ins().jump(done, &[]);

        self.builder.switch_to_block(slow);
        self.static_get_helper(dst, field, field_id);
        self.builder.ins().jump(done, &[]);
        self.builder.switch_to_block(done);
    }

    pub(super) fn emit_static_set(
        &mut self,
        val: u32,
        field: AbiStr,
        field_id: u32,
        cell_ptr: *const c_void,
        epoch_ptr: *const c_void,
    ) {
        let site = self
            .static_site(field_id, cell_ptr, epoch_ptr)
            .zip(StaticStore::of_reg(self.reg_types, val));
        let Some(((cell, epoch), store)) = site else {
            return self.static_set_helper(val, field, field_id);
        };
        let slow = self.builder.create_block();
        let done = self.builder.create_block();
        let cell_v = self.builder.ins().iconst(self.ptr, cell as i64);
        self.emit_static_gate(cell_v, epoch, slow);
        match store {
            StaticStore::Prim {
                reg_tag,
                kind,
                payload_ty,
            } => self.emit_static_prim_store(cell_v, val, reg_tag, kind, payload_ty, slow),
            StaticStore::Ref => {
                let val_addr = reg_addr(self.builder, self.regs_base, val);
                self.emit_static_ref_store(cell_v, val_addr, slow);
            }
        }
        self.builder.ins().jump(done, &[]);

        self.builder.switch_to_block(slow);
        self.static_set_helper(val, field, field_id);
        self.builder.ins().jump(done, &[]);
        self.builder.switch_to_block(done);
    }

    fn emit_static_prim_store(
        &mut self,
        cell: CValue,
        val: u32,
        reg_tag: u8,
        kind: u64,
        payload_ty: types::Type,
        slow: Block,
    ) {
        let flags = MemFlagsData::trusted();
        let promoted = self.is_promoted(val);
        let val_addr = (!promoted).then(|| reg_addr(self.builder, self.regs_base, val));
        if let Some(addr) = val_addr {
            let vtag = load_tag(self.builder, addr);
            let other_tag = self
                .builder
                .ins()
                .icmp_imm_u(IntCC::NotEqual, vtag, reg_tag as i64);
            self.continue_unless(other_tag, slow);
        }
        let w0 = self
            .builder
            .ins()
            .load(types::I64, flags, cell, self.layout.static_tag_offset);
        let other_kind = self.builder.ins().icmp_imm_u(
            IntCC::NotEqual,
            w0,
            z42_rs::engine::layout::tparam_prim_word(kind) as i64,
        );
        self.continue_unless(other_kind, slow);
        let bits = if promoted {
            let raw = self.builder.use_var(Variable::from_u32(val));
            if self.promoted_tag(val) == TAG_F64 {
                self.builder.ins().bitcast(types::I64, MemFlagsData::new(), raw)
            } else {
                raw
            }
        } else {
            let addr = val_addr.unwrap_or_else(|| reg_addr(self.builder, self.regs_base, val));
            let raw = load_payload(self.builder, addr, payload_ty);
            if payload_ty == types::I64 {
                raw
            } else {
                self.builder.ins().uextend(types::I64, raw)
            }
        };
        self.builder
            .ins()
            .store(flags, bits, cell, self.layout.static_payload_offset);
    }

    fn emit_static_ref_store(&mut self, cell: CValue, val_addr: CValue, slow: Block) {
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
        let tag_addr = self
            .builder
            .ins()
            .iadd_imm_s(cell, self.layout.static_tag_offset as i64);
        let w0 = self.builder.ins().load(types::I64, flags, tag_addr, 0);
        let old_kind = self
            .builder
            .ins()
            .band_imm_u(w0, self.layout.ref_word_kind_mask as i64);
        let is_unset = self.builder.ins().icmp_imm_u(IntCC::Equal, w0, 0);
        let is_direct = self.builder.ins().icmp_imm_u(IntCC::NotEqual, old_kind, 0);
        let not_boxed = self.builder.ins().icmp_imm_u(
            IntCC::NotEqual,
            old_kind,
            self.layout.ref_word_rk_boxed_value as i64,
        );
        let direct = self.builder.ins().band(is_direct, not_boxed);
        let ok = self.builder.ins().bor(is_unset, direct);
        let not_ok = self.builder.ins().icmp_imm_u(IntCC::Equal, ok, 0);
        self.continue_unless(not_ok, slow);
        let seen = self.builder.ins().atomic_cas(flags, tag_addr, w0, word);
        let raced = self.builder.ins().icmp(IntCC::NotEqual, seen, w0);
        self.continue_unless(raced, slow);
    }

    fn static_get_helper(&mut self, dst: u32, field: AbiStr, field_id: u32) {
        let d = self.ri(dst);
        let (fp, fl) = self.span_val(field);
        let id_val = self.builder.ins().iconst(types::I32, field_id as i64);
        let inst = self.builder.ins().call(
            self.hr_static_get,
            &[self.frame_val, self.ctx_val, d, id_val, fp, fl],
        );
        let ret = self.builder.inst_results(inst)[0];
        self.check(ret);
        self.reload_promoted_dst(dst);
    }

    fn static_set_helper(&mut self, val: u32, field: AbiStr, field_id: u32) {
        self.spill_promoted_reg(val);
        let v = self.ri(val);
        let (fp, fl) = self.span_val(field);
        let id_val = self.builder.ins().iconst(types::I32, field_id as i64);
        let inst = self.builder.ins().call(
            self.hr_static_set,
            &[self.frame_val, self.ctx_val, id_val, v, fp, fl],
        );
        let ret = self.builder.inst_results(inst)[0];
        self.check(ret);
    }
}
