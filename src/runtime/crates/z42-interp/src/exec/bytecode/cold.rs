use super::*;
#[cfg(not(target_arch = "wasm32"))]
use super::dispatch_helpers::flush_safepoint_batch;
use super::dispatch_helpers::{COLD_RETURN, ExecEnv};

impl Program {
    #[cold]
    #[inline(never)]
    pub(super) unsafe fn exec_ir_step_cold(
        env: &ExecEnv<'_>,
        block_idx: usize,
        insn_ii: usize,
    ) -> StepResult {
        let insns = unsafe { env.ir.insns() };
        let reg_types = unsafe { env.ir.reg_types() };
        let block_start = unsafe { env.ir.blocks() }[block_idx].insns_start as usize;
        unsafe {
            exec_instr::<false>(
                env.engine,
                env.thread,
                env.module,
                env.plan,
                env.ir,
                reg_types,
                &mut *env.frame,
                block_idx,
                insn_ii,
                &insns[block_start + insn_ii],
            )
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[inline(never)]
    pub(super) unsafe fn poll_osr_backedge(
        &self,
        env: &ExecEnv<'_>,
        sp_rem: u32,
        sp_init: u32,
        target_pc: u32,
    ) -> bool {
        let frame = unsafe { &mut *env.frame };
        if frame.osr_threshold == OSR_THRESHOLD_UNSET {
            frame.osr_threshold = unsafe { init_osr_threshold_cold(env.engine, env.thread) };
            if frame.osr_threshold == 0 {
                return false;
            }
        }
        frame.back_edge_count = frame.back_edge_count.wrapping_add(1);
        if frame.back_edge_count == frame.osr_threshold {
            flush_safepoint_batch(env.safepoint_slot, sp_rem, sp_init);
            if let Ok(loop_header) = self.starts.binary_search(&target_pc) {
                if let Some(outcome) =
                    unsafe { try_osr_cold(env.engine, env.thread, env.plan, frame, loop_header) }
                {
                    frame.inherited_sp = 0;
                    env.outcome.set(outcome);
                    return true;
                }
            }
            frame.osr_threshold = 0;
        }
        false
    }

    #[cold]
    #[inline(never)]
    pub(super) unsafe fn finish_non_continue(
        &self,
        env: &ExecEnv<'_>,
        block_idx: usize,
        pc_idx: usize,
        res: StepResult,
    ) -> usize {
        match res {
            StepResult::Continue => pc_idx + 1,
            StepResult::Thrown(exc) => {
                match unsafe {
                    callee_threw(
                        env.engine,
                        env.thread,
                        env.module,
                        env.plan,
                        &mut *env.frame,
                        block_idx,
                        exc,
                    )
                } {
                    Ok(Unwind::Catch(target_blk)) => self.starts[target_blk] as usize,
                    Ok(Unwind::Propagate(val)) => {
                        unsafe { (*env.frame).inherited_sp = 0 };
                        env.outcome.set(AbiExecOutcome::thrown(val));
                        COLD_RETURN
                    }
                    Err(()) => {
                        unsafe { (*env.frame).inherited_sp = 0 };
                        env.outcome.set(AbiExecOutcome::INTERNAL_ERROR);
                        COLD_RETURN
                    }
                }
            }
            StepResult::Suspended => {
                unsafe { (*env.frame).inherited_sp = 0 };
                env.outcome.set(AbiExecOutcome::SUSPENDED);
                COLD_RETURN
            }
            StepResult::InternalError => {
                unsafe { (*env.frame).inherited_sp = 0 };
                env.outcome.set(AbiExecOutcome::INTERNAL_ERROR);
                COLD_RETURN
            }
        }
    }

    #[inline(never)]
    pub(super) unsafe fn exec_static_set_bc(
        &self,
        env: &ExecEnv<'_>,
        pc_idx: usize,
        val: u16,
        abs_insn: u32,
    ) -> usize {
        let layout = &env.engine.services.layout;
        if let IrInsn::StaticSet {
            cell_ptr,
            epoch_ptr,
            ..
        } = unsafe { *env.ir.insns_ptr.add(abs_insn as usize) }
        {
            let regs = unsafe { (*env.frame).native.regs.ptr };
            let vv = unsafe { *regs.add(usize::from(val)) };
            if unsafe { fast_mem::try_inline_static_set(layout, cell_ptr, epoch_ptr, vv) } {
                return pc_idx + 1;
            }
        }
        unsafe { self.exec_ir_cold(env, pc_idx) }
    }

    #[inline(never)]
    pub(super) unsafe fn exec_const_str_bc(
        &self,
        env: &ExecEnv<'_>,
        pc_idx: usize,
        dst: u16,
        idx: u32,
    ) -> usize {
        let mut out = AbiValue::NULL;
        let st = unsafe {
            (env.engine.services.object.const_str)(env.thread, env.module, idx, &mut out)
        };
        if st == ComponentStatus::OK {
            let regs = unsafe { (*env.frame).native.regs.ptr };
            unsafe { fast_mem::write_reg_raw(regs, dst, out.tag, out.payload) };
            return pc_idx + 1;
        }
        let (block_u16, ii_u16) = self.locs[pc_idx];
        let block_idx = usize::from(block_u16);
        let ii = usize::from(ii_u16);
        let res = unsafe {
            take_exception_or_fatal(env.engine, env.thread, env.plan.func, block_idx, ii, st)
        };
        unsafe { self.finish_non_continue(env, block_idx, pc_idx, res) }
    }

    #[cold]
    #[inline(never)]
    pub(super) unsafe fn finish_frame_rc_cold(
        &self,
        env: &ExecEnv<'_>,
        pc_idx: usize,
        rc: u8,
    ) -> usize {
        let (block_u16, ii_u16) = self.locs[pc_idx];
        let block_idx = usize::from(block_u16);
        let ii = usize::from(ii_u16);
        let res = unsafe {
            crate::exec::frame_call_failed(
                env.engine,
                env.thread,
                env.plan.func,
                block_idx,
                ii,
                rc,
            )
        };
        unsafe { self.finish_non_continue(env, block_idx, pc_idx, res) }
    }

    #[cold]
    #[inline(never)]
    pub(super) unsafe fn exec_ir_cold(&self, env: &ExecEnv<'_>, pc_idx: usize) -> usize {
        let (block_u16, ii_u16) = self.locs[pc_idx];
        let block_idx = usize::from(block_u16);
        let ii = usize::from(ii_u16);
        let abs_insn = (unsafe { env.ir.blocks() }[block_idx].insns_start as usize) + ii;
        unsafe { self.exec_abs_ir_cold(env, pc_idx, block_idx, ii, abs_insn) }
    }

    #[cold]
    #[inline(never)]
    pub(super) unsafe fn exec_abs_ir_cold(
        &self,
        env: &ExecEnv<'_>,
        pc_idx: usize,
        block_idx: usize,
        ii: usize,
        abs_insn: usize,
    ) -> usize {
        let insn = unsafe { &env.ir.insns()[abs_insn] };
        match *insn {
            IrInsn::StructFieldGetPrim { dst, base, site } => {
                if let IrAuxSite::StructFieldPrim {
                    cache_ptr, kind, ..
                } = unsafe { env.ir.aux_sites()[site as usize] }
                {
                    if !cache_ptr.is_null()
                        && unsafe {
                            (env.engine.services.structs.struct_field_get_cached_frame)(
                                &mut (*env.frame).native,
                                env.thread,
                                dst,
                                base,
                                kind,
                                cache_ptr,
                            )
                        } == 0
                    {
                        return pc_idx + 1;
                    }
                }
            }
            IrInsn::StructFieldSetPrim { base, val, site } => {
                if let IrAuxSite::StructFieldPrim {
                    cache_ptr, kind, ..
                } = unsafe { env.ir.aux_sites()[site as usize] }
                {
                    if !cache_ptr.is_null()
                        && unsafe {
                            (env.engine.services.structs.struct_field_set_cached_frame)(
                                &mut (*env.frame).native,
                                env.thread,
                                base,
                                val,
                                kind,
                                cache_ptr,
                            )
                        } == 0
                    {
                        return pc_idx + 1;
                    }
                }
            }
            IrInsn::StructAlloc { dst, site } => {
                if let IrAuxSite::StructAlloc { site_ptr, .. } =
                    unsafe { env.ir.aux_sites()[site as usize] }
                {
                    if !site_ptr.is_null()
                        && unsafe {
                            (env.engine.services.structs.struct_alloc_cached_frame)(
                                &mut (*env.frame).native,
                                env.thread,
                                dst,
                                site_ptr,
                            )
                        } == 0
                    {
                        return pc_idx + 1;
                    }
                }
            }
            IrInsn::StructCopy { dst, src, size } => {
                let rc = unsafe {
                    (env.engine.services.structs.struct_copy_frame)(
                        &mut (*env.frame).native,
                        env.thread,
                        dst,
                        src,
                        size,
                    )
                };
                if rc == 0 {
                    return pc_idx + 1;
                }
                let res = unsafe {
                    crate::exec::frame_call_failed(
                        env.engine,
                        env.thread,
                        env.plan.func,
                        block_idx,
                        ii,
                        rc,
                    )
                };
                return unsafe { self.finish_non_continue(env, block_idx, pc_idx, res) };
            }
            _ => {}
        }
        let reg_types = unsafe { env.ir.reg_types() };
        let res = unsafe {
            exec_instr::<false>(
                env.engine,
                env.thread,
                env.module,
                env.plan,
                env.ir,
                reg_types,
                &mut *env.frame,
                block_idx,
                ii,
                insn,
            )
        };
        unsafe { self.finish_non_continue(env, block_idx, pc_idx, res) }
    }

    #[cold]
    #[inline(never)]
    pub(super) unsafe fn exec_ir_then_jump_cold(
        &self,
        env: &ExecEnv<'_>,
        pc_idx: usize,
        target_pc: usize,
    ) -> usize {
        let (block_u16, ii_u16) = self.locs[pc_idx];
        let block_idx = usize::from(block_u16);
        let ii = usize::from(ii_u16);
        let abs_insn = (unsafe { env.ir.blocks() }[block_idx].insns_start as usize) + ii;
        let insn = unsafe { &env.ir.insns()[abs_insn] };
        let reg_types = unsafe { env.ir.reg_types() };
        let res = unsafe {
            exec_instr::<false>(
                env.engine,
                env.thread,
                env.module,
                env.plan,
                env.ir,
                reg_types,
                &mut *env.frame,
                block_idx,
                ii,
                insn,
            )
        };
        if matches!(res, StepResult::Continue) {
            unsafe { env.engine.services.check_safepoint(env.thread) };
            return target_pc;
        }
        unsafe { self.finish_non_continue(env, block_idx, pc_idx, res) }
    }

    #[allow(clippy::too_many_arguments)]
    #[cold]
    #[inline(never)]
    pub(super) unsafe fn exec_add_imm_cold(
        &self,
        env: &ExecEnv<'_>,
        pc_idx: usize,
        dst: u16,
        src: u16,
        imm: i64,
        add_flags: u8,
        backedge_target: usize,
    ) -> usize {
        let (block_u16, ii_u16) = self.locs[pc_idx];
        let block_idx = usize::from(block_u16);
        let ii = usize::from(ii_u16);
        let frame = unsafe { &mut *env.frame };
        let vsrc = unsafe { *frame.native.regs.ptr.add(usize::from(src)) };
        let vimm = AbiValue::from_i64(imm);
        let (va, vb) = if (add_flags & ADD_FLAG_IMM_LHS) != 0 {
            (vimm, vsrc)
        } else {
            (vsrc, vimm)
        };
        let any_u64 = (add_flags & (ADD_FLAG_A_U64 | ADD_FLAG_B_U64)) != 0;
        let step = match add_numeric(va, vb, any_u64) {
            Ok(res) => {
                let dst = u32::from(dst);
                frame.set(dst, numeric_result(unsafe { env.ir.reg_types() }, dst, res));
                StepResult::Continue
            }
            Err(ScalarError::FallbackToRuntime) => {
                let flags = add_flags & (ADD_FLAG_A_U64 | ADD_FLAG_B_U64);
                let mut out = AbiValue::NULL;
                let st = unsafe {
                    (env.engine.services.object.str_add)(
                        env.thread, env.module, va, vb, flags, &mut out,
                    )
                };
                if st == z42_abi::component::ComponentStatus::OK {
                    frame.set(u32::from(dst), out);
                    StepResult::Continue
                } else {
                    unsafe {
                        take_exception_or_fatal(
                            env.engine,
                            env.thread,
                            env.plan.func,
                            block_idx,
                            ii,
                            st,
                        )
                    }
                }
            }
            Err(e) => unsafe {
                raise_scalar_error(
                    env.engine,
                    env.thread,
                    env.module,
                    env.plan.func,
                    block_idx,
                    ii,
                    e,
                    false,
                )
            },
        };
        if matches!(step, StepResult::Continue) {
            if backedge_target != usize::MAX {
                unsafe { env.engine.services.check_safepoint(env.thread) };
                return backedge_target;
            }
            return pc_idx + 1;
        }
        unsafe { self.finish_non_continue(env, block_idx, pc_idx, step) }
    }

    #[allow(clippy::too_many_arguments)]
    #[cold]
    #[inline(never)]
    pub(super) unsafe fn exec_sub_imm_cold(
        &self,
        env: &ExecEnv<'_>,
        pc_idx: usize,
        dst: u16,
        src: u16,
        imm: i64,
        a_u64: bool,
        backedge_target: usize,
    ) -> usize {
        let (block_u16, ii_u16) = self.locs[pc_idx];
        let block_idx = usize::from(block_u16);
        let ii = usize::from(ii_u16);
        let frame = unsafe { &mut *env.frame };
        let va = unsafe { *frame.native.regs.ptr.add(usize::from(src)) };
        let vb = AbiValue::from_i64(imm);
        let step = match sub_numeric(va, vb, a_u64) {
            Ok(res) => {
                let dst = u32::from(dst);
                frame.set(dst, numeric_result(unsafe { env.ir.reg_types() }, dst, res));
                StepResult::Continue
            }
            Err(e) => unsafe {
                raise_scalar_error(
                    env.engine,
                    env.thread,
                    env.module,
                    env.plan.func,
                    block_idx,
                    ii,
                    e,
                    false,
                )
            },
        };
        if matches!(step, StepResult::Continue) {
            if backedge_target != usize::MAX {
                unsafe { env.engine.services.check_safepoint(env.thread) };
                return backedge_target;
            }
            return pc_idx + 1;
        }
        unsafe { self.finish_non_continue(env, block_idx, pc_idx, step) }
    }

    #[cold]
    #[inline(never)]
    pub(super) unsafe fn exec_div_pow2_cold(
        &self,
        env: &ExecEnv<'_>,
        pc_idx: usize,
        dst: u16,
        src: u16,
        shift: u8,
    ) -> usize {
        let (block_u16, ii_u16) = self.locs[pc_idx];
        let block_idx = usize::from(block_u16);
        let ii = usize::from(ii_u16);
        let frame = unsafe { &mut *env.frame };
        let va = unsafe { *frame.native.regs.ptr.add(usize::from(src)) };
        let vb = AbiValue::from_i64(1_i64 << shift);
        let step = match z42_rs::engine::scalar::div_numeric(va, vb, false) {
            Ok(res) => {
                let dst = u32::from(dst);
                frame.set(dst, numeric_result(unsafe { env.ir.reg_types() }, dst, res));
                StepResult::Continue
            }
            Err(e) => unsafe {
                raise_scalar_error(
                    env.engine,
                    env.thread,
                    env.module,
                    env.plan.func,
                    block_idx,
                    ii,
                    e,
                    false,
                )
            },
        };
        unsafe { self.finish_non_continue(env, block_idx, pc_idx, step) }
    }

    #[cold]
    #[inline(never)]
    pub(super) unsafe fn exec_bitand_imm_cold(&self, env: &ExecEnv<'_>, pc_idx: usize) -> usize {
        let (block_u16, ii_u16) = self.locs[pc_idx];
        let _ = unsafe {
            raise_scalar_error(
                env.engine,
                env.thread,
                env.module,
                env.plan.func,
                usize::from(block_u16),
                usize::from(ii_u16),
                ScalarError::TypeMismatch,
                false,
            )
        };
        env.outcome.set(AbiExecOutcome::INTERNAL_ERROR);
        COLD_RETURN
    }

    #[allow(clippy::too_many_arguments)]
    #[cold]
    #[inline(never)]
    pub(super) unsafe fn exec_cmp_regs_branch_cold(
        &self,
        env: &ExecEnv<'_>,
        pc_idx: usize,
        op_flags: u8,
        write_dst: u32,
        a: u16,
        b: u16,
        yes_pc: u32,
        no_pc: u32,
    ) -> usize {
        let regs = unsafe { (*env.frame).native.regs.ptr };
        let va = unsafe { *regs.add(usize::from(a)) };
        let vb = unsafe { *regs.add(usize::from(b)) };
        let op = decode_cmp_op(op_flags);
        if matches!(op, crate::exec::CmpOp::Eq | crate::exec::CmpOp::Ne) {
            if let Some(eq) = unsafe { fast_mem::try_str_eq(&env.engine.services.layout, va, vb) } {
                let cond = if matches!(op, crate::exec::CmpOp::Ne) {
                    !eq
                } else {
                    eq
                };
                if write_dst != u32::MAX {
                    unsafe { fast_mem::write_reg_bool(regs, write_dst as u16, cond) };
                }
                let (target_pc, is_back) = if cond {
                    (yes_pc as usize, (op_flags & CMP_YES_BACKEDGE) != 0)
                } else {
                    (no_pc as usize, (op_flags & CMP_NO_BACKEDGE) != 0)
                };
                if is_back {
                    unsafe { env.engine.services.check_safepoint(env.thread) };
                }
                return target_pc;
            }
        }
        unsafe {
            self.exec_cmp_branch_cold(env, pc_idx, op_flags, write_dst, va, vb, yes_pc, no_pc)
        }
    }

    #[allow(clippy::too_many_arguments)]
    #[cold]
    #[inline(never)]
    pub(super) unsafe fn exec_cmp_imm_branch_cold(
        &self,
        env: &ExecEnv<'_>,
        pc_idx: usize,
        op_flags: u8,
        src: u16,
        imm: i16,
        yes_pc: u32,
        no_pc: u32,
    ) -> usize {
        let regs = unsafe { (*env.frame).native.regs.ptr };
        let vs = unsafe { *regs.add(usize::from(src)) };
        let imm_val = AbiValue::from_i64(i64::from(imm));
        let (orig_op, lhs, rhs) = if (op_flags & CMP_IMM_SWAPPED) != 0 {
            (flip_cmp_op(decode_cmp_op(op_flags)), imm_val, vs)
        } else {
            (decode_cmp_op(op_flags), vs, imm_val)
        };
        let unswapped_flags = (op_flags & !CMP_OP_MASK) | encode_cmp_op(orig_op);
        unsafe {
            self.exec_cmp_branch_cold(
                env,
                pc_idx,
                unswapped_flags,
                u32::MAX,
                lhs,
                rhs,
                yes_pc,
                no_pc,
            )
        }
    }

    #[allow(clippy::too_many_arguments)]
    #[cold]
    #[inline(never)]
    pub(super) unsafe fn exec_cmp_branch_cold(
        &self,
        env: &ExecEnv<'_>,
        pc_idx: usize,
        op_flags: u8,
        write_dst: u32,
        va: AbiValue,
        vb: AbiValue,
        yes_pc: u32,
        no_pc: u32,
    ) -> usize {
        let (block_u16, ii_u16) = self.locs[pc_idx];
        let block_idx = usize::from(block_u16);
        let ii = usize::from(ii_u16);
        let frame = unsafe { &mut *env.frame };
        let cond = match unsafe {
            eval_cmp_val(
                env.engine,
                env.thread,
                env.module,
                frame,
                decode_cmp_op(op_flags),
                va,
                vb,
                (op_flags & CMP_UNSIGNED) != 0,
            )
        } {
            Ok(c) => c,
            Err(msg) => {
                unsafe { locate_error(env.engine, env.thread, env.plan.func, block_idx, ii, &msg) };
                env.outcome.set(AbiExecOutcome::INTERNAL_ERROR);
                return COLD_RETURN;
            }
        };
        if write_dst != u32::MAX {
            frame.set(write_dst, AbiValue::from_bool(cond));
        }
        let (target_pc, is_back) = if cond {
            (yes_pc as usize, (op_flags & CMP_YES_BACKEDGE) != 0)
        } else {
            (no_pc as usize, (op_flags & CMP_NO_BACKEDGE) != 0)
        };
        if is_back {
            unsafe { env.engine.services.check_safepoint(env.thread) };
        }
        target_pc
    }

    #[allow(clippy::too_many_arguments)]
    #[cold]
    #[inline(never)]
    pub(super) unsafe fn exec_select_op_cold(
        &self,
        env: &ExecEnv<'_>,
        pc_idx: usize,
        op_flags: u8,
        dst: u16,
        a: u16,
        b: u16,
        cmp_imm: i32,
        val_imm: i32,
    ) -> usize {
        let (block_u16, ii_u16) = self.locs[pc_idx];
        let block_idx = usize::from(block_u16);
        let ii = usize::from(ii_u16);
        let frame = unsafe { &mut *env.frame };
        let mode = op_flags & SELECT_MODE_MASK;
        let (orig_op, lhs, cmp_rhs) = if mode == SELECT_MODE_REG {
            let va = unsafe { *frame.native.regs.ptr.add(usize::from(a)) };
            let vb = unsafe { *frame.native.regs.ptr.add(usize::from(b)) };
            (decode_cmp_op(op_flags), va, vb)
        } else {
            let vs = unsafe { *frame.native.regs.ptr.add(usize::from(a)) };
            let imm_val = AbiValue::from_i64(i64::from(cmp_imm));
            if (op_flags & CMP_IMM_SWAPPED) != 0 {
                (flip_cmp_op(decode_cmp_op(op_flags)), imm_val, vs)
            } else {
                (decode_cmp_op(op_flags), vs, imm_val)
            }
        };
        let cond = match unsafe {
            eval_cmp_val(
                env.engine,
                env.thread,
                env.module,
                frame,
                orig_op,
                lhs,
                cmp_rhs,
                (op_flags & CMP_UNSIGNED) != 0,
            )
        } {
            Ok(c) => c,
            Err(msg) => {
                unsafe { locate_error(env.engine, env.thread, env.plan.func, block_idx, ii, &msg) };
                env.outcome.set(AbiExecOutcome::INTERNAL_ERROR);
                return COLD_RETURN;
            }
        };
        if !cond {
            return pc_idx + 1;
        }
        if mode == SELECT_MODE_IMM {
            frame.set(u32::from(dst), AbiValue::from_i64(i64::from(val_imm)));
            return pc_idx + 1;
        }
        if mode == SELECT_MODE_REG {
            let v = unsafe { *frame.native.regs.ptr.add(usize::from(val_imm as u16)) };
            frame.set(u32::from(dst), v);
            return pc_idx + 1;
        }
        let va = unsafe { *frame.native.regs.ptr.add(usize::from(dst)) };
        let vb = unsafe { *frame.native.regs.ptr.add(usize::from(b)) };
        let step = match add_numeric(va, vb, false) {
            Ok(res) => {
                let dst = u32::from(dst);
                frame.set(dst, numeric_result(unsafe { env.ir.reg_types() }, dst, res));
                StepResult::Continue
            }
            Err(ScalarError::FallbackToRuntime) => {
                let mut out = AbiValue::NULL;
                let st = unsafe {
                    (env.engine.services.object.str_add)(
                        env.thread, env.module, va, vb, 0, &mut out,
                    )
                };
                if st == z42_abi::component::ComponentStatus::OK {
                    frame.set(u32::from(dst), out);
                    StepResult::Continue
                } else {
                    unsafe {
                        take_exception_or_fatal(
                            env.engine,
                            env.thread,
                            env.plan.func,
                            block_idx,
                            ii,
                            st,
                        )
                    }
                }
            }
            Err(e) => unsafe {
                raise_scalar_error(
                    env.engine,
                    env.thread,
                    env.module,
                    env.plan.func,
                    block_idx,
                    ii,
                    e,
                    false,
                )
            },
        };
        if matches!(step, StepResult::Continue) {
            return pc_idx + 1;
        }
        unsafe { self.finish_non_continue(env, block_idx, pc_idx, step) }
    }

    #[allow(clippy::too_many_arguments)]
    #[cold]
    #[inline(never)]
    pub(super) unsafe fn exec_add_imm_cmp_branch_cold(
        &self,
        env: &ExecEnv<'_>,
        pc_idx: usize,
        op_flags: u8,
        idx: u16,
        step: i16,
        bound: u16,
        yes_pc: u16,
        no_pc: u16,
    ) -> usize {
        let (block_u16, ii_u16) = self.locs[pc_idx];
        let block_idx = usize::from(block_u16);
        let ii = usize::from(ii_u16);
        let frame = unsafe { &mut *env.frame };
        let va = unsafe { *frame.native.regs.ptr.add(usize::from(idx)) };
        let vb = AbiValue::from_i64(i64::from(step));
        let res = match add_numeric(va, vb, false) {
            Ok(v) => v,
            Err(e) => {
                let sr = unsafe {
                    raise_scalar_error(
                        env.engine,
                        env.thread,
                        env.module,
                        env.plan.func,
                        block_idx,
                        ii,
                        e,
                        false,
                    )
                };
                return unsafe { self.finish_non_continue(env, block_idx, pc_idx, sr) };
            }
        };
        let res = numeric_result(unsafe { env.ir.reg_types() }, u32::from(idx), res);
        frame.set(u32::from(idx), res);
        let vbound = unsafe { *frame.native.regs.ptr.add(usize::from(bound)) };
        unsafe {
            self.exec_cmp_branch_cold(
                env,
                pc_idx,
                op_flags,
                u32::MAX,
                res,
                vbound,
                u32::from(yes_pc),
                u32::from(no_pc),
            )
        }
    }

    #[cold]
    #[inline(never)]
    pub(super) unsafe fn exec_load_pair_cold(&self, env: &ExecEnv<'_>, pc_idx: usize) -> usize {
        let (block_u16, ii_u16) = self.locs[pc_idx];
        let block_idx = usize::from(block_u16);
        let ii = usize::from(ii_u16);
        let abs_insn = (unsafe { env.ir.blocks() }[block_idx].insns_start as usize) + ii;
        let insns = unsafe { env.ir.insns() };
        let reg_types = unsafe { env.ir.reg_types() };
        let res1 = unsafe {
            exec_instr::<false>(
                env.engine,
                env.thread,
                env.module,
                env.plan,
                env.ir,
                reg_types,
                &mut *env.frame,
                block_idx,
                ii,
                &insns[abs_insn],
            )
        };
        if !matches!(res1, StepResult::Continue) {
            return unsafe { self.finish_non_continue(env, block_idx, pc_idx, res1) };
        }
        let res2 = unsafe {
            exec_instr::<false>(
                env.engine,
                env.thread,
                env.module,
                env.plan,
                env.ir,
                reg_types,
                &mut *env.frame,
                block_idx,
                ii + 1,
                &insns[abs_insn + 1],
            )
        };
        unsafe { self.finish_non_continue(env, block_idx, pc_idx, res2) }
    }

    #[allow(clippy::too_many_arguments)]
    #[cold]
    #[inline(never)]
    pub(super) unsafe fn exec_array_get_cmp_branch_cold(
        &self,
        env: &ExecEnv<'_>,
        pc_idx: usize,
        op_flags: u8,
        other_reg: Option<u16>,
        imm: i16,
        yes_pc: u16,
        no_pc: u16,
    ) -> usize {
        let (block_u16, ii_u16) = self.locs[pc_idx];
        let block_idx = usize::from(block_u16);
        let ii = usize::from(ii_u16);
        let abs_insn = (unsafe { env.ir.blocks() }[block_idx].insns_start as usize) + ii;
        let insns = unsafe { env.ir.insns() };
        let reg_types = unsafe { env.ir.reg_types() };
        let arr_get = &insns[abs_insn];
        let res1 = unsafe {
            exec_instr::<false>(
                env.engine,
                env.thread,
                env.module,
                env.plan,
                env.ir,
                reg_types,
                &mut *env.frame,
                block_idx,
                ii,
                arr_get,
            )
        };
        if !matches!(res1, StepResult::Continue) {
            return unsafe { self.finish_non_continue(env, block_idx, pc_idx, res1) };
        }
        let IrInsn::ArrayGet { dst: t_reg, .. } = *arr_get else {
            unreachable!()
        };
        let frame = unsafe { &*env.frame };
        let va = unsafe { *frame.native.regs.ptr.add(t_reg as usize) };
        let vb = match other_reg {
            Some(r) => unsafe { *frame.native.regs.ptr.add(usize::from(r)) },
            None => AbiValue::from_i64(i64::from(imm)),
        };
        unsafe {
            self.exec_cmp_branch_cold(
                env,
                pc_idx,
                op_flags,
                u32::MAX,
                va,
                vb,
                u32::from(yes_pc),
                u32::from(no_pc),
            )
        }
    }

    #[cold]
    #[inline(never)]
    pub(super) unsafe fn exec_throw_cold(
        &self,
        env: &ExecEnv<'_>,
        block_idx: usize,
        linear_offset: u32,
        reg: u16,
    ) -> usize {
        let frame = unsafe { &mut *env.frame };
        let val = unsafe { *frame.native.regs.ptr.add(usize::from(reg)) };
        match unsafe {
            throw_here(
                env.engine,
                env.thread,
                env.module,
                env.plan,
                frame,
                block_idx,
                linear_offset,
                val,
            )
        } {
            Ok(Unwind::Catch(target_blk)) => self.starts[target_blk] as usize,
            Ok(Unwind::Propagate(v)) => {
                env.outcome.set(AbiExecOutcome::thrown(v));
                COLD_RETURN
            }
            Err(()) => {
                env.outcome.set(AbiExecOutcome::INTERNAL_ERROR);
                COLD_RETURN
            }
        }
    }
}

