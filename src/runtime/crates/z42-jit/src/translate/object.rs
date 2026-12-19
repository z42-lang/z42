//! Object new/typeof/field/vcall/is-instance/as-cast/static translation.

use super::ctx::TxCtx;
use super::*;
use core::ffi::c_void;
use z42_rs::engine::ir::{AbiOpaqueSpan, AbiStr, AbiU32Span, IrAuxSite, IrInsn};

impl<'a, 'b> TxCtx<'a, 'b> {
    pub(super) fn tr_object(&mut self, instr: &IrInsn) -> Result<(), String> {
        match *instr {
            IrInsn::ObjNew { dst, site } => {
                let IrAuxSite::ObjNew {
                    class_name,
                    ctor_name,
                    args,
                    object_args_raw,
                    site_ptr,
                    ctor_known,
                    ..
                } = self.aux_sites[site as usize]
                else {
                    return Err("tr_object: invalid ObjNew site".to_string());
                };
                let args_slice = unsafe { args.as_slice() };
                self.spill_promoted_regs_slice(args_slice);
                if args_slice.is_empty()
                    && object_args_raw.is_null()
                    && !site_ptr.is_null()
                    && (ctor_known & 2) == 0
                {
                    let dst_addr = reg_addr(self.builder, self.regs_base, dst);
                    let cmv = self.builder.ins().iconst(self.ptr, site_ptr as i64);
                    let fast = self.builder.ins().call(
                        self.hr_obj_new_ctorless_fast,
                        &[self.ctx_val, cmv, dst_addr],
                    );
                    let fast_rc = self.builder.inst_results(fast)[0];
                    let hit = self.builder.ins().icmp_imm_s(IntCC::Equal, fast_rc, 0);
                    let slow_blk = self.builder.create_block();
                    self.builder.set_cold_block(slow_blk);
                    let done_blk = self.builder.create_block();
                    self.builder.ins().brif(hit, done_blk, &[], slow_blk, &[]);
                    self.builder.switch_to_block(slow_blk);
                    let d = self.ri(dst);
                    let (cp, cl) = self.span_val(class_name);
                    let (kp, kl) = self.span_val(ctor_name);
                    let (ap, al) = self.reg_span_val(args);
                    let tap = self.builder.ins().iconst(self.ptr, object_args_raw as i64);
                    let ckv = self.builder.ins().iconst(types::I8, ctor_known as i64);
                    let inst = self.builder.ins().call(
                        self.hr_obj_new,
                        &[
                            self.frame_val,
                            self.ctx_val,
                            d,
                            cp,
                            cl,
                            kp,
                            kl,
                            ap,
                            al,
                            tap,
                            cmv,
                            ckv,
                        ],
                    );
                    let ret = self.builder.inst_results(inst)[0];
                    self.check(ret);
                    self.builder.ins().jump(done_blk, &[]);
                    self.builder.switch_to_block(done_blk);
                } else {
                    let d = self.ri(dst);
                    let (cp, cl) = self.span_val(class_name);
                    let (kp, kl) = self.span_val(ctor_name);
                    let (ap, al) = self.reg_span_val(args);
                    let tap = self.builder.ins().iconst(self.ptr, object_args_raw as i64);
                    let cmv = self.builder.ins().iconst(self.ptr, site_ptr as i64);
                    let ckv = self.builder.ins().iconst(types::I8, ctor_known as i64);
                    let inst = self.builder.ins().call(
                        self.hr_obj_new,
                        &[
                            self.frame_val,
                            self.ctx_val,
                            d,
                            cp,
                            cl,
                            kp,
                            kl,
                            ap,
                            al,
                            tap,
                            cmv,
                            ckv,
                        ],
                    );
                    let ret = self.builder.inst_results(inst)[0];
                    self.check(ret);
                }
            }
            IrInsn::Typeof { dst, site } => {
                let IrAuxSite::Typeof {
                    type_name,
                    type_args,
                } = self.aux_sites[site as usize]
                else {
                    return Err("tr_object: invalid Typeof site".to_string());
                };
                let d = self.ri(dst);
                let (np, nl) = self.span_val(type_name);
                let (tap, tac) = self.opaque_span_val(type_args);
                self.builder.ins().call(
                    self.hr_typeof,
                    &[self.frame_val, self.ctx_val, d, np, nl, tap, tac],
                );
            }
            IrInsn::FieldGet {
                dst,
                obj,
                ic_ptr,
                name_idx,
            } => {
                let field_name = self.strs[name_idx as usize];
                self.emit_field_get(dst, obj, field_name, ic_ptr);
            }
            IrInsn::FieldSet {
                obj,
                val,
                ic_ptr,
                name_idx,
            } => {
                let field_name = self.strs[name_idx as usize];
                self.emit_field_set(obj, val, field_name, ic_ptr);
            }
            IrInsn::VCall { dst, obj, site } => {
                let vs = self.vcall_sites[site as usize];
                let args_slice = unsafe { vs.args.as_slice() };
                if let Some(k) =
                    self.str_intrinsic_of_vcall(vs.str_intrinsic, obj, vs.mta, args_slice)
                {
                    let mut recv_args: Vec<u32> = Vec::with_capacity(args_slice.len() + 1);
                    recv_args.push(obj);
                    recv_args.extend_from_slice(args_slice);
                    self.emit_str_intrinsic(k, dst, &recv_args, false, |cx| {
                        cx.emit_vcall_helper(
                            dst,
                            obj,
                            vs.method,
                            vs.args,
                            vs.mta,
                            vs.ic_ptr,
                            vs.linear_offset,
                        );
                    });
                } else {
                    self.emit_virtual_call_ic(
                        dst,
                        obj,
                        vs.method,
                        vs.args,
                        vs.mta,
                        vs.ic_ptr,
                        vs.field_reader_entry_ptr,
                        vs.linear_offset,
                    );
                }
            }
            IrInsn::IsInstance { dst, obj, site } => {
                let IrAuxSite::TypeCheck {
                    class_name,
                    type_key_ptr,
                } = self.aux_sites[site as usize]
                else {
                    return Err("tr_object: invalid IsInstance site".to_string());
                };
                self.spill_promoted_reg(obj);
                let cls_str = unsafe { class_name.as_str() };
                if cfg!(target_pointer_width = "64") && !has_type_param_markers(cls_str) {
                    self.emit_is_instance_ic(dst, obj, class_name, type_key_ptr);
                } else {
                    let d = self.ri(dst);
                    let o = self.ri(obj);
                    let (cp, cl) = self.span_val(class_name);
                    let kp = self.builder.ins().iconst(self.ptr, type_key_ptr as i64);
                    self.builder.ins().call(
                        self.hr_is_instance,
                        &[self.frame_val, self.ctx_val, d, o, cp, cl, kp],
                    );
                }
            }
            IrInsn::AsCast { dst, obj, site } => {
                let IrAuxSite::TypeCheck {
                    class_name,
                    type_key_ptr,
                } = self.aux_sites[site as usize]
                else {
                    return Err("tr_object: invalid AsCast site".to_string());
                };
                self.spill_promoted_reg(obj);
                let cls_str = unsafe { class_name.as_str() };
                if cfg!(target_pointer_width = "64") && !has_type_param_markers(cls_str) {
                    self.emit_as_cast_ic(dst, obj, class_name, type_key_ptr);
                } else {
                    let d = self.ri(dst);
                    let o = self.ri(obj);
                    let (cp, cl) = self.span_val(class_name);
                    let kp = self.builder.ins().iconst(self.ptr, type_key_ptr as i64);
                    let inst = self.builder.ins().call(
                        self.hr_as_cast,
                        &[self.frame_val, self.ctx_val, d, o, cp, cl, kp],
                    );
                    let status = self.builder.inst_results(inst)[0];
                    self.check(status);
                }
            }
            IrInsn::StaticGet {
                dst,
                site,
                cell_ptr,
                epoch_ptr,
            } => {
                let IrAuxSite::StaticField {
                    field, field_id, ..
                } = self.aux_sites[site as usize]
                else {
                    return Err("tr_object: invalid StaticGet site".to_string());
                };
                self.emit_static_get(dst, field, field_id, cell_ptr, epoch_ptr);
            }
            IrInsn::StaticSet {
                val,
                site,
                cell_ptr,
                epoch_ptr,
            } => {
                let IrAuxSite::StaticField {
                    field, field_id, ..
                } = self.aux_sites[site as usize]
                else {
                    return Err("tr_object: invalid StaticSet site".to_string());
                };
                self.emit_static_set(val, field, field_id, cell_ptr, epoch_ptr);
            }
            _ => return Err("tr_object: unexpected opcode in category dispatch".to_string()),
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn emit_vcall_helper(
        &mut self,
        dst: u32,
        obj: u32,
        method: AbiStr,
        args: AbiU32Span,
        mta: AbiOpaqueSpan,
        ic_ptr: *const c_void,
        linear_offset: u32,
    ) {
        self.spill_promoted_reg(obj);
        self.spill_promoted_regs_slice(unsafe { args.as_slice() });
        let d = self.ri(dst);
        let o = self.ri(obj);
        let (mp, ml) = self.span_val(method);
        let (ap, al) = self.reg_span_val(args);
        let ic_val = self.builder.ins().iconst(self.ptr, ic_ptr as i64);
        let off_val = self.builder.ins().iconst(types::I32, linear_offset as i64);
        let inst = if mta.len == 0 {
            self.builder.ins().call(
                self.hr_vcall,
                &[
                    self.frame_val,
                    self.ctx_val,
                    d,
                    o,
                    mp,
                    ml,
                    ap,
                    al,
                    ic_val,
                    off_val,
                ],
            )
        } else {
            let (tap, tal) = self.opaque_span_val(mta);
            self.builder.ins().call(
                self.hr_vcall_mta,
                &[
                    self.frame_val,
                    self.ctx_val,
                    d,
                    o,
                    mp,
                    ml,
                    ap,
                    al,
                    ic_val,
                    off_val,
                    tap,
                    tal,
                ],
            )
        };
        let ret = self.builder.inst_results(inst)[0];
        self.check_call_site(ret, dst);
        self.reload_promoted_dst(dst);
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn emit_vcall_leaf_helper(
        &mut self,
        dst: u32,
        obj: u32,
        method: AbiStr,
        args: AbiU32Span,
        ic_ptr: *const c_void,
        linear_offset: u32,
        leaf_pic_ptr: *const core::sync::atomic::AtomicU64,
    ) {
        self.spill_promoted_reg(obj);
        self.spill_promoted_regs_slice(unsafe { args.as_slice() });
        let d = self.ri(dst);
        let o = self.ri(obj);
        let (mp, ml) = self.span_val(method);
        let (ap, al) = self.reg_span_val(args);
        let ic_val = self.builder.ins().iconst(self.ptr, ic_ptr as i64);
        let off_val = self.builder.ins().iconst(types::I32, linear_offset as i64);
        let pic_val = self.builder.ins().iconst(self.ptr, leaf_pic_ptr as i64);
        let inst = self.builder.ins().call(
            self.hr_vcall_leaf,
            &[
                self.frame_val,
                self.ctx_val,
                d,
                o,
                mp,
                ml,
                ap,
                al,
                ic_val,
                off_val,
                pic_val,
            ],
        );
        let ret = self.builder.inst_results(inst)[0];
        self.check_call_site(ret, dst);
        self.reload_promoted_dst(dst);
    }

    /// Allocate a pinned [`crate::compiler::JitTypeCheckIc`] and emit the shared 16-slot
    /// direct-mapped probe for `IsInstance` / `AsCast`.
    ///
    /// Routes to:
    /// - `hit_blk(matched: i8, obj_bits: i64)` on plain or erased-generic IC hit
    /// - `null_blk()` when `regs[obj]` is `Null`
    /// - `miss_blk()` on IC miss or non-`Object` / non-`Null` tag
    fn emit_type_check_ic_probe(
        &mut self,
        obj: u32,
        hit_blk: cranelift_codegen::ir::Block,
        null_blk: cranelift_codegen::ir::Block,
        miss_blk: cranelift_codegen::ir::Block,
    ) -> *const c_void {
        use crate::compiler::{JitGenericTypeCheckEntry, JitTypeCheckIc, TYPE_CHECK_IC_SLOTS};
        use cranelift_codegen::ir::BlockArg;
        use super::reg_access::TAG_OBJECT;

        let ic = Box::new(JitTypeCheckIc::new());
        let ic_ptr: *const c_void = (&*ic as *const JitTypeCheckIc).cast::<c_void>();
        self.type_check_ics.push(ic);

        let flags = MemFlagsData::trusted();
        let obj_addr = reg_addr(self.builder, self.regs_base, obj);
        let tag = load_tag(self.builder, obj_addr);
        let is_obj = self
            .builder
            .ins()
            .icmp_imm_s(IntCC::Equal, tag, TAG_OBJECT as i64);
        let obj_blk = self.builder.create_block();
        let not_obj_blk = self.builder.create_block();
        self.builder.set_cold_block(not_obj_blk);
        self.builder
            .ins()
            .brif(is_obj, obj_blk, &[], not_obj_blk, &[]);

        self.builder.switch_to_block(not_obj_blk);
        let is_null = self
            .builder
            .ins()
            .icmp_imm_s(IntCC::Equal, tag, TAG_NULL as i64);
        self.builder
            .ins()
            .brif(is_null, null_blk, &[], miss_blk, &[]);

        self.builder.switch_to_block(obj_blk);
        let obj_bits = load_payload_i64(self.builder, obj_addr);
        let hdr = self
            .builder
            .ins()
            .band_imm_s(obj_bits, self.layout.obj_handle_addr_mask as i64);
        let td = self
            .builder
            .ins()
            .load(types::I64, flags, hdr, self.layout.obj_type_desc_offset);
        let tid = self
            .builder
            .ins()
            .uload32(flags, td, self.layout.obj_type_id_offset);
        let type_tag = self
            .builder
            .ins()
            .load(types::I8, flags, hdr, self.layout.obj_type_tag_offset);
        let meta_flag = self
            .builder
            .ins()
            .band_imm_u(type_tag, self.layout.str_ascii_bit as i64);
        let has_meta = self.builder.ins().icmp_imm_s(IntCC::NotEqual, meta_flag, 0);
        let plain_blk = self.builder.create_block();
        let generic_blk = self.builder.create_block();
        self.builder.set_cold_block(generic_blk);
        self.builder
            .ins()
            .brif(has_meta, generic_blk, &[], plain_blk, &[]);

        // Plain object fast path: single 64-bit aligned load from `plain_slots[tid & 15]`.
        self.builder.switch_to_block(plain_blk);
        let ic_val = self.builder.ins().iconst(self.ptr, ic_ptr as i64);
        let idx = self
            .builder
            .ins()
            .band_imm_u(tid, (TYPE_CHECK_IC_SLOTS - 1) as i64);
        let off = self.builder.ins().ishl_imm_u(idx, 3);
        let slot_addr = self.builder.ins().iadd(ic_val, off);
        let entry = self
            .builder
            .ins()
            .load(types::I64, flags, slot_addr, JitTypeCheckIc::PLAIN_SLOTS_OFFSET);
        let entry_hi = self.builder.ins().ushr_imm_u(entry, 1);
        let want_hi = self.builder.ins().iadd_imm_s(tid, 1);
        let ok = self.builder.ins().icmp(IntCC::Equal, entry_hi, want_hi);
        let matched64 = self.builder.ins().band_imm_u(entry, 1);
        let matched = self.builder.ins().ireduce(types::I8, matched64);
        self.builder.ins().brif(
            ok,
            hit_blk,
            &[BlockArg::Value(matched), BlockArg::Value(obj_bits)],
            miss_blk,
            &[],
        );

        // Erased generic fast path: load `ObjMeta` word and linear-probe `generic_slots`.
        self.builder.switch_to_block(generic_blk);
        let payload_len = self
            .builder
            .ins()
            .uload32(flags, hdr, self.layout.arr_size_offset);
        let has_room = self
            .builder
            .ins()
            .icmp_imm_u(IntCC::UnsignedGreaterThanOrEqual, payload_len, 8);
        let generic_probe_blk = self.builder.create_block();
        self.builder.set_cold_block(generic_probe_blk);
        self.builder
            .ins()
            .brif(has_room, generic_probe_blk, &[], miss_blk, &[]);

        self.builder.switch_to_block(generic_probe_blk);
        let meta_base = self.builder.ins().iadd(hdr, payload_len);
        // `ObjMeta` sits at the end of the payload and may be 4-byte aligned only.
        let unaligned_flags = MemFlagsData::new();
        let meta_ptr = self.builder.ins().load(
            types::I64,
            unaligned_flags,
            meta_base,
            self.layout.obj_fields_offset - 8,
        );
        let hash_mul = self
            .builder
            .ins()
            .iconst(types::I64, JitTypeCheckIc::GENERIC_HASH_MUL as i64);
        let meta_mixed = self.builder.ins().imul(meta_ptr, hash_mul);
        let meta_shift = self.builder.ins().ushr_imm_u(meta_mixed, 60);
        let hash = self.builder.ins().bxor(tid, meta_shift);
        let gidx0 = self
            .builder
            .ins()
            .band_imm_u(hash, (TYPE_CHECK_IC_SLOTS - 1) as i64);
        let ic_val_g = self.builder.ins().iconst(self.ptr, ic_ptr as i64);
        let init_rem = self
            .builder
            .ins()
            .iconst(types::I64, (TYPE_CHECK_IC_SLOTS - 1) as i64);

        let generic_step_blk = self.builder.create_block();
        self.builder.set_cold_block(generic_step_blk);
        self.builder.append_block_param(generic_step_blk, types::I64);
        self.builder.append_block_param(generic_step_blk, types::I64);
        self.builder.ins().jump(
            generic_step_blk,
            &[BlockArg::Value(gidx0), BlockArg::Value(init_rem)],
        );

        self.builder.switch_to_block(generic_step_blk);
        let cur_idx = self.builder.block_params(generic_step_blk)[0];
        let rem_probes = self.builder.block_params(generic_step_blk)[1];
        let goff = self.builder.ins().ishl_imm_u(cur_idx, 3);
        let gslot_addr = self.builder.ins().iadd(ic_val_g, goff);
        let gptr = self.builder.ins().load(
            types::I64,
            flags,
            gslot_addr,
            JitTypeCheckIc::GENERIC_SLOTS_OFFSET,
        );
        let g_non_null = self.builder.ins().icmp_imm_s(IntCC::NotEqual, gptr, 0);
        let generic_cmp_blk = self.builder.create_block();
        self.builder.set_cold_block(generic_cmp_blk);
        self.builder
            .ins()
            .brif(g_non_null, generic_cmp_blk, &[], miss_blk, &[]);

        self.builder.switch_to_block(generic_cmp_blk);
        let g_meta = self
            .builder
            .ins()
            .load(types::I64, flags, gptr, JitGenericTypeCheckEntry::META_PTR_OFFSET);
        let g_tid = self
            .builder
            .ins()
            .uload32(flags, gptr, JitGenericTypeCheckEntry::TID_OFFSET);
        let meta_ok = self.builder.ins().icmp(IntCC::Equal, g_meta, meta_ptr);
        let tid_ok = self.builder.ins().icmp(IntCC::Equal, g_tid, tid);
        let g_ok = self.builder.ins().band(meta_ok, tid_ok);
        let g_matched = self
            .builder
            .ins()
            .load(types::I8, flags, gptr, JitGenericTypeCheckEntry::MATCHED_OFFSET);
        let generic_next_blk = self.builder.create_block();
        self.builder.set_cold_block(generic_next_blk);
        self.builder.ins().brif(
            g_ok,
            hit_blk,
            &[BlockArg::Value(g_matched), BlockArg::Value(obj_bits)],
            generic_next_blk,
            &[],
        );

        self.builder.switch_to_block(generic_next_blk);
        let has_more = self
            .builder
            .ins()
            .icmp_imm_s(IntCC::NotEqual, rem_probes, 0);
        let next_raw = self.builder.ins().iadd_imm_s(cur_idx, 1);
        let next_idx = self
            .builder
            .ins()
            .band_imm_u(next_raw, (TYPE_CHECK_IC_SLOTS - 1) as i64);
        let next_rem = self.builder.ins().iadd_imm_s(rem_probes, -1);
        self.builder.ins().brif(
            has_more,
            generic_step_blk,
            &[BlockArg::Value(next_idx), BlockArg::Value(next_rem)],
            miss_blk,
            &[],
        );

        ic_ptr
    }

    fn emit_is_instance_ic(
        &mut self,
        dst: u32,
        obj: u32,
        class_name: AbiStr,
        type_key_ptr: *const c_void,
    ) {
        use cranelift_codegen::ir::BlockArg;

        let forward = self.local_i + 1 == self.slice_len
            && is_typed(self.reg_types, dst, IrType::Bool);
        let store_mem = !forward
            || self
                .bool_mem_needed
                .get(dst as usize)
                .copied()
                .unwrap_or(true);

        let hit_blk = self.builder.create_block();
        self.builder.append_block_param(hit_blk, types::I8);
        self.builder.append_block_param(hit_blk, types::I64);
        let null_blk = self.builder.create_block();
        self.builder.set_cold_block(null_blk);
        let miss_blk = self.builder.create_block();
        self.builder.set_cold_block(miss_blk);
        let done_blk = self.builder.create_block();
        self.builder.append_block_param(done_blk, types::I8);

        let ic_ptr = self.emit_type_check_ic_probe(obj, hit_blk, null_blk, miss_blk);

        self.builder.switch_to_block(hit_blk);
        let matched = self.builder.block_params(hit_blk)[0];
        self.builder
            .ins()
            .jump(done_blk, &[BlockArg::Value(matched)]);

        self.builder.switch_to_block(null_blk);
        let zero_b = self.builder.ins().iconst(types::I8, 0);
        self.builder
            .ins()
            .jump(done_blk, &[BlockArg::Value(zero_b)]);

        self.builder.switch_to_block(miss_blk);
        let o = self.ri(obj);
        let (cp, cl) = self.span_val(class_name);
        let kp = self.builder.ins().iconst(self.ptr, type_key_ptr as i64);
        let icv = self.builder.ins().iconst(self.ptr, ic_ptr as i64);
        let inst = self.builder.ins().call(
            self.hr_is_instance_ic,
            &[self.frame_val, self.ctx_val, o, cp, cl, kp, icv],
        );
        let slow_res = self.builder.inst_results(inst)[0];
        self.builder
            .ins()
            .jump(done_blk, &[BlockArg::Value(slow_res)]);

        self.builder.switch_to_block(done_blk);
        let res = self.builder.block_params(done_blk)[0];
        if store_mem {
            let dst_addr = reg_addr(self.builder, self.regs_base, dst);
            store_const_tag(self.builder, dst_addr, TAG_BOOL, res);
        }
        if forward {
            self.pending_br_cond = Some((dst, res));
        }
    }

    fn emit_as_cast_ic(
        &mut self,
        dst: u32,
        obj: u32,
        class_name: AbiStr,
        type_key_ptr: *const c_void,
    ) {
        use super::reg_access::TAG_OBJECT;

        let hit_blk = self.builder.create_block();
        self.builder.append_block_param(hit_blk, types::I8);
        self.builder.append_block_param(hit_blk, types::I64);
        let null_blk = self.builder.create_block();
        self.builder.set_cold_block(null_blk);
        let miss_blk = self.builder.create_block();
        self.builder.set_cold_block(miss_blk);
        let done_blk = self.builder.create_block();

        let ic_ptr = self.emit_type_check_ic_probe(obj, hit_blk, null_blk, miss_blk);

        self.builder.switch_to_block(hit_blk);
        let matched = self.builder.block_params(hit_blk)[0];
        let obj_bits = self.builder.block_params(hit_blk)[1];
        let tag_obj = self.builder.ins().iconst(types::I8, TAG_OBJECT as i64);
        let tag_null = self.builder.ins().iconst(types::I8, TAG_NULL as i64);
        let zero = self.builder.ins().iconst(types::I64, 0);
        let out_tag = self.builder.ins().select(matched, tag_obj, tag_null);
        let out_pay = self.builder.ins().select(matched, obj_bits, zero);
        let dst_addr = reg_addr(self.builder, self.regs_base, dst);
        store_tagged(self.builder, dst_addr, out_tag, out_pay);
        self.builder.ins().jump(done_blk, &[]);

        self.builder.switch_to_block(null_blk);
        let dst_addr_n = reg_addr(self.builder, self.regs_base, dst);
        let zero_n = self.builder.ins().iconst(types::I64, 0);
        store_const_tag(self.builder, dst_addr_n, TAG_NULL, zero_n);
        self.builder.ins().jump(done_blk, &[]);

        self.builder.switch_to_block(miss_blk);
        let d = self.ri(dst);
        let o = self.ri(obj);
        let (cp, cl) = self.span_val(class_name);
        let kp = self.builder.ins().iconst(self.ptr, type_key_ptr as i64);
        let icv = self.builder.ins().iconst(self.ptr, ic_ptr as i64);
        let inst = self.builder.ins().call(
            self.hr_as_cast_ic,
            &[self.frame_val, self.ctx_val, d, o, cp, cl, kp, icv],
        );
        let status = self.builder.inst_results(inst)[0];
        self.check(status);
        self.builder.ins().jump(done_blk, &[]);

        self.builder.switch_to_block(done_blk);
    }
}
