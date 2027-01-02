//! C-helper ABI marshaling and `BaselineVmBackend` implementation for the x86_64 Tier 0 JIT.

use z42_rs::engine::ir::{AbiStr, IrAuxSite, IrCallSite, IrInsn, IrVCallSite};
use z42_rs::engine::native::frame::JIT_STATUS_SUSPEND;

use super::vm_ops::{emit_vm_insn, BaselineVmBackend};
use super::x86_64_asm::{Cond, Reg};
use super::x86_64_emit::Emitter;
use super::BaselineHelpers;

/// Integer argument registers for C helper calls (`SysV AMD64` vs `Windows x64`).
#[cfg(not(windows))]
pub(super) const ARG_REGS: [Reg; 6] = [Reg::Rdi, Reg::Rsi, Reg::Rdx, Reg::Rcx, Reg::R8, Reg::R9];
#[cfg(windows)]
pub(super) const ARG_REGS: [Reg; 4] = [Reg::Rcx, Reg::Rdx, Reg::R8, Reg::R9];

/// Stack offset of the first spilled helper argument (`0` on SysV, `32` after Win64 shadow space).
#[cfg(not(windows))]
const STACK_ARG_BASE: i32 = 0;
#[cfg(windows)]
const STACK_ARG_BASE: i32 = 32;

impl<'a> Emitter<'a> {
    /// Call a C helper whose first two arguments are `(frame: Rbx, ctx: R12)`, followed
    /// by `extra` integer/pointer arguments (up to 10 extra args = 12 total).
    pub(super) fn call_frame_helper(&mut self, addr: usize, extra: &[u64]) {
        debug_assert!(extra.len() <= 10, "stack scratch supports up to 12 args");
        let reg_cap = ARG_REGS.len();
        for (idx, &val) in extra.iter().enumerate() {
            let arg_pos = idx + 2;
            if arg_pos >= reg_cap {
                let stack_off = STACK_ARG_BASE + ((arg_pos - reg_cap) * 8) as i32;
                if (val as i64) >= i32::MIN as i64 && (val as i64) <= i32::MAX as i64 {
                    self.asm.mov_mem64_imm32(Reg::Rsp, stack_off, val as i32);
                } else {
                    self.asm.mov_r64_imm(Reg::Rax, val);
                    self.asm.mov_mem_r64(Reg::Rsp, stack_off, Reg::Rax);
                }
            }
        }
        self.asm.mov_rr(ARG_REGS[0], Reg::Rbx);
        self.asm.mov_rr(ARG_REGS[1], Reg::R12);
        for (idx, &val) in extra.iter().take(reg_cap - 2).enumerate() {
            self.asm.mov_r64_imm(ARG_REGS[idx + 2], val);
        }
        self.asm.call_abs(addr);
    }

    #[inline]
    pub(super) fn call_helper_0(&mut self, addr: usize) {
        self.asm.mov_rr(ARG_REGS[0], Reg::Rbx);
        self.asm.mov_rr(ARG_REGS[1], Reg::R12);
        self.asm.call_abs(addr);
    }

    #[inline]
    pub(super) fn call_helper_1u32(&mut self, addr: usize, a: u32) {
        self.asm.mov_rr(ARG_REGS[0], Reg::Rbx);
        self.asm.mov_rr(ARG_REGS[1], Reg::R12);
        self.asm.mov_r32_imm(ARG_REGS[2], a);
        self.asm.call_abs(addr);
    }

    #[inline]
    pub(super) fn call_helper_2u32(&mut self, addr: usize, a: u32, b: u32) {
        self.asm.mov_rr(ARG_REGS[0], Reg::Rbx);
        self.asm.mov_rr(ARG_REGS[1], Reg::R12);
        self.asm.mov_r32_imm(ARG_REGS[2], a);
        self.asm.mov_r32_imm(ARG_REGS[3], b);
        self.asm.call_abs(addr);
    }

    #[inline]
    pub(super) fn call_helper_3u32(&mut self, addr: usize, a: u32, b: u32, c: u32) {
        #[cfg(windows)]
        {
            self.asm.mov_r32_imm(Reg::Rax, c);
            self.asm.mov_mem_r64(Reg::Rsp, STACK_ARG_BASE, Reg::Rax);
        }
        self.asm.mov_rr(ARG_REGS[0], Reg::Rbx);
        self.asm.mov_rr(ARG_REGS[1], Reg::R12);
        self.asm.mov_r32_imm(ARG_REGS[2], a);
        self.asm.mov_r32_imm(ARG_REGS[3], b);
        #[cfg(not(windows))]
        self.asm.mov_r32_imm(ARG_REGS[4], c);
        self.asm.call_abs(addr);
    }

    /// Check `u8` helper return code in `al`: if nonzero, branch to the block's cold
    /// catch landing pad (if covered by any `try` region) or directly to `epilogue_lbl`.
    #[inline]
    pub(super) fn check_rc(&mut self) {
        let target = self.catch_or_epilogue_label();
        self.asm.test_al();
        self.asm.jcc(Cond::Ne, target);
    }

    /// Check `i32` helper return code in `eax` (used by `jit_static_get`/`jit_static_set`).
    fn check_i32_rc(&mut self) {
        if self.cur_block_has_handlers {
            let target = self.catch_or_epilogue_label();
            self.asm.test_r32(Reg::Rax);
            self.asm.jcc(Cond::Ne, target);
        } else {
            let ok_lbl = self.asm.new_label();
            self.asm.test_r32(Reg::Rax);
            self.asm.jcc(Cond::E, ok_lbl);
            self.asm.mov_r32_imm(Reg::Rax, 1);
            self.asm.jmp(self.epilogue_lbl);
            self.asm.bind(ok_lbl);
        }
    }

    /// Check `u8` return code from a call site (`Call`, `VCall`, `CallIndirect`, `Builtin`,
    /// `CallNative`). If `al == JIT_STATUS_SUSPEND` (`2`), capture the direct suspend frame
    /// before returning; otherwise branch to the block's cold catch pad (or `epilogue_lbl`).
    fn check_call_site_rc(&mut self, dst: u32) {
        let ok_lbl = self.asm.new_label();
        let non_suspend_target = self.catch_or_epilogue_label();
        self.asm.test_al();
        self.asm.jcc(Cond::E, ok_lbl);
        self.asm.cmp_al_imm8(JIT_STATUS_SUSPEND);
        self.asm.jcc(Cond::Ne, non_suspend_target);
        self.call_helper_3u32(
            self.helpers.capture_direct_suspend,
            self.block_idx as u32,
            self.local_i as u32,
            dst,
        );
        self.asm.jmp(self.epilogue_lbl);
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
