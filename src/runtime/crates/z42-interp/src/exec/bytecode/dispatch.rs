use super::*;

use super::dispatch_helpers::{
    eval_vcall_leaf_pic, flush_safepoint_batch, refill_or_poll_safepoint, report_non_bool_branch,
    write_int_wrapped, COLD_RETURN, ExecEnv,
};

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
core::arch::global_asm!(".section .text.z42_execute,\"ax\",@progbits\n.p2align 6\n");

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

    #[inline(never)]
    #[cfg_attr(
        all(target_os = "linux", target_arch = "x86_64"),
        link_section = ".text.z42_execute"
    )]
    pub(crate) unsafe fn execute_at(
        &self,
        engine: &BaselineEngine,
        thread: ThreadHandle,
        module: ModuleHandle,
        plan: &PreparedPlan,
        frame: &mut InterpFrame,
        entry_pc: u32,
    ) -> AbiExecOutcome {
        use fast_mem::{
            both_i64, both_tag, copy_reg_raw, reg_payload, reg_tag, write_reg_bool,
            write_reg_f64_bits, write_reg_i64, write_reg_raw,
        };

        if self.min_regs > 0 && frame.native.regs.len < usize::from(self.min_regs) {
            frame.ensure_reg(u32::from(self.min_regs) - 1);
        }

        let ir = unsafe { plan.ir() };
        let layout = &engine.services.layout;
        let safepoint_slot = unsafe {
            &*(thread
                .cast::<u8>()
                .offset(layout.vm_safepoint_skip_offset as isize)
                .cast::<AtomicU32>())
        };
        let (mut sp_rem, mut sp_init) = if frame.inherited_sp != 0 {
            unpack_sp(frame.inherited_sp)
        } else {
            load_safepoint_batch(safepoint_slot)
        };
        #[cfg(not(target_arch = "wasm32"))]
        let mut osr_threshold: u32 = frame.osr_threshold;
        #[cfg(target_arch = "wasm32")]
        let has_opt_engine = false;
        #[cfg(not(target_arch = "wasm32"))]
        let has_opt_engine = unsafe { engine.services.has_optimizing_engine(thread) };

        let env = ExecEnv {
            engine,
            thread,
            module,
            plan,
            ir,
            frame: core::ptr::from_mut(frame),
            safepoint_slot,
            has_opt_engine,
            outcome: core::cell::Cell::new(AbiExecOutcome::VOID),
        };
        let mut regs: *mut AbiValue = unsafe { (*env.frame).native.regs.ptr };

        let code_base = self.code.as_ptr();
        let code_len = self.code.len();
        let mut pc = unsafe { code_base.add(entry_pc as usize) };
        #[cfg(feature = "opcode-profile")]
        let mut previous = None;

        macro_rules! on_backedge {
            ($target_pc:expr) => {{
                sp_rem -= 1;
                if sp_rem == 0 {
                    (sp_rem, sp_init) =
                        unpack_sp(unsafe { refill_or_poll_safepoint(&env, sp_init) });
                    regs = unsafe { (*env.frame).native.regs.ptr };
                }
                #[cfg(not(target_arch = "wasm32"))]
                if osr_threshold != 0 {
                    if unsafe { self.poll_osr_backedge(&env, sp_rem, sp_init, $target_pc) } {
                        return env.outcome.get();
                    }
                    regs = unsafe { (*env.frame).native.regs.ptr };
                    osr_threshold = unsafe { (*env.frame).osr_threshold };
                }
                pc = unsafe { code_base.add($target_pc as usize) };
                continue;
            }};
        }

        macro_rules! try_batch {
            ($min_ops:expr, $guard:expr, $call:expr) => {{
                #[cfg(target_arch = "wasm32")]
                let budget = sp_rem;
                #[cfg(not(target_arch = "wasm32"))]
                let budget = if osr_threshold == 0 { sp_rem } else { 0 };
                if budget > 1 && unsafe { pc.offset_from_unsigned(code_base) } + $min_ops <= code_len && $guard {
                    if let Some(b) = unsafe { $call(budget) } {
                        sp_rem -= b.iters - 1;
                        if b.exited { pc = unsafe { code_base.add(b.next_pc) }; continue; }
                        on_backedge!(b.next_pc as u32);
                    }
                }
            }};
        }

        macro_rules! cold_step {
            ($call:expr) => {{
                flush_safepoint_batch(env.safepoint_slot, sp_rem, sp_init);
                let next_idx = unsafe { $call };
                if next_idx == COLD_RETURN {
                    unsafe { (*env.frame).inherited_sp = 0 };
                    return env.outcome.get();
                }
                (sp_rem, sp_init) = load_safepoint_batch(env.safepoint_slot);
                regs = unsafe { (*env.frame).native.regs.ptr };
                #[cfg(not(target_arch = "wasm32"))]
                { osr_threshold = unsafe { (*env.frame).osr_threshold }; }
                pc = unsafe { code_base.add(next_idx) };
                continue;
            }};
        }

        loop {
            #[cfg(feature = "opcode-profile")]
            super::profile::record(&mut previous, unsafe { &*pc });
            match unsafe { *pc } {
                BcOp::RetVoid => {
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
                    return AbiExecOutcome::VOID;
                }
                BcOp::RetVal { reg } => {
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
                    return AbiExecOutcome::returned(val);
                }
                BcOp::Jump { target_pc } => {
                    pc = unsafe { code_base.add(target_pc as usize) };
                    continue;
                }
                BcOp::Backedge { target_pc } => {
                    on_backedge!(target_pc);
                }
                BcOp::Branch {
                    flags,
                    cond,
                    yes_pc,
                    no_pc,
                } => {
                    let ctag = unsafe { reg_tag(regs, cond) };
                    if ctag != value_tag::BOOL {
                        unsafe { report_non_bool_branch(&env, sp_rem, sp_init, ctag) };
                        return AbiExecOutcome::INTERNAL_ERROR;
                    }
                    let taken = (unsafe { reg_payload(regs, cond) } as u8) != 0;
                    let (target_pc, is_back) = if taken {
                        (yes_pc, (flags & BRANCH_YES_BACKEDGE) != 0)
                    } else {
                        (no_pc, (flags & BRANCH_NO_BACKEDGE) != 0)
                    };
                    if is_back {
                        on_backedge!(target_pc);
                    }
                    pc = unsafe { code_base.add(target_pc as usize) };
                    continue;
                }
                BcOp::CmpJumpI64 {
                    op_flags,
                    a,
                    b,
                    yes_pc,
                    no_pc,
                } => {
                    if unsafe { both_i64(regs, a, b) } {
                        let c = eval_cmp_i64(
                            decode_cmp_op(op_flags),
                            unsafe { reg_payload(regs, a) } as i64,
                            unsafe { reg_payload(regs, b) } as i64,
                            (op_flags & CMP_UNSIGNED) != 0,
                        );
                        let (target_pc, is_back) = if c {
                            (yes_pc, (op_flags & CMP_YES_BACKEDGE) != 0)
                        } else {
                            (no_pc, (op_flags & CMP_NO_BACKEDGE) != 0)
                        };
                        if is_back {
                            on_backedge!(target_pc);
                        }
                        pc = unsafe { code_base.add(target_pc as usize) };
                        continue;
                    }
                    let pc_idx = unsafe { pc.offset_from_unsigned(code_base) };
                    cold_step!(self.exec_cmp_regs_branch_cold(
                        &env, pc_idx, op_flags, u32::MAX, a, b, yes_pc, no_pc,
                    ));
                }
                BcOp::CmpImmJumpI64 {
                    op_flags,
                    src,
                    imm,
                    yes_pc,
                    no_pc,
                } => {
                    if unsafe { reg_tag(regs, src) } == value_tag::I64 {
                        let c = eval_cmp_i64(
                            decode_cmp_op(op_flags),
                            unsafe { reg_payload(regs, src) } as i64,
                            i64::from(imm),
                            (op_flags & CMP_UNSIGNED) != 0,
                        );
                        let (target_pc, is_back) = if c {
                            (yes_pc, (op_flags & CMP_YES_BACKEDGE) != 0)
                        } else {
                            (no_pc, (op_flags & CMP_NO_BACKEDGE) != 0)
                        };
                        if is_back {
                            on_backedge!(target_pc);
                        }
                        pc = unsafe { code_base.add(target_pc as usize) };
                        continue;
                    }
                    let pc_idx = unsafe { pc.offset_from_unsigned(code_base) };
                    cold_step!(self.exec_cmp_imm_branch_cold(
                        &env, pc_idx, op_flags, src, imm, yes_pc, no_pc,
                    ));
                }
                BcOp::CmpJumpAny {
                    op_flags,
                    a,
                    b,
                    yes_pc,
                    no_pc,
                } => {
                    let va = AbiValue {
                        tag: unsafe { reg_tag(regs, a) },
                        _pad: [0; 7],
                        payload: unsafe { reg_payload(regs, a) },
                    };
                    let vb = AbiValue {
                        tag: unsafe { reg_tag(regs, b) },
                        _pad: [0; 7],
                        payload: unsafe { reg_payload(regs, b) },
                    };
                    if let Ok(c) = eval_cmp_primitive(
                        decode_cmp_op(op_flags),
                        va,
                        vb,
                        (op_flags & CMP_UNSIGNED) != 0,
                    ) {
                        let (target_pc, is_back) = if c {
                            (yes_pc, (op_flags & CMP_YES_BACKEDGE) != 0)
                        } else {
                            (no_pc, (op_flags & CMP_NO_BACKEDGE) != 0)
                        };
                        if is_back {
                            on_backedge!(target_pc);
                        }
                        pc = unsafe { code_base.add(target_pc as usize) };
                        continue;
                    }
                    let pc_idx = unsafe { pc.offset_from_unsigned(code_base) };
                    cold_step!(self.exec_cmp_regs_branch_cold(
                        &env, pc_idx, op_flags, u32::MAX, a, b, yes_pc, no_pc,
                    ));
                }
                BcOp::CmpSetJumpI64 {
                    op_flags,
                    dst,
                    a,
                    b,
                    yes_pc,
                    no_pc,
                } => {
                    if unsafe { both_i64(regs, a, b) } {
                        let c = eval_cmp_i64(
                            decode_cmp_op(op_flags),
                            unsafe { reg_payload(regs, a) } as i64,
                            unsafe { reg_payload(regs, b) } as i64,
                            (op_flags & CMP_UNSIGNED) != 0,
                        );
                        unsafe { write_reg_bool(regs, dst, c) };
                        let (target_pc, is_back) = if c {
                            (u32::from(yes_pc), (op_flags & CMP_YES_BACKEDGE) != 0)
                        } else {
                            (u32::from(no_pc), (op_flags & CMP_NO_BACKEDGE) != 0)
                        };
                        if is_back {
                            on_backedge!(target_pc);
                        }
                        pc = unsafe { code_base.add(target_pc as usize) };
                        continue;
                    }
                    let pc_idx = unsafe { pc.offset_from_unsigned(code_base) };
                    cold_step!(self.exec_cmp_regs_branch_cold(
                        &env,
                        pc_idx,
                        op_flags,
                        u32::from(dst),
                        a,
                        b,
                        u32::from(yes_pc),
                        u32::from(no_pc),
                    ));
                }
                BcOp::AddImmCmpJumpI64 {
                    op_flags,
                    idx,
                    step,
                    bound,
                    yes_pc,
                    no_pc,
                } => {
                    if unsafe { both_i64(regs, idx, bound) } {
                        let next = (unsafe { reg_payload(regs, idx) } as i64)
                            .wrapping_add(i64::from(step));
                        let next = unsafe {
                            write_int_wrapped(regs, idx, (op_flags & CMP_WRAP_I32) != 0, next)
                        };
                        let c = eval_cmp_i64(
                            decode_cmp_op(op_flags),
                            next,
                            unsafe { reg_payload(regs, bound) } as i64,
                            (op_flags & CMP_UNSIGNED) != 0,
                        );
                        let (target_pc, is_back) = if c {
                            (u32::from(yes_pc), (op_flags & CMP_YES_BACKEDGE) != 0)
                        } else {
                            (u32::from(no_pc), (op_flags & CMP_NO_BACKEDGE) != 0)
                        };
                        if is_back {
                            on_backedge!(target_pc);
                        }
                        pc = unsafe { code_base.add(target_pc as usize) };
                        continue;
                    }
                    let pc_idx = unsafe { pc.offset_from_unsigned(code_base) };
                    cold_step!(self.exec_add_imm_cmp_branch_cold(
                        &env, pc_idx, op_flags, idx, step, bound, yes_pc, no_pc,
                    ));
                }

                BcOp::ConstI64 { dst, val } => {
                    unsafe { write_reg_i64(regs, dst, val) };
                    pc = unsafe { pc.add(1) };
                    continue;
                }
                BcOp::ConstF64 { dst, bits } => {
                    unsafe { write_reg_f64_bits(regs, dst, bits) };
                    pc = unsafe { pc.add(1) };
                    continue;
                }
                BcOp::ConstTag { tag, dst, payload } => {
                    unsafe { write_reg_raw(regs, dst, tag, payload) };
                    pc = unsafe { pc.add(1) };
                    continue;
                }
                BcOp::Copy { dst, src } => {
                    unsafe { copy_reg_raw(regs, dst, src) };
                    pc = unsafe { pc.add(1) };
                    continue;
                }

                BcOp::AddI64 {
                    wrap_i32,
                    dst,
                    a,
                    b,
                } => {
                    if unsafe { both_i64(regs, a, b) } {
                        let res = (unsafe { reg_payload(regs, a) } as i64)
                            .wrapping_add(unsafe { reg_payload(regs, b) } as i64);
                        unsafe { write_int_wrapped(regs, dst, wrap_i32, res) };
                        pc = unsafe { pc.add(1) };
                        continue;
                    }
                    let pc_idx = unsafe { pc.offset_from_unsigned(code_base) };
                    cold_step!(self.exec_ir_cold(&env, pc_idx));
                }
                BcOp::SubI64 {
                    wrap_i32,
                    dst,
                    a,
                    b,
                } => {
                    if unsafe { both_i64(regs, a, b) } {
                        let res = (unsafe { reg_payload(regs, a) } as i64)
                            .wrapping_sub(unsafe { reg_payload(regs, b) } as i64);
                        unsafe { write_int_wrapped(regs, dst, wrap_i32, res) };
                        pc = unsafe { pc.add(1) };
                        continue;
                    }
                    let pc_idx = unsafe { pc.offset_from_unsigned(code_base) };
                    cold_step!(self.exec_ir_cold(&env, pc_idx));
                }
                BcOp::MulI64 {
                    wrap_i32,
                    dst,
                    a,
                    b,
                } => {
                    if unsafe { both_i64(regs, a, b) } {
                        let res = (unsafe { reg_payload(regs, a) } as i64)
                            .wrapping_mul(unsafe { reg_payload(regs, b) } as i64);
                        unsafe { write_int_wrapped(regs, dst, wrap_i32, res) };
                        pc = unsafe { pc.add(1) };
                        continue;
                    }
                    let pc_idx = unsafe { pc.offset_from_unsigned(code_base) };
                    cold_step!(self.exec_ir_cold(&env, pc_idx));
                }
                BcOp::AddImm {
                    add_flags,
                    dst,
                    src,
                    imm,
                } => {
                    if unsafe { reg_tag(regs, src) } == value_tag::I64 {
                        let res =
                            (unsafe { reg_payload(regs, src) } as i64).wrapping_add(i64::from(imm));
                        unsafe {
                            write_int_wrapped(regs, dst, (add_flags & ADD_FLAG_WRAP_I32) != 0, res)
                        };
                        pc = unsafe { pc.add(1) };
                        continue;
                    }
                    let pc_idx = unsafe { pc.offset_from_unsigned(code_base) };
                    cold_step!(self.exec_add_imm_cold(
                        &env,
                        pc_idx,
                        dst,
                        src,
                        i64::from(imm),
                        add_flags,
                        usize::MAX,
                    ));
                }
                BcOp::SubImm {
                    sub_flags,
                    dst,
                    src,
                    imm,
                } => {
                    if unsafe { reg_tag(regs, src) } == value_tag::I64 {
                        let res =
                            (unsafe { reg_payload(regs, src) } as i64).wrapping_sub(i64::from(imm));
                        unsafe {
                            write_int_wrapped(regs, dst, (sub_flags & SUB_FLAG_WRAP_I32) != 0, res)
                        };
                        pc = unsafe { pc.add(1) };
                        continue;
                    }
                    let pc_idx = unsafe { pc.offset_from_unsigned(code_base) };
                    cold_step!(self.exec_sub_imm_cold(
                        &env,
                        pc_idx,
                        dst,
                        src,
                        i64::from(imm),
                        (sub_flags & SUB_FLAG_ANY_U64) != 0,
                        usize::MAX,
                    ));
                }
                BcOp::AddImmBackedge {
                    add_flags,
                    dst,
                    src,
                    imm,
                    target_pc,
                } => {
                    if unsafe { reg_tag(regs, src) } == value_tag::I64 {
                        let res =
                            (unsafe { reg_payload(regs, src) } as i64).wrapping_add(i64::from(imm));
                        unsafe {
                            write_int_wrapped(regs, dst, (add_flags & ADD_FLAG_WRAP_I32) != 0, res)
                        };
                        on_backedge!(target_pc);
                    }
                    let pc_idx = unsafe { pc.offset_from_unsigned(code_base) };
                    cold_step!(self.exec_add_imm_cold(
                        &env,
                        pc_idx,
                        dst,
                        src,
                        i64::from(imm),
                        add_flags,
                        target_pc as usize,
                    ));
                }
                BcOp::SubImmBackedge {
                    sub_flags,
                    dst,
                    src,
                    imm,
                    target_pc,
                } => {
                    if unsafe { reg_tag(regs, src) } == value_tag::I64 {
                        let res =
                            (unsafe { reg_payload(regs, src) } as i64).wrapping_sub(i64::from(imm));
                        unsafe {
                            write_int_wrapped(regs, dst, (sub_flags & SUB_FLAG_WRAP_I32) != 0, res)
                        };
                        on_backedge!(target_pc);
                    }
                    let pc_idx = unsafe { pc.offset_from_unsigned(code_base) };
                    cold_step!(self.exec_sub_imm_cold(
                        &env,
                        pc_idx,
                        dst,
                        src,
                        i64::from(imm),
                        (sub_flags & SUB_FLAG_ANY_U64) != 0,
                        target_pc as usize,
                    ));
                }
                BcOp::AddBackedge {
                    wrap_i32,
                    dst,
                    a,
                    b,
                    target_pc,
                } => {
                    if unsafe { both_i64(regs, a, b) } {
                        let res = (unsafe { reg_payload(regs, a) } as i64)
                            .wrapping_add(unsafe { reg_payload(regs, b) } as i64);
                        unsafe { write_int_wrapped(regs, dst, wrap_i32, res) };
                        on_backedge!(target_pc);
                    }
                    let pc_idx = unsafe { pc.offset_from_unsigned(code_base) };
                    cold_step!(self.exec_ir_then_jump_cold(&env, pc_idx, target_pc as usize));
                }
                BcOp::DivPow2I64 {
                    shift,
                    wrap_i32,
                    dst,
                    src,
                } => {
                    if unsafe { reg_tag(regs, src) } == value_tag::I64 {
                        let x = unsafe { reg_payload(regs, src) } as i64;
                        let bias = (((x >> 63) as u64) >> (64 - shift)) as i64;
                        let q = x.wrapping_add(bias) >> shift;
                        unsafe { write_int_wrapped(regs, dst, wrap_i32, q) };
                        pc = unsafe { pc.add(1) };
                        continue;
                    }
                    let pc_idx = unsafe { pc.offset_from_unsigned(code_base) };
                    cold_step!(self.exec_div_pow2_cold(&env, pc_idx, dst, src, shift));
                }
                BcOp::BitAndImm {
                    wrap_i32,
                    dst,
                    src,
                    imm,
                } => {
                    if unsafe { reg_tag(regs, src) } == value_tag::I64 {
                        let res = (unsafe { reg_payload(regs, src) } as i64) & i64::from(imm);
                        unsafe { write_int_wrapped(regs, dst, wrap_i32, res) };
                        pc = unsafe { pc.add(1) };
                        continue;
                    }
                    let pc_idx = unsafe { pc.offset_from_unsigned(code_base) };
                    cold_step!(self.exec_bitand_imm_cold(&env, pc_idx));
                }
                BcOp::BinI64 {
                    kind,
                    wrap_i32,
                    dst,
                    a,
                    b,
                } => {
                    try_batch!(4, kind == BinKind::Rem && matches!(unsafe { *pc.add(3) }, BcOp::CmpImmJumpI64 { yes_pc, .. } if yes_pc as usize == unsafe { pc.offset_from_unsigned(code_base) }), |budget| super::counted_loop_wave3::try_batch_gcd_rem_loop(regs, code_base, code_len, pc, wrap_i32, dst, a, b, budget));
                    if unsafe { both_i64(regs, a, b) } {
                        let x = unsafe { reg_payload(regs, a) } as i64;
                        let y = unsafe { reg_payload(regs, b) } as i64;
                        if let Some((cmp_op, unsigned)) = kind.as_cmp() {
                            let c = eval_cmp_i64(cmp_op, x, y, unsigned);
                            unsafe { write_reg_bool(regs, dst, c) };
                            pc = unsafe { pc.add(1) };
                            continue;
                        }
                        let z = match kind {
                            BinKind::BitAnd => x & y,
                            BinKind::BitOr => x | y,
                            BinKind::BitXor => x ^ y,
                            BinKind::Shl => shift_left(x, y),
                            BinKind::Shr => shift_right(x, y, false),
                            BinKind::ShrU => shift_right(x, y, true),
                            _ if y == 0 => {
                                let pc_idx = unsafe { pc.offset_from_unsigned(code_base) };
                                cold_step!(self.exec_ir_cold(&env, pc_idx));
                            }
                            BinKind::Div => int_div(x, y),
                            BinKind::DivU => uint_div(x, y),
                            BinKind::Rem => int_rem(x, y),
                            BinKind::RemU => uint_rem(x, y),
                            _ => unreachable!(),
                        };
                        unsafe { write_int_wrapped(regs, dst, wrap_i32, z) };
                        pc = unsafe { pc.add(1) };
                        continue;
                    }
                    let pc_idx = unsafe { pc.offset_from_unsigned(code_base) };
                    cold_step!(self.exec_ir_cold(&env, pc_idx));
                }
                BcOp::CmpAny {
                    op_flags,
                    dst,
                    a,
                    b,
                } => {
                    let va = AbiValue {
                        tag: unsafe { reg_tag(regs, a) },
                        _pad: [0; 7],
                        payload: unsafe { reg_payload(regs, a) },
                    };
                    let vb = AbiValue {
                        tag: unsafe { reg_tag(regs, b) },
                        _pad: [0; 7],
                        payload: unsafe { reg_payload(regs, b) },
                    };
                    if let Ok(c) = eval_cmp_primitive(
                        decode_cmp_op(op_flags),
                        va,
                        vb,
                        (op_flags & CMP_UNSIGNED) != 0,
                    ) {
                        unsafe { write_reg_bool(regs, dst, c) };
                        pc = unsafe { pc.add(1) };
                        continue;
                    }
                    let pc_idx = unsafe { pc.offset_from_unsigned(code_base) };
                    cold_step!(self.exec_ir_cold(&env, pc_idx));
                }
                BcOp::BinF64 { kind, dst, a, b } => {
                    if unsafe { both_tag(regs, a, b, value_tag::F64) } {
                        let x = f64::from_bits(unsafe { reg_payload(regs, a) });
                        let y = f64::from_bits(unsafe { reg_payload(regs, b) });
                        let z = match kind {
                            FloatBinKind::Add => x + y,
                            FloatBinKind::Sub => x - y,
                            FloatBinKind::Mul => x * y,
                            FloatBinKind::Div => x / y,
                            FloatBinKind::Rem => x % y,
                        };
                        unsafe { write_reg_f64_bits(regs, dst, z.to_bits()) };
                        pc = unsafe { pc.add(1) };
                        continue;
                    }
                    let pc_idx = unsafe { pc.offset_from_unsigned(code_base) };
                    cold_step!(self.exec_ir_cold(&env, pc_idx));
                }
                BcOp::SelectOpI64 {
                    op_flags,
                    dst,
                    a,
                    b,
                    cmp_imm,
                    val_imm,
                } => {
                    const _: () = assert!(value_tag::I64 == 0);
                    let mode = op_flags & SELECT_MODE_MASK;
                    let is_reg = mode == SELECT_MODE_REG;
                    let val_reg = core::hint::select_unpredictable(is_reg, val_imm as u16, b);
                    if (unsafe {
                        reg_tag(regs, a)
                            | reg_tag(regs, b)
                            | reg_tag(regs, dst)
                            | reg_tag(regs, val_reg)
                    }) == 0
                    {
                        let lhs = unsafe { reg_payload(regs, a) } as i64;
                        let b_val = unsafe { reg_payload(regs, b) } as i64;
                        let rhs =
                            core::hint::select_unpredictable(is_reg, b_val, i64::from(cmp_imm));
                        let c = eval_cmp_i64_branchless(
                            op_flags,
                            lhs,
                            rhs,
                            (op_flags & CMP_UNSIGNED) != 0,
                        );
                        let old = unsafe { reg_payload(regs, dst) } as i64;
                        let val_reg_val = unsafe { reg_payload(regs, val_reg) } as i64;
                        let taken_non_imm = core::hint::select_unpredictable(
                            is_reg,
                            val_reg_val,
                            wrap_int((op_flags & CMP_WRAP_I32) != 0, old.wrapping_add(b_val)),
                        );
                        let taken = core::hint::select_unpredictable(
                            mode == SELECT_MODE_IMM,
                            i64::from(val_imm),
                            taken_non_imm,
                        );
                        let res = core::hint::select_unpredictable(c, taken, old);
                        // Fast path already proved `reg_tag(regs, dst) == value_tag::I64`.
                        unsafe { (*regs.add(usize::from(dst))).payload = res as u64 };
                        pc = unsafe { pc.add(1) };
                        continue;
                    }
                    let pc_idx = unsafe { pc.offset_from_unsigned(code_base) };
                    cold_step!(self
                        .exec_select_op_cold(&env, pc_idx, op_flags, dst, a, b, cmp_imm, val_imm,));
                }
                BcOp::Unary {
                    kind,
                    wrap_i32,
                    dst,
                    src,
                } => {
                    let stag = unsafe { reg_tag(regs, src) };
                    let spayload = unsafe { reg_payload(regs, src) };
                    match kind {
                        UnaryKind::Neg if stag == value_tag::I64 => {
                            unsafe {
                                write_int_wrapped(
                                    regs,
                                    dst,
                                    wrap_i32,
                                    (spayload as i64).wrapping_neg(),
                                )
                            };
                            pc = unsafe { pc.add(1) };
                            continue;
                        }
                        UnaryKind::Neg if stag == value_tag::F64 => {
                            let neg_bits = (-f64::from_bits(spayload)).to_bits();
                            unsafe { write_reg_f64_bits(regs, dst, neg_bits) };
                            pc = unsafe { pc.add(1) };
                            continue;
                        }
                        UnaryKind::Not if stag == value_tag::BOOL => {
                            unsafe { write_reg_bool(regs, dst, (spayload as u8) == 0) };
                            pc = unsafe { pc.add(1) };
                            continue;
                        }
                        UnaryKind::BitNot if stag == value_tag::I64 => {
                            unsafe { write_int_wrapped(regs, dst, wrap_i32, !(spayload as i64)) };
                            pc = unsafe { pc.add(1) };
                            continue;
                        }
                        _ => {
                            let pc_idx = unsafe { pc.offset_from_unsigned(code_base) };
                            cold_step!(self.exec_ir_cold(&env, pc_idx));
                        }
                    }
                }

                BcOp::ConvertPrim { to_tag, dst, src } => {
                    let stag = unsafe { reg_tag(regs, src) };
                    let spayload = unsafe { reg_payload(regs, src) };
                    if stag == value_tag::I64 {
                        let x = spayload as i64;
                        let out = match to_tag {
                            type_tag::I32 => i64::from(x as i32),
                            type_tag::I64 | type_tag::U64 => x,
                            type_tag::I8 => i64::from(x as i8),
                            type_tag::I16 => i64::from(x as i16),
                            type_tag::U8 => i64::from(x as u8),
                            type_tag::U16 => i64::from(x as u16),
                            type_tag::U32 => i64::from(x as u32),
                            _ => {
                                let pc_idx = unsafe { pc.offset_from_unsigned(code_base) };
                                cold_step!(self.exec_ir_cold(&env, pc_idx));
                            }
                        };
                        unsafe { write_reg_i64(regs, dst, out) };
                        pc = unsafe { pc.add(1) };
                        continue;
                    }
                    if stag == value_tag::F64
                        && (to_tag == type_tag::F64 || to_tag == type_tag::F32)
                    {
                        unsafe { write_reg_f64_bits(regs, dst, spayload) };
                        pc = unsafe { pc.add(1) };
                        continue;
                    }
                    let pc_idx = unsafe { pc.offset_from_unsigned(code_base) };
                    cold_step!(self.exec_ir_cold(&env, pc_idx));
                }

                BcOp::ArrayGetI32 { dst, arr, idx } => {
                    try_batch!(3, {
                            let hpc = unsafe { pc.offset_from_unsigned(code_base) };
                            match unsafe { *pc.add(1) } {
                                BcOp::SelectOpI64 { .. } | BcOp::MulI64 { .. } | BcOp::BitAndImm { .. } => true,
                                BcOp::ArrayGetI32 { .. } => hpc + 4 <= code_len && matches!(unsafe { *pc.add(3) }, BcOp::AddImmCmpJumpI64 { yes_pc, .. } if usize::from(yes_pc) == hpc),
                                BcOp::AddI64 { .. } => hpc + 5 <= code_len && matches!(unsafe { *pc.add(4) }, BcOp::AddImmCmpJumpI64 { yes_pc, .. } if usize::from(yes_pc) == hpc),
                                BcOp::AddImm { .. } => hpc >= 3 && hpc + 5 <= code_len && matches!(unsafe { *pc.add(4) }, BcOp::CmpJumpI64 { yes_pc, .. } if yes_pc as usize + 3 == hpc),
                                BcOp::CmpJumpI64 { .. } => hpc >= 1 && hpc + 5 <= code_len && matches!(unsafe { *pc.add(4) }, BcOp::CmpImmJumpI64 { yes_pc, .. } if yes_pc as usize + 1 == hpc),
                                _ => false,
                            }
                        },
                        |budget| counted_loop::try_batch_array_i32_body_loop(layout, regs, code_base, code_len, pc, dst, arr, idx, budget));
                    if unsafe { fast_mem::try_array_get_i32_reg(layout, regs, dst, arr, idx) } {
                        pc = unsafe { pc.add(1) };
                        continue;
                    }
                    let pc_idx = unsafe { pc.offset_from_unsigned(code_base) };
                    cold_step!(self.exec_ir_cold(&env, pc_idx));
                }
                BcOp::FieldGetAdd {
                    wrap_i32,
                    dst,
                    acc,
                    obj,
                    ic_ptr,
                } => {
                    if unsafe { reg_tag(regs, acc) } == value_tag::I64 {
                        let receiver = unsafe { *regs.add(usize::from(obj)) };
                        if let Some(v) =
                            unsafe { fast_mem::try_inline_field_get(layout, receiver, ic_ptr) }
                        {
                            if v.tag == value_tag::I64 {
                                let sum = (unsafe { reg_payload(regs, acc) } as i64)
                                    .wrapping_add(v.payload as i64);
                                unsafe { write_int_wrapped(regs, dst, wrap_i32, sum) };
                                pc = unsafe { pc.add(1) };
                                continue;
                            }
                        }
                    }
                    let pc_idx = unsafe { pc.offset_from_unsigned(code_base) };
                    cold_step!(self.exec_load_pair_cold(&env, pc_idx));
                }
                BcOp::ArrayGetI64Add {
                    wrap_i32,
                    dst,
                    acc,
                    arr,
                    idx,
                } => {
                    try_batch!(2, dst == acc && matches!(unsafe { *pc.add(1) }, BcOp::AddImmCmpJumpI64 { .. }),
                        |budget| counted_loop::try_batch_array_i64_add_loop(layout, regs, code_base, code_len, pc, wrap_i32, acc, arr, idx, budget));
                    if unsafe { reg_tag(regs, acc) } == value_tag::I64 {
                        let elem = unsafe {
                            fast_mem::try_inline_array_get(
                                layout,
                                *regs.add(usize::from(arr)),
                                *regs.add(usize::from(idx)),
                            )
                        };
                        if let Some(v) = elem.filter(|v| v.tag == value_tag::I64) {
                            let sum = (unsafe { reg_payload(regs, acc) } as i64)
                                .wrapping_add(v.payload as i64);
                            unsafe { write_int_wrapped(regs, dst, wrap_i32, sum) };
                            pc = unsafe { pc.add(1) };
                            continue;
                        }
                    }
                    let pc_idx = unsafe { pc.offset_from_unsigned(code_base) };
                    cold_step!(self.exec_load_pair_cold(&env, pc_idx));
                }
                BcOp::ArrayGetI32AddI64 {
                    wrap_i32,
                    dst,
                    acc,
                    arr,
                    idx,
                } => {
                    try_batch!(2, dst == acc && {
                            let hpc = unsafe { pc.offset_from_unsigned(code_base) };
                            match unsafe { *pc.add(1) } {
                                BcOp::AddImmCmpJumpI64 { yes_pc, .. } => usize::from(yes_pc) == hpc,
                                BcOp::ArraySetI32 { .. } => hpc + 3 <= code_len && matches!(unsafe { *pc.add(2) }, BcOp::AddImmCmpJumpI64 { yes_pc, .. } if usize::from(yes_pc) == hpc || usize::from(yes_pc) + 4 == hpc),
                                _ => false,
                            }
                        },
                        |budget| counted_loop::try_batch_array_i32_add_loop(layout, regs, code_base, code_len, pc, wrap_i32, acc, arr, idx, budget));
                    if unsafe { reg_tag(regs, acc) } == value_tag::I64 {
                        if let Some(elem) =
                            unsafe { fast_mem::try_load_array_i32_reg(layout, regs, arr, idx) }
                        {
                            let sum = (unsafe { reg_payload(regs, acc) } as i64).wrapping_add(elem);
                            unsafe { write_int_wrapped(regs, dst, wrap_i32, sum) };
                            pc = unsafe { pc.add(1) };
                            continue;
                        }
                    }
                    let pc_idx = unsafe { pc.offset_from_unsigned(code_base) };
                    cold_step!(self.exec_load_pair_cold(&env, pc_idx));
                }
                BcOp::ArrayGetI32CmpJump {
                    op_flags,
                    arr,
                    idx,
                    other,
                    yes_pc,
                    no_pc,
                } => {
                    try_batch!(2, matches!(unsafe { *pc.add(1) }, BcOp::AddImmCmpJumpI64 { .. }),
                        |budget| counted_loop_ext::try_batch_array_i32_cmp_loop(layout, regs, code_base, code_len, pc, op_flags, arr, idx, other, yes_pc, no_pc, budget));
                    if unsafe { reg_tag(regs, other) } == value_tag::I64 {
                        if let Some(elem) =
                            unsafe { fast_mem::try_load_array_i32_reg(layout, regs, arr, idx) }
                        {
                            let c = eval_cmp_i64(
                                decode_cmp_op(op_flags),
                                elem,
                                unsafe { reg_payload(regs, other) } as i64,
                                false,
                            );
                            let (target_pc, is_back) = if c {
                                (u32::from(yes_pc), (op_flags & CMP_YES_BACKEDGE) != 0)
                            } else {
                                (u32::from(no_pc), (op_flags & CMP_NO_BACKEDGE) != 0)
                            };
                            if is_back {
                                on_backedge!(target_pc);
                            }
                            pc = unsafe { code_base.add(target_pc as usize) };
                            continue;
                        }
                    }
                    let pc_idx = unsafe { pc.offset_from_unsigned(code_base) };
                    cold_step!(self.exec_array_get_cmp_branch_cold(
                        &env,
                        pc_idx,
                        op_flags,
                        Some(other),
                        0,
                        yes_pc,
                        no_pc,
                    ));
                }
                BcOp::ArrayGetI32CmpImmJump {
                    op_flags,
                    arr,
                    idx,
                    imm,
                    yes_pc,
                    no_pc,
                } => {
                    if let Some(elem) =
                        unsafe { fast_mem::try_load_array_i32_reg(layout, regs, arr, idx) }
                    {
                        let c = eval_cmp_i64(decode_cmp_op(op_flags), elem, i64::from(imm), false);
                        let (target_pc, is_back) = if c {
                            (u32::from(yes_pc), (op_flags & CMP_YES_BACKEDGE) != 0)
                        } else {
                            (u32::from(no_pc), (op_flags & CMP_NO_BACKEDGE) != 0)
                        };
                        if is_back {
                            on_backedge!(target_pc);
                        }
                        pc = unsafe { code_base.add(target_pc as usize) };
                        continue;
                    }
                    let pc_idx = unsafe { pc.offset_from_unsigned(code_base) };
                    cold_step!(self.exec_array_get_cmp_branch_cold(
                        &env, pc_idx, op_flags, None, imm, yes_pc, no_pc,
                    ));
                }
                BcOp::ArrayGetI64 { dst, arr, idx } => {
                    if unsafe { fast_mem::try_array_get_i64_reg(layout, regs, dst, arr, idx) } {
                        pc = unsafe { pc.add(1) };
                        continue;
                    }
                    let pc_idx = unsafe { pc.offset_from_unsigned(code_base) };
                    cold_step!(self.exec_ir_cold(&env, pc_idx));
                }
                BcOp::ArrayGetF64 { dst, arr, idx } => {
                    try_batch!(4, matches!(unsafe { *pc.add(1) }, BcOp::BinF64 { kind: FloatBinKind::Mul, .. }),
                        |budget| counted_loop::try_batch_array_f64_body_loop(layout, regs, code_base, code_len, pc, dst, arr, idx, budget));
                    if unsafe { fast_mem::try_array_get_f64_reg(layout, regs, dst, arr, idx) } {
                        pc = unsafe { pc.add(1) };
                        continue;
                    }
                    let pc_idx = unsafe { pc.offset_from_unsigned(code_base) };
                    cold_step!(self.exec_ir_cold(&env, pc_idx));
                }
                BcOp::ArrayGetRef { dst, arr, idx } => {
                    try_batch!(3, matches!(unsafe { *pc.add(1) }, BcOp::FieldGetAdd { .. }),
                        |budget| counted_loop_ext::try_batch_ref_array_field_add_loop(layout, regs, code_base, code_len, pc, dst, arr, idx, budget));
                    if unsafe { fast_mem::try_array_get_ref_reg(layout, regs, dst, arr, idx) } {
                        pc = unsafe { pc.add(1) };
                        continue;
                    }
                    let pc_idx = unsafe { pc.offset_from_unsigned(code_base) };
                    cold_step!(self.exec_ir_cold(&env, pc_idx));
                }
                BcOp::ArrayGetGeneric { dst, arr, idx } => {
                    // `try_array_get_reg` only handles non-Struct modes (I32/Ref/I64/F64/Chars),
                    // where `erased` has no semantic effect; Struct arrays fall back to `exec_ir_cold`
                    // which reads `erased` from the original `IrInsn::ArrayGet`.
                    if unsafe { fast_mem::try_array_get_reg(layout, regs, dst, arr, idx) } {
                        pc = unsafe { pc.add(1) };
                        continue;
                    }
                    let pc_idx = unsafe { pc.offset_from_unsigned(code_base) };
                    cold_step!(self.exec_ir_cold(&env, pc_idx));
                }
                BcOp::ArraySetI32 { arr, idx, val } => {
                    if unsafe { fast_mem::try_array_set_i32_reg(layout, regs, arr, idx, val) } {
                        pc = unsafe { pc.add(1) };
                        continue;
                    }
                    let pc_idx = unsafe { pc.offset_from_unsigned(code_base) };
                    cold_step!(self.exec_ir_cold(&env, pc_idx));
                }
                BcOp::ArraySetGeneric { arr, idx, val } => {
                    if unsafe { fast_mem::try_array_set_prim_reg(layout, ir, regs, arr, idx, val) } {
                        pc = unsafe { pc.add(1) };
                        continue;
                    }
                    let rc = unsafe {
                        (env.engine.services.array.array_set_frame)(
                            &mut (*env.frame).native,
                            env.thread,
                            u32::from(arr),
                            u32::from(idx),
                            u32::from(val),
                        )
                    };
                    if rc == 0 {
                        pc = unsafe { pc.add(1) };
                        continue;
                    }
                    let pc_idx = unsafe { pc.offset_from_unsigned(code_base) };
                    cold_step!(self.finish_frame_rc_cold(&env, pc_idx, rc));
                }
                BcOp::ArrayLen { dst, arr } => {
                    if unsafe { fast_mem::try_array_len_reg(layout, regs, dst, arr) } {
                        pc = unsafe { pc.add(1) };
                        continue;
                    }
                    let pc_idx = unsafe { pc.offset_from_unsigned(code_base) };
                    cold_step!(self.exec_ir_cold(&env, pc_idx));
                }
                BcOp::FieldGet {
                    is_len_name,
                    dst,
                    obj,
                    ic_ptr,
                } => {
                    if unsafe {
                        fast_mem::try_field_get_reg(layout, regs, dst, obj, ic_ptr, is_len_name != 0)
                    } {
                        pc = unsafe { pc.add(1) };
                        continue;
                    }
                    let pc_idx = unsafe { pc.offset_from_unsigned(code_base) };
                    cold_step!(self.exec_ir_cold(&env, pc_idx));
                }
                BcOp::FieldSet { obj, val, ic_ptr } => {
                    if unsafe { fast_mem::try_field_set_reg(layout, ir, regs, obj, val, ic_ptr) } {
                        pc = unsafe { pc.add(1) };
                        continue;
                    }
                    let pc_idx = unsafe { pc.offset_from_unsigned(code_base) };
                    cold_step!(self.exec_ir_cold(&env, pc_idx));
                }
                BcOp::StaticGet { dst, abs_insn } => {
                    if let IrInsn::StaticGet {
                        cell_ptr,
                        epoch_ptr,
                        ..
                    } = unsafe { *ir.insns_ptr.add(abs_insn as usize) }
                    {
                        if unsafe {
                            fast_mem::try_static_get_reg(layout, regs, dst, cell_ptr, epoch_ptr)
                        } {
                            pc = unsafe { pc.add(1) };
                            continue;
                        }
                    }
                    let pc_idx = unsafe { pc.offset_from_unsigned(code_base) };
                    cold_step!(self.exec_ir_cold(&env, pc_idx));
                }
                BcOp::StaticSet { val, abs_insn } => {
                    let pc_idx = unsafe { pc.offset_from_unsigned(code_base) };
                    cold_step!(self.exec_static_set_bc(&env, pc_idx, val, abs_insn));
                }
                BcOp::ConstStr { dst, idx } => {
                    let pc_idx = unsafe { pc.offset_from_unsigned(code_base) };
                    cold_step!(self.exec_const_str_bc(&env, pc_idx, dst, idx));
                }
                BcOp::CallRet {
                    dst,
                    site,
                    block,
                    ii,
                }
                | BcOp::Call {
                    dst,
                    site,
                    block,
                    ii,
                } => {
                    let returns = matches!(unsafe { *pc }, BcOp::CallRet { .. });
                    try_batch!(2, !returns && matches!(unsafe { *pc.add(1) }, BcOp::AddImmCmpJumpI64 { yes_pc, .. } if usize::from(yes_pc) == unsafe { pc.offset_from_unsigned(code_base) }), |budget| super::counted_loop_call::try_batch_call_fast_loop(layout, &self.call_fasts, regs, code_base, code_len, pc, dst, site, budget));
                    let hit = self.call_fasts.get(usize::from(site)).is_some_and(|cf| {
                        let mono = cf.mono.load(Ordering::Acquire);
                        mono != MONO_EMPTY
                            && unsafe { try_call_fast(layout, cf, mono, regs, dst) }
                    });
                    if hit {
                        if !returns {
                            pc = unsafe { pc.add(1) };
                            continue;
                        }
                    } else {
                        let pc_idx = unsafe { pc.offset_from_unsigned(code_base) };
                        let (next_idx, packed_sp) = unsafe {
                            self.exec_call_bc(
                                &env,
                                pack_sp(sp_rem, sp_init),
                                pc_idx,
                                dst,
                                site,
                                block,
                                ii,
                            )
                        };
                        if next_idx == COLD_RETURN {
                            return env.outcome.get();
                        }
                        (sp_rem, sp_init) = unpack_sp(packed_sp);
                        regs = unsafe { (*env.frame).native.regs.ptr };
                        if !returns {
                            #[cfg(not(target_arch = "wasm32"))]
                            { osr_threshold = unsafe { (*env.frame).osr_threshold }; }
                            pc = unsafe { code_base.add(next_idx) };
                            continue;
                        }
                    }
                    let val = unsafe { *regs.add(usize::from(dst)) };
                    let f = unsafe { &mut *env.frame };
                    if f.inherited_sp != 0 && f.ref_writebacks.is_empty() {
                        f.inherited_sp = pack_sp(sp_rem, sp_init);
                        return AbiExecOutcome::returned(val);
                    }
                    flush_safepoint_batch(env.safepoint_slot, sp_rem, sp_init);
                    f.inherited_sp = 0;
                    if !f.ref_writebacks.is_empty()
                        && !unsafe {
                            run_ref_writebacks_slow(env.engine, env.thread, env.module, f)
                        }
                    {
                        return AbiExecOutcome::INTERNAL_ERROR;
                    }
                    return AbiExecOutcome::returned(val);
                }
                BcOp::VCall {
                    dst,
                    obj,
                    site,
                    block,
                    ii,
                } => {
                    if let Some(pic) = self.vcall_leaf_pics.get(usize::from(site)) {
                        let leaf = unsafe { eval_vcall_leaf_pic(layout, pic, regs, obj) };
                        #[cfg(feature = "opcode-profile")]
                        super::profile::probe(pic, leaf.is_some());
                        if let Some((tag, payload)) = leaf {
                            unsafe { write_reg_raw(regs, dst, tag, payload) };
                            sp_rem -= 1;
                            if sp_rem == 0 {
                                (sp_rem, sp_init) =
                                    unpack_sp(unsafe { refill_or_poll_safepoint(&env, sp_init) });
                                regs = unsafe { (*env.frame).native.regs.ptr };
                            }
                            pc = unsafe { pc.add(1) };
                            // VCall always has a following slot. Retain its result
                            // across the poll before consuming a numeric add.
                            if let BcOp::AddI64 {
                                wrap_i32,
                                dst,
                                a,
                                b,
                            } = unsafe { *pc }
                            {
                                if unsafe { both_i64(regs, a, b) } {
                                    let sum = (unsafe { reg_payload(regs, a) } as i64)
                                        .wrapping_add(unsafe { reg_payload(regs, b) } as i64);
                                    unsafe { write_int_wrapped(regs, dst, wrap_i32, sum) };
                                    pc = unsafe { pc.add(1) };
                                }
                            }
                            continue;
                        }
                        // Zero-argument field getters use a separate guarded field IC.
                        // As in exec_vcall_bc, a hit only reads memory and never calls.
                        if pic.arg == VCALL_ARG_NONE {
                            let vs = &unsafe { env.ir.vcall_sites() }[usize::from(site)];
                            let ov = unsafe { *regs.add(usize::from(obj)) };
                            if ov.tag == value_tag::OBJECT && !vs.field_reader_entry_ptr.is_null() {
                                if let Some(v) = unsafe {
                                    fast_mem::try_inline_field_get_mono(
                                        layout,
                                        ov,
                                        vs.field_reader_entry_ptr,
                                    )
                                } {
                                    unsafe { fast_mem::write_reg_raw(regs, dst, v.tag, v.payload) };
                                    pc = unsafe { pc.add(1) };
                                    continue;
                                }
                            }
                        }
                    } else {
                        #[cfg(feature = "opcode-profile")]
                        super::profile::bypass();
                    }
                    let pc_idx = unsafe { pc.offset_from_unsigned(code_base) };
                    let (next_idx, packed_sp) = unsafe {
                        self.exec_vcall_bc(
                            &env,
                            pack_sp(sp_rem, sp_init),
                            pc_idx,
                            dst,
                            obj,
                            site,
                            block,
                            ii,
                        )
                    };
                    if next_idx == COLD_RETURN {
                        return env.outcome.get();
                    }
                    (sp_rem, sp_init) = unpack_sp(packed_sp);
                    regs = unsafe { (*env.frame).native.regs.ptr };
                    #[cfg(not(target_arch = "wasm32"))]
                    { osr_threshold = unsafe { (*env.frame).osr_threshold }; }
                    pc = unsafe { code_base.add(next_idx) };
                    continue;
                }
                BcOp::ObjNew {
                    dst,
                    site,
                    block,
                    ii,
                } => {
                    let pc_idx = unsafe { pc.offset_from_unsigned(code_base) };
                    let (next_idx, packed_sp) = unsafe {
                        self.exec_obj_new_bc(
                            &env,
                            pack_sp(sp_rem, sp_init),
                            pc_idx,
                            dst,
                            site,
                            block,
                            ii,
                        )
                    };
                    if next_idx == COLD_RETURN {
                        return env.outcome.get();
                    }
                    (sp_rem, sp_init) = unpack_sp(packed_sp);
                    regs = unsafe { (*env.frame).native.regs.ptr };
                    #[cfg(not(target_arch = "wasm32"))]
                    { osr_threshold = unsafe { (*env.frame).osr_threshold }; }
                    pc = unsafe { code_base.add(next_idx) };
                    continue;
                }
                BcOp::ExecIr {
                    block,
                    ii,
                    abs_insn,
                } => {
                    let pc_idx = unsafe { pc.offset_from_unsigned(code_base) };
                    cold_step!(self.exec_abs_ir_cold(
                        &env,
                        pc_idx,
                        usize::from(block),
                        usize::from(ii),
                        abs_insn as usize,
                    ));
                }
                BcOp::Throw {
                    reg,
                    block,
                    linear_offset,
                } => {
                    cold_step!(self.exec_throw_cold(&env, usize::from(block), linear_offset, reg));
                }
            }
        }
    }

}
