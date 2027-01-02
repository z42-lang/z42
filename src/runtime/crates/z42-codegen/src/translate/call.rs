//! Call/Builtin/CallNative/closure (LoadFn/MkClos/CallIndirect) translation.

use super::ctx::TxCtx;
use super::*;
use core::ffi::c_void;
use z42_rs::engine::ir::{AbiOpaqueSpan, AbiStr, AbiU32Span, IrAuxSite, IrInsn};

impl<'a, 'b> TxCtx<'a, 'b> {
    pub(super) fn tr_call(&mut self, instr: &IrInsn) -> Result<(), String> {
        match *instr {
            IrInsn::Call { dst, site } => {
                let cs = self.call_sites[site as usize];
                let args_slice = unsafe { cs.args.as_slice() };
                if self.try_emit_num_call(dst, &cs, args_slice) {
                    return Ok(());
                }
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
                } else if self.is_aot() {
                    self.emit_call_helper(
                        dst,
                        cs.func,
                        cs.args,
                        cs.mta,
                        cs.method_id,
                        cs.token_ptr,
                        cs.linear_offset,
                    );
                } else if !self.is_throw_block[self.block_idx]
                    && args_slice.len() == 2
                    && cs.mta.len == 0
                    && cs.direct_reader.entry.is_null()
                    && args_slice
                        .iter()
                        .all(|&r| !self.may_hold_ref.get(r as usize).copied().unwrap_or(false))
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
                    } else if self.in_loop[self.block_idx]
                        && self.reg_types.get(args_slice[1] as usize).copied()
                            == Some(z42_rs::engine::ir::IrType::Str)
                        && matches!(
                            dst_ty,
                            z42_rs::engine::ir::IrType::Unknown | z42_rs::engine::ir::IrType::Ref
                        )
                    {
                        self.emit_guarded_key_get_ic(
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
                    && !self
                        .may_hold_ref
                        .get(args_slice[0] as usize)
                        .copied()
                        .unwrap_or(false)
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
                } else if cs.mta.len == 0
                    && cs.direct_reader.entry.is_null()
                    && self.can_emit_direct_call_ic(dst, args_slice, cs.func)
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
                if self.try_emit_native_mem_builtin(name_str, dst, args_slice, name, args, builtin_id)
                    || self.try_emit_num_builtin(name_str, dst, args_slice, name, args, builtin_id)
                {
                    return Ok(());
                }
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
                    self.builder.set_cold_block(slow_blk);
                    let fast_blk = self.builder.create_block();
                    let done_blk = self.builder.create_block();
                    self.builder
                        .ins()
                        .brif(pending, slow_blk, &[], fast_blk, &[]);

                    self.builder.switch_to_block(slow_blk);
                    self.spill_promoted_reg(src);
                    if name_str == "__async_suspend" {
                        self.spill_promoted_regs();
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
                self.spill_promoted_regs_slice(args_slice);
                if is_legacy_capture {
                    self.spill_promoted_regs();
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
        append_ic_ptr: *const crate::ic::JitAppendIc,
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
    pub(super) fn emit_call_append_helper_raw(
        &mut self,
        dst: u32,
        func: AbiStr,
        args: AbiU32Span,
        method_id: u32,
        token_ptr: *const c_void,
        linear_offset: u32,
        append_ic_ptr: *const crate::ic::JitAppendIc,
        direct_ic_ptr: *const crate::ic::JitDirectCallIc,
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
}

#[cfg(test)]
#[path = "call_tests.rs"]
mod call_tests;
