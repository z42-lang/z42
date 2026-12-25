//! Call/Builtin/CallNative/closure (LoadFn/MkClos/CallIndirect) translation.

use super::ctx::TxCtx;
use super::reg_access::TAG_OBJECT;
use super::*;
use core::ffi::c_void;
use z42_rs::engine::ir::{AbiOpaqueSpan, AbiStr, AbiU32Span, IrAuxSite, IrInsn};

impl<'a, 'b> TxCtx<'a, 'b> {
    pub(super) fn tr_call(&mut self, instr: &IrInsn) -> Result<(), String> {
        match *instr {
            IrInsn::Call { dst, site } => {
                let cs = self.call_sites[site as usize];
                let args_slice = unsafe { cs.args.as_slice() };
                if let Some(k) = self.str_intrinsic_of_call(cs.str_intrinsic, cs.mta, args_slice) {
                    self.emit_str_intrinsic(k, dst, args_slice, true, |cx| {
                        cx.emit_call_helper(
                            dst,
                            cs.func,
                            cs.args,
                            cs.mta,
                            cs.method_id,
                            cs.token_ptr,
                            cs.linear_offset,
                        );
                    });
                } else if !self.is_throw_block[self.block_idx]
                    && args_slice.len() == 2
                    && cs.mta.len == 0
                    && cs.direct_reader.entry.is_null()
                    && self
                        .reg_types
                        .get(args_slice[0] as usize)
                        .copied()
                        .is_none_or(|t| matches!(t, z42_rs::engine::ir::IrType::Unknown | z42_rs::engine::ir::IrType::Ref))
                {
                    let dst_ty = self
                        .reg_types
                        .get(dst as usize)
                        .copied()
                        .unwrap_or(z42_rs::engine::ir::IrType::Unknown);
                    let dst_read = self.reg_reads.get(dst as usize).copied().unwrap_or(false);
                    if dst_ty == z42_rs::engine::ir::IrType::Void || !dst_read {
                        self.emit_guarded_append_ic(
                            dst,
                            cs.func,
                            cs.args,
                            cs.method_id,
                            cs.token_ptr,
                            cs.linear_offset,
                        );
                    } else {
                        self.emit_guarded_index_get_ic(
                            dst,
                            cs.func,
                            cs.args,
                            cs.method_id,
                            cs.token_ptr,
                            cs.linear_offset,
                            None,
                        );
                    }
                } else if !self.is_throw_block[self.block_idx]
                    && self.in_loop[self.block_idx]
                    && args_slice.len() == 1
                    && cs.mta.len == 0
                    && cs.direct_reader.entry.is_null()
                    && self
                        .reg_types
                        .get(args_slice[0] as usize)
                        .copied()
                        .is_none_or(|t| {
                            matches!(
                                t,
                                z42_rs::engine::ir::IrType::Unknown
                                    | z42_rs::engine::ir::IrType::Ref
                            )
                        })
                    && self
                        .reg_types
                        .get(dst as usize)
                        .copied()
                        .is_some_and(|t| {
                            matches!(
                                t,
                                z42_rs::engine::ir::IrType::Bool
                                    | z42_rs::engine::ir::IrType::I32
                                    | z42_rs::engine::ir::IrType::I64
                                    | z42_rs::engine::ir::IrType::F64
                                    | z42_rs::engine::ir::IrType::Str
                            )
                        })
                    && self.reg_reads.get(dst as usize).copied().unwrap_or(false)
                {
                    self.emit_guarded_field_get_ic(
                        dst,
                        cs.func,
                        cs.args,
                        cs.method_id,
                        cs.token_ptr,
                        cs.linear_offset,
                    );
                } else if !self.is_throw_block[self.block_idx]
                    && cs.mta.len == 0
                    && cs.direct_reader.entry.is_null()
                    && args_slice.len() <= 8
                    && dst <= self.max_reg
                    && args_slice.iter().all(|&r| r <= self.max_reg)
                    && self.direct_call_ctx.is_some()
                    && (self.in_loop[self.block_idx]
                        || self.allow_non_loop_direct_calls
                        || unsafe { cs.func.as_str() } == self.func_name)
                {
                    self.emit_direct_call_ic(
                        dst,
                        cs.func,
                        cs.args,
                        cs.method_id,
                        cs.token_ptr,
                        cs.linear_offset,
                    );
                } else {
                    self.emit_direct_field_read(
                        dst,
                        cs.func,
                        cs.args,
                        cs.mta,
                        cs.method_id,
                        cs.token_ptr,
                        cs.linear_offset,
                        cs.direct_reader,
                    );
                }
            }
            IrInsn::Builtin { dst, site } => {
                let IrAuxSite::Builtin {
                    name,
                    args,
                    builtin_id,
                } = self.aux_sites[site as usize]
                else {
                    return Err("tr_call: invalid Builtin site".to_string());
                };
                let name_str = unsafe { name.as_str() };
                let args_slice = unsafe { args.as_slice() };
                if (name_str == "__async_suspend" || name_str == "__sync_await")
                    && args_slice.len() == 1
                {
                    let src = args_slice[0];
                    let pending = self.builder.ins().load(
                        types::I8,
                        MemFlagsData::trusted(),
                        self.ctx_val,
                        self.layout.vm_async_pending_offset,
                    );
                    let slow_blk = self.builder.create_block();
                    let fast_blk = self.builder.create_block();
                    let done_blk = self.builder.create_block();
                    self.builder
                        .ins()
                        .brif(pending, slow_blk, &[], fast_blk, &[]);

                    self.builder.switch_to_block(slow_blk);
                    if name_str == "__async_suspend" {
                        self.spill_promoted_regs();
                    } else {
                        self.spill_promoted_reg(src);
                    }
                    let d = self.ri(dst);
                    let (np, nl) = self.span_val(name);
                    let (ap, al) = self.reg_span_val(args);
                    let bid = self.builder.ins().iconst(types::I32, builtin_id as i64);
                    let inst = self.builder.ins().call(
                        self.hr_builtin,
                        &[self.frame_val, self.ctx_val, d, bid, np, nl, ap, al],
                    );
                    let ret = self.builder.inst_results(inst)[0];
                    self.check(ret);
                    self.reload_promoted_dst(dst);
                    self.builder.ins().jump(done_blk, &[]);

                    self.builder.switch_to_block(fast_blk);
                    if dst != src {
                        let dst_prom = self.is_promoted(dst);
                        let src_prom = self.is_promoted(src);
                        if dst_prom && src_prom {
                            let v = read_promoted(self.builder, src);
                            write_promoted(self.builder, self.reg_types, dst, v);
                        } else if dst_prom {
                            let src_addr = reg_addr(self.builder, self.regs_base, src);
                            let v = if self.promoted_tag(dst) == TAG_F64 {
                                load_payload(self.builder, src_addr, types::F64)
                            } else {
                                load_payload_i64(self.builder, src_addr)
                            };
                            write_promoted(self.builder, self.reg_types, dst, v);
                        } else if src_prom && dst <= self.max_reg {
                            let v = read_promoted(self.builder, src);
                            let dst_addr = reg_addr(self.builder, self.regs_base, dst);
                            let tag = self.promoted_tag(src);
                            store_const_tag(self.builder, dst_addr, tag, v);
                        } else if dst <= self.max_reg && src <= self.max_reg {
                            emit_value_copy(self.builder, self.regs_base, dst, src);
                        } else {
                            self.spill_promoted_reg(src);
                            let d2 = self.ri(dst);
                            let s2 = self.ri(src);
                            self.builder
                                .ins()
                                .call(self.hr_copy, &[self.frame_val, self.ctx_val, d2, s2]);
                        }
                    }
                    self.builder.ins().jump(done_blk, &[]);

                    self.builder.switch_to_block(done_blk);
                    return Ok(());
                }
                let is_legacy_capture = name_str == "__async_suspend" || name_str == "__await_task";
                if is_legacy_capture {
                    self.spill_promoted_regs();
                } else {
                    self.spill_promoted_regs_slice(args_slice);
                }
                let d = self.ri(dst);
                let (np, nl) = self.span_val(name);
                let (ap, al) = self.reg_span_val(args);
                let bid = self.builder.ins().iconst(types::I32, builtin_id as i64);
                let inst = self.builder.ins().call(
                    self.hr_builtin,
                    &[self.frame_val, self.ctx_val, d, bid, np, nl, ap, al],
                );
                let ret = self.builder.inst_results(inst)[0];
                if is_legacy_capture || name_str == "__sync_await" {
                    self.check(ret);
                } else {
                    self.check_call_site(ret, dst);
                }
                self.reload_promoted_dst(dst);
            }
            IrInsn::CallNative { dst, site } => {
                let IrAuxSite::CallNative {
                    module,
                    symbol,
                    args,
                    linear_offset,
                    ..
                } = self.aux_sites[site as usize]
                else {
                    return Err("tr_call: invalid CallNative site".to_string());
                };
                self.spill_promoted_regs_slice(unsafe { args.as_slice() });
                let d = self.ri(dst);
                let (mp, ml) = self.span_val(module);
                let (np, nl) = self.span_val(symbol);
                let (ap, al) = self.reg_span_val(args);
                let off_val = self.builder.ins().iconst(types::I32, linear_offset as i64);
                let inst = self.builder.ins().call(
                    self.hr_native_module,
                    &[self.frame_val, self.ctx_val, d, mp, ml, np, nl, ap, al, off_val],
                );
                let ret = self.builder.inst_results(inst)[0];
                self.check(ret);
                self.reload_promoted_dst(dst);
                let pc = self.current_linear_offset();
                emit_safepoint_check(
                    self.builder,
                    self.layout,
                    self.ctx_val,
                    self.frame_val,
                    self.hr_check_safepoint_slow,
                    pc,
                );
            }
            IrInsn::LoadFn { dst, site } => {
                let IrAuxSite::LoadFn {
                    func,
                    baked_id,
                    token_ptr,
                } = self.aux_sites[site as usize]
                else {
                    return Err("tr_call: invalid LoadFn site".to_string());
                };
                if baked_id != self.layout.unresolved_token {
                    let addr = reg_addr(self.builder, self.regs_base, dst);
                    let v = self.builder.ins().iconst(types::I64, baked_id as i64);
                    store_const_tag(self.builder, addr, TAG_FUNCREF, v);
                } else {
                    let d = self.ri(dst);
                    let (np, nl) = self.span_val(func);
                    let tp = self.builder.ins().iconst(self.ptr, token_ptr as i64);
                    let inst = self.builder.ins().call(
                        self.hr_load_fn,
                        &[self.frame_val, self.ctx_val, d, np, nl, tp],
                    );
                    let ret = self.builder.inst_results(inst)[0];
                    self.check(ret);
                }
            }
            IrInsn::MkClos { dst, site } => {
                let IrAuxSite::MkClos {
                    fn_name,
                    captures,
                    baked_id,
                    token_ptr,
                } = self.aux_sites[site as usize]
                else {
                    return Err("tr_call: invalid MkClos site".to_string());
                };
                self.spill_promoted_regs_slice(unsafe { captures.as_slice() });
                let d = self.ri(dst);
                let bv = self.builder.ins().iconst(types::I32, baked_id as i64);
                let (np, nl) = self.span_val(fn_name);
                let tp = self.builder.ins().iconst(self.ptr, token_ptr as i64);
                let (cp, cl) = self.reg_span_val(captures);
                let inst = self.builder.ins().call(
                    self.hr_mk_clos,
                    &[self.frame_val, self.ctx_val, d, bv, np, nl, tp, cp, cl],
                );
                let ret = self.builder.inst_results(inst)[0];
                self.check(ret);
            }
            IrInsn::CallIndirect { dst, callee, site } => {
                let IrAuxSite::CallIndirect {
                    args,
                    linear_offset,
                } = self.aux_sites[site as usize]
                else {
                    return Err("tr_call: invalid CallIndirect site".to_string());
                };
                self.spill_promoted_regs_slice(unsafe { args.as_slice() });
                let d = self.ri(dst);
                let c = self.ri(callee);
                let (ap, al) = self.reg_span_val(args);
                let off_val = self.builder.ins().iconst(types::I32, linear_offset as i64);
                let inst = self.builder.ins().call(
                    self.hr_call_indirect,
                    &[self.frame_val, self.ctx_val, d, c, ap, al, off_val],
                );
                let ret = self.builder.inst_results(inst)[0];
                self.check_call_site(ret, dst);
                self.reload_promoted_dst(dst);
                let pc = self.current_linear_offset();
                emit_safepoint_check(
                    self.builder,
                    self.layout,
                    self.ctx_val,
                    self.frame_val,
                    self.hr_check_safepoint_slow,
                    pc,
                );
            }
            _ => return Err("tr_call: unexpected opcode in category dispatch".to_string()),
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn emit_call_append_helper(
        &mut self,
        dst: u32,
        func: AbiStr,
        args: AbiU32Span,
        method_id: u32,
        token_ptr: *const c_void,
        linear_offset: u32,
        append_ic_ptr: *const crate::compiler::JitAppendIc,
    ) {
        let ret = self.emit_call_append_helper_raw(
            dst,
            func,
            args,
            method_id,
            token_ptr,
            linear_offset,
            append_ic_ptr,
            core::ptr::null(),
        );
        self.check_call_site(ret, dst);
        self.reload_promoted_dst(dst);
        let pc = self.current_linear_offset();
        emit_safepoint_check(
            self.builder,
            self.layout,
            self.ctx_val,
            self.frame_val,
            self.hr_check_safepoint_slow,
            pc,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_call_append_helper_raw(
        &mut self,
        dst: u32,
        func: AbiStr,
        args: AbiU32Span,
        method_id: u32,
        token_ptr: *const c_void,
        linear_offset: u32,
        append_ic_ptr: *const crate::compiler::JitAppendIc,
        direct_ic_ptr: *const crate::compiler::JitDirectCallIc,
    ) -> cranelift_codegen::ir::Value {
        self.spill_promoted_regs_slice(unsafe { args.as_slice() });
        let d = self.ri(dst);
        let (np, nl) = self.span_val(func);
        let (ap, al) = self.reg_span_val(args);
        let mid_val = self.builder.ins().iconst(types::I32, method_id as i64);
        let ic_val = self.builder.ins().iconst(self.ptr, token_ptr as i64);
        let off_val = self.builder.ins().iconst(types::I32, linear_offset as i64);
        let aic_val = self.builder.ins().iconst(self.ptr, append_ic_ptr as i64);
        let dic_val = self.builder.ins().iconst(self.ptr, direct_ic_ptr as i64);
        let inst = self.builder.ins().call(
            self.hr_call_append,
            &[
                self.frame_val,
                self.ctx_val,
                d,
                mid_val,
                np,
                nl,
                ap,
                al,
                ic_val,
                off_val,
                aic_val,
                dic_val,
            ],
        );
        self.builder.inst_results(inst)[0]
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn emit_call_helper(
        &mut self,
        dst: u32,
        func: AbiStr,
        args: AbiU32Span,
        mta: AbiOpaqueSpan,
        method_id: u32,
        token_ptr: *const c_void,
        linear_offset: u32,
    ) {
        self.spill_promoted_regs_slice(unsafe { args.as_slice() });
        let d = self.ri(dst);
        let (np, nl) = self.span_val(func);
        let (ap, al) = self.reg_span_val(args);
        let mid_val = self.builder.ins().iconst(types::I32, method_id as i64);
        let ic_val = self.builder.ins().iconst(self.ptr, token_ptr as i64);
        let off_val = self.builder.ins().iconst(types::I32, linear_offset as i64);
        let inst = if mta.len == 0 {
            self.builder.ins().call(
                self.hr_call,
                &[
                    self.frame_val,
                    self.ctx_val,
                    d,
                    mid_val,
                    np,
                    nl,
                    ap,
                    al,
                    ic_val,
                    off_val,
                ],
            )
        } else {
            let (tap, tal) = self.opaque_span_val(mta);
            self.builder.ins().call(
                self.hr_call_mta,
                &[
                    self.frame_val,
                    self.ctx_val,
                    d,
                    mid_val,
                    np,
                    nl,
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
        let pc = self.current_linear_offset();
        emit_safepoint_check(
            self.builder,
            self.layout,
            self.ctx_val,
            self.frame_val,
            self.hr_check_safepoint_slow,
            pc,
        );
    }

    /// Emit a compact, loop-free inline direct JIT-to-JIT call fast path guarded by a per-site
    /// [`crate::compiler::JitDirectCallIc`]:
    /// - checks `code_ptr != null`, call-barrier settled, `AbiFrameStack` room, and `RegSlab` room,
    /// - bumps `RegSlab::len` and copies caller arguments directly (callee prologue null-inits locals),
    /// - stamps caller `pc`, pushes `AbiVmFrame`, invokes compiled callee via `call_indirect`,
    /// - checks `(arena_seq == saved_seq) & (rc == 0)` in a single branch; fast-pops `AbiFrameStack`
    ///   and copies `nf.ret` (pre-initialized to `AbiValue::NULL`), or routes arena-dirty / nonzero `rc`
    ///   to `jit_direct_call_post_cold`.
    pub(super) fn can_emit_direct_call_ic(
        &self,
        dst: u32,
        args_slice: &[u32],
        func: AbiStr,
    ) -> bool {
        args_slice.len() <= 8
            && dst <= self.max_reg
            && args_slice.iter().all(|&r| r <= self.max_reg)
            && self.direct_call_ctx.is_some()
            && !self.is_throw_block[self.block_idx]
            && (self.in_loop[self.block_idx]
                || self.allow_non_loop_direct_calls
                || unsafe { func.as_str() } == self.func_name)
    }

    /// Same preconditions as [`Self::can_emit_direct_call_ic`], reserving slot 0 for `this`.
    pub(super) fn can_emit_vcall_direct_ic(
        &self,
        dst: u32,
        obj: u32,
        args_slice: &[u32],
    ) -> bool {
        args_slice.len() <= 7
            && dst <= self.max_reg
            && obj <= self.max_reg
            && args_slice.iter().all(|&r| r <= self.max_reg)
            && self.direct_call_ctx.is_some()
            && !self.is_throw_block[self.block_idx]
            && (self.in_loop[self.block_idx] || self.allow_non_loop_direct_calls)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn emit_direct_call_ic(
        &mut self,
        dst: u32,
        func: AbiStr,
        args: AbiU32Span,
        method_id: u32,
        token_ptr: *const c_void,
        linear_offset: u32,
    ) {
        self.emit_direct_call_ic_with_append(
            dst,
            func,
            args,
            method_id,
            token_ptr,
            linear_offset,
            core::ptr::null(),
        );
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn emit_direct_call_ic_with_append(
        &mut self,
        dst: u32,
        func: AbiStr,
        args: AbiU32Span,
        method_id: u32,
        token_ptr: *const c_void,
        linear_offset: u32,
        append_ic_ptr: *const crate::compiler::JitAppendIc,
    ) {
        let done = self.builder.create_block();
        if self.in_cold_path {
            self.builder.set_cold_block(done);
        }
        let kind = DirectIcSlow::DirectCall {
            func,
            method_id,
            token_ptr,
            append_ic_ptr,
        };
        self.emit_direct_call_ic_body(dst, None, args, None, linear_offset, kind, done);
        self.builder.switch_to_block(done);
    }

    /// Emit a monomorphic `tid`-guarded direct JIT-to-JIT `VCall` IC when `tid32` has not
    /// been loaded yet (verifies `TAG_OBJECT`, loads `hdr -> td -> tid32`, then enters the
    /// shared direct-call body).
    #[allow(clippy::too_many_arguments)]
    pub(super) fn emit_vcall_direct_ic(
        &mut self,
        dst: u32,
        obj: u32,
        method: AbiStr,
        args: AbiU32Span,
        ic_ptr: *const c_void,
        linear_offset: u32,
    ) {
        let slow_tag = self.builder.create_block();
        let done = self.builder.create_block();
        self.builder.set_cold_block(slow_tag);
        if self.in_cold_path {
            self.builder.set_cold_block(done);
        }
        let forwarded = self.prev_tagged_reg.filter(|&(r, _, _)| r == obj);
        let (obj_tag, fwd_payload, obj_addr_opt) = if let Some((_, fwd_tag, fwd_pay)) = forwarded {
            (fwd_tag, Some(fwd_pay), None)
        } else {
            let obj_addr = reg_addr(self.builder, self.regs_base, obj);
            (load_tag(self.builder, obj_addr), None, Some(obj_addr))
        };
        let is_obj = self
            .builder
            .ins()
            .icmp_imm_s(IntCC::Equal, obj_tag, TAG_OBJECT as i64);
        self.continue_if(is_obj, slow_tag);
        let bits = match fwd_payload {
            Some(pay) => pay,
            None => load_payload_i64(
                self.builder,
                obj_addr_opt.expect("obj_addr loaded when not forwarded"),
            ),
        };
        let hdr = super::object_layout::mask_object_header(self.builder, &self.layout, bits);
        let tid32 =
            super::object_layout::load_object_type_id_i32(self.builder, &self.layout, hdr);
        self.emit_vcall_direct_ic_with_tid(
            dst,
            obj,
            method,
            args,
            ic_ptr,
            linear_offset,
            tid32,
            core::ptr::null(),
            core::ptr::null(),
            core::ptr::null(),
            done,
            false,
        );
        self.builder.switch_to_block(slow_tag);
        self.emit_vcall_helper(dst, obj, method, args, AbiOpaqueSpan::EMPTY, ic_ptr, linear_offset);
        self.builder.ins().jump(done, &[]);
        self.builder.switch_to_block(done);
    }

    /// Emit a specialized 2-slot bimorphic inline PIC for 1-arg `F64`, `Str.Length`, or
    /// `arg.field <op> const` virtual methods, falling back to `emit_vcall_direct_ic_with_tid`
    /// on miss while reusing the same `JitVCallFieldExprPic` and `jit_vcall_direct` helper.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn emit_vcall_expr_specialized_pic(
        &mut self,
        dst: u32,
        obj: u32,
        arg0: u32,
        method: AbiStr,
        args: AbiU32Span,
        ic_ptr: *const c_void,
        linear_offset: u32,
        kind: VCallExprKind,
    ) {
        use z42_rs::engine::scalar::{
            FieldExprOp, FIELD_EXPR_ARG_FIELD_BIT, FIELD_EXPR_F64_BIT, FIELD_EXPR_KIND0_SHIFT,
            FIELD_EXPR_KIND_U32, FIELD_EXPR_OP_SHIFT, FIELD_EXPR_STR_LEN_BIT,
        };
        let pic_box = Box::new(crate::compiler::JitVCallFieldExprPic::new());
        let pic_ptr: *const crate::compiler::JitVCallFieldExprPic = &*pic_box;
        self.ics.vcall_field_expr_pics.push(pic_box);

        let flags = MemFlagsData::trusted();
        let slow_tag = self.builder.create_block();
        let direct_miss = self.builder.create_block();
        let done = self.builder.create_block();
        self.builder.set_cold_block(slow_tag);
        self.builder.set_cold_block(direct_miss);
        if self.in_cold_path {
            self.builder.set_cold_block(done);
        }

        // Verify receiver is `TAG_OBJECT` and load `(hdr, tid32)`.
        let forwarded = self.prev_tagged_reg.filter(|&(r, _, _)| r == obj);
        let (obj_tag, fwd_payload, obj_addr_opt) = if let Some((_, fwd_tag, fwd_pay)) = forwarded {
            (fwd_tag, Some(fwd_pay), None)
        } else {
            let obj_addr = reg_addr(self.builder, self.regs_base, obj);
            (load_tag(self.builder, obj_addr), None, Some(obj_addr))
        };
        let is_obj = self
            .builder
            .ins()
            .icmp_imm_s(IntCC::Equal, obj_tag, TAG_OBJECT as i64);
        self.continue_if(is_obj, slow_tag);
        let bits = match fwd_payload {
            Some(pay) => pay,
            None => load_payload_i64(
                self.builder,
                obj_addr_opt.expect("obj_addr loaded when not forwarded"),
            ),
        };
        let hdr = super::object_layout::mask_object_header(self.builder, &self.layout, bits);
        let tid32 =
            super::object_layout::load_object_type_id_i32(self.builder, &self.layout, hdr);

        // 2-slot bimorphic probe on `meta.tid == tid32`.
        let pic_addr = self.builder.ins().iconst(self.ptr, pic_ptr as i64);
        let hit_blk = self.builder.create_block();
        self.builder.append_block_param(hit_blk, self.ptr);
        self.builder.append_block_param(hit_blk, types::I64);
        let s1_blk = self.builder.create_block();

        let meta0 = self.builder.ins().atomic_load(types::I64, flags, pic_addr);
        let tid0 = self.builder.ins().ireduce(types::I32, meta0);
        let m0 = self.builder.ins().icmp(IntCC::Equal, tid32, tid0);
        self.builder.ins().brif(
            m0,
            hit_blk,
            &[
                cranelift_codegen::ir::BlockArg::Value(pic_addr),
                cranelift_codegen::ir::BlockArg::Value(meta0),
            ],
            s1_blk,
            &[],
        );

        self.builder.switch_to_block(s1_blk);
        let s1_addr = self.builder.ins().iadd_imm_s(
            pic_addr,
            crate::compiler::JitVCallFieldExprSlot::STRIDE as i64,
        );
        let meta1 = self.builder.ins().atomic_load(types::I64, flags, s1_addr);
        let tid1 = self.builder.ins().ireduce(types::I32, meta1);
        let m1 = self.builder.ins().icmp(IntCC::Equal, tid32, tid1);
        self.builder.ins().brif(
            m1,
            hit_blk,
            &[
                cranelift_codegen::ir::BlockArg::Value(s1_addr),
                cranelift_codegen::ir::BlockArg::Value(meta1),
            ],
            direct_miss,
            &[],
        );

        self.builder.switch_to_block(hit_blk);
        let slot_addr = self.builder.block_params(hit_blk)[0];
        let meta = self.builder.block_params(hit_blk)[1];
        let req_bit = match kind {
            VCallExprKind::F64Leaf => FIELD_EXPR_F64_BIT,
            VCallExprKind::ArgFieldConst => FIELD_EXPR_ARG_FIELD_BIT,
            VCallExprKind::StrLenConst => FIELD_EXPR_STR_LEN_BIT,
        };
        let has_mode = self.builder.ins().band_imm_u(meta, req_bit as i64);
        self.continue_if(has_mode, direct_miss);
        let payload = self.builder.ins().load(
            types::I64,
            flags,
            slot_addr,
            crate::compiler::JitVCallFieldExprSlot::OFFSETS_OFFSET,
        );
        let op_shift = self.builder.ins().ushr_imm_u(meta, FIELD_EXPR_OP_SHIFT as i64);
        let op = self.builder.ins().band_imm_u(op_shift, 0xF);

        match kind {
            VCallExprKind::F64Leaf => {
                let x = if self.is_promoted(arg0) {
                    read_promoted(self.builder, arg0)
                } else {
                    let arg_addr = reg_addr(self.builder, self.regs_base, arg0);
                    let arg_tag = load_tag(self.builder, arg_addr);
                    let is_f64 = self
                        .builder
                        .ins()
                        .icmp_imm_s(IntCC::Equal, arg_tag, TAG_F64 as i64);
                    self.continue_if(is_f64, direct_miss);
                    load_payload(self.builder, arg_addr, types::F64)
                };
                let imm = self
                    .builder
                    .ins()
                    .bitcast(types::F64, MemFlagsData::new(), payload);
                let res_blk = self.builder.create_block();
                self.builder.append_block_param(res_blk, types::F64);
                let b_add = self.builder.create_block();
                let b_not_add = self.builder.create_block();
                let b_sub = self.builder.create_block();
                let b_other = self.builder.create_block();
                let b_rsub = self.builder.create_block();
                let b_mul = self.builder.create_block();
                self.builder.set_cold_block(b_other);
                self.builder.set_cold_block(b_rsub);
                self.builder.set_cold_block(b_mul);

                let is_add = self
                    .builder
                    .ins()
                    .icmp_imm_u(IntCC::Equal, op, FieldExprOp::Add as i64);
                self.builder.ins().brif(is_add, b_add, &[], b_not_add, &[]);
                self.builder.switch_to_block(b_add);
                let r_add = self.builder.ins().fadd(x, imm);
                self.builder
                    .ins()
                    .jump(res_blk, &[cranelift_codegen::ir::BlockArg::Value(r_add)]);

                self.builder.switch_to_block(b_not_add);
                let is_sub = self
                    .builder
                    .ins()
                    .icmp_imm_u(IntCC::Equal, op, FieldExprOp::Sub as i64);
                self.builder.ins().brif(is_sub, b_sub, &[], b_other, &[]);
                self.builder.switch_to_block(b_sub);
                let r_sub = self.builder.ins().fsub(x, imm);
                self.builder
                    .ins()
                    .jump(res_blk, &[cranelift_codegen::ir::BlockArg::Value(r_sub)]);

                self.builder.switch_to_block(b_other);
                let is_rsub = self
                    .builder
                    .ins()
                    .icmp_imm_u(IntCC::Equal, op, FieldExprOp::ReverseSub as i64);
                self.builder.ins().brif(is_rsub, b_rsub, &[], b_mul, &[]);
                self.builder.switch_to_block(b_rsub);
                let r_rsub = self.builder.ins().fsub(imm, x);
                self.builder
                    .ins()
                    .jump(res_blk, &[cranelift_codegen::ir::BlockArg::Value(r_rsub)]);

                self.builder.switch_to_block(b_mul);
                let r_mul = self.builder.ins().fmul(x, imm);
                self.builder
                    .ins()
                    .jump(res_blk, &[cranelift_codegen::ir::BlockArg::Value(r_mul)]);

                self.builder.switch_to_block(res_blk);
                let fval = self.builder.block_params(res_blk)[0];
                if self.is_promoted(dst) {
                    write_promoted(self.builder, self.reg_types, dst, fval);
                } else {
                    let dst_addr = reg_addr(self.builder, self.regs_base, dst);
                    store_const_tag(self.builder, dst_addr, TAG_F64, fval);
                }
                self.builder.ins().jump(done, &[]);
            }
            VCallExprKind::ArgFieldConst => {
                let arg_addr = reg_addr(self.builder, self.regs_base, arg0);
                let (arg_hdr, arg_tid) =
                    self.guard_object_header_and_tid_i32(arg_addr, direct_miss);
                let want_tid = self.builder.ins().ireduce(types::I32, payload);
                let tid_ok = self.builder.ins().icmp(IntCC::Equal, arg_tid, want_tid);
                self.continue_if(tid_ok, direct_miss);

                let off_s = self.builder.ins().ushr_imm_u(payload, 32);
                let off = self.builder.ins().band_imm_u(off_s, 0xFFFF);
                let fields_base = self
                    .builder
                    .ins()
                    .iadd_imm_s(arg_hdr, self.layout.obj_fields_offset as i64);
                let faddr = self.builder.ins().iadd(fields_base, off);
                let imm = self.builder.ins().sshr_imm_s(payload, 48);

                let k_shift = self
                    .builder
                    .ins()
                    .ushr_imm_u(meta, FIELD_EXPR_KIND0_SHIFT as i64);
                let k0 = self.builder.ins().band_imm_u(k_shift, 0x3);
                let is_i32 = self.builder.ins().icmp_imm_u(IntCC::Equal, k0, 0);
                let b_i32 = self.builder.create_block();
                let b_other = self.builder.create_block();
                let b_u32 = self.builder.create_block();
                let b_i64 = self.builder.create_block();
                let b_val = self.builder.create_block();
                self.builder.set_cold_block(b_other);
                self.builder.set_cold_block(b_u32);
                self.builder.set_cold_block(b_i64);
                self.builder.append_block_param(b_val, types::I64);
                self.builder.ins().brif(is_i32, b_i32, &[], b_other, &[]);
                self.builder.switch_to_block(b_i32);
                let v32 = self.builder.ins().sload32(flags, faddr, 0);
                self.builder
                    .ins()
                    .jump(b_val, &[cranelift_codegen::ir::BlockArg::Value(v32)]);
                self.builder.switch_to_block(b_other);
                let is_u32 = self
                    .builder
                    .ins()
                    .icmp_imm_u(IntCC::Equal, k0, FIELD_EXPR_KIND_U32 as i64);
                self.builder.ins().brif(is_u32, b_u32, &[], b_i64, &[]);
                self.builder.switch_to_block(b_u32);
                let vu32 = self.builder.ins().uload32(flags, faddr, 0);
                self.builder
                    .ins()
                    .jump(b_val, &[cranelift_codegen::ir::BlockArg::Value(vu32)]);
                self.builder.switch_to_block(b_i64);
                let v64 = self.builder.ins().load(types::I64, flags, faddr, 0);
                self.builder
                    .ins()
                    .jump(b_val, &[cranelift_codegen::ir::BlockArg::Value(v64)]);
                self.builder.switch_to_block(b_val);
                let lhs = self.builder.block_params(b_val)[0];
                self.emit_vcall_expr_int_binop_finish(dst, op, lhs, imm, meta, done);
            }
            VCallExprKind::StrLenConst => {
                let arg_addr = reg_addr(self.builder, self.regs_base, arg0);
                let arg_tag = load_tag(self.builder, arg_addr);
                let is_str = self
                    .builder
                    .ins()
                    .icmp_imm_s(IntCC::Equal, arg_tag, TAG_STR as i64);
                self.continue_if(is_str, direct_miss);
                let arg_bits = load_payload_i64(self.builder, arg_addr);
                let str_hdr = self
                    .builder
                    .ins()
                    .band_imm_s(arg_bits, self.layout.str_handle_addr_mask as i64);
                let tflags = self
                    .builder
                    .ins()
                    .uload8(types::I32, flags, str_hdr, self.layout.str_flags_offset);
                let ascii = self
                    .builder
                    .ins()
                    .band_imm_s(tflags, self.layout.str_ascii_bit as i64);
                self.continue_if(ascii, direct_miss);
                let lhs = self
                    .builder
                    .ins()
                    .uload32(flags, str_hdr, self.layout.str_len_offset);
                self.emit_vcall_expr_int_binop_finish(dst, op, lhs, payload, meta, done);
            }
        }

        // Cold fallback to bimorphic direct JIT-to-JIT IC (warms `pic_ptr`).
        self.builder.switch_to_block(direct_miss);
        self.emit_vcall_direct_ic_with_tid(
            dst,
            obj,
            method,
            args,
            ic_ptr,
            linear_offset,
            tid32,
            core::ptr::null(),
            pic_ptr,
            core::ptr::null(),
            done,
            true,
        );

        self.builder.switch_to_block(slow_tag);
        self.emit_vcall_helper(dst, obj, method, args, AbiOpaqueSpan::EMPTY, ic_ptr, linear_offset);
        self.builder.ins().jump(done, &[]);
        self.builder.switch_to_block(done);
    }

    fn emit_vcall_expr_int_binop_finish(
        &mut self,
        dst: u32,
        op: cranelift_codegen::ir::Value,
        lhs: cranelift_codegen::ir::Value,
        rhs: cranelift_codegen::ir::Value,
        meta: cranelift_codegen::ir::Value,
        done: cranelift_codegen::ir::Block,
    ) {
        use z42_rs::engine::scalar::{FieldExprOp, FIELD_EXPR_I32_RESULT_BIT};
        let res_blk = self.builder.create_block();
        self.builder.append_block_param(res_blk, types::I64);
        let add_blk = self.builder.create_block();
        let not_add = self.builder.create_block();
        let sub_blk = self.builder.create_block();
        let other_op = self.builder.create_block();
        let b_rsub = self.builder.create_block();
        let b_chk_mul = self.builder.create_block();
        let b_mul = self.builder.create_block();
        let b_chk_and = self.builder.create_block();
        let b_and = self.builder.create_block();
        let b_chk_or = self.builder.create_block();
        let b_or = self.builder.create_block();
        let b_xor = self.builder.create_block();
        for b in [other_op, b_rsub, b_chk_mul, b_mul, b_chk_and, b_and, b_chk_or, b_or, b_xor] {
            self.builder.set_cold_block(b);
        }

        let is_add = self
            .builder
            .ins()
            .icmp_imm_u(IntCC::Equal, op, FieldExprOp::Add as i64);
        self.builder.ins().brif(is_add, add_blk, &[], not_add, &[]);
        self.builder.switch_to_block(add_blk);
        let r_add = self.builder.ins().iadd(lhs, rhs);
        self.builder
            .ins()
            .jump(res_blk, &[cranelift_codegen::ir::BlockArg::Value(r_add)]);

        self.builder.switch_to_block(not_add);
        let is_sub = self
            .builder
            .ins()
            .icmp_imm_u(IntCC::Equal, op, FieldExprOp::Sub as i64);
        self.builder.ins().brif(is_sub, sub_blk, &[], other_op, &[]);
        self.builder.switch_to_block(sub_blk);
        let r_sub = self.builder.ins().isub(lhs, rhs);
        self.builder
            .ins()
            .jump(res_blk, &[cranelift_codegen::ir::BlockArg::Value(r_sub)]);

        self.builder.switch_to_block(other_op);
        let is_rsub = self
            .builder
            .ins()
            .icmp_imm_u(IntCC::Equal, op, FieldExprOp::ReverseSub as i64);
        self.builder.ins().brif(is_rsub, b_rsub, &[], b_chk_mul, &[]);
        self.builder.switch_to_block(b_rsub);
        let r_rsub = self.builder.ins().isub(rhs, lhs);
        self.builder
            .ins()
            .jump(res_blk, &[cranelift_codegen::ir::BlockArg::Value(r_rsub)]);

        self.builder.switch_to_block(b_chk_mul);
        let is_mul = self
            .builder
            .ins()
            .icmp_imm_u(IntCC::Equal, op, FieldExprOp::Mul as i64);
        self.builder.ins().brif(is_mul, b_mul, &[], b_chk_and, &[]);
        self.builder.switch_to_block(b_mul);
        let r_mul = self.builder.ins().imul(lhs, rhs);
        self.builder
            .ins()
            .jump(res_blk, &[cranelift_codegen::ir::BlockArg::Value(r_mul)]);

        self.builder.switch_to_block(b_chk_and);
        let is_and = self
            .builder
            .ins()
            .icmp_imm_u(IntCC::Equal, op, FieldExprOp::BitAnd as i64);
        self.builder.ins().brif(is_and, b_and, &[], b_chk_or, &[]);
        self.builder.switch_to_block(b_and);
        let r_and = self.builder.ins().band(lhs, rhs);
        self.builder
            .ins()
            .jump(res_blk, &[cranelift_codegen::ir::BlockArg::Value(r_and)]);

        self.builder.switch_to_block(b_chk_or);
        let is_or = self
            .builder
            .ins()
            .icmp_imm_u(IntCC::Equal, op, FieldExprOp::BitOr as i64);
        self.builder.ins().brif(is_or, b_or, &[], b_xor, &[]);
        self.builder.switch_to_block(b_or);
        let r_or = self.builder.ins().bor(lhs, rhs);
        self.builder
            .ins()
            .jump(res_blk, &[cranelift_codegen::ir::BlockArg::Value(r_or)]);

        self.builder.switch_to_block(b_xor);
        let r_xor = self.builder.ins().bxor(lhs, rhs);
        self.builder
            .ins()
            .jump(res_blk, &[cranelift_codegen::ir::BlockArg::Value(r_xor)]);

        self.builder.switch_to_block(res_blk);
        let raw_res = self.builder.block_params(res_blk)[0];
        let is_i32_res = self
            .builder
            .ins()
            .band_imm_u(meta, FIELD_EXPR_I32_RESULT_BIT as i64);
        let res32 = self.builder.ins().ireduce(types::I32, raw_res);
        let res32_sext = self.builder.ins().sextend(types::I64, res32);
        let final_res = self.builder.ins().select(is_i32_res, res32_sext, raw_res);
        self.emit_store_i64_dst(dst, final_res);
        self.builder.ins().jump(done, &[]);
    }

    /// Emit the inline monomorphic/bimorphic field-expression probe for a `VCall` whose
    /// receiver is already verified to be `TAG_OBJECT` with header pointer `hdr` and runtime
    /// `TypeId` in `tid32`. Returns the allocated PIC pointer to pass on the slow path.
    ///
    /// On a slot hit, loads 1 (`UnaryFieldBinOp`) or 2 (`NullaryFieldBinOp`) integer fields
    /// directly from `hdr + obj_fields_offset + off`, executes the binary op, wraps to `i32`
    /// if required, stores to `dst`, and jumps to `done`. On miss, branches to `miss_blk`.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn emit_vcall_field_expr_pic_probe(
        &mut self,
        dst: u32,
        hdr: cranelift_codegen::ir::Value,
        tid32: cranelift_codegen::ir::Value,
        arg0_val: Option<cranelift_codegen::ir::Value>,
        miss_blk: cranelift_codegen::ir::Block,
        done: cranelift_codegen::ir::Block,
    ) -> *const crate::compiler::JitVCallFieldExprPic {
        use z42_rs::engine::scalar::{
            FIELD_EXPR_KIND0_SHIFT, FIELD_EXPR_KIND1_SHIFT, FIELD_EXPR_KIND_U32,
            FIELD_EXPR_OP_SHIFT,
        };
        let pic_box = Box::new(crate::compiler::JitVCallFieldExprPic::new());
        let pic_ptr: *const crate::compiler::JitVCallFieldExprPic = &*pic_box;
        self.ics.vcall_field_expr_pics.push(pic_box);

        let flags = MemFlagsData::trusted();
        let pic_addr = self.builder.ins().iconst(self.ptr, pic_ptr as i64);
        let hit_blk = self.builder.create_block();
        self.builder.append_block_param(hit_blk, self.ptr);
        self.builder.append_block_param(hit_blk, types::I64);

        let s1_blk = self.builder.create_block();
        self.builder.set_cold_block(s1_blk);
        let meta0 = self.builder.ins().atomic_load(types::I64, flags, pic_addr);
        let tid0 = self.builder.ins().ireduce(types::I32, meta0);
        let m0 = self.builder.ins().icmp(IntCC::Equal, tid32, tid0);
        self.builder.ins().brif(
            m0,
            hit_blk,
            &[
                cranelift_codegen::ir::BlockArg::Value(pic_addr),
                cranelift_codegen::ir::BlockArg::Value(meta0),
            ],
            s1_blk,
            &[],
        );

        self.builder.switch_to_block(s1_blk);
        let s1_addr = self.builder.ins().iadd_imm_s(
            pic_addr,
            crate::compiler::JitVCallFieldExprSlot::STRIDE as i64,
        );
        let meta1 = self.builder.ins().atomic_load(types::I64, flags, s1_addr);
        let tid1 = self.builder.ins().ireduce(types::I32, meta1);
        let m1 = self.builder.ins().icmp(IntCC::Equal, tid32, tid1);
        self.builder.ins().brif(
            m1,
            hit_blk,
            &[
                cranelift_codegen::ir::BlockArg::Value(s1_addr),
                cranelift_codegen::ir::BlockArg::Value(meta1),
            ],
            miss_blk,
            &[],
        );

        self.builder.switch_to_block(hit_blk);
        let slot_addr = self.builder.block_params(hit_blk)[0];
        let meta = self.builder.block_params(hit_blk)[1];
        let offsets = self.builder.ins().load(
            types::I64,
            flags,
            slot_addr,
            crate::compiler::JitVCallFieldExprSlot::OFFSETS_OFFSET,
        );
        let fields_base = self
            .builder
            .ins()
            .iadd_imm_s(hdr, self.layout.obj_fields_offset as i64);

        let load_field_slow = |cx: &mut Self,
                               addr: cranelift_codegen::ir::Value,
                               kind: cranelift_codegen::ir::Value| {
            let b_i32 = cx.builder.create_block();
            let b_other = cx.builder.create_block();
            let b_u32 = cx.builder.create_block();
            let b_i64 = cx.builder.create_block();
            let merge = cx.builder.create_block();
            for b in [b_i32, b_other, b_u32, b_i64, merge] {
                cx.builder.set_cold_block(b);
            }
            cx.builder.append_block_param(merge, types::I64);
            let is_i32 = cx.builder.ins().icmp_imm_u(IntCC::Equal, kind, 0);
            cx.builder.ins().brif(is_i32, b_i32, &[], b_other, &[]);
            cx.builder.switch_to_block(b_i32);
            let v32 = cx.builder.ins().sload32(flags, addr, 0);
            cx.builder
                .ins()
                .jump(merge, &[cranelift_codegen::ir::BlockArg::Value(v32)]);
            cx.builder.switch_to_block(b_other);
            let is_u32 = cx
                .builder
                .ins()
                .icmp_imm_u(IntCC::Equal, kind, FIELD_EXPR_KIND_U32 as i64);
            cx.builder.ins().brif(is_u32, b_u32, &[], b_i64, &[]);
            cx.builder.switch_to_block(b_u32);
            let vu32 = cx.builder.ins().uload32(flags, addr, 0);
            cx.builder
                .ins()
                .jump(merge, &[cranelift_codegen::ir::BlockArg::Value(vu32)]);
            cx.builder.switch_to_block(b_i64);
            let v64 = cx.builder.ins().load(types::I64, flags, addr, 0);
            cx.builder
                .ins()
                .jump(merge, &[cranelift_codegen::ir::BlockArg::Value(v64)]);
            cx.builder.switch_to_block(merge);
            cx.builder.block_params(merge)[0]
        };

        let off0 = self.builder.ins().band_imm_u(offsets, 0xFFFF);
        let addr0 = self.builder.ins().iadd(fields_base, off0);
        let kinds_mask = if arg0_val.is_some() { 0x3i64 } else { 0xFi64 };
        let kinds_shift = self
            .builder
            .ins()
            .ushr_imm_u(meta, FIELD_EXPR_KIND0_SHIFT as i64);
        let kinds = self.builder.ins().band_imm_u(kinds_shift, kinds_mask);
        let all_i32 = self.builder.ins().icmp_imm_u(IntCC::Equal, kinds, 0);

        let b_fast = self.builder.create_block();
        let b_slow = self.builder.create_block();
        let b_ops = self.builder.create_block();
        self.builder.set_cold_block(b_slow);
        self.builder.append_block_param(b_ops, types::I64);
        self.builder.append_block_param(b_ops, types::I64);
        self.builder.ins().brif(all_i32, b_fast, &[], b_slow, &[]);

        self.builder.switch_to_block(b_fast);
        let fv0 = self.builder.ins().sload32(flags, addr0, 0);
        let (fl, fr) = if let Some(x) = arg0_val {
            (x, fv0)
        } else {
            let off1_s = self.builder.ins().ushr_imm_u(offsets, 16);
            let off1 = self.builder.ins().band_imm_u(off1_s, 0xFFFF);
            let addr1 = self.builder.ins().iadd(fields_base, off1);
            let fv1 = self.builder.ins().sload32(flags, addr1, 0);
            (fv0, fv1)
        };
        self.builder.ins().jump(
            b_ops,
            &[
                cranelift_codegen::ir::BlockArg::Value(fl),
                cranelift_codegen::ir::BlockArg::Value(fr),
            ],
        );

        self.builder.switch_to_block(b_slow);
        let k0 = self.builder.ins().band_imm_u(kinds, 0x3);
        let sv0 = load_field_slow(self, addr0, k0);
        let (sl, sr) = if let Some(x) = arg0_val {
            (x, sv0)
        } else {
            let off1_s = self.builder.ins().ushr_imm_u(offsets, 16);
            let off1 = self.builder.ins().band_imm_u(off1_s, 0xFFFF);
            let addr1 = self.builder.ins().iadd(fields_base, off1);
            let k1_shift = self
                .builder
                .ins()
                .ushr_imm_u(meta, FIELD_EXPR_KIND1_SHIFT as i64);
            let k1 = self.builder.ins().band_imm_u(k1_shift, 0x3);
            let sv1 = load_field_slow(self, addr1, k1);
            (sv0, sv1)
        };
        self.builder.ins().jump(
            b_ops,
            &[
                cranelift_codegen::ir::BlockArg::Value(sl),
                cranelift_codegen::ir::BlockArg::Value(sr),
            ],
        );

        self.builder.switch_to_block(b_ops);
        let lhs = self.builder.block_params(b_ops)[0];
        let rhs = self.builder.block_params(b_ops)[1];

        let op_shift = self.builder.ins().ushr_imm_u(meta, FIELD_EXPR_OP_SHIFT as i64);
        let op = self.builder.ins().band_imm_u(op_shift, 0xF);
        self.emit_vcall_expr_int_binop_finish(dst, op, lhs, rhs, meta, done);

        pic_ptr
    }

    /// Emit the inline monomorphic/bimorphic direct-call probe for a `VCall` whose receiver is
    /// already verified to be `TAG_OBJECT` with runtime `TypeId` in `tid32`.
    /// Branches directly to `done` on all paths; leaves `done` unswitched.
    /// When `cold_blocks` is true (fallback behind a field-reader or scalar-leaf PIC),
    /// all generated blocks are marked cold so hot getter/leaf loops stay compact.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn emit_vcall_direct_ic_with_tid(
        &mut self,
        dst: u32,
        obj: u32,
        method: AbiStr,
        args: AbiU32Span,
        ic_ptr: *const c_void,
        linear_offset: u32,
        tid32: cranelift_codegen::ir::Value,
        leaf_pic_ptr: *const core::sync::atomic::AtomicU64,
        field_expr_pic_ptr: *const crate::compiler::JitVCallFieldExprPic,
        guarded_ic_ptr: *const crate::compiler::JitAppendIc,
        done: cranelift_codegen::ir::Block,
        cold_blocks: bool,
    ) {
        let kind = DirectIcSlow::VCallDirect {
            obj,
            method,
            ic_ptr,
            leaf_pic_ptr,
            field_expr_pic_ptr,
            guarded_ic_ptr,
        };
        let saved_cold = self.in_cold_path;
        let target_done = if cold_blocks {
            self.in_cold_path = true;
            let cd = self.builder.create_block();
            self.builder.set_cold_block(cd);
            cd
        } else {
            done
        };
        self.emit_direct_call_ic_body(
            dst,
            Some(obj),
            args,
            Some(tid32),
            linear_offset,
            kind,
            target_done,
        );
        if cold_blocks {
            self.builder.switch_to_block(target_done);
            self.reload_promoted_dst(dst);
            self.builder.ins().jump(done, &[]);
        }
        self.in_cold_path = saved_cold;
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_direct_call_ic_body(
        &mut self,
        dst: u32,
        receiver_reg: Option<u32>,
        args: AbiU32Span,
        expected_tid: Option<cranelift_codegen::ir::Value>,
        linear_offset: u32,
        slow_kind: DirectIcSlow,
        done: cranelift_codegen::ir::Block,
    ) {
        use z42_rs::engine::layout::{
            NATIVE_FRAME_HAS_RET_OFFSET, NATIVE_FRAME_REGS_PTR_OFFSET, NATIVE_FRAME_RET_OFFSET,
        };
        use z42_rs::engine::services::{AbiFrameStack, AbiVmFrame, ABI_FRAME_REGS_TAG};

        let Some((sig_jit_fn, nf_slot)) = self.direct_call_ctx else {
            match slow_kind {
                DirectIcSlow::DirectCall {
                    func,
                    method_id,
                    token_ptr,
                    ..
                } => self.emit_call_helper(
                    dst,
                    func,
                    args,
                    AbiOpaqueSpan::EMPTY,
                    method_id,
                    token_ptr,
                    linear_offset,
                ),
                DirectIcSlow::VCallDirect {
                    obj,
                    method,
                    ic_ptr,
                    leaf_pic_ptr,
                    ..
                } => {
                    if !leaf_pic_ptr.is_null() {
                        self.emit_vcall_leaf_helper(
                            dst,
                            obj,
                            method,
                            args,
                            ic_ptr,
                            linear_offset,
                            leaf_pic_ptr,
                        );
                    } else {
                        self.emit_vcall_helper(
                            dst,
                            obj,
                            method,
                            args,
                            AbiOpaqueSpan::EMPTY,
                            ic_ptr,
                            linear_offset,
                        );
                    }
                }
            }
            self.builder.ins().jump(done, &[]);
            return;
        };

        let (ic_ptr_addr, check_slot1) = match &slow_kind {
            DirectIcSlow::DirectCall { .. } => {
                let ic_box = Box::new(crate::compiler::JitDirectCallIc::new());
                let ic_ptr: *const crate::compiler::JitDirectCallIc = &*ic_box;
                self.ics.direct_call_ics.push(ic_box);
                (ic_ptr as usize, false)
            }
            DirectIcSlow::VCallDirect { .. } => {
                let ic_box = Box::new(crate::compiler::JitVCallDirectIc::new());
                let ic_ptr: *const crate::compiler::JitVCallDirectIc = &*ic_box;
                self.ics.vcall_direct_ics.push(ic_box);
                (ic_ptr as usize, !self.in_cold_path)
            }
        };

        let flags = MemFlagsData::trusted();
        let slow = self.builder.create_block();
        let post_cold = self.builder.create_block();
        let err_merge = self.builder.create_block();
        self.builder.set_cold_block(slow);
        self.builder.set_cold_block(post_cold);
        self.builder.set_cold_block(err_merge);
        self.builder.append_block_param(err_merge, types::I8);

        // 1. Acquire load of compiled callee entry pointer (`code_ptr != null`).
        let ic_addr = self.builder.ins().iconst(self.ptr, ic_ptr_addr as i64);
        let code0 = self.builder.ins().atomic_load(self.ptr, flags, ic_addr);
        let is_cold0 = self.builder.ins().icmp_imm_u(IntCC::Equal, code0, 0);
        self.continue_unless(is_cold0, slow);

        // Optional monomorphic / bimorphic receiver `TypeId` check for `VCall` sites.
        let (sel_ic, sel_code) = if let Some(tid32) = expected_tid {
            let cached_tid0 = self.builder.ins().load(
                types::I32,
                flags,
                ic_addr,
                crate::compiler::JitDirectCallIc::EXPECTED_TID_OFFSET,
            );
            let tid_match0 = self.builder.ins().icmp(IntCC::Equal, tid32, cached_tid0);
            if check_slot1 {
                let check_s1 = self.builder.create_block();
                let dispatch = self.builder.create_block();
                self.builder.append_block_param(dispatch, self.ptr);
                self.builder.append_block_param(dispatch, self.ptr);
                self.builder.ins().brif(
                    tid_match0,
                    dispatch,
                    &[
                        cranelift_codegen::ir::BlockArg::Value(ic_addr),
                        cranelift_codegen::ir::BlockArg::Value(code0),
                    ],
                    check_s1,
                    &[],
                );

                self.builder.switch_to_block(check_s1);
                let ic1_addr = self.builder.ins().iadd_imm_s(
                    ic_addr,
                    crate::compiler::JitVCallDirectIc::SLOT1_OFFSET as i64,
                );
                let code1 = self.builder.ins().atomic_load(self.ptr, flags, ic1_addr);
                let is_cold1 = self.builder.ins().icmp_imm_u(IntCC::Equal, code1, 0);
                self.continue_unless(is_cold1, slow);
                let cached_tid1 = self.builder.ins().load(
                    types::I32,
                    flags,
                    ic1_addr,
                    crate::compiler::JitDirectCallIc::EXPECTED_TID_OFFSET,
                );
                let tid_match1 = self.builder.ins().icmp(IntCC::Equal, tid32, cached_tid1);
                self.builder.ins().brif(
                    tid_match1,
                    dispatch,
                    &[
                        cranelift_codegen::ir::BlockArg::Value(ic1_addr),
                        cranelift_codegen::ir::BlockArg::Value(code1),
                    ],
                    slow,
                    &[],
                );

                self.builder.switch_to_block(dispatch);
                let params = self.builder.block_params(dispatch);
                (params[0], params[1])
            } else {
                self.continue_if(tid_match0, slow);
                (ic_addr, code0)
            }
        } else {
            (ic_addr, code0)
        };

        let fs_addr = self
            .builder
            .ins()
            .iadd_imm_s(self.ctx_val, self.layout.vm_frame_stack_offset as i64);
        let slab_addr = self
            .builder
            .ins()
            .iadd_imm_s(self.ctx_val, self.layout.vm_reg_slab_offset as i64);
        let nf_addr = self.builder.ins().stack_addr(self.ptr, nf_slot, 0);

        // 2. Single combined guard: call-barrier settled, `AbiFrameStack` has room
        //    (JIT code always executes with `fs_len >= 1`), and `RegSlab` has room
        //    (`frame_len >= 1` guarantees `slab_cap >= 1` and `!slab_ptr.is_null()`).
        let ready_ptr = self.builder.ins().load(
            self.ptr,
            flags,
            sel_ic,
            crate::compiler::JitDirectCallIc::READY_PTR_OFFSET,
        );
        let epoch_ptr = self.builder.ins().load(
            self.ptr,
            flags,
            sel_ic,
            crate::compiler::JitDirectCallIc::EPOCH_PTR_OFFSET,
        );
        let ready = self.builder.ins().atomic_load(types::I32, flags, ready_ptr);
        let epoch = self.builder.ins().atomic_load(types::I32, flags, epoch_ptr);
        let settled = self.builder.ins().icmp(IntCC::Equal, ready, epoch);

        let fs_len = self
            .builder
            .ins()
            .load(types::I64, flags, fs_addr, AbiFrameStack::LEN_OFFSET);
        let fs_cap = self
            .builder
            .ins()
            .load(types::I64, flags, fs_addr, AbiFrameStack::CAP_OFFSET);
        let fs_has_room = self.builder.ins().icmp(IntCC::UnsignedLessThan, fs_len, fs_cap);

        let slab_len = self.builder.ins().load(types::I64, flags, slab_addr, 8);
        let slab_cap = self.builder.ins().load(types::I64, flags, slab_addr, 16);
        let frame_len = self.builder.ins().uload32(
            flags,
            sel_ic,
            crate::compiler::JitDirectCallIc::FRAME_LEN_OFFSET,
        );
        let slab_new = self.builder.ins().iadd(slab_len, frame_len);
        let slab_has_room = self
            .builder
            .ins()
            .icmp(IntCC::UnsignedLessThanOrEqual, slab_new, slab_cap);

        let ok1 = self.builder.ins().band(settled, fs_has_room);
        let all_ok = self.builder.ins().band(ok1, slab_has_room);
        self.continue_if(all_ok, slow);

        // 3. Bump `RegSlab::len` and copy caller arguments directly into `callee_regs[0..argc]`.
        let slab_ptr = self.builder.ins().load(self.ptr, flags, slab_addr, 0);
        self.builder.ins().store(flags, slab_new, slab_addr, 8);
        let slab_byte_off = self.builder.ins().ishl_imm_u(slab_len, 4);
        let callee_regs = self.builder.ins().iadd(slab_ptr, slab_byte_off);

        let copy_arg = |cx: &mut Self, slot_idx: usize, arg_reg: u32| {
            let dst_off = (slot_idx as i32) * 16;
            if cx.promoted.get(arg_reg as usize).copied().unwrap_or(false) {
                let is_f64 = cx.reg_types.get(arg_reg as usize).copied()
                    == Some(z42_rs::engine::ir::IrType::F64);
                let tag = cx
                    .builder
                    .ins()
                    .iconst(types::I64, if is_f64 { TAG_F64 } else { TAG_I64 } as i64);
                let v = read_promoted(cx.builder, arg_reg);
                cx.builder.ins().store(flags, tag, callee_regs, dst_off);
                cx.builder.ins().store(flags, v, callee_regs, dst_off + 8);
            } else {
                let src_addr = reg_addr(cx.builder, cx.regs_base, arg_reg);
                let lo = cx.builder.ins().load(types::I64, flags, src_addr, 0);
                let hi = cx.builder.ins().load(types::I64, flags, src_addr, 8);
                cx.builder.ins().store(flags, lo, callee_regs, dst_off);
                cx.builder.ins().store(flags, hi, callee_regs, dst_off + 8);
            }
        };

        let arg_base = if let Some(recv) = receiver_reg {
            copy_arg(self, 0, recv);
            1
        } else {
            0
        };
        let args_slice = unsafe { args.as_slice() };
        for (i, &arg_reg) in args_slice.iter().enumerate() {
            copy_arg(self, arg_base + i, arg_reg);
        }

        // 4. Populate reusable `NativeFrame` (`method_type_args` was zeroed once in prologue).
        let dst_read = self.reg_reads.get(dst as usize).copied().unwrap_or(true);
        let dst_prom = self.is_promoted(dst);
        let dst_needed = dst_read || dst_prom;
        let zero64 = self.builder.ins().iconst(types::I64, 0);
        self.builder
            .ins()
            .store(flags, callee_regs, nf_addr, NATIVE_FRAME_REGS_PTR_OFFSET as i32);
        self.builder
            .ins()
            .store(flags, frame_len, nf_addr, NATIVE_FRAME_REGS_PTR_OFFSET as i32 + 8);
        self.builder
            .ins()
            .store(flags, frame_len, nf_addr, NATIVE_FRAME_REGS_PTR_OFFSET as i32 + 16);
        if dst_needed {
            let null_tag64 = self.builder.ins().iconst(types::I64, TAG_NULL as i64);
            self.builder
                .ins()
                .store(flags, null_tag64, nf_addr, NATIVE_FRAME_RET_OFFSET as i32);
            self.builder
                .ins()
                .store(flags, zero64, nf_addr, NATIVE_FRAME_RET_OFFSET as i32 + 8);
        }
        // Zero `has_ret` (1 B) + `_pad` (3 B) + `frame_id` (4 B) in one 8-byte store.
        self.builder
            .ins()
            .store(flags, zero64, nf_addr, NATIVE_FRAME_HAS_RET_OFFSET as i32);

        // 5. Stamp caller `pc` and push callee `AbiVmFrame` onto `AbiFrameStack`.
        let fs_ptr = self
            .builder
            .ins()
            .load(self.ptr, flags, fs_addr, AbiFrameStack::PTR_OFFSET);
        let frame_stride = self.builder.ins().iconst(types::I64, AbiVmFrame::SIZE as i64);
        let callee_off = self.builder.ins().imul(fs_len, frame_stride);
        let callee_slot = self.builder.ins().iadd(fs_ptr, callee_off);
        let caller_pc_val = self.builder.ins().iconst(types::I32, linear_offset as i64);
        self.builder.ins().store(
            flags,
            caller_pc_val,
            callee_slot,
            AbiVmFrame::PC_OFFSET - (AbiVmFrame::SIZE as i32),
        );

        let callee_func = self.builder.ins().load(
            self.ptr,
            flags,
            sel_ic,
            crate::compiler::JitDirectCallIc::FUNC_OFFSET,
        );
        let tagged_regs = self.builder.ins().bor_imm_u(
            nf_addr,
            (ABI_FRAME_REGS_TAG | z42_rs::engine::services::ABI_FRAME_NATIVE_TAG) as i64,
        );
        let pc_unset = self.builder.ins().iconst(types::I32, u32::MAX as i64);
        let saved_seq = self
            .builder
            .ins()
            .load(types::I32, flags, fs_addr, AbiFrameStack::ARENA_SEQ_OFFSET);
        let bases0 = self
            .builder
            .ins()
            .load(types::I64, flags, fs_addr, AbiFrameStack::BASES0_OFFSET);
        let bases1 = self
            .builder
            .ins()
            .load(types::I64, flags, fs_addr, AbiFrameStack::BASES1_OFFSET);

        self.builder
            .ins()
            .store(flags, callee_func, callee_slot, AbiVmFrame::FUNC_OFFSET);
        self.builder
            .ins()
            .store(flags, tagged_regs, callee_slot, AbiVmFrame::REGS_OFFSET);
        self.builder
            .ins()
            .store(flags, pc_unset, callee_slot, AbiVmFrame::PC_OFFSET);
        self.builder
            .ins()
            .store(flags, saved_seq, callee_slot, AbiVmFrame::ARENA_SEQ_OFFSET);
        self.builder
            .ins()
            .store(flags, bases0, callee_slot, AbiVmFrame::BASES0_OFFSET);
        self.builder
            .ins()
            .store(flags, bases1, callee_slot, AbiVmFrame::BASES1_OFFSET);

        let fs_new_len = self.builder.ins().iadd_imm_u(fs_len, 1);
        self.builder
            .ins()
            .store(flags, fs_new_len, fs_addr, AbiFrameStack::LEN_OFFSET);
        self.builder
            .ins()
            .store(flags, fs_new_len, fs_addr, AbiFrameStack::DEPTH_OFFSET);

        // 6. Direct native JIT-to-JIT call and immediate `RegSlab::len` restore.
        let call_inst = self
            .builder
            .ins()
            .call_indirect(sig_jit_fn, sel_code, &[nf_addr, self.ctx_val]);
        let rc = self.builder.inst_results(call_inst)[0];
        self.builder.ins().store(flags, slab_len, slab_addr, 8);

        // 7. Single post-call branch: `(cur_seq == saved_seq) & (rc == 0)` handles
        //    arena-clean pop and unconditional `nf.ret` copy (`nf.ret` was pre-nulled).
        let cur_seq = self
            .builder
            .ins()
            .load(types::I32, flags, fs_addr, AbiFrameStack::ARENA_SEQ_OFFSET);
        let arena_clean = self.builder.ins().icmp(IntCC::Equal, cur_seq, saved_seq);
        let rc_zero = self.builder.ins().icmp_imm_u(IntCC::Equal, rc, 0);
        let fast_ok = self.builder.ins().band(arena_clean, rc_zero);
        self.continue_if(fast_ok, post_cold);

        self.builder
            .ins()
            .store(flags, fs_len, fs_addr, AbiFrameStack::LEN_OFFSET);
        self.builder
            .ins()
            .store(flags, fs_len, fs_addr, AbiFrameStack::DEPTH_OFFSET);
        let inline_prom_write = dst_prom && !self.in_cold_path;
        if dst_needed {
            if inline_prom_write {
                let v = if is_typed(self.reg_types, dst, z42_rs::engine::ir::IrType::F64) {
                    self.builder.ins().load(
                        types::F64,
                        flags,
                        nf_addr,
                        NATIVE_FRAME_RET_OFFSET as i32 + 8,
                    )
                } else {
                    self.builder.ins().load(
                        types::I64,
                        flags,
                        nf_addr,
                        NATIVE_FRAME_RET_OFFSET as i32 + 8,
                    )
                };
                write_promoted(self.builder, self.reg_types, dst, v);
            } else {
                let ret_lo = self
                    .builder
                    .ins()
                    .load(types::I64, flags, nf_addr, NATIVE_FRAME_RET_OFFSET as i32);
                let ret_hi = self
                    .builder
                    .ins()
                    .load(types::I64, flags, nf_addr, NATIVE_FRAME_RET_OFFSET as i32 + 8);
                let dst_addr = reg_addr(self.builder, self.regs_base, dst);
                self.builder.ins().store(flags, ret_lo, dst_addr, 0);
                self.builder.ins().store(flags, ret_hi, dst_addr, 8);
            }
        }
        self.builder.ins().jump(done, &[]);

        // 8. Cold post-call handler (arena-dirty pop and/or nonzero return status).
        self.builder.switch_to_block(post_cold);
        let post_dst = self
            .builder
            .ins()
            .iconst(types::I32, if dst_needed { dst as i64 } else { u32::MAX as i64 });
        let post_inst = self.builder.ins().call(
            self.hr_direct_call_post_cold,
            &[
                self.frame_val,
                self.ctx_val,
                post_dst,
                nf_addr,
                saved_seq,
                fs_len,
                rc,
            ],
        );
        let post_rc = self.builder.inst_results(post_inst)[0];
        if inline_prom_write {
            let post_ok = self.builder.create_block();
            self.builder.set_cold_block(post_ok);
            self.builder.ins().brif(
                post_rc,
                err_merge,
                &[cranelift_codegen::ir::BlockArg::Value(post_rc)],
                post_ok,
                &[],
            );
            self.builder.switch_to_block(post_ok);
            self.reload_promoted_dst(dst);
            self.builder.ins().jump(done, &[]);
        } else {
            self.builder.ins().brif(
                post_rc,
                err_merge,
                &[cranelift_codegen::ir::BlockArg::Value(post_rc)],
                done,
                &[],
            );
        }

        // 9. Cold slow path: warms IC, handles cold/interp/variadic/barrier-pending calls.
        self.builder.switch_to_block(slow);
        let slow_rc = match slow_kind {
            DirectIcSlow::DirectCall {
                func,
                method_id,
                token_ptr,
                append_ic_ptr,
            } => {
                if !append_ic_ptr.is_null() {
                    self.emit_call_append_helper_raw(
                        dst,
                        func,
                        args,
                        method_id,
                        token_ptr,
                        linear_offset,
                        append_ic_ptr,
                        ic_ptr_addr as *const crate::compiler::JitDirectCallIc,
                    )
                } else {
                    self.emit_call_direct_helper_raw(
                        dst,
                        func,
                        args,
                        method_id,
                        token_ptr,
                        linear_offset,
                        ic_ptr_addr as *const crate::compiler::JitDirectCallIc,
                    )
                }
            }
            DirectIcSlow::VCallDirect {
                obj,
                method,
                ic_ptr: vcall_ic_ptr,
                leaf_pic_ptr,
                field_expr_pic_ptr,
                guarded_ic_ptr,
            } => self.emit_vcall_direct_helper_raw(
                dst,
                obj,
                method,
                args,
                vcall_ic_ptr,
                linear_offset,
                leaf_pic_ptr,
                ic_ptr_addr as *const crate::compiler::JitVCallDirectIc,
                field_expr_pic_ptr,
                guarded_ic_ptr,
            ),
        };
        if inline_prom_write {
            let slow_ok = self.builder.create_block();
            self.builder.set_cold_block(slow_ok);
            self.builder.ins().brif(
                slow_rc,
                err_merge,
                &[cranelift_codegen::ir::BlockArg::Value(slow_rc)],
                slow_ok,
                &[],
            );
            self.builder.switch_to_block(slow_ok);
            self.reload_promoted_dst(dst);
            self.builder.ins().jump(done, &[]);
        } else {
            self.builder.ins().brif(
                slow_rc,
                err_merge,
                &[cranelift_codegen::ir::BlockArg::Value(slow_rc)],
                done,
                &[],
            );
        }

        // 10. Single shared nonzero error/throw/suspend dispatch block.
        self.builder.switch_to_block(err_merge);
        let err_rc = self.builder.block_params(err_merge)[0];
        self.check_call_site_nonzero(err_rc, dst, done);
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_vcall_direct_helper_raw(
        &mut self,
        dst: u32,
        obj: u32,
        method: AbiStr,
        args: AbiU32Span,
        ic_ptr: *const c_void,
        linear_offset: u32,
        leaf_pic_ptr: *const core::sync::atomic::AtomicU64,
        direct_ic_ptr: *const crate::compiler::JitVCallDirectIc,
        field_expr_pic_ptr: *const crate::compiler::JitVCallFieldExprPic,
        guarded_ic_ptr: *const crate::compiler::JitAppendIc,
    ) -> cranelift_codegen::ir::Value {
        self.spill_promoted_reg(obj);
        self.spill_promoted_regs_slice(unsafe { args.as_slice() });
        let d = self.ri(dst);
        let o = self.ri(obj);
        let (mp, ml) = self.span_val(method);
        let (ap, al) = self.reg_span_val(args);
        let ic_val = self.builder.ins().iconst(self.ptr, ic_ptr as i64);
        let off_val = self.builder.ins().iconst(types::I32, linear_offset as i64);
        let pic_val = self.builder.ins().iconst(self.ptr, leaf_pic_ptr as i64);
        let dic_val = self.builder.ins().iconst(self.ptr, direct_ic_ptr as i64);
        let epic_val = self
            .builder
            .ins()
            .iconst(self.ptr, field_expr_pic_ptr as i64);
        let gic_val = self.builder.ins().iconst(self.ptr, guarded_ic_ptr as i64);
        let inst = self.builder.ins().call(
            self.hr_vcall_direct,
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
                dic_val,
                epic_val,
                gic_val,
            ],
        );
        self.builder.inst_results(inst)[0]
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_call_direct_helper_raw(
        &mut self,
        dst: u32,
        func: AbiStr,
        args: AbiU32Span,
        method_id: u32,
        token_ptr: *const c_void,
        linear_offset: u32,
        direct_ic_ptr: *const crate::compiler::JitDirectCallIc,
    ) -> cranelift_codegen::ir::Value {
        self.spill_promoted_regs_slice(unsafe { args.as_slice() });
        let d = self.ri(dst);
        let (np, nl) = self.span_val(func);
        let (ap, al) = self.reg_span_val(args);
        let mid_val = self.builder.ins().iconst(types::I32, method_id as i64);
        let ic_val = self.builder.ins().iconst(self.ptr, token_ptr as i64);
        let off_val = self.builder.ins().iconst(types::I32, linear_offset as i64);
        let dic_val = self.builder.ins().iconst(self.ptr, direct_ic_ptr as i64);
        let inst = self.builder.ins().call(
            self.hr_call_direct,
            &[
                self.frame_val,
                self.ctx_val,
                d,
                mid_val,
                np,
                nl,
                ap,
                al,
                ic_val,
                off_val,
                dic_val,
            ],
        );
        self.builder.inst_results(inst)[0]
    }
}

pub(super) enum VCallExprKind {
    F64Leaf,
    ArgFieldConst,
    StrLenConst,
}

enum DirectIcSlow {
    DirectCall {
        func: AbiStr,
        method_id: u32,
        token_ptr: *const c_void,
        append_ic_ptr: *const crate::compiler::JitAppendIc,
    },
    VCallDirect {
        obj: u32,
        method: AbiStr,
        ic_ptr: *const c_void,
        leaf_pic_ptr: *const core::sync::atomic::AtomicU64,
        field_expr_pic_ptr: *const crate::compiler::JitVCallFieldExprPic,
        guarded_ic_ptr: *const crate::compiler::JitAppendIc,
    },
}

#[cfg(test)]
#[path = "call_tests.rs"]
mod call_tests;

