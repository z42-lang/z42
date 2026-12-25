//! Unified Cranelift GC write-barrier & ref-word packing emitters.
//!
//! Single choke point for all inline reference stores in `z42-jit`:
//! - object field stores (`field_ic.rs`),
//! - reference array element stores (`array.rs`),
//! - static reference cell stores (`static_field.rs`).

use core::ffi::c_void;
use cranelift_codegen::ir::condcodes::IntCC;
use cranelift_codegen::ir::{types, Block, InstBuilder, MemFlagsData, Value as CValue};

use super::ctx::TxCtx;
use super::reg_access::{load_payload_i64, load_tag};

/// Packed `RefWord` decomposition returned by [`TxCtx::emit_pack_ref_word_and_satb`].
pub(super) struct PackedRefWord {
    pub(super) kind: CValue,
    pub(super) payload: CValue,
    pub(super) word: CValue,
}

impl<'a, 'b> TxCtx<'a, 'b> {
    /// Extract the GC object age nibble from an object/array `type_tag` byte.
    pub(super) fn age_of(&mut self, tt: CValue) -> CValue {
        let shifted = self.builder.ins().ushr_imm_u(tt, self.layout.obj_age_shift);
        self.builder
            .ins()
            .band_imm_u(shifted, self.layout.obj_age_mask)
    }

    /// Pack a `Value` slot at `val_addr` into a tagged `RefWord` and guard against
    /// active SATB concurrent marking. Jumps to `slow` if the tag requires a runtime
    /// slow path or SATB marking is active.
    #[cfg(target_pointer_width = "64")]
    pub(super) fn emit_pack_ref_word_and_satb(
        &mut self,
        val_addr: CValue,
        check_tag_range: bool,
        slow: Block,
    ) -> PackedRefWord {
        let flags = MemFlagsData::trusted();
        let vtag = load_tag(self.builder, val_addr);
        if check_tag_range {
            let tag_ok = self.builder.ins().icmp_imm_u(IntCC::UnsignedLessThan, vtag, 32);
            self.continue_if(tag_ok, slow);
        }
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
        PackedRefWord {
            kind,
            payload,
            word,
        }
    }

    /// Emit the generational write-barrier fast-path check for storing a reference into
    /// a heap container (`owner_hdr`) and switch the builder into the ready-to-store block.
    ///
    /// When `allow_remembered_elision` is `true` (object fields), an already-remembered old
    /// owner skips the young-value check. Reference arrays pass `false` because large carded
    /// arrays require per-card dirtying on old->young writes.
    #[cfg(target_pointer_width = "64")]
    pub(super) fn emit_generational_ref_barrier(
        &mut self,
        owner_hdr: CValue,
        packed: &PackedRefWord,
        mode: *const c_void,
        promo: *const c_void,
        allow_remembered_elision: bool,
        slow: Block,
    ) {
        let flags = MemFlagsData::trusted();
        let store_blk = self.builder.create_block();
        let gen_chk = self.builder.create_block();
        self.builder
            .ins()
            .brif(packed.kind, gen_chk, &[], store_blk, &[]);

        self.builder.switch_to_block(gen_chk);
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
            .brif(generational, owner_chk, &[], store_blk, &[]);

        self.builder.switch_to_block(owner_chk);
        let promo_addr = self.builder.ins().iconst(self.ptr, promo as i64);
        let promo_v = self.builder.ins().uload8(types::I32, flags, promo_addr, 0);
        let tt = self.builder.ins().uload8(
            types::I32,
            flags,
            owner_hdr,
            self.layout.obj_type_tag_offset,
        );
        let age = self.age_of(tt);
        let old = self
            .builder
            .ins()
            .icmp(IntCC::UnsignedGreaterThanOrEqual, age, promo_v);
        let needs_value = if allow_remembered_elision {
            let remembered = self
                .builder
                .ins()
                .band_imm_u(tt, self.layout.obj_remembered_bit);
            let not_remembered = self.builder.ins().icmp_imm_u(IntCC::Equal, remembered, 0);
            self.builder.ins().band(old, not_remembered)
        } else {
            old
        };
        let value_chk = self.builder.create_block();
        if !allow_remembered_elision {
            self.builder.set_cold_block(value_chk);
        }
        self.builder
            .ins()
            .brif(needs_value, value_chk, &[], store_blk, &[]);

        self.builder.switch_to_block(value_chk);
        let is_array = self.builder.ins().icmp_imm_u(
            IntCC::Equal,
            packed.kind,
            self.layout.ref_word_rk_array as i64,
        );
        self.continue_unless(is_array, slow);
        let vhdr = self
            .builder
            .ins()
            .band_imm_s(packed.payload, self.layout.obj_handle_addr_mask as i64);
        let vtt = self
            .builder
            .ins()
            .uload8(types::I32, flags, vhdr, self.layout.obj_type_tag_offset);
        let vage = self.age_of(vtt);
        let young = self.builder.ins().icmp(IntCC::UnsignedLessThan, vage, promo_v);
        self.builder.ins().brif(young, slow, &[], store_blk, &[]);

        self.builder.switch_to_block(store_blk);
    }

    /// Emit a release-ordered `RefWord` store to `dst_addr` (plain store on x86-64 TSO,
    /// `atomic_store` on weak memory models).
    #[cfg(target_pointer_width = "64")]
    pub(super) fn emit_ref_word_release_store(&mut self, word: CValue, dst_addr: CValue) {
        let flags = MemFlagsData::trusted();
        if cfg!(target_arch = "x86_64") {
            self.builder.ins().store(flags, word, dst_addr, 0);
        } else {
            self.builder.ins().atomic_store(flags, word, dst_addr);
        }
    }

    /// Emit an inline reference store into an object field cell (`cell_addr + obj_fields_offset`).
    #[cfg(target_pointer_width = "64")]
    pub(super) fn emit_object_field_ref_store(
        &mut self,
        hdr: CValue,
        cell_addr: CValue,
        val_addr: CValue,
        mode: *const c_void,
        promo: *const c_void,
        slow: Block,
    ) {
        let packed = self.emit_pack_ref_word_and_satb(val_addr, false, slow);
        self.emit_generational_ref_barrier(hdr, &packed, mode, promo, true, slow);
        let addr = self
            .builder
            .ins()
            .iadd_imm_s(cell_addr, self.layout.obj_fields_offset as i64);
        self.emit_ref_word_release_store(packed.word, addr);
    }

    /// Emit an inline reference store into a static field cell via CAS.
    #[cfg(target_pointer_width = "64")]
    pub(super) fn emit_static_ref_store(&mut self, cell: CValue, val_addr: CValue, slow: Block) {
        let flags = MemFlagsData::trusted();
        let packed = self.emit_pack_ref_word_and_satb(val_addr, false, slow);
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
        let seen = self
            .builder
            .ins()
            .atomic_cas(flags, tag_addr, w0, packed.word);
        let raced = self.builder.ins().icmp(IntCC::NotEqual, seen, w0);
        self.continue_unless(raced, slow);
    }
}
