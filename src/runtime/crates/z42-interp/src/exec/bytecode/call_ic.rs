use super::*;
use super::dispatch_helpers::{flush_safepoint_batch, refill_or_poll_safepoint, ExecEnv, COLD_RETURN};

impl Program {
    #[allow(clippy::too_many_arguments)]
    #[inline(never)]
    pub(super) unsafe fn exec_call_bc(
        &self,
        env: &ExecEnv<'_>,
        packed_sp: u64,
        pc_idx: usize,
        dst: u16,
        site: u16,
        block: u16,
        ii: u16,
    ) -> (usize, u64) {
        let cf_opt = self.call_fasts.get(usize::from(site));
        let tail_flags = cf_opt.map_or(0, |cf| cf.tail_flags);
        let mut cur_sp = packed_sp;
        let (call_dst, add_acc) = if tail_flags != 0 {
            if cf_opt.is_some_and(CallFastSlot::has_array_arg) {
                let block_idx = usize::from(block);
                let arr_ii = usize::from(ii) - 1;
                let block_start = unsafe { env.ir.blocks() }[block_idx].insns_start as usize;
                let IrInsn::ArrayGet {
                    dst: elem,
                    arr,
                    idx,
                    ..
                } = unsafe { env.ir.insns() }[block_start + arr_ii]
                else {
                    unreachable!("fused ArrayGet+Call must be preceded by IrInsn::ArrayGet");
                };
                let regs = unsafe { (*env.frame).native.regs.ptr };
                if !unsafe {
                    fast_mem::try_array_get_reg(
                        &env.engine.services.layout,
                        regs,
                        elem as u16,
                        arr as u16,
                        idx as u16,
                    )
                } {
                    let (r, i) = unpack_sp(cur_sp);
                    flush_safepoint_batch(env.safepoint_slot, r, i);
                    let res = unsafe { Self::exec_ir_step_cold(env, block_idx, arr_ii) };
                    let (fr, fi) = load_safepoint_batch(env.safepoint_slot);
                    cur_sp = pack_sp(fr, fi);
                    if !matches!(res, StepResult::Continue) {
                        let after = unsafe { self.finish_non_continue(env, block_idx, pc_idx, res) };
                        return (after, cur_sp);
                    }
                }
            }
            if cf_opt.is_some_and(CallFastSlot::has_add) {
                let block_start =
                    unsafe { env.ir.blocks() }[usize::from(block)].insns_start as usize;
                let IrInsn::Call { dst: orig_dst, .. } =
                    unsafe { env.ir.insns() }[block_start + usize::from(ii)]
                else {
                    unreachable!("fused Call+Add must point at IrInsn::Call");
                };
                (orig_dst as u16, dst)
            } else {
                (dst, 0)
            }
        } else {
            (dst, 0)
        };
        let (next_idx, mut next_sp) =
            unsafe { self.exec_call_bc_inner(env, cur_sp, pc_idx, call_dst, site, block, ii) };
        if (tail_flags & !CALL_FAST_HAS_ARRAY_ARG) == 0 || next_idx != pc_idx + 1 {
            return (next_idx, next_sp);
        }
        let Some(cf) = cf_opt else {
            return (next_idx, next_sp);
        };
        let has_add = cf.has_add();
        let to_tag = cf.convert_to_tag();
        let block_idx = usize::from(block);

        let mut val_reg = call_dst;
        if to_tag != 0 {
            let conv_ii = usize::from(ii) + 1;
            let conv_dst = if has_add {
                let block_start = unsafe { env.ir.blocks() }[block_idx].insns_start as usize;
                let IrInsn::Convert { dst: d, .. } = unsafe { env.ir.insns() }[block_start + conv_ii] else {
                    unreachable!("fused Call+Convert+Add must point at IrInsn::Convert");
                };
                d as u16
            } else {
                cf.tail_dst
            };
            let regs = unsafe { (*env.frame).native.regs.ptr };
            let val = unsafe { *regs.add(usize::from(call_dst)) };
            if let Some((tag, payload)) = convert_prim_fast(val, to_tag) {
                unsafe { fast_mem::write_reg_raw(regs, conv_dst, tag, payload) };
            } else {
                let (r, i) = unpack_sp(next_sp);
                flush_safepoint_batch(env.safepoint_slot, r, i);
                let res = unsafe { Self::exec_ir_step_cold(env, block_idx, conv_ii) };
                let (fr, fi) = load_safepoint_batch(env.safepoint_slot);
                next_sp = pack_sp(fr, fi);
                if !matches!(res, StepResult::Continue) {
                    let after = unsafe { self.finish_non_continue(env, block_idx, pc_idx, res) };
                    return (after, next_sp);
                }
            }
            val_reg = conv_dst;
        }

        if has_add {
            let regs = unsafe { (*env.frame).native.regs.ptr };
            if unsafe { fast_mem::both_i64(regs, add_acc, val_reg) } {
                let sum = (unsafe { fast_mem::reg_payload(regs, add_acc) } as i64)
                    .wrapping_add(unsafe { fast_mem::reg_payload(regs, val_reg) } as i64);
                let sum = int_result(unsafe { env.ir.reg_types() }, u32::from(cf.tail_dst), sum);
                unsafe { fast_mem::write_reg_i64(regs, cf.tail_dst, sum) };
                return (next_idx, next_sp);
            }
            let add_ii = usize::from(ii) + if to_tag != 0 { 2 } else { 1 };
            let (r, i) = unpack_sp(next_sp);
            flush_safepoint_batch(env.safepoint_slot, r, i);
            let res = unsafe { Self::exec_ir_step_cold(env, block_idx, add_ii) };
            let (fr, fi) = load_safepoint_batch(env.safepoint_slot);
            next_sp = pack_sp(fr, fi);
            let after = unsafe { self.finish_non_continue(env, block_idx, pc_idx, res) };
            return (after, next_sp);
        }

        (next_idx, next_sp)
    }

    #[allow(clippy::too_many_arguments)]
    #[inline(always)]
    pub(super) unsafe fn exec_call_bc_inner(
        &self,
        env: &ExecEnv<'_>,
        packed_sp: u64,
        pc_idx: usize,
        dst: u16,
        site: u16,
        block: u16,
        ii: u16,
    ) -> (usize, u64) {
        let (mut sp_rem, mut sp_init) = unpack_sp(packed_sp);
        let cs = unsafe { &env.ir.call_sites()[usize::from(site)] };
        let layout = &env.engine.services.layout;

        // Zero-frame inline call fast path: avoids `safepoint_slot` flush/reload atomics,
        // `BoundMtaGuard` setup, and 16-arg `exec_call` dispatch on leaf `ScalarReturn`,
        // `GuardedAppend`, `GuardedIndexGet`, `str_intrinsic`, and `direct_reader` hits.
        let nested_target: Option<&PreparedPlan> = 'resolve: {
            if cs.has_forwarded_mta == 0 && cs.mta.len == 0 {
                let frame = unsafe { &mut *env.frame };
                let regs_slice = frame.regs();
                let args_slice = unsafe { cs.args.as_slice() };

                if cs.str_intrinsic != IrStrIntrinsic::None {
                    let val = if cs.str_intrinsic == IrStrIntrinsic::FromUtf8 {
                        unsafe {
                            crate::exec::fast_str::try_str_from_utf8(
                                &env.engine.services.array,
                                env.thread,
                                regs_slice,
                                args_slice,
                            )
                        }
                    } else {
                        let recv_ok = args_slice
                            .first()
                            .and_then(|&r| regs_slice.get(r as usize))
                            .copied();
                        let idx_ok = match cs.str_intrinsic {
                            IrStrIntrinsic::Length | IrStrIntrinsic::ByteLength => Some(AbiValue::NULL),
                            IrStrIntrinsic::CharAt | IrStrIntrinsic::IndexOf | IrStrIntrinsic::ByteAt => args_slice
                                .get(1)
                                .and_then(|&r| regs_slice.get(r as usize))
                                .copied(),
                            IrStrIntrinsic::None | IrStrIntrinsic::FromUtf8 => None,
                        };
                        match (recv_ok, idx_ok) {
                            (Some(rv), Some(iv)) => unsafe {
                                fast_mem::try_inline_str_intrinsic(layout, env.thread, cs.str_intrinsic, rv, iv, true)
                            },
                            _ => None,
                        }
                    };
                    if let Some(val) = val {
                        unsafe {
                            fast_mem::write_reg_raw(frame.native.regs.ptr, dst, val.tag, val.payload);
                        }
                        sp_rem -= 1;
                        let next_sp = if sp_rem == 0 {
                            unsafe { refill_or_poll_safepoint(env, sp_init) }
                        } else {
                            pack_sp(sp_rem, sp_init)
                        };
                        return (pc_idx + 1, next_sp);
                    }
                }

                if args_slice.len() == 1 && !cs.direct_reader.entry.is_null() {
                    let amb = unsafe {
                        (&*cs.direct_reader.ambiguous.cast::<AtomicU8>()).load(Ordering::Relaxed)
                    };
                    if amb == 0 {
                        let ready = unsafe {
                            (&*cs.direct_reader.ready.cast::<AtomicU32>()).load(Ordering::Relaxed)
                        };
                        let epoch = unsafe {
                            (&*cs.direct_reader.epoch.cast::<AtomicU32>()).load(Ordering::Relaxed)
                        };
                        if ready == epoch {
                            if let Some(&ov) = regs_slice.get(args_slice[0] as usize) {
                                if let Some(val) = unsafe {
                                    fast_mem::try_inline_field_get_mono(
                                        layout,
                                        ov,
                                        cs.direct_reader.entry,
                                    )
                                } {
                                    unsafe {
                                        fast_mem::write_reg_raw(
                                            frame.native.regs.ptr,
                                            dst,
                                            val.tag,
                                            val.payload,
                                        );
                                    }
                                    sp_rem -= 1;
                                    let next_sp = if sp_rem == 0 {
                                        unsafe { refill_or_poll_safepoint(env, sp_init) }
                                    } else {
                                        pack_sp(sp_rem, sp_init)
                                    };
                                    return (pc_idx + 1, next_sp);
                                }
                            }
                        }
                    }
                }

                let unresolved = layout.unresolved_token;
                let slot = self.call_plans.get(usize::from(site));
                let cached = slot
                    .map(|s| s.load(Ordering::Relaxed))
                    .unwrap_or(core::ptr::null_mut());
                let target_plan = if !cached.is_null() {
                    Some(unsafe { &*cached })
                } else {
                    let token = if !cs.token_ptr.is_null() {
                        unsafe { (&*cs.token_ptr.cast::<AtomicU32>()).load(Ordering::Relaxed) }
                    } else {
                        cs.method_id
                    };
                    if token != unresolved {
                        let plan =
                            unsafe { env.engine.plan_by_fn_id(env.thread, env.module, token) };
                        if let (Some(p), Some(s)) = (plan, slot) {
                            s.store(core::ptr::from_ref(p).cast_mut(), Ordering::Relaxed);
                        }
                        plan
                    } else {
                        None
                    }
                };
                if let Some(target_plan) = target_plan {
                    if !target_plan.has_special_fast {
                        if !env.has_opt_engine && unsafe { target_plan.call_barriers_clear() } {
                            if self.self_rec_ok && core::ptr::eq(target_plan, env.plan) {
                                self.has_self_call.store(true, Ordering::Relaxed);
                            }
                            break 'resolve Some(target_plan);
                        }
                    } else if unsafe { target_plan.call_barriers_clear() }
                        && target_plan.has_direct_field_reader == 0
                        && target_plan.forward_token == unresolved
                    {
                    if let Some(ret) = target_plan.scalar_return.as_deref() {
                        if let Some(val) = ret.evaluate(regs_slice, args_slice) {
                            unsafe {
                                fast_mem::write_reg_raw(
                                    frame.native.regs.ptr,
                                    dst,
                                    val.tag,
                                    val.payload,
                                );
                            }
                            sp_rem -= 1;
                            let next_sp = if sp_rem == 0 {
                                unsafe { refill_or_poll_safepoint(env, sp_init) }
                            } else {
                                pack_sp(sp_rem, sp_init)
                            };
                            return (pc_idx + 1, next_sp);
                        }
                    }
                    if let Some(append_site) = target_plan.append.as_deref() {
                        if unsafe { append_site.try_append(layout, regs_slice, args_slice) } {
                            if let Some(cf) = self.call_fasts.get(usize::from(site)) {
                                if cf.recv != CALL_FAST_INELIGIBLE
                                    && cf.mono.load(Ordering::Relaxed) == MONO_EMPTY
                                {
                                    let mono = append_site.fast_mono_word();
                                    let target_ir = unsafe { &*target_plan.ir };
                                    if mono != 0
                                        && mono != MONO_EMPTY
                                        && !target_ir.call_init_ready_ptr.is_null()
                                        && !target_ir.barrier_epoch_ptr.is_null()
                                        && !target_ir.symbol_ambiguity_ptr.is_null()
                                    {
                                        cf.ready_ptr.store(
                                            target_ir
                                                .call_init_ready_ptr
                                                .cast::<AtomicU32>()
                                                .cast_mut(),
                                            Ordering::Relaxed,
                                        );
                                        cf.epoch_ptr.store(
                                            target_ir
                                                .barrier_epoch_ptr
                                                .cast::<AtomicU32>()
                                                .cast_mut(),
                                            Ordering::Relaxed,
                                        );
                                        cf.amb_ptr.store(
                                            target_ir
                                                .symbol_ambiguity_ptr
                                                .cast::<AtomicBool>()
                                                .cast_mut(),
                                            Ordering::Relaxed,
                                        );
                                        cf.kind.store(CALL_FAST_APPEND, Ordering::Relaxed);
                                        cf.mono.store(mono, Ordering::Release);
                                    }
                                }
                            }
                            unsafe {
                                fast_mem::write_reg_raw(
                                    frame.native.regs.ptr,
                                    dst,
                                    value_tag::NULL,
                                    0,
                                );
                            }
                            sp_rem -= 1;
                            let next_sp = if sp_rem == 0 {
                                unsafe { refill_or_poll_safepoint(env, sp_init) }
                            } else {
                                pack_sp(sp_rem, sp_init)
                            };
                            return (pc_idx + 1, next_sp);
                        }
                    }
                    if let Some(index_get) = target_plan.index_get.as_deref() {
                        if let Some(val) =
                            unsafe { index_get.try_get(layout, regs_slice, args_slice) }
                        {
                            if let Some(cf) = self.call_fasts.get(usize::from(site)) {
                                if cf.recv != CALL_FAST_INELIGIBLE
                                    && cf.mono.load(Ordering::Relaxed) == MONO_EMPTY
                                {
                                    let mono = index_get.fast_mono_word();
                                    let target_ir = unsafe { &*target_plan.ir };
                                    if mono != 0
                                        && mono != MONO_EMPTY
                                        && !target_ir.call_init_ready_ptr.is_null()
                                        && !target_ir.barrier_epoch_ptr.is_null()
                                        && !target_ir.symbol_ambiguity_ptr.is_null()
                                    {
                                        cf.ready_ptr.store(
                                            target_ir
                                                .call_init_ready_ptr
                                                .cast::<AtomicU32>()
                                                .cast_mut(),
                                            Ordering::Relaxed,
                                        );
                                        cf.epoch_ptr.store(
                                            target_ir
                                                .barrier_epoch_ptr
                                                .cast::<AtomicU32>()
                                                .cast_mut(),
                                            Ordering::Relaxed,
                                        );
                                        cf.amb_ptr.store(
                                            target_ir
                                                .symbol_ambiguity_ptr
                                                .cast::<AtomicBool>()
                                                .cast_mut(),
                                            Ordering::Relaxed,
                                        );
                                        cf.kind.store(CALL_FAST_INDEX_GET, Ordering::Relaxed);
                                        cf.mono.store(mono, Ordering::Release);
                                    }
                                }
                            }
                            unsafe {
                                fast_mem::write_reg_raw(
                                    frame.native.regs.ptr,
                                    dst,
                                    val.tag,
                                    val.payload,
                                );
                            }
                            sp_rem -= 1;
                            let next_sp = if sp_rem == 0 {
                                unsafe { refill_or_poll_safepoint(env, sp_init) }
                            } else {
                                pack_sp(sp_rem, sp_init)
                            };
                            return (pc_idx + 1, next_sp);
                        }
                    }
                    if !env.has_opt_engine {
                        break 'resolve Some(target_plan);
                    }
                }
            }
        }
        None
        };

        if let Some(target_plan) = nested_target {
            let frame = unsafe { &mut *env.frame };
            let regs_slice = frame.regs();
            let args_slice = unsafe { cs.args.as_slice() };
            sp_rem -= 1;
            let mut cur_sp = if sp_rem == 0 {
                unsafe { refill_or_poll_safepoint(env, sp_init) }
            } else {
                pack_sp(sp_rem, sp_init)
            };
            let outcome = unsafe {
                exec_function_from_regs_nested(
                    env.engine,
                    env.thread,
                    env.module,
                    target_plan,
                    regs_slice,
                    args_slice,
                    cs.linear_offset,
                    &mut cur_sp,
                )
            };
            match outcome.kind {
                AbiOutcomeKind::ReturnedValue => {
                    if matches!(self.code[pc_idx], BcOp::CallRet { .. })
                        && frame.ref_writebacks.is_empty()
                    {
                        if frame.inherited_sp != 0 {
                            frame.inherited_sp = cur_sp;
                        } else if cur_sp != 0 {
                            let (r, i) = unpack_sp(cur_sp);
                            flush_safepoint_batch(env.safepoint_slot, r, i);
                        }
                        env.outcome.set(outcome);
                        return (COLD_RETURN, cur_sp);
                    }
                    unsafe {
                        fast_mem::write_reg_raw(
                            frame.native.regs.ptr,
                            dst,
                            outcome.value.tag,
                            outcome.value.payload,
                        );
                    }
                    let next_sp = if cur_sp != 0 {
                        cur_sp
                    } else {
                        let (r, i) = load_safepoint_batch(env.safepoint_slot);
                        pack_sp(r, i)
                    };
                    return (pc_idx + 1, next_sp);
                }
                AbiOutcomeKind::ReturnedVoid => {
                    unsafe {
                        fast_mem::write_reg_raw(
                            frame.native.regs.ptr,
                            dst,
                            value_tag::NULL,
                            0,
                        );
                    }
                    let next_sp = if cur_sp != 0 {
                        cur_sp
                    } else {
                        let (r, i) = load_safepoint_batch(env.safepoint_slot);
                        pack_sp(r, i)
                    };
                    return (pc_idx + 1, next_sp);
                }
                _ => {
                    if cur_sp != 0 {
                        let (r, i) = unpack_sp(cur_sp);
                        flush_safepoint_batch(env.safepoint_slot, r, i);
                    }
                    let step = apply_call_outcome(
                        env.engine,
                        env.thread,
                        env.plan.func,
                        env.ir,
                        frame,
                        usize::from(block),
                        usize::from(ii),
                        u32::from(dst),
                        outcome,
                    );
                    let (fresh_rem, fresh_init) = load_safepoint_batch(env.safepoint_slot);
                    let next_pc = match step {
                        StepResult::Continue => pc_idx + 1,
                        other => unsafe {
                            self.finish_non_continue(env, usize::from(block), pc_idx, other)
                        },
                    };
                    return (next_pc, pack_sp(fresh_rem, fresh_init));
                }
            }
        }

        flush_safepoint_batch(env.safepoint_slot, sp_rem, sp_init);
        let res = unsafe {
            exec_call_site::<false>(
                env.engine,
                env.thread,
                env.module,
                env.plan,
                env.ir,
                &mut *env.frame,
                usize::from(block),
                usize::from(ii),
                u32::from(dst),
                u32::from(site),
            )
        };
        (sp_rem, sp_init) = load_safepoint_batch(env.safepoint_slot);
        let next_pc = match res {
            StepResult::Continue => pc_idx + 1,
            other => unsafe { self.finish_non_continue(env, usize::from(block), pc_idx, other) },
        };
        (next_pc, pack_sp(sp_rem, sp_init))
    }

    #[allow(clippy::too_many_arguments)]
    #[inline(never)]
    pub(super) unsafe fn exec_vcall_bc(
        &self,
        env: &ExecEnv<'_>,
        packed_sp: u64,
        pc_idx: usize,
        dst: u16,
        obj: u16,
        site: u16,
        block: u16,
        ii: u16,
    ) -> (usize, u64) {
        let (mut sp_rem, sp_init) = unpack_sp(packed_sp);
        let layout = &env.engine.services.layout;
        let vs = unsafe { &env.ir.vcall_sites()[usize::from(site)] };

        if vs.has_forwarded_mta == 0 && vs.mta.len == 0 {
            let frame = unsafe { &mut *env.frame };
            let regs_slice = frame.regs();
            if let Some(&ov) = regs_slice.get(usize::from(obj)) {
                if vs.str_intrinsic != IrStrIntrinsic::None {
                    let args_slice = unsafe { vs.args.as_slice() };
                    let idx_ok = match vs.str_intrinsic {
                        IrStrIntrinsic::Length | IrStrIntrinsic::ByteLength => Some(AbiValue::NULL),
                        IrStrIntrinsic::CharAt | IrStrIntrinsic::IndexOf | IrStrIntrinsic::ByteAt => args_slice
                            .first()
                            .and_then(|&r| regs_slice.get(r as usize))
                            .copied(),
                        IrStrIntrinsic::None | IrStrIntrinsic::FromUtf8 => None,
                    };
                    if let Some(iv) = idx_ok {
                        if let Some(val) = unsafe {
                            fast_mem::try_inline_str_intrinsic(
                                layout,
                                env.thread,
                                vs.str_intrinsic,
                                ov,
                                iv,
                                false,
                            )
                        } {
                            unsafe {
                                fast_mem::write_reg_raw(
                                    frame.native.regs.ptr,
                                    dst,
                                    val.tag,
                                    val.payload,
                                );
                            }
                            return (pc_idx + 1, packed_sp);
                        }
                    }
                }
                if vs.args.len == 0
                    && ov.tag == value_tag::OBJECT
                    && !vs.field_reader_entry_ptr.is_null()
                    && !self.vcall_leaf_pics.get(usize::from(site))
                        .is_some_and(|pic| pic.arg == VCALL_ARG_NONE)
                {
                    if let Some(val) = unsafe {
                        fast_mem::try_inline_field_get_mono(layout, ov, vs.field_reader_entry_ptr)
                    } {
                        unsafe {
                            fast_mem::write_reg_raw(
                                frame.native.regs.ptr,
                                dst,
                                val.tag,
                                val.payload,
                            );
                        }
                        return (pc_idx + 1, packed_sp);
                    }
                }
                if (ov.tag == value_tag::OBJECT || ov.tag == value_tag::I64) && !vs.ic_ptr.is_null()
                {
                    let try_leaf = vs.args.len <= 1 && (vs.args.len == 0 || !vs.args.ptr.is_null());
                    let try_nested = ov.tag == value_tag::OBJECT && !env.has_opt_engine;
                    if try_leaf || try_nested {
                        let target = unsafe {
                            z42_rs::engine::layout::try_inline_vcall_ic(layout, ov, vs.ic_ptr)
                                .and_then(|id| env.engine.plan_by_fn_id(env.thread, env.module, id))
                        };
                        if let Some(target_plan) = target {
                            if try_leaf {
                                if let Some(next_sp) = unsafe {
                                    self.try_exec_vcall_leaf_bc(
                                        env, target_plan, vs, site, frame, ov, dst, sp_rem, sp_init,
                                    )
                                } {
                                    return (pc_idx + 1, next_sp);
                                }
                            }
                            if try_nested {
                                let unresolved = layout.unresolved_token;
                                if target_plan.has_direct_field_reader == 0
                                    && (target_plan.method_flags & IR_METHOD_FLAG_VCALL_FORWARD)
                                        == 0
                                    && target_plan.forward_token == unresolved
                                {
                                    let args_slice = unsafe { vs.args.as_slice() };
                                    sp_rem -= 1;
                                    let mut cur_sp = if sp_rem == 0 {
                                        unsafe { refill_or_poll_safepoint(env, sp_init) }
                                    } else {
                                        pack_sp(sp_rem, sp_init)
                                    };
                                    let outcome = unsafe {
                                        exec_function_from_receiver_regs_nested(
                                            env.engine,
                                            env.thread,
                                            env.module,
                                            target_plan,
                                            ov,
                                            frame.regs(),
                                            args_slice,
                                            vs.linear_offset,
                                            env.has_opt_engine,
                                            &mut cur_sp,
                                        )
                                    };
                                    match outcome.kind {
                                        AbiOutcomeKind::ReturnedValue => {
                                            unsafe {
                                                fast_mem::write_reg_raw(
                                                    frame.native.regs.ptr,
                                                    dst,
                                                    outcome.value.tag,
                                                    outcome.value.payload,
                                                );
                                            }
                                            let next_sp = if cur_sp != 0 {
                                                cur_sp
                                            } else {
                                                let (r, i) =
                                                    load_safepoint_batch(env.safepoint_slot);
                                                pack_sp(r, i)
                                            };
                                            return (pc_idx + 1, next_sp);
                                        }
                                        AbiOutcomeKind::ReturnedVoid => {
                                            unsafe {
                                                fast_mem::write_reg_raw(
                                                    frame.native.regs.ptr,
                                                    dst,
                                                    value_tag::NULL,
                                                    0,
                                                );
                                            }
                                            let next_sp = if cur_sp != 0 {
                                                cur_sp
                                            } else {
                                                let (r, i) =
                                                    load_safepoint_batch(env.safepoint_slot);
                                                pack_sp(r, i)
                                            };
                                            return (pc_idx + 1, next_sp);
                                        }
                                        _ => {
                                            if cur_sp != 0 {
                                                let (r, i) = unpack_sp(cur_sp);
                                                flush_safepoint_batch(env.safepoint_slot, r, i);
                                            }
                                            let step = apply_call_outcome(
                                                env.engine,
                                                env.thread,
                                                env.plan.func,
                                                env.ir,
                                                frame,
                                                usize::from(block),
                                                usize::from(ii),
                                                u32::from(dst),
                                                outcome,
                                            );
                                            let (fresh_rem, fresh_init) =
                                                load_safepoint_batch(env.safepoint_slot);
                                            let next_pc = match step {
                                                StepResult::Continue => pc_idx + 1,
                                                other => unsafe {
                                                    self.finish_non_continue(
                                                        env,
                                                        usize::from(block),
                                                        pc_idx,
                                                        other,
                                                    )
                                                },
                                            };
                                            return (next_pc, pack_sp(fresh_rem, fresh_init));
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        flush_safepoint_batch(env.safepoint_slot, sp_rem, sp_init);
        let res = unsafe {
            exec_vcall_site(
                env.engine,
                env.thread,
                env.module,
                env.plan,
                env.ir,
                &mut *env.frame,
                usize::from(block),
                usize::from(ii),
                u32::from(dst),
                u32::from(obj),
                u32::from(site),
                false,
            )
        };
        let (fresh_rem, fresh_init) = load_safepoint_batch(env.safepoint_slot);
        let next_pc = match res {
            StepResult::Continue => pc_idx + 1,
            other => unsafe { self.finish_non_continue(env, usize::from(block), pc_idx, other) },
        };
        (next_pc, pack_sp(fresh_rem, fresh_init))
    }

    #[allow(clippy::too_many_arguments)]
    #[cold]
    #[inline(never)]
    pub(super) unsafe fn try_exec_vcall_leaf_bc(
        &self,
        env: &ExecEnv<'_>,
        target_plan: &PreparedPlan,
        vs: &z42_rs::engine::ir::IrVCallSite,
        site: u16,
        frame: &mut InterpFrame,
        ov: AbiValue,
        dst: u16,
        mut sp_rem: u32,
        sp_init: u32,
    ) -> Option<u64> {
        let layout = &env.engine.services.layout;
        let leaf = target_plan.scalar_return.as_deref()?.vcall_leaf()?;
        let (out_tag, out_payload, tid_opt) = if leaf.uses_i64_receiver() {
            if ov.tag != value_tag::I64 {
                return None;
            }
            let prim_tid = layout.vcall_prim_i64_id;
            let tid_opt = (prim_tid != 0 && prim_tid != layout.unresolved_token).then_some(prim_tid);
            match leaf.op {
                IntLeafOp::Identity if vs.args.len == 0 => (value_tag::I64, ov.payload, tid_opt),
                IntLeafOp::Eq if vs.args.len == 1 => {
                    let arg_reg = unsafe { *vs.args.ptr };
                    let av = *frame.regs().get(arg_reg as usize)?;
                    if av.tag != value_tag::I64 {
                        return None;
                    }
                    (value_tag::BOOL, u64::from(ov.payload == av.payload), tid_opt)
                }
                _ => return None,
            }
        } else {
            if ov.tag != value_tag::OBJECT {
                return None;
            }
            let res = if vs.args.len == 0 {
                leaf.is_nullary().then_some(leaf.literal)?
            } else {
                if leaf.is_nullary() {
                    return None;
                }
                let arg_reg = unsafe { *vs.args.ptr };
                let av = *frame.regs().get(arg_reg as usize)?;
                if av.tag != value_tag::I64 {
                    return None;
                }
                leaf.eval(av.payload as i64)
            };
            let tid_opt = unsafe { fast_mem::object_type_id(layout, ov.payload) };
            (value_tag::I64, res as u64, tid_opt)
        };
        if let Some(pic) = self.vcall_leaf_pics.get(usize::from(site)) {
            if pic.arg != VCALL_ARG_INELIGIBLE {
                if let Some(tid) = tid_opt {
                    if let Some(word) = leaf.pack_pic_word(tid) {
                        pic.insert(word);
                    }
                }
            }
        }
        unsafe {
            fast_mem::write_reg_raw(frame.native.regs.ptr, dst, out_tag, out_payload);
        }
        sp_rem -= 1;
        let next_sp = if sp_rem == 0 {
            unsafe { refill_or_poll_safepoint(env, sp_init) }
        } else {
            pack_sp(sp_rem, sp_init)
        };
        Some(next_sp)
    }

    #[allow(clippy::too_many_arguments)]
    #[inline(never)]
    pub(super) unsafe fn exec_obj_new_bc(
        &self,
        env: &ExecEnv<'_>,
        packed_sp: u64,
        pc_idx: usize,
        dst: u16,
        site: u16,
        block: u16,
        ii: u16,
    ) -> (usize, u64) {
        if !env.has_opt_engine {
            let slot = unsafe { self.obj_new_fasts.get_unchecked(usize::from(site)) };
            let plan_ptr = slot.plan.load(Ordering::Acquire);
            if plan_ptr == OBJ_NEW_CTORLESS_SENTINEL {
                let mut obj = AbiValue::NULL;
                if unsafe {
                    (env.engine.services.object.obj_new_ctorless_fast)(
                        env.thread,
                        slot.site_ptr,
                        &mut obj,
                    )
                } == 0
                {
                    let regs = unsafe { (*env.frame).native.regs.ptr };
                    unsafe { fast_mem::write_reg_raw(regs, dst, obj.tag, obj.payload) };
                    return (pc_idx + 1, packed_sp);
                }
            } else if !plan_ptr.is_null() {
                let ready =
                    unsafe { (*slot.ready_ptr.load(Ordering::Relaxed)).load(Ordering::Acquire) };
                let epoch =
                    unsafe { (*slot.epoch_ptr.load(Ordering::Relaxed)).load(Ordering::Relaxed) };
                if ready == epoch {
                    let mut obj = AbiValue::NULL;
                    if unsafe {
                        (env.engine.services.object.obj_new_plain_alloc_fast)(
                            env.thread,
                            slot.site_ptr,
                            &mut obj,
                        )
                    } == 0
                    {
                        let plan = unsafe { &*plan_ptr };
                        let args_slice = unsafe { slot.args.as_slice() };
                        if plan.stores_only
                            && args_slice.len() + 1 == plan.param_count as usize
                            && unsafe {
                                crate::exec::instr::call::try_receiver_stores(
                                    env.engine,
                                    plan,
                                    obj,
                                    (*env.frame).regs(),
                                    args_slice,
                                )
                            }
                        {
                            let regs = unsafe { (*env.frame).native.regs.ptr };
                            unsafe { fast_mem::write_reg_raw(regs, dst, obj.tag, obj.payload) };
                            let (mut sp_rem, sp_init) = unpack_sp(packed_sp);
                            sp_rem -= 1;
                            let next_sp = if sp_rem == 0 {
                                unsafe { refill_or_poll_safepoint(env, sp_init) }
                            } else {
                                pack_sp(sp_rem, sp_init)
                            };
                            return (pc_idx + 1, next_sp);
                        }
                        let next_idx = unsafe {
                            self.exec_obj_new_cached_ctor(env, pc_idx, dst, slot, block, ii, plan, obj)
                        };
                        return (next_idx, packed_sp);
                    }
                }
            }
        }
        let next_idx = unsafe { self.exec_obj_new_bc_cold(env, pc_idx, dst, site, block, ii) };
        (next_idx, packed_sp)
    }

    #[allow(clippy::too_many_arguments)]
    #[inline(never)]
    unsafe fn exec_obj_new_cached_ctor(
        &self,
        env: &ExecEnv<'_>,
        pc_idx: usize,
        dst: u16,
        slot: &ObjNewFastSlot,
        block: u16,
        ii: u16,
        plan: &PreparedPlan,
        obj: AbiValue,
    ) -> usize {
        let frame = unsafe { &mut *env.frame };
        let step = unsafe {
            crate::exec::instr::call::run_interp_ctor_plan::<false>(
                env.engine,
                env.thread,
                env.module,
                env.plan.func,
                frame,
                usize::from(block),
                usize::from(ii),
                u32::from(dst),
                slot.args,
                plan,
                obj,
            )
        };
        match step {
            StepResult::Continue => pc_idx + 1,
            other => unsafe { self.finish_non_continue(env, usize::from(block), pc_idx, other) },
        }
    }

    #[allow(clippy::too_many_arguments)]
    #[cold]
    #[inline(never)]
    unsafe fn exec_obj_new_bc_cold(
        &self,
        env: &ExecEnv<'_>,
        pc_idx: usize,
        dst: u16,
        site: u16,
        block: u16,
        ii: u16,
    ) -> usize {
        let aux = &unsafe { env.ir.aux_sites() }[usize::from(site)];
        let z42_rs::engine::ir::IrAuxSite::ObjNew {
            class_name,
            ctor_name,
            args,
            object_args_raw,
            site_ptr,
            ctor_known,
            stack_alloc,
        } = *aux
        else {
            unreachable!("BcOp::ObjNew must reference IrAuxSite::ObjNew");
        };
        let frame = unsafe { &mut *env.frame };
        let (step, resolved_plan, ctorless_candidate) = unsafe {
            crate::exec::instr::call::exec_obj_new_for_bc(
                env.engine,
                env.thread,
                env.module,
                env.plan.func,
                frame,
                usize::from(block),
                usize::from(ii),
                u32::from(dst),
                class_name,
                ctor_name,
                args,
                object_args_raw,
                site_ptr,
                ctor_known,
                stack_alloc,
            )
        };
        if matches!(step, StepResult::Continue) && !env.has_opt_engine {
            if let Some(slot) = self.obj_new_fasts.get(usize::from(site)) {
                if !slot.site_ptr.is_null() && slot.plan.load(Ordering::Relaxed).is_null() {
                    if let Some(plan_ptr) = resolved_plan {
                        let mut ctor_id = u32::MAX;
                        let mut ready_ptr: *const c_void = core::ptr::null();
                        let mut epoch_ptr: *const c_void = core::ptr::null();
                        let ok = unsafe {
                            (env.engine.services.object.obj_new_direct_probe)(
                                env.thread,
                                slot.site_ptr,
                                &mut ctor_id,
                                &mut ready_ptr,
                                &mut epoch_ptr,
                            )
                        };
                        if ok == 0 && !ready_ptr.is_null() && !epoch_ptr.is_null() {
                            slot.ready_ptr
                                .store(ready_ptr.cast::<AtomicU32>().cast_mut(), Ordering::Relaxed);
                            slot.epoch_ptr
                                .store(epoch_ptr.cast::<AtomicU32>().cast_mut(), Ordering::Relaxed);
                            slot.plan.store(plan_ptr.cast_mut(), Ordering::Release);
                        }
                    } else if ctorless_candidate {
                        slot.plan
                            .store(OBJ_NEW_CTORLESS_SENTINEL, Ordering::Release);
                    }
                }
            }
        }
        match step {
            StepResult::Continue => pc_idx + 1,
            other => unsafe { self.finish_non_continue(env, usize::from(block), pc_idx, other) },
        }
    }
}
