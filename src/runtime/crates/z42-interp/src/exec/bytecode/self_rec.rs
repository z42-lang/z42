//! Zero-recursion in-loop call stack for pure-interpreter self-recursive functions.
//!
//! For small, exception-free, non-sret functions executing in pure-interpreter mode
//! (`--mode=interp` on native or Browser WASM), self-calls push a lightweight `SelfFrame`
//! onto a fixed stack array and bump-allocate callee registers from the thread's
//! contiguous `RegSlab`, eliminating per-call Rust recursion while keeping `AbiFrameStack`
//! and GC roots synchronized.

use core::ffi::c_void;
use core::sync::atomic::{AtomicU32, Ordering};

use z42_abi::types::{
    value_tag, AbiExecOutcome, AbiOutcomeKind, AbiValue, ModuleHandle, ThreadHandle,
};
use z42_rs::engine::ir::{IrFunction, IrInsn, IR_METHOD_FLAG_SRET};
use z42_rs::engine::scalar::{
    int_div, int_rem, int_result, shift_left, shift_right, uint_div, uint_rem,
};
use z42_rs::engine::services::{AbiFrameStack, AbiRegBuffer, AbiVmFrame, ABI_FRAME_REGS_TAG};

use super::dispatch_helpers::{
    flush_safepoint_batch, refill_or_poll_safepoint, report_non_bool_branch, write_int_wrapped,
    ExecEnv,
};
use super::*;

const MAX_SELF_DEPTH: usize = 64;
const MAX_SELF_FRAME_REGS: usize = 32;
const PC_UNSET: u32 = u32::MAX;

const SF_HAS_ADD: u8 = 0x80;
const SF_RETURNS: u8 = 0x40;
const SF_CONV_MASK: u8 = 0x3F;

#[derive(Clone, Copy)]
struct SelfFrame {
    reg_buf: AbiRegBuffer,
    old_regs: *mut AbiValue,
    old_slab_len: usize,
    ret_pc: *const BcOp,
    dst: u16,
    add_acc: u16,
    tail_dst: u16,
    tail_flags: u8,
}

impl SelfFrame {
    const EMPTY: Self = Self {
        reg_buf: AbiRegBuffer::EMPTY,
        old_regs: core::ptr::null_mut(),
        old_slab_len: 0,
        ret_pc: core::ptr::null(),
        dst: 0,
        add_acc: 0,
        tail_dst: 0,
        tail_flags: 0,
    };
}

struct SelfStackGuard {
    frame_stack: *mut AbiFrameStack,
    slab_ptr: *mut AbiRegBuffer,
    base_fs_len: usize,
    base_slab_len: usize,
    pushed_chunk: bool,
    thread: ThreadHandle,
    pop_chunk: unsafe extern "C" fn(ThreadHandle),
}

impl Drop for SelfStackGuard {
    #[inline(always)]
    fn drop(&mut self) {
        unsafe {
            let fs = &mut *self.frame_stack;
            if fs.len != self.base_fs_len {
                fs.len = self.base_fs_len;
                fs.depth.store(self.base_fs_len, Ordering::Relaxed);
            }
            if self.pushed_chunk {
                (self.pop_chunk)(self.thread);
            } else {
                (*self.slab_ptr).len = self.base_slab_len;
            }
        }
    }
}

/// Precompute whether `code` is eligible for the in-loop self-recursion fast path.
pub(super) fn compute_self_rec_ok(
    ir: &IrFunction,
    code: &[BcOp],
    call_fasts: &[CallFastSlot],
) -> bool {
    if ir.exceptions_len != 0
        || (ir.method_flags & IR_METHOD_FLAG_SRET) != 0
        || ir.max_reg == 0
        || (ir.max_reg as usize) > MAX_SELF_FRAME_REGS
        || ir.param_count > ir.max_reg
    {
        return false;
    }
    if call_fasts.iter().any(CallFastSlot::has_array_arg) {
        return false;
    }
    let call_sites = unsafe { ir.call_sites() };
    for cs in call_sites {
        if cs.str_intrinsic != IrStrIntrinsic::None
            || cs.has_forwarded_mta != 0
            || cs.mta.len != 0
            || !cs.direct_reader.entry.is_null()
        {
            return false;
        }
    }
    let mut has_call = false;
    for op in code {
        match *op {
            BcOp::Call { .. } | BcOp::CallRet { .. } => has_call = true,
            BcOp::RetVoid
            | BcOp::RetVal { .. }
            | BcOp::Jump { .. }
            | BcOp::Backedge { .. }
            | BcOp::Branch { .. }
            | BcOp::CmpJumpI64 { .. }
            | BcOp::CmpImmJumpI64 { .. }
            | BcOp::CmpSetJumpI64 { .. }
            | BcOp::ConstI64 { .. }
            | BcOp::ConstF64 { .. }
            | BcOp::ConstTag { .. }
            | BcOp::Copy { .. }
            | BcOp::AddI64 { .. }
            | BcOp::SubI64 { .. }
            | BcOp::MulI64 { .. }
            | BcOp::AddImm { .. }
            | BcOp::SubImm { .. }
            | BcOp::DivPow2I64 { .. }
            | BcOp::BitAndImm { .. }
            | BcOp::BinI64 { .. }
            | BcOp::Unary { .. }
            | BcOp::ConvertPrim { .. }
            | BcOp::ArrayGetI32 { .. }
            | BcOp::ArrayGetI64 { .. }
            | BcOp::ArrayGetF64 { .. }
            | BcOp::ArrayGetRef { .. }
            | BcOp::ArrayGetGeneric { .. }
            | BcOp::ArrayLen { .. }
            | BcOp::FieldGet { .. } => {}
            _ => return false,
        }
    }
    has_call
}

impl Program {
    /// Execute a self-recursive pure-interpreter function using an in-loop frame stack.
    /// Returns `None` if entry preconditions fail (caller falls back to `execute_at`).
    #[inline(never)]
    pub(super) unsafe fn try_execute_self_rec(
        &self,
        engine: &BaselineEngine,
        thread: ThreadHandle,
        module: ModuleHandle,
        plan: &PreparedPlan,
        frame: &mut InterpFrame,
    ) -> Option<AbiExecOutcome> {
        use fast_mem::{
            both_i64, copy_reg_raw, reg_payload, reg_tag, write_reg_bool, write_reg_f64_bits,
            write_reg_i64, write_reg_raw,
        };

        if !frame.ref_writebacks.is_empty() || frame.native.method_type_args.len != 0 {
            return None;
        }
        let frame_len = usize::from(self.min_regs);
        if frame_len == 0 || frame_len > MAX_SELF_FRAME_REGS {
            return None;
        }
        if !unsafe { plan.call_barriers_clear() } {
            return None;
        }
        if frame.native.regs.len < frame_len {
            frame.ensure_reg((frame_len - 1) as u32);
        }

        let frame_stack = unsafe { engine.services.frame_stack_ptr(thread) };
        if frame_stack.is_null() {
            return None;
        }
        let slab = unsafe { engine.services.reg_slab(thread) }?;
        if slab.slab_ptr.is_null() {
            return None;
        }
        let base_fs_len = unsafe { (*frame_stack).len };
        if base_fs_len == 0 {
            return None;
        }
        let base_slab_len = unsafe { (*slab.slab_ptr).len };
        let free_slots = unsafe { (*slab.slab_ptr).cap.saturating_sub(base_slab_len) };
        let pushed_chunk = if free_slots < frame_len * 16 {
            if unsafe { (slab.push_chunk)(thread, frame_len * MAX_SELF_DEPTH) } != 0 {
                return None;
            }
            true
        } else {
            false
        };

        let _guard = SelfStackGuard {
            frame_stack,
            slab_ptr: slab.slab_ptr,
            base_fs_len,
            base_slab_len,
            pushed_chunk,
            thread,
            pop_chunk: slab.pop_chunk,
        };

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
        let env = ExecEnv {
            engine,
            thread,
            module,
            plan,
            ir,
            frame: core::ptr::from_mut(frame),
            safepoint_slot,
            has_opt_engine: false,
            outcome: core::cell::Cell::new(AbiExecOutcome::VOID),
        };

        let mut stack = [SelfFrame::EMPTY; MAX_SELF_DEPTH];
        let mut depth: usize = 0;
        let code_base = self.code.as_ptr();
        let mut pc = code_base;
        let mut regs: *mut AbiValue = frame.native.regs.ptr;
        let self_plan_ptr = core::ptr::from_ref(plan);
        let unresolved = layout.unresolved_token;

        macro_rules! finish_return {
            ($outcome:expr) => {{
                if frame.inherited_sp != 0 {
                    frame.inherited_sp = pack_sp(sp_rem, sp_init);
                } else {
                    flush_safepoint_batch(safepoint_slot, sp_rem, sp_init);
                }
                return Some($outcome);
            }};
        }
        macro_rules! poll_sp {
            () => {{
                sp_rem -= 1;
                if sp_rem == 0 {
                    (sp_rem, sp_init) =
                        unpack_sp(unsafe { refill_or_poll_safepoint(&env, sp_init) });
                }
            }};
        }
        macro_rules! cold_step {
            ($pc_ptr:expr) => {{
                let pc_idx = unsafe { $pc_ptr.offset_from_unsigned(code_base) };
                flush_safepoint_batch(safepoint_slot, sp_rem, sp_init);
                match unsafe { self.self_rec_cold_step(&env, regs, frame_len, pc_idx) } {
                    Ok(next_idx) => {
                        (sp_rem, sp_init) = load_safepoint_batch(safepoint_slot);
                        pc = unsafe { code_base.add(next_idx) };
                        continue;
                    }
                    Err(outcome) => {
                        frame.inherited_sp = 0;
                        return Some(outcome);
                    }
                }
            }};
            ($pc_ptr:expr, $lbl:lifetime) => {{
                let pc_idx = unsafe { $pc_ptr.offset_from_unsigned(code_base) };
                flush_safepoint_batch(safepoint_slot, sp_rem, sp_init);
                match unsafe { self.self_rec_cold_step(&env, regs, frame_len, pc_idx) } {
                    Ok(next_idx) => {
                        (sp_rem, sp_init) = load_safepoint_batch(safepoint_slot);
                        pc = unsafe { code_base.add(next_idx) };
                        continue $lbl;
                    }
                    Err(outcome) => {
                        frame.inherited_sp = 0;
                        return Some(outcome);
                    }
                }
            }};
        }
        macro_rules! pop_and_return_val {
            ($initial_val:expr, $lbl:lifetime) => {{
                let mut val = $initial_val;
                loop {
                    if depth == 0 {
                        finish_return!(AbiExecOutcome::returned(val));
                    }
                    depth -= 1;
                    let sf = stack[depth];
                    unsafe {
                        let fs = &mut *frame_stack;
                        let nl = fs.len - 1;
                        fs.len = nl;
                        fs.depth.store(nl, Ordering::Relaxed);
                        (*slab.slab_ptr).len = sf.old_slab_len;
                    }
                    regs = sf.old_regs;
                    let to_tag = sf.tail_flags & SF_CONV_MASK;
                    if to_tag != 0 {
                        if let Some((t, p)) = convert_prim_fast(val, to_tag) {
                            val = AbiValue { tag: t, _pad: [0; 7], payload: p };
                        } else {
                            unsafe { write_reg_raw(regs, sf.dst, val.tag, val.payload) };
                            let call_pc = unsafe { sf.ret_pc.sub(1) };
                            cold_step!(call_pc, $lbl);
                        }
                    }
                    if (sf.tail_flags & SF_HAS_ADD) != 0 {
                        if unsafe { reg_tag(regs, sf.add_acc) } == value_tag::I64
                            && val.tag == value_tag::I64
                        {
                            let sum = (unsafe { reg_payload(regs, sf.add_acc) } as i64)
                                .wrapping_add(val.payload as i64);
                            let sum =
                                int_result(unsafe { ir.reg_types() }, u32::from(sf.tail_dst), sum);
                            val = AbiValue::from_i64(sum);
                            unsafe { write_reg_i64(regs, sf.tail_dst, sum) };
                        } else {
                            unsafe { write_reg_raw(regs, sf.dst, val.tag, val.payload) };
                            let call_pc = unsafe { sf.ret_pc.sub(1) };
                            cold_step!(call_pc, $lbl);
                        }
                    } else {
                        unsafe { write_reg_raw(regs, sf.dst, val.tag, val.payload) };
                    }
                    poll_sp!();
                    if (sf.tail_flags & SF_RETURNS) != 0 {
                        continue;
                    }
                    pc = sf.ret_pc;
                    break;
                }
            }};
        }

        'dispatch: loop {
            match unsafe { *pc } {
                BcOp::RetVoid => {
                    if depth == 0 {
                        finish_return!(AbiExecOutcome::VOID);
                    }
                    depth -= 1;
                    let sf = stack[depth];
                    unsafe {
                        let fs = &mut *frame_stack;
                        let nl = fs.len - 1;
                        fs.len = nl;
                        fs.depth.store(nl, Ordering::Relaxed);
                        (*slab.slab_ptr).len = sf.old_slab_len;
                    }
                    regs = sf.old_regs;
                    pc = sf.ret_pc;
                    poll_sp!();
                    continue;
                }
                BcOp::RetVal { reg } => {
                    let val = unsafe { *regs.add(usize::from(reg)) };
                    pop_and_return_val!(val, 'dispatch);
                    continue;
                }
                BcOp::CallRet { dst, site, block, ii } | BcOp::Call { dst, site, block, ii } => {
                    let returns = matches!(unsafe { *pc }, BcOp::CallRet { .. });
                    let cs = unsafe { &ir.call_sites()[usize::from(site)] };
                    let slot = self.call_plans.get(usize::from(site));
                    let mut cached = slot
                        .map(|s| s.load(Ordering::Relaxed))
                        .unwrap_or(core::ptr::null_mut());
                    if cached.is_null() {
                        let token = if !cs.token_ptr.is_null() {
                            unsafe { (&*cs.token_ptr.cast::<AtomicU32>()).load(Ordering::Relaxed) }
                        } else {
                            cs.method_id
                        };
                        if token != unresolved {
                            if let Some(p) = unsafe { engine.plan_by_fn_id(thread, module, token) }
                            {
                                cached = core::ptr::from_ref(p).cast_mut();
                                if let Some(s) = slot {
                                    s.store(cached, Ordering::Relaxed);
                                }
                            }
                        }
                    }

                    let cf_opt = self.call_fasts.get(usize::from(site));
                    let has_add = cf_opt.is_some_and(CallFastSlot::has_add);
                    let to_tag = cf_opt.map_or(0, CallFastSlot::convert_to_tag);
                    let tail_dst = cf_opt.map_or(dst, |cf| cf.tail_dst);
                    let (call_dst, add_acc) = if has_add {
                        let bs = unsafe { ir.blocks() }[usize::from(block)].insns_start as usize;
                        if let IrInsn::Call { dst: od, .. } =
                            unsafe { ir.insns() }[bs + usize::from(ii)]
                        {
                            (od as u16, dst)
                        } else {
                            (dst, 0)
                        }
                    } else {
                        (dst, 0)
                    };

                    if cached.cast_const() == self_plan_ptr
                        && cs.has_forwarded_mta == 0
                        && cs.mta.len == 0
                        && depth < MAX_SELF_DEPTH
                    {
                        let slab_hdr = unsafe { &mut *slab.slab_ptr };
                        let fs = unsafe { &mut *frame_stack };
                        if slab_hdr.len + frame_len <= slab_hdr.cap && fs.len < fs.cap {
                            let args_slice = unsafe { cs.args.as_slice() };
                            let old_slab_len = slab_hdr.len;
                            let callee_regs = unsafe { slab_hdr.ptr.add(old_slab_len) };
                            let mut has_ref = false;
                            for (i, &r) in args_slice.iter().enumerate() {
                                let v = unsafe { *regs.add(r as usize) };
                                if v.tag == value_tag::REF {
                                    has_ref = true;
                                    break;
                                }
                                unsafe { callee_regs.add(i).write(v) };
                            }
                            if !has_ref {
                                for i in args_slice.len()..frame_len {
                                    unsafe { callee_regs.add(i).write(AbiValue::NULL) };
                                }
                                slab_hdr.len = old_slab_len + frame_len;
                                let mut sf_flags = to_tag & SF_CONV_MASK;
                                if has_add {
                                    sf_flags |= SF_HAS_ADD;
                                }
                                if returns {
                                    sf_flags |= SF_RETURNS;
                                }
                                stack[depth] = SelfFrame {
                                    reg_buf: AbiRegBuffer {
                                        ptr: callee_regs,
                                        len: frame_len,
                                        cap: frame_len,
                                    },
                                    old_regs: regs,
                                    old_slab_len,
                                    ret_pc: unsafe { pc.add(1) },
                                    dst: call_dst,
                                    add_acc,
                                    tail_dst,
                                    tail_flags: sf_flags,
                                };
                                let tagged_regs = (&stack[depth].reg_buf as *const AbiRegBuffer)
                                    .cast::<c_void>()
                                    .map_addr(|a| a | ABI_FRAME_REGS_TAG);
                                let fs_len = fs.len;
                                unsafe {
                                    fs.ptr.add(fs_len).write(AbiVmFrame {
                                        func: plan.func,
                                        regs: tagged_regs,
                                        pc: PC_UNSET,
                                        arena_seq: fs.arena_seq,
                                        stack_obj_base: fs.stack_obj_base,
                                        stack_arr_base: fs.stack_arr_base,
                                        struct_base: fs.struct_base,
                                        transient_base: fs.transient_base,
                                    });
                                }
                                fs.len = fs_len + 1;
                                fs.depth.store(fs_len + 1, Ordering::Relaxed);
                                depth += 1;
                                regs = callee_regs;
                                pc = code_base;
                                continue;
                            }
                        }
                    }

                    // Fallback: depth overflow, non-self call, or ref arg.
                    if !cached.is_null()
                        && !unsafe { (&*cached).has_special_fast }
                        && unsafe { (&*cached).call_barriers_clear() }
                    {
                        let target_plan = unsafe { &*cached };
                        let regs_slice = unsafe { core::slice::from_raw_parts(regs, frame_len) };
                        let args_slice = unsafe { cs.args.as_slice() };
                        let mut packed = pack_sp(sp_rem, sp_init);
                        let outcome = unsafe {
                            exec_function_from_regs_nested(
                                engine, thread, module, target_plan, regs_slice, args_slice,
                                PC_UNSET, &mut packed,
                            )
                        };
                        (sp_rem, sp_init) = unpack_sp(packed);
                        match outcome.kind {
                            AbiOutcomeKind::ReturnedValue => {
                                let mut val = outcome.value;
                                if to_tag != 0 {
                                    let Some((t, p)) = convert_prim_fast(val, to_tag) else {
                                        cold_step!(pc);
                                    };
                                    val = AbiValue { tag: t, _pad: [0; 7], payload: p };
                                }
                                if has_add {
                                    if unsafe { reg_tag(regs, add_acc) } == value_tag::I64
                                        && val.tag == value_tag::I64
                                    {
                                        let sum = (unsafe { reg_payload(regs, add_acc) } as i64)
                                            .wrapping_add(val.payload as i64);
                                        let sum = int_result(
                                            unsafe { ir.reg_types() },
                                            u32::from(tail_dst),
                                            sum,
                                        );
                                        val = AbiValue::from_i64(sum);
                                        unsafe { write_reg_i64(regs, tail_dst, sum) };
                                    } else {
                                        cold_step!(pc);
                                    }
                                } else {
                                    unsafe { write_reg_raw(regs, call_dst, val.tag, val.payload) };
                                }
                                if returns {
                                    pop_and_return_val!(val, 'dispatch);
                                    continue;
                                }
                                pc = unsafe { pc.add(1) };
                                continue;
                            }
                            AbiOutcomeKind::ReturnedVoid => {
                                if returns {
                                    if depth == 0 {
                                        finish_return!(AbiExecOutcome::VOID);
                                    }
                                    depth -= 1;
                                    let sf = stack[depth];
                                    unsafe {
                                        let fs = &mut *frame_stack;
                                        let nl = fs.len - 1;
                                        fs.len = nl;
                                        fs.depth.store(nl, Ordering::Relaxed);
                                        (*slab.slab_ptr).len = sf.old_slab_len;
                                    }
                                    regs = sf.old_regs;
                                    pc = sf.ret_pc;
                                    continue;
                                }
                                pc = unsafe { pc.add(1) };
                                continue;
                            }
                            _ => {
                                frame.inherited_sp = 0;
                                return Some(outcome);
                            }
                        }
                    }
                    // Cold call execution (e.g. special-fast callee or unresolved token):
                    let pc_idx = unsafe { pc.offset_from_unsigned(code_base) };
                    flush_safepoint_batch(safepoint_slot, sp_rem, sp_init);
                    match unsafe { self.self_rec_cold_step(&env, regs, frame_len, pc_idx) } {
                        Ok(_) => {
                            (sp_rem, sp_init) = load_safepoint_batch(safepoint_slot);
                            let mut val = unsafe { *regs.add(usize::from(call_dst)) };
                            if to_tag != 0 {
                                if let Some((t, p)) = convert_prim_fast(val, to_tag) {
                                    val = AbiValue { tag: t, _pad: [0; 7], payload: p };
                                    if !has_add {
                                        unsafe { write_reg_raw(regs, tail_dst, t, p) };
                                    }
                                } else {
                                    frame.inherited_sp = 0;
                                    return Some(AbiExecOutcome::INTERNAL_ERROR);
                                }
                            }
                            if has_add {
                                let sum = (unsafe { reg_payload(regs, add_acc) } as i64)
                                    .wrapping_add(val.payload as i64);
                                let sum =
                                    int_result(unsafe { ir.reg_types() }, u32::from(tail_dst), sum);
                                val = AbiValue::from_i64(sum);
                                unsafe { write_reg_i64(regs, tail_dst, sum) };
                            }
                            if returns {
                                pop_and_return_val!(val, 'dispatch);
                                continue;
                            }
                            pc = unsafe { pc.add(1) };
                            continue;
                        }
                        Err(outcome) => {
                            frame.inherited_sp = 0;
                            return Some(outcome);
                        }
                    }
                }
                BcOp::Jump { target_pc } => {
                    pc = unsafe { code_base.add(target_pc as usize) };
                }
                BcOp::Backedge { target_pc } => {
                    poll_sp!();
                    pc = unsafe { code_base.add(target_pc as usize) };
                }
                BcOp::Branch { flags, cond, yes_pc, no_pc } => {
                    if unsafe { reg_tag(regs, cond) } != value_tag::BOOL {
                        unsafe { report_non_bool_branch(&env, sp_rem, sp_init, reg_tag(regs, cond)) };
                        frame.inherited_sp = 0;
                        return Some(AbiExecOutcome::INTERNAL_ERROR);
                    }
                    let taken = unsafe { reg_payload(regs, cond) } != 0;
                    if (taken && (flags & BRANCH_YES_BACKEDGE) != 0)
                        || (!taken && (flags & BRANCH_NO_BACKEDGE) != 0)
                    {
                        poll_sp!();
                    }
                    pc = unsafe { code_base.add(if taken { yes_pc } else { no_pc } as usize) };
                }
                BcOp::CmpJumpI64 { op_flags, a, b, yes_pc, no_pc } => {
                    if unsafe { both_i64(regs, a, b) } {
                        let taken = eval_cmp_i64_branchless(
                            op_flags,
                            unsafe { reg_payload(regs, a) } as i64,
                            unsafe { reg_payload(regs, b) } as i64,
                            (op_flags & CMP_UNSIGNED) != 0,
                        );
                        if (taken && (op_flags & CMP_YES_BACKEDGE) != 0)
                            || (!taken && (op_flags & CMP_NO_BACKEDGE) != 0)
                        {
                            poll_sp!();
                        }
                        pc = unsafe { code_base.add(if taken { yes_pc } else { no_pc } as usize) };
                        continue;
                    }
                    cold_step!(pc);
                }
                BcOp::CmpImmJumpI64 { op_flags, src, imm, yes_pc, no_pc } => {
                    if unsafe { reg_tag(regs, src) } == value_tag::I64 {
                        let rv = unsafe { reg_payload(regs, src) } as i64;
                        let iv = i64::from(imm);
                        let (lhs, rhs) =
                            if (op_flags & CMP_IMM_SWAPPED) != 0 { (iv, rv) } else { (rv, iv) };
                        let taken =
                            eval_cmp_i64_branchless(op_flags, lhs, rhs, (op_flags & CMP_UNSIGNED) != 0);
                        if (taken && (op_flags & CMP_YES_BACKEDGE) != 0)
                            || (!taken && (op_flags & CMP_NO_BACKEDGE) != 0)
                        {
                            poll_sp!();
                        }
                        pc = unsafe { code_base.add(if taken { yes_pc } else { no_pc } as usize) };
                        continue;
                    }
                    cold_step!(pc);
                }
                BcOp::CmpSetJumpI64 { op_flags, dst, a, b, yes_pc, no_pc } => {
                    if unsafe { both_i64(regs, a, b) } {
                        let taken = eval_cmp_i64_branchless(
                            op_flags,
                            unsafe { reg_payload(regs, a) } as i64,
                            unsafe { reg_payload(regs, b) } as i64,
                            (op_flags & CMP_UNSIGNED) != 0,
                        );
                        unsafe { write_reg_bool(regs, dst, taken) };
                        pc = unsafe {
                            code_base.add(usize::from(if taken { yes_pc } else { no_pc }))
                        };
                        continue;
                    }
                    cold_step!(pc);
                }
                BcOp::ConstI64 { dst, val } => {
                    unsafe { write_reg_i64(regs, dst, val) };
                    pc = unsafe { pc.add(1) };
                }
                BcOp::ConstF64 { dst, bits } => {
                    unsafe { write_reg_f64_bits(regs, dst, bits) };
                    pc = unsafe { pc.add(1) };
                }
                BcOp::ConstTag { tag, dst, payload } => {
                    unsafe { write_reg_raw(regs, dst, tag, payload) };
                    pc = unsafe { pc.add(1) };
                }
                BcOp::Copy { dst, src } => {
                    unsafe { copy_reg_raw(regs, dst, src) };
                    pc = unsafe { pc.add(1) };
                }
                BcOp::AddI64 { wrap_i32, dst, a, b } => {
                    if unsafe { both_i64(regs, a, b) } {
                        let r = (unsafe { reg_payload(regs, a) } as i64)
                            .wrapping_add(unsafe { reg_payload(regs, b) } as i64);
                        unsafe { write_int_wrapped(regs, dst, wrap_i32, r) };
                        pc = unsafe { pc.add(1) };
                        continue;
                    }
                    cold_step!(pc);
                }
                BcOp::SubI64 { wrap_i32, dst, a, b } => {
                    if unsafe { both_i64(regs, a, b) } {
                        let r = (unsafe { reg_payload(regs, a) } as i64)
                            .wrapping_sub(unsafe { reg_payload(regs, b) } as i64);
                        unsafe { write_int_wrapped(regs, dst, wrap_i32, r) };
                        pc = unsafe { pc.add(1) };
                        continue;
                    }
                    cold_step!(pc);
                }
                BcOp::MulI64 { wrap_i32, dst, a, b } => {
                    if unsafe { both_i64(regs, a, b) } {
                        let r = (unsafe { reg_payload(regs, a) } as i64)
                            .wrapping_mul(unsafe { reg_payload(regs, b) } as i64);
                        unsafe { write_int_wrapped(regs, dst, wrap_i32, r) };
                        pc = unsafe { pc.add(1) };
                        continue;
                    }
                    cold_step!(pc);
                }
                BcOp::AddImm { add_flags, dst, src, imm } => {
                    if unsafe { reg_tag(regs, src) } == value_tag::I64 {
                        let r = (unsafe { reg_payload(regs, src) } as i64)
                            .wrapping_add(i64::from(imm));
                        unsafe {
                            write_int_wrapped(regs, dst, (add_flags & ADD_FLAG_WRAP_I32) != 0, r)
                        };
                        pc = unsafe { pc.add(1) };
                        continue;
                    }
                    cold_step!(pc);
                }
                BcOp::SubImm { sub_flags, dst, src, imm } => {
                    if unsafe { reg_tag(regs, src) } == value_tag::I64 {
                        let r = (unsafe { reg_payload(regs, src) } as i64)
                            .wrapping_sub(i64::from(imm));
                        unsafe {
                            write_int_wrapped(regs, dst, (sub_flags & SUB_FLAG_WRAP_I32) != 0, r)
                        };
                        pc = unsafe { pc.add(1) };
                        continue;
                    }
                    cold_step!(pc);
                }
                BcOp::DivPow2I64 { shift, wrap_i32, dst, src } => {
                    if unsafe { reg_tag(regs, src) } == value_tag::I64 {
                        let x = unsafe { reg_payload(regs, src) } as i64;
                        let s = u32::from(shift);
                        let bias = (x >> 63) & ((1i64 << s) - 1);
                        let r = x.wrapping_add(bias) >> s;
                        unsafe { write_int_wrapped(regs, dst, wrap_i32, r) };
                        pc = unsafe { pc.add(1) };
                        continue;
                    }
                    cold_step!(pc);
                }
                BcOp::BitAndImm { wrap_i32, dst, src, imm } => {
                    if unsafe { reg_tag(regs, src) } == value_tag::I64 {
                        let r = (unsafe { reg_payload(regs, src) } as i64) & i64::from(imm);
                        unsafe { write_int_wrapped(regs, dst, wrap_i32, r) };
                        pc = unsafe { pc.add(1) };
                        continue;
                    }
                    cold_step!(pc);
                }
                BcOp::BinI64 { kind, wrap_i32, dst, a, b } => {
                    if unsafe { both_i64(regs, a, b) } {
                        let av = unsafe { reg_payload(regs, a) } as i64;
                        let bv = unsafe { reg_payload(regs, b) } as i64;
                        let res = match kind {
                            BinKind::Div => (bv != 0 && !(av == i64::MIN && bv == -1))
                                .then(|| int_div(av, bv)),
                            BinKind::DivU => (bv != 0).then(|| uint_div(av, bv)),
                            BinKind::Rem => (bv != 0 && !(av == i64::MIN && bv == -1))
                                .then(|| int_rem(av, bv)),
                            BinKind::RemU => (bv != 0).then(|| uint_rem(av, bv)),
                            BinKind::BitAnd => Some(av & bv),
                            BinKind::BitOr => Some(av | bv),
                            BinKind::BitXor => Some(av ^ bv),
                            BinKind::Shl => Some(shift_left(av, bv)),
                            BinKind::Shr => Some(shift_right(av, bv, false)),
                            BinKind::ShrU => Some(shift_right(av, bv, true)),
                            _ => None,
                        };
                        if let Some(r) = res {
                            unsafe { write_int_wrapped(regs, dst, wrap_i32, r) };
                            pc = unsafe { pc.add(1) };
                            continue;
                        }
                    }
                    cold_step!(pc);
                }
                BcOp::Unary { kind, wrap_i32, dst, src } => {
                    let tag = unsafe { reg_tag(regs, src) };
                    let pay = unsafe { reg_payload(regs, src) };
                    match (kind, tag) {
                        (UnaryKind::Neg, value_tag::I64) => {
                            unsafe { write_int_wrapped(regs, dst, wrap_i32, (pay as i64).wrapping_neg()) };
                            pc = unsafe { pc.add(1) };
                        }
                        (UnaryKind::BitNot, value_tag::I64) => {
                            unsafe { write_int_wrapped(regs, dst, wrap_i32, !(pay as i64)) };
                            pc = unsafe { pc.add(1) };
                        }
                        (UnaryKind::Not, value_tag::BOOL) => {
                            unsafe { write_reg_bool(regs, dst, pay == 0) };
                            pc = unsafe { pc.add(1) };
                        }
                        _ => cold_step!(pc),
                    }
                }
                BcOp::ConvertPrim { to_tag, dst, src } => {
                    let val = unsafe { *regs.add(usize::from(src)) };
                    if let Some((tag, payload)) = convert_prim_fast(val, to_tag) {
                        unsafe { write_reg_raw(regs, dst, tag, payload) };
                        pc = unsafe { pc.add(1) };
                        continue;
                    }
                    cold_step!(pc);
                }
                BcOp::ArrayGetI32 { dst, arr, idx } => {
                    if unsafe { fast_mem::try_array_get_i32_reg(layout, regs, dst, arr, idx) } {
                        pc = unsafe { pc.add(1) };
                        continue;
                    }
                    cold_step!(pc);
                }
                BcOp::ArrayGetI64 { dst, arr, idx } => {
                    if unsafe { fast_mem::try_array_get_i64_reg(layout, regs, dst, arr, idx) } {
                        pc = unsafe { pc.add(1) };
                        continue;
                    }
                    cold_step!(pc);
                }
                BcOp::ArrayGetF64 { dst, arr, idx } => {
                    if unsafe { fast_mem::try_array_get_f64_reg(layout, regs, dst, arr, idx) } {
                        pc = unsafe { pc.add(1) };
                        continue;
                    }
                    cold_step!(pc);
                }
                BcOp::ArrayGetRef { dst, arr, idx } => {
                    if unsafe { fast_mem::try_array_get_ref_reg(layout, regs, dst, arr, idx) } {
                        pc = unsafe { pc.add(1) };
                        continue;
                    }
                    cold_step!(pc);
                }
                BcOp::ArrayGetGeneric { dst, arr, idx } => {
                    if unsafe { fast_mem::try_array_get_reg(layout, regs, dst, arr, idx) } {
                        pc = unsafe { pc.add(1) };
                        continue;
                    }
                    cold_step!(pc);
                }
                BcOp::ArrayLen { dst, arr } => {
                    if unsafe { fast_mem::try_array_len_reg(layout, regs, dst, arr) } {
                        pc = unsafe { pc.add(1) };
                        continue;
                    }
                    cold_step!(pc);
                }
                BcOp::FieldGet { is_len_name, dst, obj, ic_ptr } => {
                    if unsafe {
                        fast_mem::try_field_get_reg(layout, regs, dst, obj, ic_ptr, is_len_name != 0)
                    } {
                        pc = unsafe { pc.add(1) };
                        continue;
                    }
                    cold_step!(pc);
                }
                _ => cold_step!(pc),
            }
        }
    }

    #[cold]
    #[inline(never)]
    unsafe fn self_rec_cold_step(
        &self,
        env: &ExecEnv<'_>,
        regs: *mut AbiValue,
        frame_len: usize,
        pc_idx: usize,
    ) -> Result<usize, AbiExecOutcome> {
        let (block_idx, instr_idx) = self.locs[pc_idx];
        let bi = usize::from(block_idx);
        let ii = usize::from(instr_idx);
        let ir = env.ir;
        let blk = unsafe { &ir.blocks()[bi] };
        let insn = unsafe { &ir.insns()[blk.insns_start as usize + ii] };
        let mut tmp_frame = InterpFrame::from_raw_regs_unowned(regs, frame_len);
        let res = unsafe {
            exec_instr::<false>(
                env.engine, env.thread, env.module, env.plan, ir, ir.reg_types(), &mut tmp_frame,
                bi, ii, insn,
            )
        };
        match res {
            StepResult::Continue => Ok(pc_idx + 1),
            StepResult::Thrown(exc) => Err(AbiExecOutcome::thrown(exc)),
            StepResult::Suspended => Err(AbiExecOutcome::SUSPENDED),
            StepResult::InternalError => Err(AbiExecOutcome::INTERNAL_ERROR),
        }
    }
}
