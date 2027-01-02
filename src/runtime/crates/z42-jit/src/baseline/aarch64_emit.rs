//! Single-pass AArch64 (AAPCS64) Tier 0 baseline emitter.
//!
//! Translates an eligible [`IrFunction`] directly into AArch64 machine code in one
//! linear pass over blocks and instructions, with zero Cranelift overhead.
//!
//! Register convention (callee-saved, pinned for the entire function):
//! - `X19` = `frame: *mut NativeFrame`
//! - `X20` = `ctx: ThreadHandle`
//! - `X21` = `regs_base: *mut AbiValue` (`frame.regs.as_mut_ptr()`)
//!
//! Stack frame (80 bytes, 16-byte aligned):
//! - `[sp + 0..32]`  : stack arguments 9..12 for C helper calls (4 × 8B slots)
//! - `[sp + 32..48]` : saved `(x29/fp, x30/lr)` (with `fp = sp + 32`)
//! - `[sp + 48..64]` : saved `(x19, x20)`
//! - `[sp + 64..72]` : saved `x21`

use z42_abi::types::{type_tag, value_tag};
use z42_rs::engine::ir::{
    AbiStr, IrAuxSite, IrBlock, IrCallSite, IrException, IrFunction, IrInsn, IrTerm, IrType,
    IrVCallSite, IR_METHOD_FLAG_SRET,
};
use z42_rs::engine::layout::VmLayout;

use super::aarch64_asm::{Asm, Cond, Label, Reg};
use super::BaselineHelpers;
use z42_rs::engine::native::frame::JIT_STATUS_SUSPEND;

/// Stack frame size (16B aligned): 32B outgoing stack args (args 9..12) + 48B saved regs.
const FRAME_BYTES: u16 = 80;
/// Byte stride of one `AbiValue` slot in `frame.regs`.
const VALUE_STRIDE: i32 = 16;
/// Payload offset within one `AbiValue` slot.
const PAYLOAD_OFFSET: i32 = 8;
/// Maximum number of locals initialized inline before calling `jit_null_locals`.
const INLINE_NULL_LOCALS_MAX: u32 = 8;
/// Internal runtime error status code (bypasses catch handlers).
const JIT_STATUS_INTERNAL: u8 = 4;

/// Deferred cold exception-dispatch landing pad emitted after all hot blocks.
pub(super) struct CatchPad {
    pub(super) label: Label,
    pub(super) block_idx: usize,
    pub(super) is_local_throw: bool,
}

/// Single-pass Tier 0 AArch64 emitter state.
pub(super) struct Emitter<'a> {
    pub(super) asm: Asm,
    pub(super) func_name: &'a str,
    pub(super) reg_types: &'a [IrType],
    pub(super) call_sites: &'a [IrCallSite],
    pub(super) vcall_sites: &'a [IrVCallSite],
    pub(super) aux_sites: &'a [IrAuxSite],
    pub(super) strs: &'a [AbiStr],
    pub(super) exceptions: &'a [IrException],
    pub(super) layout: &'a VmLayout,
    pub(super) helpers: &'a BaselineHelpers,
    pub(super) max_reg: u32,
    pub(super) epilogue_lbl: Label,
    pub(super) stack_overflow_lbl: Label,
    pub(super) block_idx: usize,
    pub(super) local_i: usize,
    pub(super) cur_block_has_handlers: bool,
    pub(super) cur_catch_pad: Option<Label>,
    pub(super) cur_local_catch_pad: Option<Label>,
    pub(super) pending_catch_pads: Vec<CatchPad>,
}

/// Emit AArch64 machine code for `func` in a single pass.
pub(super) fn emit_function(
    func: &IrFunction,
    layout: &VmLayout,
    helpers: &BaselineHelpers,
) -> Result<Vec<u8>, String> {
    // SAFETY: slices live inside Core's immutable `IrFunction` arena for this call.
    let blocks = unsafe { func.blocks() };
    let insns = unsafe { func.insns() };
    let reg_types = unsafe { func.reg_types() };
    let call_sites = unsafe { func.call_sites() };
    let vcall_sites = unsafe { func.vcall_sites() };
    let aux_sites = unsafe { func.aux_sites() };
    let strs = unsafe { func.strs() };
    let exceptions = unsafe { func.exceptions() };
    let func_name = unsafe { func.name.as_str() };

    if blocks.is_empty() {
        return Err(format!("Tier0: empty CFG in `{func_name}`"));
    }
    for entry in exceptions {
        if (entry.catch_block as usize) >= blocks.len() {
            return Err(format!(
                "Tier0: catch block {} out of range in `{func_name}`",
                entry.catch_block
            ));
        }
    }
    let max_offset = (func.max_reg as usize)
        .checked_mul(VALUE_STRIDE as usize)
        .and_then(|v| v.checked_add(PAYLOAD_OFFSET as usize))
        .ok_or_else(|| format!("Tier0: frame size overflow in `{func_name}`"))?;
    if max_offset > i32::MAX as usize {
        return Err(format!("Tier0: frame displacement overflow in `{func_name}`"));
    }

    let mut asm = Asm::with_capacity(insns.len().saturating_mul(36).saturating_add(256));
    let epilogue_lbl = asm.new_label();
    let stack_overflow_lbl = asm.new_label();
    let block_labels: Vec<Label> = (0..blocks.len()).map(|_| asm.new_label()).collect();

    let mut em = Emitter {
        asm,
        func_name,
        reg_types,
        call_sites,
        vcall_sites,
        aux_sites,
        strs,
        exceptions,
        layout,
        helpers,
        max_reg: func.max_reg,
        epilogue_lbl,
        stack_overflow_lbl,
        block_idx: 0,
        local_i: 0,
        cur_block_has_handlers: false,
        cur_catch_pad: None,
        cur_local_catch_pad: None,
        pending_catch_pads: Vec::new(),
    };

    let first_local = func
        .param_count
        .saturating_add(u32::from((func.method_flags & IR_METHOD_FLAG_SRET) != 0));
    let frame_len = (func.max_reg + 1).max(first_local);
    em.emit_prologue(first_local, frame_len);

    for (bi, blk) in blocks.iter().enumerate() {
        em.block_idx = bi;
        em.cur_block_has_handlers = block_has_handlers(exceptions, bi);
        em.cur_catch_pad = None;
        em.cur_local_catch_pad = None;
        em.asm.bind(block_labels[bi]);
        let start = blk.insns_start as usize;
        let end = start + blk.insns_len as usize;
        if end > insns.len() {
            return Err(format!("Tier0: block {bi} insn range out of bounds in `{func_name}`"));
        }
        for (li, insn) in insns[start..end].iter().enumerate() {
            em.local_i = li;
            em.emit_insn(insn)?;
        }
        em.emit_terminator(blk, &block_labels)?;
    }

    em.emit_cold_and_epilogue(&block_labels);
    em.asm.finish()
}

#[inline]
fn block_has_handlers(exceptions: &[IrException], block_idx: usize) -> bool {
    exceptions.iter().any(|e| {
        let start = e.try_start_block as usize;
        let end = e.try_end_block as usize;
        block_idx >= start && block_idx < end
    })
}

impl<'a> Emitter<'a> {
    #[inline]
    pub(super) fn reg_disp(reg: u32) -> i32 {
        (reg as i32) * VALUE_STRIDE
    }

    #[inline]
    pub(super) fn current_linear_offset(&self) -> u32 {
        ((self.block_idx as u32) << 16) | ((self.local_i as u32) & 0xffff)
    }

    #[inline]
    fn reg_type(&self, reg: u32) -> IrType {
        self.reg_types
            .get(reg as usize)
            .copied()
            .unwrap_or(IrType::Unknown)
    }

    #[inline]
    pub(super) fn catch_or_epilogue_label(&mut self) -> Label {
        if !self.cur_block_has_handlers {
            return self.epilogue_lbl;
        }
        if let Some(lbl) = self.cur_catch_pad {
            return lbl;
        }
        let lbl = self.asm.new_label();
        self.cur_catch_pad = Some(lbl);
        self.pending_catch_pads.push(CatchPad {
            label: lbl,
            block_idx: self.block_idx,
            is_local_throw: false,
        });
        lbl
    }

    #[inline]
    fn local_throw_catch_label(&mut self) -> Option<Label> {
        if !self.cur_block_has_handlers {
            return None;
        }
        if let Some(lbl) = self.cur_local_catch_pad {
            return Some(lbl);
        }
        let lbl = self.asm.new_label();
        self.cur_local_catch_pad = Some(lbl);
        self.pending_catch_pads.push(CatchPad {
            label: lbl,
            block_idx: self.block_idx,
            is_local_throw: true,
        });
        Some(lbl)
    }

    fn emit_prologue(&mut self, first_local: u32, frame_len: u32) {
        self.asm.bti_c();
        self.asm.sub_sp_imm12(FRAME_BYTES);
        self.asm.stp_sp(Reg::Fp, Reg::Lr, 32);
        self.asm.add_reg_sp_imm12(Reg::Fp, 32);
        self.asm.stp_sp(Reg::X19, Reg::X20, 48);
        self.asm.str_x(Reg::X21, Reg::Sp, 64);

        // Pin `frame` in X19, `ctx` in X20.
        self.asm.mov_rr(Reg::X19, Reg::X0);
        self.asm.mov_rr(Reg::X20, Reg::X1);

        // Stack overflow guard: if sp <= ctx.stack_limit, jump to cold overflow handler.
        self.asm.add_reg_sp_imm12(Reg::X9, 0);
        self.asm
            .ldr_x(Reg::X10, Reg::X20, self.layout.vm_stack_limit_offset);
        self.asm.cmp_r64(Reg::X9, Reg::X10);
        self.asm.b_cond(Cond::Ls, self.stack_overflow_lbl);

        // Pin `regs_base` in X21.
        self.asm
            .ldr_x(Reg::X21, Reg::X19, self.layout.jit_frame_regs_ptr_offset);

        // Null-initialize local register slots `[first_local..frame_len)`.
        if first_local < frame_len {
            let count = frame_len - first_local;
            if count <= INLINE_NULL_LOCALS_MAX {
                self.asm.mov_imm32(Reg::X9, u32::from(value_tag::NULL));
                for r in first_local..frame_len {
                    self.asm.str_x(Reg::X9, Reg::X21, Self::reg_disp(r));
                }
            } else {
                self.asm.mov_rr(Reg::X0, Reg::X21);
                self.asm.mov_imm32(Reg::X1, first_local);
                self.asm.mov_imm32(Reg::X2, frame_len);
                self.asm.call_abs(self.helpers.null_locals);
            }
        }

        // Entry safepoint check (also drives Tier 2 hotness sampling on cold->warm loops).
        self.emit_safepoint(0);
    }

    fn emit_cold_and_epilogue(&mut self, block_labels: &[Label]) {
        let pads = core::mem::take(&mut self.pending_catch_pads);
        for pad in pads {
            self.emit_catch_pad(pad, block_labels);
        }

        // Cold stack-overflow handler.
        self.asm.bind(self.stack_overflow_lbl);
        self.call_helper_0(self.helpers.stack_overflow);
        self.asm.mov_imm32(Reg::X0, 1);

        // Shared epilogue: `w0` holds return status (0 ok, 1 thrown, 2 suspend, 4 internal).
        self.asm.bind(self.epilogue_lbl);
        self.asm.ldr_x(Reg::X21, Reg::Sp, 64);
        self.asm.ldp_sp(Reg::X19, Reg::X20, 48);
        self.asm.ldp_sp(Reg::Fp, Reg::Lr, 32);
        self.asm.add_sp_imm12(FRAME_BYTES);
        self.asm.ret();
    }

    fn emit_catch_pad(&mut self, pad: CatchPad, block_labels: &[Label]) {
        self.asm.bind(pad.label);
        if !pad.is_local_throw {
            // Suspend (2) and internal errors (4) bypass catch handlers and unwind directly.
            self.asm.cmp_w_imm12(Reg::X0, u16::from(JIT_STATUS_SUSPEND));
            self.asm.b_cond(Cond::Eq, self.epilogue_lbl);
            self.asm
                .cmp_w_imm12(Reg::X0, u16::from(JIT_STATUS_INTERNAL));
            self.asm.b_cond(Cond::Eq, self.epilogue_lbl);
        }

        // Fatal errors (e.g. StackOverflow / OOM) cannot be caught; unwind with status 4.
        let not_fatal_lbl = self.asm.new_label();
        self.call_helper_0(self.helpers.fatal_pending);
        self.asm.uxtb(Reg::X0, Reg::X0);
        self.asm.cmp_w_imm12(Reg::X0, 0);
        self.asm.b_cond(Cond::Eq, not_fatal_lbl);
        self.asm
            .mov_imm32(Reg::X0, u32::from(JIT_STATUS_INTERNAL));
        self.asm.b(self.epilogue_lbl);
        self.asm.bind(not_fatal_lbl);

        let install_fn = if pad.is_local_throw {
            self.helpers.install_local_catch
        } else {
            self.helpers.install_catch
        };
        let mut closed_by_wildcard = false;
        for entry in self.exceptions {
            let start = entry.try_start_block as usize;
            let end = entry.try_end_block as usize;
            if pad.block_idx < start || pad.block_idx >= end {
                continue;
            }
            let catch_lbl = block_labels[entry.catch_block as usize];
            if entry.catch_type.is_null() {
                self.call_helper_1u32(install_fn, entry.catch_reg);
                self.asm.b(catch_lbl);
                closed_by_wildcard = true;
                break;
            }
            let next_lbl = self.asm.new_label();
            self.call_frame_helper(
                self.helpers.match_catch_type,
                &[
                    entry.catch_type.ptr as u64,
                    entry.catch_type.len as u64,
                    entry.catch_key_ptr as u64,
                ],
            );
            self.asm.uxtb(Reg::X0, Reg::X0);
            self.asm.cmp_w_imm12(Reg::X0, 0);
            self.asm.b_cond(Cond::Eq, next_lbl);
            self.call_helper_1u32(install_fn, entry.catch_reg);
            self.asm.b(catch_lbl);
            self.asm.bind(next_lbl);
        }
        if !closed_by_wildcard {
            self.asm.mov_imm32(Reg::X0, 1);
            self.asm.b(self.epilogue_lbl);
        }
    }

    /// Emit a lightweight safepoint countdown check; calls `jit_check_safepoint_slow`
    /// when `ctx.safepoint_skip <= 0`.
    fn emit_safepoint(&mut self, pc: u32) {
        let off = self.layout.vm_safepoint_skip_offset;
        let skip_lbl = self.asm.new_label();
        self.asm.ldr_w(Reg::X9, Reg::X20, off);
        self.asm.sub_w_imm12(Reg::X9, Reg::X9, 1);
        self.asm.str_w(Reg::X9, Reg::X20, off);
        self.asm.cmp_w_imm12(Reg::X9, 0);
        self.asm.b_cond(Cond::Gt, skip_lbl);
        self.call_helper_1u32(self.helpers.check_safepoint_slow, pc);
        self.asm.bind(skip_lbl);
    }

    /// Emit a loop back-edge safepoint check that can OSR into Cranelift at `target_block`.
    fn emit_backedge_safepoint(&mut self, pc: u32, target_block: u32) {
        let off = self.layout.vm_safepoint_skip_offset;
        let skip_lbl = self.asm.new_label();
        self.asm.ldr_w(Reg::X9, Reg::X20, off);
        self.asm.sub_w_imm12(Reg::X9, Reg::X9, 1);
        self.asm.str_w(Reg::X9, Reg::X20, off);
        self.asm.cmp_w_imm12(Reg::X9, 0);
        self.asm.b_cond(Cond::Gt, skip_lbl);
        self.call_helper_2u32(self.helpers.tier0_osr_safepoint, pc, target_block);
        self.asm.uxtb(Reg::X0, Reg::X0);
        self.asm
            .cmp_w_imm12(Reg::X0, u16::from(crate::runtime::tier2::TIER0_OSR_CONTINUE));
        self.asm.b_cond(Cond::Ne, self.epilogue_lbl);
        self.asm.bind(skip_lbl);
    }

    /// Store `(tag, payload_reg)` into `regs[dst]`. `payload` must not be `X10`/`X11`/`X12`.
    #[inline]
    fn store_slot_reg(&mut self, dst: u32, tag: u8, payload: Reg) {
        let disp = Self::reg_disp(dst);
        self.asm.mov_imm32(Reg::X10, u32::from(tag));
        self.asm.str_x(Reg::X10, Reg::X21, disp);
        self.asm.str_x(payload, Reg::X21, disp + PAYLOAD_OFFSET);
    }

    /// Store `(tag, imm64)` into `regs[dst]`.
    #[inline]
    fn store_slot_imm(&mut self, dst: u32, tag: u8, payload: u64) {
        let disp = Self::reg_disp(dst);
        self.asm.mov_imm32(Reg::X9, u32::from(tag));
        self.asm.str_x(Reg::X9, Reg::X21, disp);
        self.asm.mov_imm64(Reg::X9, payload);
        self.asm.str_x(Reg::X9, Reg::X21, disp + PAYLOAD_OFFSET);
    }

    fn emit_insn(&mut self, insn: &IrInsn) -> Result<(), String> {
        match *insn {
            IrInsn::Copy { src, .. } | IrInsn::ToStr { src, .. } if src > self.max_reg => {
                Err(format!(
                    "JIT: source register %{src} outside frame of `{}`",
                    self.func_name
                ))
            }

            // ── Constants & Copy (inline) ─────────────────────────────────────
            IrInsn::ConstI32 { dst, val } => {
                self.store_slot_imm(dst, value_tag::I64, (val as i64) as u64);
                Ok(())
            }
            IrInsn::ConstI64 { dst, val } => {
                self.store_slot_imm(dst, value_tag::I64, val as u64);
                Ok(())
            }
            IrInsn::ConstF64 { dst, val } => {
                self.store_slot_imm(dst, value_tag::F64, val.to_bits());
                Ok(())
            }
            IrInsn::ConstBool { dst, val } => {
                self.store_slot_imm(dst, value_tag::BOOL, u64::from(val));
                Ok(())
            }
            IrInsn::ConstChar { dst, val } => {
                self.store_slot_imm(dst, value_tag::CHAR, u64::from(val));
                Ok(())
            }
            IrInsn::ConstNull { dst } => {
                self.store_slot_imm(dst, value_tag::NULL, 0);
                Ok(())
            }
            IrInsn::ConstStr { dst, idx } => {
                self.call_helper_2u32(self.helpers.const_str, dst, idx);
                self.check_rc();
                Ok(())
            }
            IrInsn::Copy { dst, src } => {
                if dst != src {
                    let s = Self::reg_disp(src);
                    let d = Self::reg_disp(dst);
                    self.asm.ldr_x(Reg::X9, Reg::X21, s);
                    self.asm.ldr_x(Reg::X10, Reg::X21, s + PAYLOAD_OFFSET);
                    self.asm.str_x(Reg::X9, Reg::X21, d);
                    self.asm.str_x(Reg::X10, Reg::X21, d + PAYLOAD_OFFSET);
                }
                Ok(())
            }
            IrInsn::StrConcat { dst, a, b } => {
                self.call_helper_3u32(self.helpers.str_concat, dst, a, b);
                self.check_rc();
                Ok(())
            }
            IrInsn::ToStr { dst, src } => {
                self.call_helper_2u32(self.helpers.to_str, dst, src);
                self.check_rc();
                Ok(())
            }

            // ── Arithmetic (inline for typed I32/I64/F64, helper fallback) ────
            IrInsn::Add { dst, a, b } => {
                self.emit_num_binop(dst, a, b, IntBinOp::Add, Some(F64BinOp::Add), self.helpers.add);
                Ok(())
            }
            IrInsn::Sub { dst, a, b } => {
                self.emit_num_binop(dst, a, b, IntBinOp::Sub, Some(F64BinOp::Sub), self.helpers.sub);
                Ok(())
            }
            IrInsn::Mul { dst, a, b } => {
                self.emit_num_binop(dst, a, b, IntBinOp::Mul, Some(F64BinOp::Mul), self.helpers.mul);
                Ok(())
            }
            IrInsn::BitAnd { dst, a, b } => {
                self.emit_num_binop(dst, a, b, IntBinOp::BitAnd, None, self.helpers.bit_and);
                Ok(())
            }
            IrInsn::BitOr { dst, a, b } => {
                self.emit_num_binop(dst, a, b, IntBinOp::BitOr, None, self.helpers.bit_or);
                Ok(())
            }
            IrInsn::BitXor { dst, a, b } => {
                self.emit_num_binop(dst, a, b, IntBinOp::BitXor, None, self.helpers.bit_xor);
                Ok(())
            }
            IrInsn::Div { dst, a, b } => {
                if self.reg_type(a) == IrType::F64
                    && self.reg_type(b) == IrType::F64
                    && self.reg_type(dst) == IrType::F64
                {
                    self.emit_f64_binop(dst, a, b, F64BinOp::Div);
                } else {
                    self.call_helper_3u32(self.helpers.div, dst, a, b);
                    self.check_rc();
                    self.emit_narrow_int_dst(dst);
                }
                Ok(())
            }
            IrInsn::Rem { dst, a, b } => {
                self.call_helper_3u32(self.helpers.rem, dst, a, b);
                self.check_rc();
                self.emit_narrow_int_dst(dst);
                Ok(())
            }
            IrInsn::And { dst, a, b } => {
                self.emit_bool_binop(dst, a, b, false, self.helpers.and);
                Ok(())
            }
            IrInsn::Or { dst, a, b } => {
                self.emit_bool_binop(dst, a, b, true, self.helpers.or);
                Ok(())
            }
            IrInsn::Shl { dst, a, b } => {
                self.emit_int_shift(dst, a, b, false, self.helpers.shl);
                Ok(())
            }
            IrInsn::Shr { dst, a, b } => {
                self.emit_int_shift(dst, a, b, true, self.helpers.shr);
                Ok(())
            }
            IrInsn::Not { dst, src } => {
                if self.reg_type(src) == IrType::Bool {
                    self.asm
                        .ldrb(Reg::X9, Reg::X21, Self::reg_disp(src) + PAYLOAD_OFFSET);
                    self.asm.mov_imm32(Reg::X10, 1);
                    self.asm.eor_r64(Reg::X9, Reg::X9, Reg::X10);
                    self.store_slot_reg(dst, value_tag::BOOL, Reg::X9);
                } else {
                    self.call_helper_2u32(self.helpers.not, dst, src);
                    self.check_rc();
                }
                Ok(())
            }
            IrInsn::Neg { dst, src } => {
                let ty = self.reg_type(src);
                if matches!(ty, IrType::I32 | IrType::I64) && self.reg_type(dst) == ty {
                    self.asm
                        .ldr_x(Reg::X9, Reg::X21, Self::reg_disp(src) + PAYLOAD_OFFSET);
                    self.asm.neg_r64(Reg::X9, Reg::X9);
                    if ty == IrType::I32 {
                        self.asm.sxtw(Reg::X9, Reg::X9);
                    }
                    self.store_slot_reg(dst, value_tag::I64, Reg::X9);
                } else if ty == IrType::F64 && self.reg_type(dst) == IrType::F64 {
                    self.asm
                        .ldr_d(0, Reg::X21, Self::reg_disp(src) + PAYLOAD_OFFSET);
                    self.asm.fneg_d(0, 0);
                    let disp = Self::reg_disp(dst);
                    self.asm.mov_imm32(Reg::X9, u32::from(value_tag::F64));
                    self.asm.str_x(Reg::X9, Reg::X21, disp);
                    self.asm.str_d(0, Reg::X21, disp + PAYLOAD_OFFSET);
                } else {
                    self.call_helper_2u32(self.helpers.neg, dst, src);
                    self.check_rc();
                    self.emit_narrow_int_dst(dst);
                }
                Ok(())
            }
            IrInsn::BitNot { dst, src } => {
                let ty = self.reg_type(src);
                if matches!(ty, IrType::I32 | IrType::I64) && self.reg_type(dst) == ty {
                    self.asm
                        .ldr_x(Reg::X9, Reg::X21, Self::reg_disp(src) + PAYLOAD_OFFSET);
                    self.asm.mvn_r64(Reg::X9, Reg::X9);
                    if ty == IrType::I32 {
                        self.asm.sxtw(Reg::X9, Reg::X9);
                    }
                    self.store_slot_reg(dst, value_tag::I64, Reg::X9);
                } else {
                    self.call_helper_2u32(self.helpers.bit_not, dst, src);
                    self.check_rc();
                    self.emit_narrow_int_dst(dst);
                }
                Ok(())
            }

            // ── Comparisons (inline for typed I32/I64/F64, helper fallback) ───
            IrInsn::Eq { dst, a, b } => {
                self.emit_num_cmp(dst, a, b, Cond::Eq, Cond::Eq, self.helpers.eq, false);
                Ok(())
            }
            IrInsn::Ne { dst, a, b } => {
                self.emit_num_cmp(dst, a, b, Cond::Ne, Cond::Ne, self.helpers.ne, false);
                Ok(())
            }
            IrInsn::Lt { dst, a, b } => {
                self.emit_num_cmp(dst, a, b, Cond::Lt, Cond::Mi, self.helpers.lt, true);
                Ok(())
            }
            IrInsn::Le { dst, a, b } => {
                self.emit_num_cmp(dst, a, b, Cond::Le, Cond::Ls, self.helpers.le, true);
                Ok(())
            }
            IrInsn::Gt { dst, a, b } => {
                self.emit_num_cmp(dst, a, b, Cond::Gt, Cond::Gt, self.helpers.gt, true);
                Ok(())
            }
            IrInsn::Ge { dst, a, b } => {
                self.emit_num_cmp(dst, a, b, Cond::Ge, Cond::Ge, self.helpers.ge, true);
                Ok(())
            }

            // ── Convert ───────────────────────────────────────────────────────
            IrInsn::Convert { dst, src, to_tag } => {
                self.emit_convert(dst, src, to_tag);
                Ok(())
            }

            // ── Helper-backed VM operations (calls, arrays, objects, structs) ─
            _ => self.emit_vm_insn(insn),
        }
    }

    /// Wrap helper-produced 64-bit integer results back to the static 32-bit width (`I32`
    /// sign-extended, `U32` zero-extended) so 32-bit overflow matches z42 semantics.
    #[inline]
    fn emit_narrow_int_dst(&mut self, dst: u32) {
        match self.reg_type(dst) {
            IrType::I32 => {
                let disp = Self::reg_disp(dst) + PAYLOAD_OFFSET;
                self.asm.ldr_w(Reg::X9, Reg::X21, disp);
                self.asm.sxtw(Reg::X9, Reg::X9);
                self.asm.str_x(Reg::X9, Reg::X21, disp);
            }
            IrType::U32 => {
                let disp = Self::reg_disp(dst) + PAYLOAD_OFFSET;
                self.asm.ldr_w(Reg::X9, Reg::X21, disp);
                self.asm.str_x(Reg::X9, Reg::X21, disp);
            }
            _ => {}
        }
    }

    fn emit_f64_binop(&mut self, dst: u32, a: u32, b: u32, op: F64BinOp) {
        self.asm
            .ldr_d(0, Reg::X21, Self::reg_disp(a) + PAYLOAD_OFFSET);
        self.asm
            .ldr_d(1, Reg::X21, Self::reg_disp(b) + PAYLOAD_OFFSET);
        match op {
            F64BinOp::Add => self.asm.fadd_d(0, 0, 1),
            F64BinOp::Sub => self.asm.fsub_d(0, 0, 1),
            F64BinOp::Mul => self.asm.fmul_d(0, 0, 1),
            F64BinOp::Div => self.asm.fdiv_d(0, 0, 1),
        }
        let disp = Self::reg_disp(dst);
        self.asm.mov_imm32(Reg::X9, u32::from(value_tag::F64));
        self.asm.str_x(Reg::X9, Reg::X21, disp);
        self.asm.str_d(0, Reg::X21, disp + PAYLOAD_OFFSET);
    }

    fn emit_num_binop(
        &mut self,
        dst: u32,
        a: u32,
        b: u32,
        op: IntBinOp,
        fop: Option<F64BinOp>,
        helper: usize,
    ) {
        let ta = self.reg_type(a);
        let tb = self.reg_type(b);
        let td = self.reg_type(dst);
        if matches!(ta, IrType::I32 | IrType::I64) && ta == tb && ta == td {
            self.asm
                .ldr_x(Reg::X9, Reg::X21, Self::reg_disp(a) + PAYLOAD_OFFSET);
            self.asm
                .ldr_x(Reg::X10, Reg::X21, Self::reg_disp(b) + PAYLOAD_OFFSET);
            match op {
                IntBinOp::Add => self.asm.add_r64(Reg::X9, Reg::X9, Reg::X10),
                IntBinOp::Sub => self.asm.sub_r64(Reg::X9, Reg::X9, Reg::X10),
                IntBinOp::Mul => self.asm.mul_r64(Reg::X9, Reg::X9, Reg::X10),
                IntBinOp::BitAnd => self.asm.and_r64(Reg::X9, Reg::X9, Reg::X10),
                IntBinOp::BitOr => self.asm.orr_r64(Reg::X9, Reg::X9, Reg::X10),
                IntBinOp::BitXor => self.asm.eor_r64(Reg::X9, Reg::X9, Reg::X10),
            }
            if ta == IrType::I32 {
                self.asm.sxtw(Reg::X9, Reg::X9);
            }
            self.store_slot_reg(dst, value_tag::I64, Reg::X9);
        } else if let Some(fop) = fop.filter(|_| ta == IrType::F64 && tb == IrType::F64 && td == IrType::F64) {
            self.emit_f64_binop(dst, a, b, fop);
        } else {
            self.call_helper_3u32(helper, dst, a, b);
            self.check_rc();
            self.emit_narrow_int_dst(dst);
        }
    }

    fn emit_int_shift(&mut self, dst: u32, a: u32, b: u32, is_shr: bool, helper: usize) {
        let ta = self.reg_type(a);
        let tb = self.reg_type(b);
        let td = self.reg_type(dst);
        if matches!(ta, IrType::I32 | IrType::I64)
            && matches!(tb, IrType::I32 | IrType::I64)
            && matches!(td, IrType::I32 | IrType::I64)
        {
            self.asm
                .ldr_x(Reg::X9, Reg::X21, Self::reg_disp(a) + PAYLOAD_OFFSET);
            self.asm
                .ldr_x(Reg::X10, Reg::X21, Self::reg_disp(b) + PAYLOAD_OFFSET);
            if is_shr {
                self.asm.asrv_r64(Reg::X9, Reg::X9, Reg::X10);
            } else {
                self.asm.lslv_r64(Reg::X9, Reg::X9, Reg::X10);
            }
            if td == IrType::I32 {
                self.asm.sxtw(Reg::X9, Reg::X9);
            }
            self.store_slot_reg(dst, value_tag::I64, Reg::X9);
        } else {
            self.call_helper_3u32(helper, dst, a, b);
            self.check_rc();
            self.emit_narrow_int_dst(dst);
        }
    }

    fn emit_bool_binop(&mut self, dst: u32, a: u32, b: u32, is_or: bool, helper: usize) {
        if self.reg_type(a) == IrType::Bool && self.reg_type(b) == IrType::Bool {
            self.asm
                .ldrb(Reg::X9, Reg::X21, Self::reg_disp(a) + PAYLOAD_OFFSET);
            self.asm
                .ldrb(Reg::X10, Reg::X21, Self::reg_disp(b) + PAYLOAD_OFFSET);
            if is_or {
                self.asm.orr_r64(Reg::X9, Reg::X9, Reg::X10);
            } else {
                self.asm.and_r64(Reg::X9, Reg::X9, Reg::X10);
            }
            self.store_slot_reg(dst, value_tag::BOOL, Reg::X9);
        } else {
            self.call_helper_3u32(helper, dst, a, b);
            self.check_rc();
        }
    }

    fn emit_convert(&mut self, dst: u32, src: u32, to_tag: u8) {
        if matches!(self.reg_type(src), IrType::I32 | IrType::I64) {
            let src_off = Self::reg_disp(src) + PAYLOAD_OFFSET;
            match to_tag {
                type_tag::I64 => {
                    self.asm.ldr_x(Reg::X9, Reg::X21, src_off);
                    self.store_slot_reg(dst, value_tag::I64, Reg::X9);
                    return;
                }
                type_tag::I32 => {
                    self.asm.ldr_w(Reg::X9, Reg::X21, src_off);
                    self.asm.sxtw(Reg::X9, Reg::X9);
                    self.store_slot_reg(dst, value_tag::I64, Reg::X9);
                    return;
                }
                type_tag::U32 => {
                    self.asm.ldr_w(Reg::X9, Reg::X21, src_off);
                    self.store_slot_reg(dst, value_tag::I64, Reg::X9);
                    return;
                }
                type_tag::F64 | type_tag::F32 => {
                    self.asm.ldr_x(Reg::X9, Reg::X21, src_off);
                    self.asm.scvtf_d_x(0, Reg::X9);
                    let disp = Self::reg_disp(dst);
                    self.asm.mov_imm32(Reg::X9, u32::from(value_tag::F64));
                    self.asm.str_x(Reg::X9, Reg::X21, disp);
                    self.asm.str_d(0, Reg::X21, disp + PAYLOAD_OFFSET);
                    return;
                }
                _ => {}
            }
        }
        self.call_helper_3u32(self.helpers.convert, dst, src, u32::from(to_tag));
        self.check_rc();
    }

    fn emit_num_cmp(
        &mut self,
        dst: u32,
        a: u32,
        b: u32,
        cc: Cond,
        fcc: Cond,
        helper: usize,
        has_rc: bool,
    ) {
        let ta = self.reg_type(a);
        let tb = self.reg_type(b);
        if matches!(ta, IrType::I32 | IrType::I64) && matches!(tb, IrType::I32 | IrType::I64) {
            self.asm
                .ldr_x(Reg::X9, Reg::X21, Self::reg_disp(a) + PAYLOAD_OFFSET);
            self.asm
                .ldr_x(Reg::X10, Reg::X21, Self::reg_disp(b) + PAYLOAD_OFFSET);
            self.asm.cmp_r64(Reg::X9, Reg::X10);
            self.asm.cset(Reg::X9, cc);
            self.store_slot_reg(dst, value_tag::BOOL, Reg::X9);
        } else if ta == IrType::Char && tb == IrType::Char {
            self.asm
                .ldr_w(Reg::X9, Reg::X21, Self::reg_disp(a) + PAYLOAD_OFFSET);
            self.asm
                .ldr_w(Reg::X10, Reg::X21, Self::reg_disp(b) + PAYLOAD_OFFSET);
            self.asm.cmp_r64(Reg::X9, Reg::X10);
            self.asm.cset(Reg::X9, cc);
            self.store_slot_reg(dst, value_tag::BOOL, Reg::X9);
        } else if !has_rc && ta == IrType::Bool && tb == IrType::Bool {
            self.asm
                .ldrb(Reg::X9, Reg::X21, Self::reg_disp(a) + PAYLOAD_OFFSET);
            self.asm
                .ldrb(Reg::X10, Reg::X21, Self::reg_disp(b) + PAYLOAD_OFFSET);
            self.asm.cmp_r64(Reg::X9, Reg::X10);
            self.asm.cset(Reg::X9, cc);
            self.store_slot_reg(dst, value_tag::BOOL, Reg::X9);
        } else if ta == IrType::F64 && tb == IrType::F64 {
            self.asm
                .ldr_d(0, Reg::X21, Self::reg_disp(a) + PAYLOAD_OFFSET);
            self.asm
                .ldr_d(1, Reg::X21, Self::reg_disp(b) + PAYLOAD_OFFSET);
            self.asm.fcmp_d(0, 1);
            self.asm.cset(Reg::X9, fcc);
            self.store_slot_reg(dst, value_tag::BOOL, Reg::X9);
        } else {
            self.call_helper_3u32(helper, dst, a, b);
            if has_rc {
                self.check_rc();
            }
        }
    }

    fn emit_terminator(&mut self, blk: &IrBlock, block_labels: &[Label]) -> Result<(), String> {
        match blk.terminator {
            IrTerm::RetVoid => {
                self.asm.mov_imm32(Reg::X9, 0);
                self.asm
                    .strb(Reg::X9, Reg::X19, self.layout.jit_frame_has_ret_offset);
                self.asm.mov_imm32(Reg::X0, 0);
                self.asm.b(self.epilogue_lbl);
            }
            IrTerm::RetVal { reg } => {
                let s = Self::reg_disp(reg);
                let ret_off = self.layout.jit_frame_ret_offset;
                self.asm.ldr_x(Reg::X9, Reg::X21, s);
                self.asm.ldr_x(Reg::X10, Reg::X21, s + PAYLOAD_OFFSET);
                self.asm.str_x(Reg::X9, Reg::X19, ret_off);
                self.asm
                    .str_x(Reg::X10, Reg::X19, ret_off + PAYLOAD_OFFSET);
                self.asm.mov_imm32(Reg::X9, 1);
                self.asm
                    .strb(Reg::X9, Reg::X19, self.layout.jit_frame_has_ret_offset);
                self.asm.mov_imm32(Reg::X0, 0);
                self.asm.b(self.epilogue_lbl);
            }
            IrTerm::Br { target } => {
                let t = target as usize;
                let lbl = *block_labels
                    .get(t)
                    .ok_or_else(|| format!("Tier0: invalid Br target {t} in `{}`", self.func_name))?;
                if t <= self.block_idx {
                    self.emit_backedge_safepoint((self.block_idx as u32) + 1, target);
                }
                self.asm.b(lbl);
            }
            IrTerm::BrCond {
                cond,
                true_target,
                false_target,
            } => {
                let tt = true_target as usize;
                let et = false_target as usize;
                let then_lbl = *block_labels.get(tt).ok_or_else(|| {
                    format!("Tier0: invalid BrCond then {tt} in `{}`", self.func_name)
                })?;
                let else_lbl = *block_labels.get(et).ok_or_else(|| {
                    format!("Tier0: invalid BrCond else {et} in `{}`", self.func_name)
                })?;
                let true_back = tt <= self.block_idx;
                let false_back = et <= self.block_idx;
                if self.reg_type(cond) == IrType::Bool {
                    self.asm
                        .ldrb(Reg::X9, Reg::X21, Self::reg_disp(cond) + PAYLOAD_OFFSET);
                    self.asm.cmp_w_imm12(Reg::X9, 0);
                } else {
                    self.call_helper_1u32(self.helpers.get_bool, cond);
                    self.asm.uxtb(Reg::X0, Reg::X0);
                    self.asm.cmp_w_imm12(Reg::X0, 0);
                }
                match (true_back, false_back) {
                    (true, true) => {
                        // Select the OSR target before polling, once per taken edge.
                        let on_false = self.asm.new_label();
                        self.asm.b_cond(Cond::Eq, on_false);
                        self.emit_backedge_safepoint((self.block_idx as u32) + 1, true_target);
                        self.asm.b(then_lbl);
                        self.asm.bind(on_false);
                        self.emit_backedge_safepoint((self.block_idx as u32) + 1, false_target);
                        self.asm.b(else_lbl);
                    }
                    (false, false) => {
                        self.asm.b_cond(Cond::Ne, then_lbl);
                        self.asm.b(else_lbl);
                    }
                    (true, false) => {
                        self.asm.b_cond(Cond::Eq, else_lbl);
                        self.emit_backedge_safepoint((self.block_idx as u32) + 1, true_target);
                        self.asm.b(then_lbl);
                    }
                    (false, true) => {
                        self.asm.b_cond(Cond::Ne, then_lbl);
                        self.emit_backedge_safepoint((self.block_idx as u32) + 1, false_target);
                        self.asm.b(else_lbl);
                    }
                }
            }
            IrTerm::Throw { reg, linear_offset } => {
                self.call_helper_2u32(self.helpers.throw, reg, linear_offset);
                if let Some(catch_lbl) = self.local_throw_catch_label() {
                    self.asm.b(catch_lbl);
                } else {
                    self.asm.mov_imm32(Reg::X0, 1);
                    self.asm.b(self.epilogue_lbl);
                }
            }
        }
        Ok(())
    }
}

#[derive(Clone, Copy)]
enum IntBinOp {
    Add,
    Sub,
    Mul,
    BitAnd,
    BitOr,
    BitXor,
}

#[derive(Clone, Copy)]
enum F64BinOp {
    Add,
    Sub,
    Mul,
    Div,
}
