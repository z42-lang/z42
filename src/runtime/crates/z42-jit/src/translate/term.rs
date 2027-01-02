//! Block terminator translation (RetVoid/RetVal/Br/BrCond/Throw) + pre-terminator flush.

use super::ctx::TxCtx;
use super::reg_access::{PAYLOAD_OFFSET, TAG_OFFSET};
use super::*;
use z42_rs::engine::layout::GET_BOOL_ERR;
use z42_rs::engine::ir::{IrType, IrTerm};

impl<'a, 'b> TxCtx<'a, 'b> {
    pub(super) fn tr_terminator(&mut self, term: IrTerm) -> Result<(), String> {
        let forwarded_br_cond = self.pending_br_cond.take();
        self.cache.flush(self.builder, self.regs_base);
        match term {
            IrTerm::RetVoid => {
                let zero = self.builder.ins().iconst(types::I8, 0);
                self.builder.ins().return_(&[zero]);
            }
            IrTerm::RetVal { reg } => {
                let flags = MemFlagsData::trusted();
                let ret_off = self.layout.jit_frame_ret_offset;
                if self.promoted.get(reg as usize).copied().unwrap_or(false) {
                    let v = read_promoted(self.builder, reg);
                    let tag = if self.reg_types.get(reg as usize).copied() == Some(IrType::F64) {
                        TAG_F64
                    } else {
                        TAG_I64
                    };
                    let tag = self.builder.ins().iconst(types::I8, tag as i64);
                    self.builder
                        .ins()
                        .store(flags, tag, self.frame_val, ret_off + TAG_OFFSET);
                    self.builder
                        .ins()
                        .store(flags, v, self.frame_val, ret_off + PAYLOAD_OFFSET);
                } else {
                    let addr = reg_addr(self.builder, self.regs_base, reg);
                    let lo = self.builder.ins().load(types::I64, flags, addr, 0);
                    let hi = self.builder.ins().load(types::I64, flags, addr, 8);
                    self.builder.ins().store(flags, lo, self.frame_val, ret_off);
                    self.builder
                        .ins()
                        .store(flags, hi, self.frame_val, ret_off + 8);
                }
                let one = self.builder.ins().iconst(types::I8, 1);
                self.builder.ins().store(
                    flags,
                    one,
                    self.frame_val,
                    self.layout.jit_frame_has_ret_offset,
                );
                let zero = self.builder.ins().iconst(types::I8, 0);
                self.builder.ins().return_(&[zero]);
            }
            IrTerm::Br { target } => {
                let target = target as usize;
                let Some(&target_blk) = self.cl_blocks.get(target) else {
                    return Err(format!("JIT: Br target block {target} out of range"));
                };
                if target <= self.block_idx {
                    let pc = self.current_linear_offset();
                    emit_safepoint_check_to(
                        self.builder,
                        self.layout,
                        self.ctx_val,
                        self.frame_val,
                        self.hr_check_safepoint_slow,
                        target_blk,
                        pc,
                    );
                } else {
                    self.builder.ins().jump(target_blk, &[]);
                }
            }
            IrTerm::BrCond {
                cond,
                true_target,
                false_target,
            } => {
                let true_idx = true_target as usize;
                let false_idx = false_target as usize;
                let (Some(&true_blk), Some(&false_blk)) =
                    (self.cl_blocks.get(true_idx), self.cl_blocks.get(false_idx))
                else {
                    return Err(format!(
                        "JIT: BrCond target blocks ({true_idx}, {false_idx}) out of range"
                    ));
                };
                if self.try_if_convert_brcond(cond, true_idx, false_idx, forwarded_br_cond) {
                    return Ok(());
                }
                // Place back-edge safepoints on the back-edge target rather than before `brif`,
                // so a preceding forwarded `icmp` stays in the same Cranelift block as `brif`
                // (preserving flag fusion and avoiding keeping the bool live across `hr_slow`)
                // and loop exits skip the safepoint check.
                let true_back = true_idx <= self.block_idx;
                let false_back = false_idx <= self.block_idx;
                let bce_pre = self
                    .bce_pre_target
                    .take()
                    .filter(|(bce, _, _)| true_idx == bce.body_idx && false_idx == bce.exit_idx);
                let true_blk = if true_back {
                    self.bce_back_target.unwrap_or(true_blk)
                } else {
                    true_blk
                };
                let true_edge = if true_back || bce_pre.is_some() {
                    self.builder.create_block()
                } else {
                    true_blk
                };
                let false_edge = if false_back {
                    self.builder.create_block()
                } else {
                    false_blk
                };
                if let Some((_, b)) = forwarded_br_cond.filter(|&(r, _)| r == cond) {
                    self.builder.ins().brif(b, true_edge, &[], false_edge, &[]);
                } else if self.reg_types.get(cond as usize).copied() == Some(IrType::Bool) {
                    let addr = reg_addr(self.builder, self.regs_base, cond);
                    let b = load_payload(self.builder, addr, types::I8);
                    self.builder.ins().brif(b, true_edge, &[], false_edge, &[]);
                } else {
                    self.spill_promoted_reg(cond);
                    let cv = self.ri(cond);
                    let inst = self
                        .builder
                        .ins()
                        .call(self.hr_get_bool, &[self.frame_val, self.ctx_val, cv]);
                    let b = self.builder.inst_results(inst)[0];
                    let is_err = self
                        .builder
                        .ins()
                        .icmp_imm_s(IntCC::Equal, b, GET_BOOL_ERR as i64);
                    self.check(is_err);
                    self.builder.ins().brif(b, true_edge, &[], false_edge, &[]);
                }
                if let Some((bce, fast_blk, active_extra)) = bce_pre {
                    self.builder.switch_to_block(true_edge);
                    let (mut ok, bound_len) = if bce.bound_is_ref {
                        if let Some((_, blen, binfo)) = self.lookup_hoisted_ref_array(bce.bound_arr)
                        {
                            let stride = self.builder.ins().band_imm_s(binfo, 0xFF);
                            (
                                self.builder.ins().icmp_imm_u(IntCC::Equal, stride, 8),
                                blen,
                            )
                        } else {
                            (
                                self.builder.ins().iconst(types::I8, 0),
                                self.builder.ins().iconst(types::I64, 0),
                            )
                        }
                    } else if let Some((_, blen, bwidth)) = self.lookup_hoisted_array(bce.bound_arr) {
                        let cond = if bce.bound_write_width != 0 {
                            self.builder.ins().icmp_imm_s(
                                IntCC::Equal,
                                bwidth,
                                bce.bound_write_width as i64,
                            )
                        } else {
                            self.builder.ins().icmp_imm_s(IntCC::NotEqual, bwidth, 0)
                        };
                        (cond, blen)
                    } else {
                        (
                            self.builder.ins().iconst(types::I8, 0),
                            self.builder.ins().iconst(types::I64, 0),
                        )
                    };
                    // The last executed index is at most len - 1. Keep
                    // signed 32-bit wraparound on the checked path.
                    if bce.body_idx != bce.latch_idx && self.reg_types[bce.idx_reg as usize] == IrType::I32 {
                        let safe = self.builder.ins().icmp_imm_s(
                            IntCC::UnsignedLessThanOrEqual, bound_len, i32::MAX as i64,
                        );
                        ok = self.builder.ins().band(ok, safe);
                    }
                    for &extra_arr in &active_extra {
                        if let Some((_, elen, ewidth)) = self.lookup_hoisted_array(extra_arr) {
                            let req_w = bce
                                .extra_arrs
                                .iter()
                                .find(|&&(a, _)| a == extra_arr)
                                .map_or(0, |&(_, w)| w);
                            let w_ok = if req_w != 0 {
                                self.builder
                                    .ins()
                                    .icmp_imm_s(IntCC::Equal, ewidth, req_w as i64)
                            } else {
                                self.builder.ins().icmp_imm_s(IntCC::NotEqual, ewidth, 0)
                            };
                            let l_ok = self.builder.ins().icmp(
                                IntCC::UnsignedLessThanOrEqual,
                                bound_len,
                                elen,
                            );
                            let extra_ok = self.builder.ins().band(w_ok, l_ok);
                            ok = self.builder.ins().band(ok, extra_ok);
                        }
                    }
                    self.builder.ins().brif(ok, fast_blk, &[], true_blk, &[]);
                } else if true_back {
                    self.builder.switch_to_block(true_edge);
                    let batch_reg = self
                        .bce_active
                        .filter(|(b, _)| self.bce_back_target.is_some() && b.step_is_one)
                        .map(|(b, _)| b.idx_reg)
                        .or_else(|| (true_idx == self.block_idx).then_some(self.unit_step_safepoint_reg).flatten());
                    let pc = self.current_linear_offset();
                    if let Some(idx_reg) = batch_reg {
                        // The poll uses only the low six bits of the counter.
                        let idx_val = load_int_as(
                            self.builder, self.cache, self.promoted, self.regs_base, idx_reg,
                            native_i32(self.cache, self.promoted, idx_reg),
                        );
                        emit_bce_safepoint_check_to(
                            self.builder,
                            self.layout,
                            self.ctx_val,
                            self.frame_val,
                            self.hr_check_safepoint_slow,
                            true_blk,
                            idx_val,
                            pc,
                        );
                    } else {
                        emit_safepoint_check_to(
                            self.builder,
                            self.layout,
                            self.ctx_val,
                            self.frame_val,
                            self.hr_check_safepoint_slow,
                            true_blk,
                            pc,
                        );
                    }
                }
                if false_back {
                    self.builder.switch_to_block(false_edge);
                    let batch_reg = (false_idx == self.block_idx)
                        .then_some(self.unit_step_safepoint_reg)
                        .flatten();
                    let pc = self.current_linear_offset();
                    if let Some(idx_reg) = batch_reg {
                        // The poll uses only the low six bits of the counter.
                        let idx_val = load_int_as(
                            self.builder, self.cache, self.promoted, self.regs_base, idx_reg,
                            native_i32(self.cache, self.promoted, idx_reg),
                        );
                        emit_bce_safepoint_check_to(
                            self.builder,
                            self.layout,
                            self.ctx_val,
                            self.frame_val,
                            self.hr_check_safepoint_slow,
                            false_blk,
                            idx_val,
                            pc,
                        );
                    } else {
                        emit_safepoint_check_to(
                            self.builder,
                            self.layout,
                            self.ctx_val,
                            self.frame_val,
                            self.hr_check_safepoint_slow,
                            false_blk,
                            pc,
                        );
                    }
                }
            }
            IrTerm::Throw { reg, linear_offset } => {
                self.spill_promoted_reg(reg);
                let rv = self.ri(reg);
                let off_val = self.builder.ins().iconst(types::I32, linear_offset as i64);
                self.builder
                    .ins()
                    .call(self.hr_throw, &[self.frame_val, self.ctx_val, rv, off_val]);
                self.dispatch_to_catch_or_return(self.hr_install_local_catch);
            }
        }
        Ok(())
    }

    /// Lower a pure, single-predecessor forward diamond or triangle (`if (c) ... else ...`)
    /// writing only promoted scalar registers directly into branchless Cranelift `select`
    /// (`cmov` on x86_64 / `csel` on aarch64), eliminating unpredictable branch mispredicts.
    fn try_if_convert_brcond(
        &mut self,
        cond: u32,
        true_idx: usize,
        false_idx: usize,
        forwarded_br_cond: Option<(u32, cranelift_codegen::ir::Value)>,
    ) -> bool {
        if !self.allow_if_convert || true_idx == false_idx {
            return false;
        }
        let Some(plan) = self.plan_if_convert(true_idx, false_idx) else {
            return false;
        };
        let cond_val = if let Some((_, b)) = forwarded_br_cond.filter(|&(r, _)| r == cond) {
            b
        } else if self.reg_types.get(cond as usize).copied() == Some(IrType::Bool) {
            let addr = reg_addr(self.builder, self.regs_base, cond);
            load_payload(self.builder, addr, types::I8)
        } else {
            return false;
        };

        let (then_arm, else_arm, merge) = match plan {
            IfConvertPlan::Diamond {
                then_blk,
                else_blk,
                merge,
            } => (Some(then_blk), Some(else_blk), merge),
            IfConvertPlan::ThenTriangle { then_blk, merge } => (Some(then_blk), None, merge),
            IfConvertPlan::ElseTriangle { else_blk, merge } => (None, Some(else_blk), merge),
        };
        if then_arm.is_some_and(|b| self.hoist_preheaders.get(b).copied().unwrap_or(false))
            || else_arm.is_some_and(|b| self.hoist_preheaders.get(b).copied().unwrap_or(false))
        {
            return false;
        }

        let then_slice = then_arm.map_or(&[][..], |bi| block_slice(self.blocks, self.insns, bi));
        let else_slice = else_arm.map_or(&[][..], |bi| block_slice(self.blocks, self.insns, bi));

        // Collect every destination register written by either arm (in deterministic order)
        // that is actually read outside the if-converted arms. Under `opt_level = "none"`,
        // skipping arm-local dead temporaries avoids emitting dead `select`s and loop PHIs.
        let mut live_written: Vec<u32> = Vec::with_capacity(then_slice.len() + else_slice.len());
        for ins in then_slice.iter().chain(else_slice.iter()) {
            if let Some(d) = ins.written_reg() {
                if !live_written.contains(&d)
                    && self.is_reg_read_outside(d, then_arm, else_arm)
                {
                    live_written.push(d);
                }
            }
        }

        let orig: Vec<cranelift_codegen::ir::Value> = live_written
            .iter()
            .map(|&r| read_promoted(self.builder, r))
            .collect();
        let mut t_env: Vec<(u32, cranelift_codegen::ir::Value)> =
            Vec::with_capacity(then_slice.len());
        for ins in then_slice {
            eval_select_insn(self.builder, self.reg_types, &mut t_env, ins);
        }
        let mut f_env: Vec<(u32, cranelift_codegen::ir::Value)> =
            Vec::with_capacity(else_slice.len());
        for ins in else_slice {
            eval_select_insn(self.builder, self.reg_types, &mut f_env, ins);
        }

        for (i, &r) in live_written.iter().enumerate() {
            let vt = lookup_env(&t_env, r).unwrap_or(orig[i]);
            let vf = lookup_env(&f_env, r).unwrap_or(orig[i]);
            if vt != vf {
                let selected = self.builder.ins().select(cond_val, vt, vf);
                write_promoted(self.builder, self.reg_types, r, selected);
            }
        }

        if let Some(t) = then_arm {
            self.skipped_blocks[t] = true;
        }
        if let Some(f) = else_arm {
            self.skipped_blocks[f] = true;
        }
        self.builder.ins().jump(self.cl_blocks[merge], &[]);
        true
    }

    fn is_reg_read_outside(
        &self,
        reg: u32,
        then_arm: Option<usize>,
        else_arm: Option<usize>,
    ) -> bool {
        for (bi, blk) in self.blocks.iter().enumerate() {
            if Some(bi) == then_arm || Some(bi) == else_arm {
                continue;
            }
            match blk.terminator {
                IrTerm::RetVal { reg: r }
                | IrTerm::BrCond { cond: r, .. }
                | IrTerm::Throw { reg: r, .. }
                    if r == reg =>
                {
                    return true;
                }
                _ => {}
            }
            let slice = block_slice(self.blocks, self.insns, bi);
            let mut found = false;
            for ins in slice {
                analysis::for_each_insn_read(
                    ins,
                    self.call_sites,
                    self.vcall_sites,
                    self.aux_sites,
                    |r| {
                        if r == reg {
                            found = true;
                        }
                    },
                );
                if found {
                    return true;
                }
            }
        }
        false
    }

    fn plan_if_convert(&self, true_idx: usize, false_idx: usize) -> Option<IfConvertPlan> {
        let arm_target = |bi: usize| -> Option<usize> {
            if bi <= self.block_idx || self.pred_counts.get(bi).copied() != Some(1) {
                return None;
            }
            let blk = self.blocks.get(bi)?;
            let IrTerm::Br { target } = blk.terminator else {
                return None;
            };
            let target = target as usize;
            if target <= bi || target >= self.blocks.len() {
                return None;
            }
            let slice = block_slice(self.blocks, self.insns, bi);
            if slice.is_empty() || slice.len() > MAX_IF_CONVERT_INSNS {
                return None;
            }
            if !slice
                .iter()
                .all(|ins| is_pure_select_insn(ins, self.reg_types, self.promoted))
            {
                return None;
            }
            Some(target)
        };

        let t_tgt = arm_target(true_idx);
        let f_tgt = arm_target(false_idx);
        if let (Some(tm), Some(fm)) = (t_tgt, f_tgt) {
            if tm == fm && tm > true_idx && tm > false_idx {
                return Some(IfConvertPlan::Diamond {
                    then_blk: true_idx,
                    else_blk: false_idx,
                    merge: tm,
                });
            }
        }
        if t_tgt == Some(false_idx) && false_idx > true_idx {
            return Some(IfConvertPlan::ThenTriangle {
                then_blk: true_idx,
                merge: false_idx,
            });
        }
        if f_tgt == Some(true_idx) && true_idx > false_idx {
            return Some(IfConvertPlan::ElseTriangle {
                else_blk: false_idx,
                merge: true_idx,
            });
        }
        None
    }
}

const MAX_IF_CONVERT_INSNS: usize = 3;

#[derive(Clone, Copy)]
enum IfConvertPlan {
    Diamond {
        then_blk: usize,
        else_blk: usize,
        merge: usize,
    },
    ThenTriangle {
        then_blk: usize,
        merge: usize,
    },
    ElseTriangle {
        else_blk: usize,
        merge: usize,
    },
}

pub(super) fn compute_pred_counts(
    blocks: &[z42_rs::engine::ir::IrBlock],
    entry_mode: EntryMode,
) -> Vec<u32> {
    let mut counts = vec![0u32; blocks.len()];
    if !counts.is_empty() {
        counts[0] += 1;
    }
    if let EntryMode::Osr(k) = entry_mode {
        if let Some(c) = counts.get_mut(k) {
            *c += 1;
        }
    }
    for blk in blocks {
        match blk.terminator {
            IrTerm::Br { target } => {
                if let Some(c) = counts.get_mut(target as usize) {
                    *c += 1;
                }
            }
            IrTerm::BrCond {
                true_target,
                false_target,
                ..
            } => {
                if let Some(c) = counts.get_mut(true_target as usize) {
                    *c += 1;
                }
                if let Some(c) = counts.get_mut(false_target as usize) {
                    *c += 1;
                }
            }
            IrTerm::RetVoid | IrTerm::RetVal { .. } | IrTerm::Throw { .. } => {}
        }
    }
    counts
}

#[inline]
fn block_slice<'a>(
    blocks: &[z42_rs::engine::ir::IrBlock],
    insns: &'a [IrInsn],
    bi: usize,
) -> &'a [IrInsn] {
    let blk = &blocks[bi];
    let start = blk.insns_start as usize;
    let end = start.saturating_add(blk.insns_len as usize).min(insns.len());
    &insns[start..end]
}

#[inline]
fn is_prom(promoted: &[bool], r: u32) -> bool {
    promoted.get(r as usize).copied().unwrap_or(false)
}

#[inline]
fn is_int_reg(rt: &[IrType], r: u32) -> bool {
    rt.get(r as usize).copied().is_some_and(IrType::is_integer)
}

#[inline]
fn is_f64_reg(rt: &[IrType], r: u32) -> bool {
    rt.get(r as usize).copied() == Some(IrType::F64)
}

fn is_pure_select_insn(ins: &IrInsn, rt: &[IrType], promoted: &[bool]) -> bool {
    match *ins {
        IrInsn::ConstI32 { dst, .. } | IrInsn::ConstI64 { dst, .. } => {
            is_prom(promoted, dst) && is_int_reg(rt, dst)
        }
        IrInsn::ConstF64 { dst, .. } => is_prom(promoted, dst) && is_f64_reg(rt, dst),
        IrInsn::Copy { dst, src } | IrInsn::Neg { dst, src } => {
            is_prom(promoted, dst)
                && is_prom(promoted, src)
                && ((is_int_reg(rt, dst) && is_int_reg(rt, src))
                    || (is_f64_reg(rt, dst) && is_f64_reg(rt, src)))
        }
        IrInsn::BitNot { dst, src } => {
            is_prom(promoted, dst)
                && is_prom(promoted, src)
                && is_int_reg(rt, dst)
                && is_int_reg(rt, src)
        }
        IrInsn::Add { dst, a, b } | IrInsn::Sub { dst, a, b } | IrInsn::Mul { dst, a, b } => {
            is_prom(promoted, dst)
                && is_prom(promoted, a)
                && is_prom(promoted, b)
                && (is_int_typed(rt, dst, a, b) || is_f64_typed(rt, dst, a, b))
        }
        IrInsn::BitAnd { dst, a, b }
        | IrInsn::BitOr { dst, a, b }
        | IrInsn::BitXor { dst, a, b } => {
            is_prom(promoted, dst)
                && is_prom(promoted, a)
                && is_prom(promoted, b)
                && is_int_typed(rt, dst, a, b)
        }
        _ => false,
    }
}

fn lookup_env(
    env: &[(u32, cranelift_codegen::ir::Value)],
    r: u32,
) -> Option<cranelift_codegen::ir::Value> {
    for &(k, v) in env {
        if k == r {
            return Some(v);
        }
    }
    None
}

fn read_env(
    builder: &mut FunctionBuilder,
    env: &[(u32, cranelift_codegen::ir::Value)],
    r: u32,
) -> cranelift_codegen::ir::Value {
    lookup_env(env, r).unwrap_or_else(|| read_promoted(builder, r))
}

fn write_env(
    env: &mut Vec<(u32, cranelift_codegen::ir::Value)>,
    r: u32,
    v: cranelift_codegen::ir::Value,
) {
    for entry in env.iter_mut() {
        if entry.0 == r {
            entry.1 = v;
            return;
        }
    }
    env.push((r, v));
}

fn eval_select_insn(
    builder: &mut FunctionBuilder,
    rt: &[IrType],
    env: &mut Vec<(u32, cranelift_codegen::ir::Value)>,
    ins: &IrInsn,
) {
    let write_result = |builder: &mut FunctionBuilder, env: &mut Vec<_>, dst, value| {
        let v = if is_typed(rt, dst, IrType::I32) { sign_extend_int32(builder, value) } else { value };
        write_env(env, dst, v);
    };
    match *ins {
        IrInsn::ConstI32 { dst, val } => {
            let v = builder.ins().iconst(types::I64, val as i64);
            write_env(env, dst, v);
        }
        IrInsn::ConstI64 { dst, val } => {
            let v = builder.ins().iconst(types::I64, val);
            write_env(env, dst, v);
        }
        IrInsn::ConstF64 { dst, val } => {
            let v = builder.ins().f64const(val);
            write_env(env, dst, v);
        }
        IrInsn::Copy { dst, src } => {
            let v = read_env(builder, env, src);
            write_env(env, dst, v);
        }
        IrInsn::Neg { dst, src } => {
            let s = read_env(builder, env, src);
            let v = if is_f64_reg(rt, dst) {
                builder.ins().fneg(s)
            } else {
                builder.ins().ineg(s)
            };
            write_result(builder, env, dst, v);
        }
        IrInsn::BitNot { dst, src } => {
            let s = read_env(builder, env, src);
            let v = builder.ins().bnot(s);
            write_result(builder, env, dst, v);
        }
        IrInsn::Add { dst, a, b } => {
            let va = read_env(builder, env, a);
            let vb = read_env(builder, env, b);
            let v = if is_f64_reg(rt, dst) {
                builder.ins().fadd(va, vb)
            } else {
                builder.ins().iadd(va, vb)
            };
            write_result(builder, env, dst, v);
        }
        IrInsn::Sub { dst, a, b } => {
            let va = read_env(builder, env, a);
            let vb = read_env(builder, env, b);
            let v = if is_f64_reg(rt, dst) {
                builder.ins().fsub(va, vb)
            } else {
                builder.ins().isub(va, vb)
            };
            write_result(builder, env, dst, v);
        }
        IrInsn::Mul { dst, a, b } => {
            let va = read_env(builder, env, a);
            let vb = read_env(builder, env, b);
            let v = if is_f64_reg(rt, dst) {
                builder.ins().fmul(va, vb)
            } else {
                builder.ins().imul(va, vb)
            };
            write_result(builder, env, dst, v);
        }
        IrInsn::BitAnd { dst, a, b } => {
            let va = read_env(builder, env, a);
            let vb = read_env(builder, env, b);
            let v = builder.ins().band(va, vb);
            write_result(builder, env, dst, v);
        }
        IrInsn::BitOr { dst, a, b } => {
            let va = read_env(builder, env, a);
            let vb = read_env(builder, env, b);
            let v = builder.ins().bor(va, vb);
            write_result(builder, env, dst, v);
        }
        IrInsn::BitXor { dst, a, b } => {
            let va = read_env(builder, env, a);
            let vb = read_env(builder, env, b);
            let v = builder.ins().bxor(va, vb);
            write_result(builder, env, dst, v);
        }
        _ => {}
    }
}
