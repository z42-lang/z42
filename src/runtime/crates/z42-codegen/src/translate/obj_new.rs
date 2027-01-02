//! `ObjNew` translation (ctorless fast path, direct JIT-to-JIT constructor IC, and slow fallback).

use core::ffi::c_void;

use z42_rs::engine::ir::{AbiStr, AbiU32Span, IrAuxSite};

use super::ctx::TxCtx;
use super::*;

impl<'a, 'b> TxCtx<'a, 'b> {
    pub(super) fn tr_obj_new(&mut self, dst: u32, site: u32) -> Result<(), String> {
        let IrAuxSite::ObjNew {
            class_name,
            ctor_name,
            args,
            object_args_raw,
            site_ptr,
            ctor_known,
            stack_alloc,
        } = self.aux_sites[site as usize]
        else {
            return Err("tr_object: invalid ObjNew site".to_string());
        };
        let args_slice = unsafe { args.as_slice() };
        let can_direct = !self.is_aot()
            && object_args_raw.is_null()
            && !site_ptr.is_null()
            && stack_alloc == 0
            && (ctor_known & 2) == 0
            && (!args_slice.is_empty() || (ctor_known & 1) != 0)
            && args_slice.len() <= 7
            && dst <= self.max_reg
            && args_slice.iter().all(|&r| {
                r <= self.max_reg
                    && !self.may_hold_ref.get(r as usize).copied().unwrap_or(false)
            })
            && self.direct_call_ctx.is_some()
            && !self.is_throw_block[self.block_idx]
            && (self.in_loop[self.block_idx] || self.allow_non_loop_direct_calls);
        if can_direct {
            self.emit_obj_new_direct_ic(
                dst,
                class_name,
                ctor_name,
                args,
                object_args_raw,
                site_ptr,
                ctor_known,
            );
        } else if !self.is_aot()
            && args_slice.is_empty()
            && object_args_raw.is_null()
            && !site_ptr.is_null()
            && stack_alloc == 0
            && (ctor_known & 2) == 0
        {
            let dst_addr = reg_addr(self.builder, self.regs_base, dst);
            let cmv = self.builder.ins().iconst(self.ptr, site_ptr as i64);
            let fast = self
                .builder
                .ins()
                .call(self.hr_obj_new_ctorless_fast, &[self.ctx_val, cmv, dst_addr]);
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
            self.spill_promoted_regs_slice(args_slice);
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
        Ok(())
    }

    /// Emit fast plain-object allocation + inline JIT-to-JIT constructor dispatch for a
    /// non-generic heap `ObjNew` site (`<= 7` explicit args). Keeps the fresh instance
    /// rooted in the trailing register slot `callee_regs[frame_len - 1]` across the call.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn emit_obj_new_direct_ic(
        &mut self,
        dst: u32,
        class_name: AbiStr,
        ctor_name: AbiStr,
        args: AbiU32Span,
        object_args_raw: *const c_void,
        site_ptr: *const c_void,
        ctor_known: u8,
    ) {
        use z42_rs::engine::layout::{
            NATIVE_FRAME_HAS_RET_OFFSET, NATIVE_FRAME_REGS_PTR_OFFSET, NATIVE_FRAME_RET_OFFSET,
        };
        use z42_rs::engine::services::{AbiFrameStack, AbiVmFrame, ABI_FRAME_REGS_TAG};

        let (sig_jit_fn, nf_slot) = self
            .direct_call_ctx
            .expect("emit_obj_new_direct_ic requires direct_call_ctx");

        let ic_box = Box::new(crate::ic::JitDirectCallIc::new());
        let ic_ptr: *const crate::ic::JitDirectCallIc = &*ic_box;
        self.ics.direct_call_ics.push(ic_box);

        let args_slice = unsafe { args.as_slice() };
        let flags = MemFlagsData::trusted();
        let done = self.builder.create_block();
        let slow = self.builder.create_block();
        let post_cold = self.builder.create_block();
        let err_merge = self.builder.create_block();
        self.builder.set_cold_block(slow);
        self.builder.set_cold_block(post_cold);
        self.builder.set_cold_block(err_merge);
        self.builder.append_block_param(err_merge, types::I8);

        let cmv = self.builder.ins().iconst(self.ptr, site_ptr as i64);
        let ic_addr = self.builder.ins().iconst(self.ptr, ic_ptr as i64);
        let code_ptr = self.builder.ins().atomic_load(self.ptr, flags, ic_addr);
        let is_cold = self.builder.ins().icmp_imm_u(IntCC::Equal, code_ptr, 0);

        let ctorless_blk = if args_slice.is_empty() {
            let b = self.builder.create_block();
            self.continue_unless(is_cold, b);
            Some(b)
        } else {
            self.continue_unless(is_cold, slow);
            None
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

        // 1. Combined guard: init barrier settled, AbiFrameStack has room, RegSlab has room.
        let ready_ptr = self.builder.ins().load(
            self.ptr,
            flags,
            ic_addr,
            crate::ic::JitDirectCallIc::READY_PTR_OFFSET,
        );
        let epoch_ptr = self.builder.ins().load(
            self.ptr,
            flags,
            ic_addr,
            crate::ic::JitDirectCallIc::EPOCH_PTR_OFFSET,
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
        let fs_has_room = self
            .builder
            .ins()
            .icmp(IntCC::UnsignedLessThan, fs_len, fs_cap);

        let slab_len = self.builder.ins().load(types::I64, flags, slab_addr, 8);
        let slab_cap = self.builder.ins().load(types::I64, flags, slab_addr, 16);
        let frame_len = self.builder.ins().uload32(
            flags,
            ic_addr,
            crate::ic::JitDirectCallIc::FRAME_LEN_OFFSET,
        );
        let slab_new = self.builder.ins().iadd(slab_len, frame_len);
        let slab_has_room =
            self.builder
                .ins()
                .icmp(IntCC::UnsignedLessThanOrEqual, slab_new, slab_cap);

        let ok1 = self.builder.ins().band(settled, fs_has_room);
        let all_ok = self.builder.ins().band(ok1, slab_has_room);
        self.continue_if(all_ok, slow);

        // 2. Fast plain-object TLAB allocation directly into `callee_regs[0]` (no slab bump yet).
        let slab_ptr = self.builder.ins().load(self.ptr, flags, slab_addr, 0);
        let slab_byte_off = self.builder.ins().ishl_imm_u(slab_len, 4);
        let callee_regs = self.builder.ins().iadd(slab_ptr, slab_byte_off);
        let alloc_inst = self.builder.ins().call(
            self.hr_obj_new_plain_alloc_fast,
            &[self.ctx_val, cmv, callee_regs],
        );
        let alloc_rc = self.builder.inst_results(alloc_inst)[0];
        let alloc_ok = self.builder.ins().icmp_imm_u(IntCC::Equal, alloc_rc, 0);
        self.continue_if(alloc_ok, slow);

        // 3. Copy the fresh instance into the trailing root slot `callee_regs[frame_len - 1]`,
        //    bump `RegSlab::len`, and populate explicit constructor arguments into `[1..1+argc]`.
        let obj_lo = self.builder.ins().load(types::I64, flags, callee_regs, 0);
        let obj_hi = self.builder.ins().load(types::I64, flags, callee_regs, 8);
        let keep_idx = self.builder.ins().iadd_imm_s(frame_len, -1);
        let keep_off = self.builder.ins().ishl_imm_u(keep_idx, 4);
        let keep_addr = self.builder.ins().iadd(callee_regs, keep_off);
        self.builder.ins().store(flags, obj_lo, keep_addr, 0);
        self.builder.ins().store(flags, obj_hi, keep_addr, 8);

        self.builder.ins().store(flags, slab_new, slab_addr, 8);
        for (i, &arg_reg) in args_slice.iter().enumerate() {
            let dst_off = ((i + 1) as i32) * 16;
            if self.promoted.get(arg_reg as usize).copied().unwrap_or(false) {
                let is_f64 = self.reg_types.get(arg_reg as usize).copied()
                    == Some(z42_rs::engine::ir::IrType::F64);
                let tag = self
                    .builder
                    .ins()
                    .iconst(types::I64, if is_f64 { TAG_F64 } else { TAG_I64 } as i64);
                let v = read_promoted(self.builder, arg_reg);
                self.builder.ins().store(flags, tag, callee_regs, dst_off);
                self.builder
                    .ins()
                    .store(flags, v, callee_regs, dst_off + 8);
            } else {
                let src_addr = reg_addr(self.builder, self.regs_base, arg_reg);
                let lo = self.builder.ins().load(types::I64, flags, src_addr, 0);
                let hi = self.builder.ins().load(types::I64, flags, src_addr, 8);
                self.builder.ins().store(flags, lo, callee_regs, dst_off);
                self.builder
                    .ins()
                    .store(flags, hi, callee_regs, dst_off + 8);
            }
        }

        // 4. Populate reusable `NativeFrame` and push callee `AbiVmFrame`.
        let zero64 = self.builder.ins().iconst(types::I64, 0);
        let null_tag64 = self.builder.ins().iconst(types::I64, TAG_NULL as i64);
        self.builder.ins().store(
            flags,
            callee_regs,
            nf_addr,
            NATIVE_FRAME_REGS_PTR_OFFSET as i32,
        );
        self.builder.ins().store(
            flags,
            frame_len,
            nf_addr,
            NATIVE_FRAME_REGS_PTR_OFFSET as i32 + 8,
        );
        self.builder.ins().store(
            flags,
            frame_len,
            nf_addr,
            NATIVE_FRAME_REGS_PTR_OFFSET as i32 + 16,
        );
        self.builder
            .ins()
            .store(flags, null_tag64, nf_addr, NATIVE_FRAME_RET_OFFSET as i32);
        self.builder
            .ins()
            .store(flags, zero64, nf_addr, NATIVE_FRAME_RET_OFFSET as i32 + 8);
        self.builder.ins().store(
            flags,
            zero64,
            nf_addr,
            NATIVE_FRAME_HAS_RET_OFFSET as i32,
        );

        let fs_ptr = self
            .builder
            .ins()
            .load(self.ptr, flags, fs_addr, AbiFrameStack::PTR_OFFSET);
        let frame_stride = self.builder.ins().iconst(types::I64, AbiVmFrame::SIZE as i64);
        let callee_off = self.builder.ins().imul(fs_len, frame_stride);
        let callee_slot = self.builder.ins().iadd(fs_ptr, callee_off);

        let callee_func = self.builder.ins().load(
            self.ptr,
            flags,
            ic_addr,
            crate::ic::JitDirectCallIc::FUNC_OFFSET,
        );
        let tagged_regs = self.builder.ins().bor_imm_u(
            nf_addr,
            (ABI_FRAME_REGS_TAG | z42_rs::engine::services::ABI_FRAME_NATIVE_TAG) as i64,
        );
        let pc_unset = self.builder.ins().iconst(types::I32, u32::MAX as i64);
        let saved_seq =
            self.builder
                .ins()
                .load(types::I32, flags, fs_addr, AbiFrameStack::ARENA_SEQ_OFFSET);
        let bases0 =
            self.builder
                .ins()
                .load(types::I64, flags, fs_addr, AbiFrameStack::BASES0_OFFSET);
        let bases1 =
            self.builder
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

        // 5. Direct native JIT-to-JIT constructor call and immediate `RegSlab::len` restore.
        let call_inst =
            self.builder
                .ins()
                .call_indirect(sig_jit_fn, code_ptr, &[nf_addr, self.ctx_val]);
        let rc = self.builder.inst_results(call_inst)[0];
        self.builder.ins().store(flags, slab_len, slab_addr, 8);

        // 6. Arena-clean + rc == 0 fast pop, then store the constructed object into `dst`.
        let cur_seq =
            self.builder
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
        let dst_needed = self.reg_reads.get(dst as usize).copied().unwrap_or(true);
        if dst_needed {
            let dst_addr = reg_addr(self.builder, self.regs_base, dst);
            self.builder.ins().store(flags, obj_lo, dst_addr, 0);
            self.builder.ins().store(flags, obj_hi, dst_addr, 8);
        }
        self.builder.ins().jump(done, &[]);

        // 7. Cold post-call handler: place `obj` into `nf.ret` so `rc == 0` writes `obj` to `dst`
        //    after popping dirty arenas, while `rc != 0` leaves `dst` untouched.
        self.builder.switch_to_block(post_cold);
        self.builder
            .ins()
            .store(flags, obj_lo, nf_addr, NATIVE_FRAME_RET_OFFSET as i32);
        self.builder
            .ins()
            .store(flags, obj_hi, nf_addr, NATIVE_FRAME_RET_OFFSET as i32 + 8);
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
        self.builder.ins().brif(
            post_rc,
            err_merge,
            &[cranelift_codegen::ir::BlockArg::Value(post_rc)],
            done,
            &[],
        );

        // 8. 0-arg ctorless fast path (when `code_ptr == null`).
        if let Some(cb) = ctorless_blk {
            self.builder.switch_to_block(cb);
            let dst_addr = reg_addr(self.builder, self.regs_base, dst);
            let fast = self.builder.ins().call(
                self.hr_obj_new_ctorless_fast,
                &[self.ctx_val, cmv, dst_addr],
            );
            let fast_rc = self.builder.inst_results(fast)[0];
            let hit = self.builder.ins().icmp_imm_s(IntCC::Equal, fast_rc, 0);
            self.builder.ins().brif(hit, done, &[], slow, &[]);
        }

        // 9. Cold slow path: delegates to `obj_new_frame` and warms `direct_ic_ptr`.
        self.builder.switch_to_block(slow);
        self.spill_promoted_regs_slice(args_slice);
        let d = self.ri(dst);
        let (cp, cl) = self.span_val(class_name);
        let (kp, kl) = self.span_val(ctor_name);
        let (ap, al) = self.reg_span_val(args);
        let tap = self.builder.ins().iconst(self.ptr, object_args_raw as i64);
        let ckv = self.builder.ins().iconst(types::I8, ctor_known as i64);
        let slow_inst = self.builder.ins().call(
            self.hr_obj_new_direct,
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
                ic_addr,
            ],
        );
        let slow_rc = self.builder.inst_results(slow_inst)[0];
        self.builder.ins().brif(
            slow_rc,
            err_merge,
            &[cranelift_codegen::ir::BlockArg::Value(slow_rc)],
            done,
            &[],
        );

        // 10. Shared nonzero error/exception dispatch.
        self.builder.switch_to_block(err_merge);
        let err_rc = self.builder.block_params(err_merge)[0];
        self.check(err_rc);
        self.builder.ins().jump(done, &[]);

        self.builder.switch_to_block(done);
    }
}
