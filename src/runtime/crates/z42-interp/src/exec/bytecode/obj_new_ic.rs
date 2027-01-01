//! Bytecode inline cache fast/slow execution for `BcOp::ObjNew`.

use super::dispatch_helpers::{refill_or_poll_safepoint, ExecEnv};
use super::*;

impl Program {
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
        if let Some(slot) = self
            .obj_new_fasts
            .get(usize::from(site))
            .filter(|_| !env.has_opt_engine)
        {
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
                        let regs = unsafe { (*env.frame).native.regs.ptr };
                        let mono = slot.mono_store.load(Ordering::Relaxed);
                        if mono != MONO_EMPTY
                            && unsafe {
                                fast_mem::try_store_prim_mono(
                                    &env.engine.services.layout,
                                    mono,
                                    obj,
                                    regs,
                                )
                            }
                        {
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
                        let plan = unsafe { &*plan_ptr };
                        let args_slice = unsafe { slot.args.as_slice() };
                        if let Some(stores) = plan.ctor_stores.as_deref() {
                            if args_slice.len() + 1 == plan.param_count as usize
                                && unsafe {
                                    crate::exec::instr::obj_vcall::try_receiver_stores(
                                        env.engine,
                                        plan,
                                        stores,
                                        obj,
                                        (*env.frame).regs(),
                                        args_slice,
                                    )
                                }
                            {
                                if mono == MONO_EMPTY
                                    && stores.len() == 1
                                    && args_slice.len() == 1
                                    && stores[0].0 == 1
                                {
                                    if let Some(packed) = unsafe {
                                        fast_mem::try_pack_prim_mono_store(
                                            &env.engine.services.layout,
                                            obj,
                                            args_slice[0],
                                            stores[0].1,
                                        )
                                    } {
                                        slot.mono_store.store(packed, Ordering::Relaxed);
                                    }
                                }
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
                        }
                        let next_idx = unsafe {
                            self.exec_obj_new_cached_ctor(
                                env, pc_idx, dst, slot, block, ii, plan, obj,
                            )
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
            crate::exec::instr::obj_vcall::run_interp_ctor_plan::<false>(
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
            crate::exec::instr::obj_vcall::exec_obj_new_for_bc(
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
