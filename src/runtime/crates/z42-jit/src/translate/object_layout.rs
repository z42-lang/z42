//! Shared 64-bit `ScriptObject` header decoding and `TypeId` loading helpers for Cranelift IR.

use cranelift_codegen::ir::condcodes::IntCC;
use cranelift_codegen::ir::{types, Block, InstBuilder, MemFlagsData, Value as CValue};
use cranelift_frontend::FunctionBuilder;
use z42_rs::engine::layout::VmLayout;

use super::ctx::TxCtx;
use super::reg_access::{load_payload_i64, load_tag, TAG_OBJECT};

/// Mask a tagged `ScriptObject` handle payload into its raw 48-bit header pointer.
#[inline]
pub(super) fn mask_object_header(
    builder: &mut FunctionBuilder,
    layout: &VmLayout,
    obj_bits: CValue,
) -> CValue {
    builder
        .ins()
        .band_imm_s(obj_bits, layout.obj_handle_addr_mask as i64)
}

/// Load an object's `TypeId` as a zero-extended `i64` from its raw header pointer.
#[inline]
pub(super) fn load_object_type_id_u64(
    builder: &mut FunctionBuilder,
    layout: &VmLayout,
    hdr: CValue,
) -> CValue {
    let flags = MemFlagsData::trusted();
    let td = builder
        .ins()
        .load(types::I64, flags, hdr, layout.obj_type_desc_offset);
    builder.ins().uload32(flags, td, layout.obj_type_id_offset)
}

/// Load an object's `TypeId` as an `i32` from its raw header pointer.
#[inline]
pub(super) fn load_object_type_id_i32(
    builder: &mut FunctionBuilder,
    layout: &VmLayout,
    hdr: CValue,
) -> CValue {
    let flags = MemFlagsData::trusted();
    let td = builder
        .ins()
        .load(types::I64, flags, hdr, layout.obj_type_desc_offset);
    builder
        .ins()
        .load(types::I32, flags, td, layout.obj_type_id_offset)
}

impl<'a, 'b> TxCtx<'a, 'b> {
    /// Guard that `obj_addr` holds `TAG_OBJECT`, decode its header pointer, and load
    /// its `TypeId` as `i32`. Jumps to `slow` on tag mismatch.
    pub(super) fn guard_object_header_and_tid_i32(
        &mut self,
        obj_addr: CValue,
        slow: Block,
    ) -> (CValue, CValue) {
        let tag = load_tag(self.builder, obj_addr);
        let is_obj = self
            .builder
            .ins()
            .icmp_imm_s(IntCC::Equal, tag, TAG_OBJECT as i64);
        self.continue_if(is_obj, slow);
        let obj_bits = load_payload_i64(self.builder, obj_addr);
        let hdr = mask_object_header(self.builder, &self.layout, obj_bits);
        let tid = load_object_type_id_i32(self.builder, &self.layout, hdr);
        (hdr, tid)
    }
}
