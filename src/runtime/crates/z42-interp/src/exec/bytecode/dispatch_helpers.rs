use super::*;

/// Publish the same signed result to the register and to fused consumers.
///
/// # Safety
/// `dst` must be an in-bounds register in `regs` (as for `write_reg_i64`).
#[inline(always)]
pub(super) unsafe fn write_int_wrapped(regs: *mut AbiValue, dst: u16, wrap_i32: bool, n: i64) -> i64 {
    let value = wrap_int(wrap_i32, n);
    unsafe { fast_mem::write_reg_i64(regs, dst, value) };
    value
}

pub(super) const COLD_RETURN: usize = usize::MAX;

#[inline(always)]
pub(super) const fn pack_sp(rem: u32, init: u32) -> u64 {
    (rem as u64) | ((init as u64) << 32)
}

#[inline(always)]
pub(super) const fn unpack_sp(packed: u64) -> (u32, u32) {
    (packed as u32, (packed >> 32) as u32)
}

#[inline(always)]
pub(super) fn load_safepoint_batch(slot: &AtomicU32) -> (u32, u32) {
    let cur = slot.load(Ordering::Relaxed);
    let batch = cur.clamp(1, MAX_SAFEPOINT_BATCH);
    (batch, batch)
}

#[inline(always)]
pub(super) fn flush_safepoint_batch(slot: &AtomicU32, local_rem: u32, initial_batch: u32) {
    let spent = initial_batch.saturating_sub(local_rem);
    if spent == 0 {
        return;
    }
    let cur = slot.load(Ordering::Relaxed);
    // Never clobber an external `force_safepoint` poke (`cur <= 1`).
    if cur > 1 {
        slot.store(cur.saturating_sub(spent).max(1), Ordering::Relaxed);
    }
}

#[cold]
#[inline(never)]
pub(in crate::exec) unsafe fn flush_packed_safepoint(
    engine: &BaselineEngine,
    thread: ThreadHandle,
    packed_sp: u64,
) {
    let slot = unsafe {
        &*(thread
            .cast::<u8>()
            .offset(engine.services.layout.vm_safepoint_skip_offset as isize)
            .cast::<AtomicU32>())
    };
    let (rem, init) = unpack_sp(packed_sp);
    flush_safepoint_batch(slot, rem, init);
}

pub(super) struct ExecEnv<'a> {
    pub(super) engine: &'a BaselineEngine,
    pub(super) thread: ThreadHandle,
    pub(super) module: ModuleHandle,
    pub(super) plan: &'a PreparedPlan,
    pub(super) ir: &'a IrFunction,
    pub(super) frame: *mut InterpFrame,
    pub(super) safepoint_slot: &'a AtomicU32,
    pub(super) has_opt_engine: bool,
    pub(super) outcome: core::cell::Cell<AbiExecOutcome>,
}

#[cold]
#[inline(never)]
pub(super) unsafe fn refill_or_poll_safepoint(env: &ExecEnv<'_>, initial_batch: u32) -> u64 {
    let cur = env.safepoint_slot.load(Ordering::Relaxed);
    if cur <= initial_batch {
        unsafe { (env.engine.services.frame.check_safepoint_slow)(env.thread) };
        let fresh = env
            .safepoint_slot
            .load(Ordering::Relaxed)
            .clamp(1, MAX_SAFEPOINT_BATCH);
        return pack_sp(fresh, fresh);
    }
    let updated = cur - initial_batch;
    env.safepoint_slot.store(updated, Ordering::Relaxed);
    let next = updated.clamp(1, MAX_SAFEPOINT_BATCH);
    pack_sp(next, next)
}

#[cold]
#[inline(never)]
pub(super) unsafe fn report_non_bool_branch(
    env: &ExecEnv<'_>,
    sp_rem: u32,
    sp_init: u32,
    tag: u8,
) {
    flush_safepoint_batch(env.safepoint_slot, sp_rem, sp_init);
    unsafe { (*env.frame).inherited_sp = 0 };
    unsafe {
        report_error(
            env.engine,
            env.thread,
            &format!("BrCond expects bool, got tag {tag}"),
        );
    }
}

#[inline(always)]
pub(super) unsafe fn eval_vcall_leaf_pic(
    layout: &z42_rs::engine::layout::VmLayout,
    pic: &VCallLeafPic,
    regs: *const AbiValue,
    obj: u16,
) -> Option<(u8, u64)> {
    let first = pic.slots[0].load(Ordering::Relaxed);
    if first == VCALL_LEAF_PIC_EMPTY {
        return None;
    }
    let ov = unsafe { *regs.add(usize::from(obj)) };
    if ov.tag == value_tag::OBJECT {
        let tid = unsafe { fast_mem::object_type_id(layout, ov.payload) }?;
        let matched = pic.lookup_from(first, tid)?;
        let (_, op, lit) = ScalarIntLeaf::decode_pic_word(matched);
        let arg = pic.arg;
        if arg == VCALL_ARG_NONE {
            return (op == PIC_OP_CONST).then_some((value_tag::I64, lit as u64));
        }
        let av = unsafe { *regs.add(usize::from(arg)) };
        if av.tag != value_tag::I64 {
            return None;
        }
        let x = av.payload as i64;
        use z42_rs::engine::scalar::{wrap_int, PIC_ARITH_I32};
        let n = match op & !PIC_ARITH_I32 {
            PIC_OP_ADD => Some(x.wrapping_add(lit)),
            PIC_OP_REVERSE_SUB => Some(lit.wrapping_sub(x)),
            PIC_OP_MUL => Some(x.wrapping_mul(lit)),
            PIC_OP_BIT_AND => Some(x & lit),
            PIC_OP_BIT_OR => Some(x | lit),
            PIC_OP_BIT_XOR => Some(x ^ lit),
            _ => None,
        }?;
        return Some((value_tag::I64, wrap_int(op & PIC_ARITH_I32 != 0, n) as u64));
    }
    if ov.tag == value_tag::I64 {
        let tid = layout.vcall_prim_i64_id;
        if tid == 0 || tid == layout.unresolved_token {
            return None;
        }
        let matched = pic.lookup_from(first, tid)?;
        let (_, op, _) = ScalarIntLeaf::decode_pic_word(matched);
        let arg = pic.arg;
        if arg == VCALL_ARG_NONE && op == PIC_OP_IDENTITY {
            return Some((value_tag::I64, ov.payload));
        }
        if arg != VCALL_ARG_NONE && op == PIC_OP_EQ_I64 {
            let av = unsafe { *regs.add(usize::from(arg)) };
            if av.tag == value_tag::I64 {
                return Some((value_tag::BOOL, u64::from(ov.payload == av.payload)));
            }
        }
    }
    None
}

#[inline(always)]
pub(super) unsafe fn finish_return_void(
    env: &ExecEnv<'_>,
    sp_rem: u32,
    sp_init: u32,
) -> AbiExecOutcome {
    let f = unsafe { &mut *env.frame };
    if f.inherited_sp != 0 && f.ref_writebacks.is_empty() {
        f.inherited_sp = pack_sp(sp_rem, sp_init);
        return AbiExecOutcome::VOID;
    }
    flush_safepoint_batch(env.safepoint_slot, sp_rem, sp_init);
    f.inherited_sp = 0;
    if !f.ref_writebacks.is_empty()
        && !unsafe { run_ref_writebacks_slow(env.engine, env.thread, env.module, f) }
    {
        return AbiExecOutcome::INTERNAL_ERROR;
    }
    AbiExecOutcome::VOID
}

#[inline(always)]
pub(super) unsafe fn finish_return_val(
    env: &ExecEnv<'_>,
    regs: *const AbiValue,
    reg: u16,
    sp_rem: u32,
    sp_init: u32,
) -> AbiExecOutcome {
    let val = unsafe { *regs.add(usize::from(reg)) };
    let f = unsafe { &mut *env.frame };
    if f.inherited_sp != 0 && f.ref_writebacks.is_empty() {
        f.inherited_sp = pack_sp(sp_rem, sp_init);
        return AbiExecOutcome::returned(val);
    }
    flush_safepoint_batch(env.safepoint_slot, sp_rem, sp_init);
    f.inherited_sp = 0;
    if !f.ref_writebacks.is_empty()
        && !unsafe { run_ref_writebacks_slow(env.engine, env.thread, env.module, f) }
    {
        return AbiExecOutcome::INTERNAL_ERROR;
    }
    AbiExecOutcome::returned(val)
}

impl Program {
    #[inline(always)]
    pub(crate) unsafe fn execute(
        &self,
        engine: &BaselineEngine,
        thread: ThreadHandle,
        module: ModuleHandle,
        plan: &PreparedPlan,
        frame: &mut InterpFrame,
        entry_block: usize,
    ) -> AbiExecOutcome {
        let Some(&entry_pc) = self.starts.get(entry_block) else {
            unsafe {
                report_error(
                    engine,
                    thread,
                    &format!("block index {entry_block} out of range"),
                );
            }
            return AbiExecOutcome::INTERNAL_ERROR;
        };
        if self.self_rec_ok && self.has_self_call.load(Ordering::Relaxed) && entry_block == 0 {
            #[cfg(not(target_arch = "wasm32"))]
            let pure_interp = !unsafe { engine.services.has_optimizing_engine(thread) };
            #[cfg(target_arch = "wasm32")]
            let pure_interp = true;
            if pure_interp {
                if let Some(outcome) =
                    unsafe { self.try_execute_self_rec(engine, thread, module, plan, frame) }
                {
                    return outcome;
                }
            }
        }
        unsafe { self.execute_at(engine, thread, module, plan, frame, entry_pc) }
    }

    /// Resolve `(entry_block, entry_instr)` to a flat bytecode PC, returning `None` if the
    /// target instruction was fused or skipped so the caller can fall back to IR execution.
    pub(crate) fn pc_for(
        &self,
        entry_block: usize,
        entry_instr: usize,
        ir: &z42_rs::engine::ir::IrFunction,
    ) -> Option<u32> {
        let start_pc = *self.starts.get(entry_block)? as usize;
        let end_pc = self
            .starts
            .get(entry_block + 1)
            .map_or(self.code.len(), |&p| p as usize);
        if start_pc == end_pc {
            return None;
        }
        if entry_instr == 0 {
            return Some(start_pc as u32);
        }
        let b_u16 = u16::try_from(entry_block).ok()?;
        let i_u16 = u16::try_from(entry_instr).ok()?;
        for pc in start_pc..end_pc {
            if self.locs[pc] == (b_u16, i_u16) {
                return Some(pc as u32);
            }
        }
        // Check omitted fallthrough `Br { target: entry_block + 1 }` at block terminator.
        let blocks = unsafe { ir.blocks() };
        let blk = blocks.get(entry_block)?;
        if entry_instr == blk.insns_len as usize
            && matches!(blk.terminator, z42_rs::engine::ir::IrTerm::Br { target } if target as usize == entry_block + 1)
            && self.locs.get(end_pc) == Some(&(b_u16.checked_add(1)?, 0))
        {
            return Some(end_pc as u32);
        }
        None
    }
}
