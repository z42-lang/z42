//! `TxCtx` — per-block translation context threaded through every instruction handler.

use super::*;
use core::ffi::c_void;
use cranelift_codegen::ir::{Block, FuncRef, Value};
use z42_rs::engine::layout::VmLayout;
use z42_rs::engine::ir::{
    AbiOpaqueSpan, AbiStr, AbiU16Span, AbiU32Span, IrAuxSite, IrCallSite, IrType, IrVCallSite,
};

pub(super) struct TxCtx<'a, 'b> {
    pub(super) builder: &'a mut FunctionBuilder<'b>,
    pub(super) cache: &'a mut RegCache<'b>,
    pub(super) func_name: &'a str,
    pub(super) reg_types: &'a [IrType],
    pub(super) blocks: &'a [z42_rs::engine::ir::IrBlock],
    pub(super) insns: &'a [IrInsn],
    pub(super) exceptions: &'a [z42_rs::engine::ir::IrException],
    pub(super) pred_counts: &'a [u32],
    pub(super) skipped_blocks: &'a mut [bool],
    pub(super) allow_if_convert: bool,
    pub(super) call_sites: &'a [IrCallSite],
    pub(super) vcall_sites: &'a [IrVCallSite],
    pub(super) aux_sites: &'a [IrAuxSite],
    pub(super) strs: &'a [AbiStr],
    pub(super) layout: &'a VmLayout,
    pub(super) ics: &'a mut crate::ic::IcArena,
    pub(super) rodata: Option<&'a mut dyn crate::rodata::RodataEmitter>,
    pub(super) barrier: Option<(*const c_void, *const c_void)>,
    pub(super) promoted: &'a [bool],
    pub(super) promoted_liveness: &'a super::liveness::PromotedLiveness,
    pub(super) live_scratch: &'a mut Vec<u64>,
    pub(super) reg_reads: &'a [bool],
    pub(super) reg_defs: &'a [u32],
    pub(super) first_local: u32,
    pub(super) max_reg: u32,
    pub(super) cl_blocks: &'a [Block],
    pub(super) regs_base: Value,
    pub(super) frame_val: Value,
    pub(super) ctx_val: Value,
    pub(super) ptr: cranelift_codegen::ir::Type,
    pub(super) block_idx: usize,
    pub(super) catch_info: Option<(Block, u32)>,
    pub(super) catch_chain: &'a [(Block, u32, Option<(AbiStr, *const c_void)>)],
    pub(super) hoisted_arrays: &'a mut std::collections::HashMap<u32, (Value, Value, Value)>,
    pub(super) hoisted_fields: &'a mut super::field_ic::HoistedFields,
    pub(super) hoisted_ref_arrays: &'a mut std::collections::HashMap<u32, (Value, Value, Value)>,
    pub(super) scoped_hoists: &'a mut super::hoist::ScopedHoists,
    pub(super) hoist_preheaders: &'a [bool],
    pub(super) hr_array_ref_data: FuncRef,
    // Imported helper FuncRefs
    pub(super) hr_const_i32: FuncRef,
    pub(super) hr_const_i64: FuncRef,
    pub(super) hr_const_f64: FuncRef,
    pub(super) hr_const_bool: FuncRef,
    pub(super) hr_const_char: FuncRef,
    pub(super) hr_const_null: FuncRef,
    pub(super) hr_const_str: FuncRef,
    pub(super) hr_copy: FuncRef,
    pub(super) hr_add: FuncRef,
    pub(super) hr_sub: FuncRef,
    pub(super) hr_mul: FuncRef,
    pub(super) hr_div: FuncRef,
    pub(super) hr_rem: FuncRef,
    pub(super) hr_eq: FuncRef,
    pub(super) hr_ne: FuncRef,
    pub(super) hr_lt: FuncRef,
    pub(super) hr_le: FuncRef,
    pub(super) hr_gt: FuncRef,
    pub(super) hr_ge: FuncRef,
    pub(super) hr_and: FuncRef,
    pub(super) hr_or: FuncRef,
    pub(super) hr_not: FuncRef,
    pub(super) hr_neg: FuncRef,
    pub(super) hr_bit_and: FuncRef,
    pub(super) hr_bit_or: FuncRef,
    pub(super) hr_bit_xor: FuncRef,
    pub(super) hr_bit_not: FuncRef,
    pub(super) hr_shl: FuncRef,
    pub(super) hr_shr: FuncRef,
    pub(super) hr_eq_str: FuncRef,
    pub(super) hr_str_index_of: FuncRef,
    pub(super) hr_add_str: FuncRef,
    pub(super) hr_to_str_u64: FuncRef,
    pub(super) hr_add_str_u64: FuncRef,
    pub(super) hr_str_concat: FuncRef,
    pub(super) hr_to_str: FuncRef,
    pub(super) hr_call: FuncRef,
    pub(super) hr_call_append: FuncRef,
    pub(super) hr_call_direct: FuncRef,
    pub(super) hr_call_mta: FuncRef,
    pub(super) hr_direct_call_post_cold: FuncRef,
    /// Reusable direct-call `(sig_jit_fn, nf_slot)` prepared once in the function prologue.
    /// Addresses (`fs_addr`, `slab_addr`, `nf_addr`) are materialized inside the call site so
    /// hot loops that never take a cold direct-call fallback pay zero register pressure.
    pub(super) direct_call_ctx: Option<(cranelift_codegen::ir::SigRef, cranelift_codegen::ir::StackSlot)>,
    pub(super) in_cold_path: bool,
    pub(super) in_loop: &'a [bool],
    pub(super) is_throw_block: &'a [bool],
    pub(super) allow_non_loop_direct_calls: bool,
    pub(super) hr_builtin: FuncRef,
    pub(super) hr_capture_direct_suspend: FuncRef,
    pub(super) hr_native_module: FuncRef,
    pub(super) hr_array_new: FuncRef,
    pub(super) hr_array_new_zeroed_fast: FuncRef,
    pub(super) hr_str_from_utf8_fast: FuncRef,
    pub(super) hr_array_new_lit: FuncRef,
    pub(super) hr_array_get: FuncRef,
    #[cfg_attr(target_pointer_width = "64", allow(dead_code))]
    pub(super) hr_array_data: FuncRef,
    pub(super) hr_array_set: FuncRef,
    pub(super) hr_array_len: FuncRef,
    pub(super) hr_obj_new: FuncRef,
    pub(super) hr_obj_new_ctorless_fast: FuncRef,
    pub(super) hr_obj_new_plain_alloc_fast: FuncRef,
    pub(super) hr_obj_new_direct: FuncRef,
    pub(super) hr_typeof: FuncRef,
    pub(super) hr_field_get: FuncRef,
    pub(super) hr_field_set: FuncRef,
    pub(super) hr_vcall: FuncRef,
    pub(super) hr_vcall_leaf: FuncRef,
    pub(super) hr_vcall_direct: FuncRef,
    pub(super) hr_vcall_mta: FuncRef,
    pub(super) hr_is_instance: FuncRef,
    pub(super) hr_is_instance_ic: FuncRef,
    pub(super) hr_as_cast: FuncRef,
    pub(super) hr_as_cast_ic: FuncRef,
    pub(super) hr_static_get: FuncRef,
    pub(super) hr_static_set: FuncRef,
    pub(super) hr_struct_alloc: FuncRef,
    pub(super) hr_struct_alloc_fast: FuncRef,
    pub(super) hr_struct_copy: FuncRef,
    pub(super) hr_struct_copy_dynamic: FuncRef,
    pub(super) hr_struct_field_get_prim: FuncRef,
    pub(super) hr_struct_field_get_fast: FuncRef,
    pub(super) hr_struct_field_get_scalar: FuncRef,
    pub(super) hr_struct_field_set_prim: FuncRef,
    pub(super) hr_struct_field_set_fast: FuncRef,
    pub(super) hr_struct_field_set_scalar: FuncRef,
    pub(super) hr_load_local_addr: FuncRef,
    pub(super) hr_load_elem_addr: FuncRef,
    pub(super) hr_load_field_addr: FuncRef,
    pub(super) hr_pin_ptr: FuncRef,
    pub(super) hr_unpin_ptr: FuncRef,
    pub(super) hr_get_bool: FuncRef,
    pub(super) hr_throw: FuncRef,
    pub(super) hr_install_catch: FuncRef,
    pub(super) hr_install_local_catch: FuncRef,
    pub(super) hr_match_catch_type: FuncRef,
    pub(super) hr_load_fn: FuncRef,
    pub(super) hr_mk_clos: FuncRef,
    pub(super) hr_call_indirect: FuncRef,
    pub(super) hr_default_of: FuncRef,
    pub(super) hr_method_type_arg: FuncRef,
    pub(super) hr_load_method_witness: FuncRef,
    pub(super) hr_method_struct_alloc: FuncRef,
    pub(super) hr_method_default: FuncRef,
    pub(super) hr_convert: FuncRef,
    pub(super) hr_check_safepoint_slow: FuncRef,
    pub(super) hr_fatal_pending: FuncRef,
    pub(super) bool_mem_needed: &'a [bool],
    pub(super) addr_taken_regs: &'a [bool],
    pub(super) may_hold_ref: &'a [bool],
    pub(super) dom_int_consts: &'a super::analysis::DominatingIntConsts,
    pub(super) block_int_consts: &'a mut [Option<i64>],
    pub(super) pending_br_cond: Option<(u32, Value)>,
    pub(super) pending_tagged_reg: Option<(u32, Value, Value)>,
    pub(super) prev_tagged_reg: Option<(u32, Value, Value)>,
    pub(super) next_field_obj: Option<u32>,
    pub(super) slice_len: usize,
    pub(super) local_i: usize,
    pub(super) next_is_legacy_suspend: bool,
    pub(super) bce_active: Option<(&'a super::bce::BceLoop, &'a [u32])>,
    pub(super) bce_pre_target: Option<(&'a super::bce::BceLoop, Block, Vec<u32>)>,
    pub(super) bce_back_target: Option<Block>,
    pub(super) unit_step_safepoint_reg: Option<u32>,
}

impl<'a, 'b> TxCtx<'a, 'b> {
    #[inline]
    pub(super) fn is_aot(&self) -> bool {
        self.rodata.is_some()
    }

    #[inline]
    pub(super) fn current_linear_offset(&self) -> u32 {
        ((self.block_idx as u32) << 16) | ((self.local_i as u32) & 0xffff)
    }

    #[inline]
    pub(super) fn is_bce_checked(&self, arr: u32, idx: u32) -> bool {
        let Some((bce, active_extra)) = self.bce_active else {
            return false;
        };
        idx == bce.idx_reg
            && self.local_i < bce.step_pos
            && (arr == bce.bound_arr || active_extra.contains(&arr))
    }

    #[inline]
    pub(super) fn known_int_const(&self, reg: u32) -> Option<i64> {
        self.block_int_consts
            .get(reg as usize)
            .copied()
            .flatten()
            .or_else(|| self.dom_int_consts.lookup(reg, self.block_idx, self.local_i))
    }

    #[inline]
    pub(super) fn ri(&mut self, r: u32) -> Value {
        self.builder.ins().iconst(types::I32, r as i64)
    }

    #[inline]
    pub(super) fn span_val(&mut self, s: AbiStr) -> (Value, Value) {
        let slen = self.builder.ins().iconst(types::I64, s.len as i64);
        if s.len == 0 || s.ptr.is_null() {
            let zero = self.builder.ins().iconst(self.ptr, 0);
            return (zero, slen);
        }
        if let Some(ro) = self.rodata.as_deref_mut() {
            let bytes = unsafe { core::slice::from_raw_parts(s.ptr, s.len) };
            if let Ok(gv) = ro.intern_bytes(self.builder.func, bytes) {
                return (self.builder.ins().symbol_value(self.ptr, gv), slen);
            }
        }
        let sptr = self.builder.ins().iconst(self.ptr, s.ptr as i64);
        (sptr, slen)
    }

    #[inline]
    pub(super) fn path_span_val(&mut self, p: AbiU16Span) -> (Value, Value) {
        let plen = self.builder.ins().iconst(types::I64, p.len as i64);
        if p.len == 0 || p.ptr.is_null() {
            let zero = self.builder.ins().iconst(self.ptr, 0);
            return (zero, plen);
        }
        if let Some(ro) = self.rodata.as_deref_mut() {
            let slice = unsafe { core::slice::from_raw_parts(p.ptr, p.len) };
            if let Ok(gv) = ro.intern_u16_slice(self.builder.func, slice) {
                return (self.builder.ins().symbol_value(self.ptr, gv), plen);
            }
        }
        let pptr = self.builder.ins().iconst(self.ptr, p.ptr as i64);
        (pptr, plen)
    }

    #[inline]
    pub(super) fn reg_span_val(&mut self, r: AbiU32Span) -> (Value, Value) {
        let rlen = self.builder.ins().iconst(types::I64, r.len as i64);
        if r.len == 0 || r.ptr.is_null() {
            let zero = self.builder.ins().iconst(self.ptr, 0);
            return (zero, rlen);
        }
        if let Some(ro) = self.rodata.as_deref_mut() {
            let slice = unsafe { core::slice::from_raw_parts(r.ptr, r.len) };
            if let Ok(gv) = ro.intern_u32_slice(self.builder.func, slice) {
                return (self.builder.ins().symbol_value(self.ptr, gv), rlen);
            }
        }
        let rptr = self.builder.ins().iconst(self.ptr, r.ptr as i64);
        (rptr, rlen)
    }

    #[inline]
    pub(super) fn opaque_span_val(&mut self, o: AbiOpaqueSpan) -> (Value, Value) {
        let optr = self.builder.ins().iconst(self.ptr, o.ptr as i64);
        let olen = self.builder.ins().iconst(types::I64, o.len as i64);
        (optr, olen)
    }

    #[inline]
    pub(super) fn kind_to_value_tag_table(&mut self) -> Value {
        if let Some(ro) = self.rodata.as_deref_mut() {
            let gv = ro.kind_to_value_tag_gv(self.builder.func);
            return self.builder.ins().symbol_value(self.ptr, gv);
        }
        self.builder
            .ins()
            .iconst(self.ptr, self.layout.kind_to_value_tag_ptr as i64)
    }

    #[inline]
    pub(super) fn prim_kind_to_value_tag_table(&mut self) -> Value {
        if let Some(ro) = self.rodata.as_deref_mut() {
            let gv = ro.prim_kind_to_value_tag_gv(self.builder.func);
            return self.builder.ins().symbol_value(self.ptr, gv);
        }
        self.builder
            .ins()
            .iconst(self.ptr, self.layout.prim_kind_to_value_tag_ptr as i64)
    }

    #[inline]
    pub(super) fn value_tag_to_kind_table(&mut self) -> Value {
        if let Some(ro) = self.rodata.as_deref_mut() {
            let gv = ro.value_tag_to_kind_gv(self.builder.func);
            return self.builder.ins().symbol_value(self.ptr, gv);
        }
        self.builder
            .ins()
            .iconst(self.ptr, self.layout.value_tag_to_kind_ptr as i64)
    }

    #[inline]
    pub(super) fn satb_marking_heaps_addr(&mut self) -> Value {
        if let Some(ro) = self.rodata.as_deref_mut() {
            let gv = ro.satb_marking_slot_gv(self.builder.func);
            let slot = self.builder.ins().symbol_value(self.ptr, gv);
            return self
                .builder
                .ins()
                .load(self.ptr, MemFlagsData::trusted(), slot, 0);
        }
        self.builder
            .ins()
            .iconst(self.ptr, self.layout.satb_marking_heaps_addr as i64)
    }

    #[inline]
    pub(super) fn is_promoted(&self, reg: u32) -> bool {
        self.promoted.get(reg as usize).copied().unwrap_or(false)
    }

    #[inline]
    pub(super) fn promoted_tag(&self, reg: u32) -> u8 {
        if self.reg_types.get(reg as usize).copied() == Some(IrType::F64) {
            TAG_F64
        } else {
            TAG_I64
        }
    }

    /// Returns true when `reg` is an unwritten parameter slot (`reg < first_local` with
    /// zero definitions in the function body), so `frame.regs[reg]` already holds the exact
    /// caller-supplied `Value` (tag + payload) for the entire invocation.
    #[inline]
    pub(super) fn is_readonly_param(&self, reg: u32) -> bool {
        reg < self.first_local && self.reg_defs.get(reg as usize).copied().unwrap_or(1) == 0
    }

    /// Spill a single 2C-promoted Cranelift `Variable` into its `frame.regs[reg]` slot
    /// before a helper call that reads `frame.regs[reg]`. No-op if `reg` is not promoted
    /// or is a read-only parameter (whose memory slot already holds the caller's `Value`).
    #[inline]
    pub(super) fn spill_promoted_reg(&mut self, reg: u32) {
        if self.is_promoted(reg) && !self.is_readonly_param(reg) {
            let val = read_promoted(self.builder, reg);
            let addr = reg_addr(self.builder, self.regs_base, reg);
            let tag = self.promoted_tag(reg);
            store_const_tag(self.builder, addr, tag, val);
        }
    }

    /// Spill every unique 2C-promoted register in `regs` before a helper call that reads
    /// them from `frame.regs`.
    #[inline]
    pub(super) fn spill_promoted_regs_slice(&mut self, regs: &[u32]) {
        for (i, &r) in regs.iter().enumerate() {
            if self.is_promoted(r) && !self.is_readonly_param(r) && !regs[..i].contains(&r) {
                self.spill_promoted_reg(r);
            }
        }
    }

    /// Reload a 2C-promoted destination register from `frame.regs[dst]` after a helper
    /// call wrote its result into memory. No-op if `dst` is not promoted.
    #[inline]
    pub(super) fn reload_promoted_dst(&mut self, dst: u32) {
        if self.is_promoted(dst) {
            let addr = reg_addr(self.builder, self.regs_base, dst);
            let val = if is_typed(self.reg_types, dst, IrType::F64) {
                load_payload(self.builder, addr, types::F64)
            } else {
                load_payload_i64(self.builder, addr)
            };
            write_promoted(self.builder, self.reg_types, dst, val);
        }
    }

    /// Materialize live 2C-promoted Cranelift `Variable`s into `frame.regs` so
    /// continuation capture (`capture_native_suspend`) sees current scalar values
    /// without forcing dead single-block temporaries live across the entire CFG.
    pub(super) fn spill_promoted_regs(&mut self) {
        self.promoted_liveness.live_after(
            self.block_idx,
            self.local_i,
            self.blocks,
            self.insns,
            self.exceptions,
            self.call_sites,
            self.vcall_sites,
            self.aux_sites,
            self.promoted,
            self.live_scratch,
        );
        for (wi, &word) in self.live_scratch.iter().enumerate() {
            let mut m = word;
            while m != 0 {
                let bit = m.trailing_zeros() as usize;
                m &= m - 1;
                let r = (wi * 64 + bit) as u32;
                if self.is_readonly_param(r) {
                    continue;
                }
                let val = read_promoted(self.builder, r);
                let addr = reg_addr(self.builder, self.regs_base, r);
                let tag = self.promoted_tag(r);
                store_const_tag(self.builder, addr, tag, val);
            }
        }
    }

    pub(super) fn continue_if(&mut self, cond: Value, otherwise: Block) {
        let next = self.builder.create_block();
        if self.in_cold_path {
            self.builder.set_cold_block(next);
        }
        self.builder.ins().brif(cond, next, &[], otherwise, &[]);
        self.builder.switch_to_block(next);
    }

    #[inline]
    pub(super) fn check(&mut self, ret: Value) {
        let ok_blk = self.builder.create_block();
        let exc_blk = self.builder.create_block();
        self.builder.ins().brif(ret, exc_blk, &[], ok_blk, &[]);
        self.builder.switch_to_block(exc_blk);
        let is_suspend = self.builder.ins().icmp_imm_s(IntCC::Equal, ret, 2);
        let susp_blk = self.builder.create_block();
        let err_or_catch_blk = self.builder.create_block();
        self.builder
            .ins()
            .brif(is_suspend, susp_blk, &[], err_or_catch_blk, &[]);
        self.builder.switch_to_block(susp_blk);
        let two = self.builder.ins().iconst(types::I8, 2);
        self.builder.ins().return_(&[two]);
        self.builder.switch_to_block(err_or_catch_blk);
        let is_internal = self.builder.ins().icmp_imm_s(IntCC::Equal, ret, 4);
        let internal_blk = self.builder.create_block();
        let catch_blk = self.builder.create_block();
        self.builder
            .ins()
            .brif(is_internal, internal_blk, &[], catch_blk, &[]);
        self.builder.switch_to_block(internal_blk);
        let four = self.builder.ins().iconst(types::I8, 4);
        self.builder.ins().return_(&[four]);
        self.builder.switch_to_block(catch_blk);
        self.dispatch_to_catch_or_return(self.hr_install_catch);
        self.builder.switch_to_block(ok_blk);
    }

    /// Check status returned by `Call`, `VCall`, `CallIndirect`, or non-legacy `Builtin`.
    /// When `next_is_legacy_suspend` is true, status `2` falls through to the adjacent
    /// `__async_suspend`/`__sync_await`; otherwise the cold `ret == 2` block spills promoted
    /// registers and captures the frame directly before unwinding with `JIT_STATUS_SUSPEND`.
    #[inline]
    pub(super) fn check_call_site(&mut self, ret: Value, dst: u32) {
        let ok_blk = self.builder.create_block();
        let exc_blk = self.builder.create_block();
        self.builder.set_cold_block(exc_blk);
        self.builder.ins().brif(ret, exc_blk, &[], ok_blk, &[]);
        self.builder.switch_to_block(exc_blk);
        self.check_call_site_nonzero(ret, dst, ok_blk);
        self.builder.switch_to_block(ok_blk);
    }

    pub(super) fn check_call_site_nonzero(&mut self, ret: Value, dst: u32, ok_blk: Block) {
        let is_suspend = self.builder.ins().icmp_imm_s(IntCC::Equal, ret, 2);
        let susp_blk = self.builder.create_block();
        let err_or_catch_blk = self.builder.create_block();
        self.builder.set_cold_block(susp_blk);
        self.builder.set_cold_block(err_or_catch_blk);
        self.builder
            .ins()
            .brif(is_suspend, susp_blk, &[], err_or_catch_blk, &[]);
        self.builder.switch_to_block(susp_blk);
        if self.next_is_legacy_suspend {
            self.builder.ins().jump(ok_blk, &[]);
        } else {
            self.spill_promoted_regs();
            let b_val = self.builder.ins().iconst(types::I32, self.block_idx as i64);
            let i_val = self.builder.ins().iconst(types::I32, self.local_i as i64);
            let d_val = self.ri(dst);
            let inst = self.builder.ins().call(
                self.hr_capture_direct_suspend,
                &[self.frame_val, self.ctx_val, b_val, i_val, d_val],
            );
            let cap_rc = self.builder.inst_results(inst)[0];
            self.builder.ins().return_(&[cap_rc]);
        }
        self.builder.switch_to_block(err_or_catch_blk);
        let is_internal = self.builder.ins().icmp_imm_s(IntCC::Equal, ret, 4);
        let internal_blk = self.builder.create_block();
        let catch_blk = self.builder.create_block();
        self.builder.set_cold_block(internal_blk);
        self.builder.set_cold_block(catch_blk);
        self.builder
            .ins()
            .brif(is_internal, internal_blk, &[], catch_blk, &[]);
        self.builder.switch_to_block(internal_blk);
        let four = self.builder.ins().iconst(types::I8, 4);
        self.builder.ins().return_(&[four]);
        self.builder.switch_to_block(catch_blk);
        self.dispatch_to_catch_or_return(self.hr_install_catch);
    }

    pub(super) fn dispatch_to_catch_or_return(&mut self, install: FuncRef) {
        if self.catch_info.is_some() || !self.catch_chain.is_empty() {
            let inst = self
                .builder
                .ins()
                .call(self.hr_fatal_pending, &[self.frame_val, self.ctx_val]);
            let fatal = self.builder.inst_results(inst)[0];
            let out_blk = self.builder.create_block();
            let go_blk = self.builder.create_block();
            self.builder.ins().brif(fatal, out_blk, &[], go_blk, &[]);
            self.builder.switch_to_block(out_blk);
            let four = self.builder.ins().iconst(types::I8, 4);
            self.builder.ins().return_(&[four]);
            self.builder.switch_to_block(go_blk);
        }
        if let Some((catch_cl, catch_reg)) = self.catch_info {
            let creg = self.ri(catch_reg);
            self.builder
                .ins()
                .call(install, &[self.frame_val, self.ctx_val, creg]);
            self.builder.ins().jump(catch_cl, &[]);
        } else if !self.catch_chain.is_empty() {
            let mut closed_by_wildcard = false;
            let chain: Vec<(Block, u32, Option<(AbiStr, *const c_void)>)> =
                self.catch_chain.to_vec();
            for (catch_cl, catch_reg, ty) in chain {
                match ty {
                    None => {
                        let creg = self.ri(catch_reg);
                        self.builder
                            .ins()
                            .call(install, &[self.frame_val, self.ctx_val, creg]);
                        self.builder.ins().jump(catch_cl, &[]);
                        closed_by_wildcard = true;
                        break;
                    }
                    Some((t_span, key)) => {
                        let (tptr, tlen) = self.span_val(t_span);
                        let kp = self.builder.ins().iconst(self.ptr, key as i64);
                        let inst = self.builder.ins().call(
                            self.hr_match_catch_type,
                            &[self.frame_val, self.ctx_val, tptr, tlen, kp],
                        );
                        let m = self.builder.inst_results(inst)[0];
                        let take_blk = self.builder.create_block();
                        let next_blk = self.builder.create_block();
                        self.builder.ins().brif(m, take_blk, &[], next_blk, &[]);
                        self.builder.switch_to_block(take_blk);
                        let creg = self.ri(catch_reg);
                        self.builder
                            .ins()
                            .call(install, &[self.frame_val, self.ctx_val, creg]);
                        self.builder.ins().jump(catch_cl, &[]);
                        self.builder.switch_to_block(next_blk);
                    }
                }
            }
            if !closed_by_wildcard {
                let one = self.builder.ins().iconst(types::I8, 1);
                self.builder.ins().return_(&[one]);
            }
        } else {
            let one = self.builder.ins().iconst(types::I8, 1);
            self.builder.ins().return_(&[one]);
        }
    }

    pub(super) fn emit_int_divrem(
        &mut self,
        dst: u32,
        a: u32,
        b: u32,
        hr_fn: FuncRef,
        is_div: bool,
        unsigned: bool,
    ) {
        let ai = load_int(self.builder, self.cache, self.promoted, self.regs_base, a);
        let bi = load_int(self.builder, self.cache, self.promoted, self.regs_base, b);
        self.cache.flush(self.builder, self.regs_base);
        let danger = if unsigned {
            self.builder.ins().icmp_imm_s(IntCC::Equal, bi, 0)
        } else {
            let bp1 = self.builder.ins().iadd_imm_s(bi, 1);
            self.builder
                .ins()
                .icmp_imm_s(IntCC::UnsignedLessThanOrEqual, bp1, 1)
        };
        let a_prom = self.promoted.get(a as usize).copied().unwrap_or(false);
        let b_prom = self.promoted.get(b as usize).copied().unwrap_or(false);
        let d_prom = self.promoted.get(dst as usize).copied().unwrap_or(false);

        let cold_blk = self.builder.create_block();
        let fast_blk = self.builder.create_block();
        let fast32_blk = self.builder.create_block();
        let wide64_blk = self.builder.create_block();
        let done_blk = self.builder.create_block();
        self.builder.set_cold_block(cold_blk);
        self.builder.set_cold_block(wide64_blk);
        self.builder.ins().brif(danger, cold_blk, &[], fast_blk, &[]);

        self.builder.switch_to_block(cold_blk);
        if a_prom {
            let a_addr = reg_addr(self.builder, self.regs_base, a);
            store_const_tag(self.builder, a_addr, TAG_I64, ai);
        }
        if b_prom && b != a {
            let b_addr = reg_addr(self.builder, self.regs_base, b);
            store_const_tag(self.builder, b_addr, TAG_I64, bi);
        }
        let d = self.ri(dst);
        let av = self.ri(a);
        let bv = self.ri(b);
        let cinst = self
            .builder
            .ins()
            .call(hr_fn, &[self.frame_val, self.ctx_val, d, av, bv]);
        let cret = self.builder.inst_results(cinst)[0];
        self.check(cret);
        if d_prom {
            let d_addr = reg_addr(self.builder, self.regs_base, dst);
            let q_cold = load_payload_i64(self.builder, d_addr);
            write_promoted(self.builder, self.reg_types, dst, q_cold);
        }
        self.builder.ins().jump(done_blk, &[]);

        // Fast 32-bit unsigned division (`div r32`) when both operands fit in [0, 2^31 - 1]
        // (signed) or [0, 2^32 - 1] (unsigned); x86-64 32-bit division is ~3-5x faster than 64-bit.
        self.builder.switch_to_block(fast_blk);
        let combined = self.builder.ins().bor(ai, bi);
        let hi_shift = if unsigned { 32 } else { 31 };
        let hi_bits = self.builder.ins().ushr_imm_u(combined, hi_shift);
        let fits_u32 = self.builder.ins().icmp_imm_u(IntCC::Equal, hi_bits, 0);
        self.builder
            .ins()
            .brif(fits_u32, fast32_blk, &[], wide64_blk, &[]);

        self.builder.switch_to_block(fast32_blk);
        let a32 = self.builder.ins().ireduce(types::I32, ai);
        let b32 = self.builder.ins().ireduce(types::I32, bi);
        let q32 = if is_div {
            self.builder.ins().udiv(a32, b32)
        } else {
            self.builder.ins().urem(a32, b32)
        };
        let q_fast = self.builder.ins().uextend(types::I64, q32);
        if d_prom {
            write_promoted(self.builder, self.reg_types, dst, q_fast);
        } else {
            let d_addr = reg_addr(self.builder, self.regs_base, dst);
            store_const_tag(self.builder, d_addr, TAG_I64, q_fast);
        }
        self.builder.ins().jump(done_blk, &[]);

        self.builder.switch_to_block(wide64_blk);
        let q = match (is_div, unsigned) {
            (true, false) => self.builder.ins().sdiv(ai, bi),
            (false, false) => self.builder.ins().srem(ai, bi),
            (true, true) => self.builder.ins().udiv(ai, bi),
            (false, true) => self.builder.ins().urem(ai, bi),
        };
        if d_prom {
            write_promoted(self.builder, self.reg_types, dst, q);
        } else {
            let d_addr = reg_addr(self.builder, self.regs_base, dst);
            store_const_tag(self.builder, d_addr, TAG_I64, q);
        }
        self.builder.ins().jump(done_blk, &[]);
        self.builder.switch_to_block(done_blk);
    }

    pub(super) fn lookup_hoisted_array(&self, arr: u32) -> Option<(Value, Value, Value)> {
        self.hoisted_arrays
            .get(&arr)
            .copied()
            .or_else(|| self.scoped_hoists.get_array(arr, self.block_idx))
    }

    pub(super) fn lookup_hoisted_ref_array(&self, arr: u32) -> Option<(Value, Value, Value)> {
        self.hoisted_ref_arrays
            .get(&arr)
            .copied()
            .or_else(|| self.scoped_hoists.get_ref_array(arr, self.block_idx))
    }
}
