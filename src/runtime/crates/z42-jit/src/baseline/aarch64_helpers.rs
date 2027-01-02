//! C-helper ABI marshaling and `BaselineVmBackend` implementation for the AArch64 Tier 0 JIT.

use z42_rs::engine::ir::{AbiStr, IrAuxSite, IrCallSite, IrInsn, IrVCallSite};
use z42_rs::engine::native::frame::JIT_STATUS_SUSPEND;

use super::aarch64_asm::{Cond, Reg};
use super::aarch64_emit::Emitter;
use super::vm_ops::{emit_vm_insn, BaselineVmBackend};
use super::BaselineHelpers;

/// AAPCS64 integer argument registers (arguments 1..8; args 9..12 go to `[sp + 0, 8, 16, 24]`).
const ARG_REGS: [Reg; 8] = [
    Reg::X0,
    Reg::X1,
    Reg::X2,
    Reg::X3,
    Reg::X4,
    Reg::X5,
    Reg::X6,
    Reg::X7,
];

impl<'a> Emitter<'a> {
    /// Call a C helper whose first two arguments are `(frame: X19, ctx: X20)`, followed
    /// by `extra` integer/pointer arguments (up to 10 extra args = 12 total).
    ///
    /// Note: all spilled arguments (positions 9..12) across z42's helper table land on
    /// 8-byte-aligned stack slots `[sp + 0, 8, 16, 24]` under both Linux AAPCS64 and
    /// Apple ARM64 natural-alignment rules.
    pub(super) fn call_frame_helper(&mut self, addr: usize, extra: &[u64]) {
        debug_assert!(extra.len() <= 10, "AArch64 frame supports up to 12 args");
        for (idx, &val) in extra.iter().enumerate() {
            let arg_pos = idx + 2;
            if arg_pos >= 8 {
                let stack_off = ((arg_pos - 8) * 8) as i32;
                self.asm.mov_imm64(Reg::X9, val);
                self.asm.str_x(Reg::X9, Reg::Sp, stack_off);
            }
        }
        self.asm.mov_rr(Reg::X0, Reg::X19);
        self.asm.mov_rr(Reg::X1, Reg::X20);
        for (idx, &val) in extra.iter().take(6).enumerate() {
            self.asm.mov_imm64(ARG_REGS[idx + 2], val);
        }
        self.asm.call_abs(addr);
    }

    #[inline]
    pub(super) fn call_helper_0(&mut self, addr: usize) {
        self.asm.mov_rr(Reg::X0, Reg::X19);
        self.asm.mov_rr(Reg::X1, Reg::X20);
        self.asm.call_abs(addr);
    }

    #[inline]
    pub(super) fn call_helper_1u32(&mut self, addr: usize, a: u32) {
        self.asm.mov_rr(Reg::X0, Reg::X19);
        self.asm.mov_rr(Reg::X1, Reg::X20);
        self.asm.mov_imm32(Reg::X2, a);
        self.asm.call_abs(addr);
    }

    #[inline]
    pub(super) fn call_helper_2u32(&mut self, addr: usize, a: u32, b: u32) {
        self.asm.mov_rr(Reg::X0, Reg::X19);
        self.asm.mov_rr(Reg::X1, Reg::X20);
        self.asm.mov_imm32(Reg::X2, a);
        self.asm.mov_imm32(Reg::X3, b);
        self.asm.call_abs(addr);
    }

    #[inline]
    pub(super) fn call_helper_3u32(&mut self, addr: usize, a: u32, b: u32, c: u32) {
        self.asm.mov_rr(Reg::X0, Reg::X19);
        self.asm.mov_rr(Reg::X1, Reg::X20);
        self.asm.mov_imm32(Reg::X2, a);
        self.asm.mov_imm32(Reg::X3, b);
        self.asm.mov_imm32(Reg::X4, c);
        self.asm.call_abs(addr);
    }

    /// Check `u8` helper return code in `w0`: if nonzero, branch to the block's cold
    /// catch landing pad (if covered by any `try` region) or directly to `epilogue_lbl`.
    #[inline]
    pub(super) fn check_rc(&mut self) {
        let target = self.catch_or_epilogue_label();
        self.asm.uxtb(Reg::X0, Reg::X0);
        self.asm.cmp_w_imm12(Reg::X0, 0);
        self.asm.b_cond(Cond::Ne, target);
    }

    /// Check `i32` helper return code in `w0` (used by `jit_static_get`/`jit_static_set`).
    fn check_i32_rc(&mut self) {
        if self.cur_block_has_handlers {
            let target = self.catch_or_epilogue_label();
            self.asm.cmp_w_imm12(Reg::X0, 0);
            self.asm.b_cond(Cond::Ne, target);
        } else {
            let ok_lbl = self.asm.new_label();
            self.asm.cmp_w_imm12(Reg::X0, 0);
            self.asm.b_cond(Cond::Eq, ok_lbl);
            self.asm.mov_imm32(Reg::X0, 1);
            self.asm.b(self.epilogue_lbl);
            self.asm.bind(ok_lbl);
        }
    }

    /// Check `u8` return code from a call site (`Call`, `VCall`, `CallIndirect`, `Builtin`,
    /// `CallNative`). If `w0 == JIT_STATUS_SUSPEND` (`2`), capture the direct suspend frame
    /// before returning; otherwise branch to the block's cold catch pad (or `epilogue_lbl`).
    fn check_call_site_rc(&mut self, dst: u32) {
        let ok_lbl = self.asm.new_label();
        let non_suspend_target = self.catch_or_epilogue_label();
        self.asm.uxtb(Reg::X0, Reg::X0);
        self.asm.cmp_w_imm12(Reg::X0, 0);
        self.asm.b_cond(Cond::Eq, ok_lbl);
        self.asm.cmp_w_imm12(Reg::X0, u16::from(JIT_STATUS_SUSPEND));
        self.asm.b_cond(Cond::Ne, non_suspend_target);
        self.call_helper_3u32(
            self.helpers.capture_direct_suspend,
            self.block_idx as u32,
            self.local_i as u32,
            dst,
        );
        self.asm.b(self.epilogue_lbl);
        self.asm.bind(ok_lbl);
    }

    pub(super) fn emit_vm_insn(&mut self, insn: &IrInsn) -> Result<(), String> {
        emit_vm_insn(self, insn)
    }
}

impl<'a> BaselineVmBackend for Emitter<'a> {
    fn func_name(&self) -> &str {
        self.func_name
    }
    fn call_sites(&self) -> &[IrCallSite] {
        self.call_sites
    }
    fn vcall_sites(&self) -> &[IrVCallSite] {
        self.vcall_sites
    }
    fn aux_sites(&self) -> &[IrAuxSite] {
        self.aux_sites
    }
    fn strs(&self) -> &[AbiStr] {
        self.strs
    }
    fn helpers(&self) -> &BaselineHelpers {
        self.helpers
    }
    fn current_linear_offset(&self) -> u32 {
        Emitter::current_linear_offset(self)
    }
    fn call_frame_helper(&mut self, addr: usize, extra: &[u64]) {
        Emitter::call_frame_helper(self, addr, extra);
    }
    fn call_helper_2u32(&mut self, addr: usize, a: u32, b: u32) {
        Emitter::call_helper_2u32(self, addr, a, b);
    }
    fn call_helper_3u32(&mut self, addr: usize, a: u32, b: u32, c: u32) {
        Emitter::call_helper_3u32(self, addr, a, b, c);
    }
    fn check_rc(&mut self) {
        Emitter::check_rc(self);
    }
    fn check_i32_rc(&mut self) {
        Emitter::check_i32_rc(self);
    }
    fn check_call_site_rc(&mut self, dst: u32) {
        Emitter::check_call_site_rc(self, dst);
    }
}
