//! Direct JIT-to-JIT `Call` and `VCall` inline-cache emission.
//!
//! Bypasses Core helper dispatch on warm monomorphic/bimorphic call sites by bumping
//! `RegSlab::len`, copying caller arguments into a stack-allocated `NativeFrame`,
//! pushing `AbiVmFrame`, and issuing `call_indirect` directly to the compiled callee.

use core::ffi::c_void;

use z42_rs::engine::ir::{AbiOpaqueSpan, AbiStr, AbiU32Span};

use super::ctx::TxCtx;
use super::reg_access::TAG_OBJECT;
use super::*;

impl<'a, 'b> TxCtx<'a, 'b> {
    /// Whether this `Call` site can emit an inline direct JIT-to-JIT call IC.
    ///
    /// Fast path:
    /// - loads `JitDirectCallIc::{code_ptr, ready_ptr, epoch_ptr, frame_len, func}`,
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
            && args_slice.iter().all(|&r| {
                r <= self.max_reg && !self.may_hold_ref.get(r as usize).copied().unwrap_or(false)
            })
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
            && !self.may_hold_ref.get(obj as usize).copied().unwrap_or(false)
            && args_slice.iter().all(|&r| {
                r <= self.max_reg && !self.may_hold_ref.get(r as usize).copied().unwrap_or(false)
            })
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
