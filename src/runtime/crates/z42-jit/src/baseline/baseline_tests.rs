//! Unit tests for Tier 0 baseline code pool reclamation and native code emission.

use std::sync::Arc;

use super::pool::Tier0CodePool;

struct ExecGuard<'a>(&'a Tier0CodePool);

impl Drop for ExecGuard<'_> {
    fn drop(&mut self) {
        self.0.exit_exec_raw();
    }
}

impl Tier0CodePool {
    fn enter_exec(&self) -> ExecGuard<'_> {
        self.enter_exec_raw();
        ExecGuard(self)
    }
}

fn emit_ret_const(val: u32) -> Vec<u8> {
    #[cfg(target_arch = "x86_64")]
    {
        use super::x86_64_asm::{Asm, Reg};
        let mut asm = Asm::with_capacity(16);
        if val == 0 {
            asm.xor_zero(Reg::Rax);
        } else {
            asm.mov_r32_imm(Reg::Rax, val);
        }
        asm.ret();
        asm.finish().expect("assemble x86_64 ret")
    }
    #[cfg(target_arch = "aarch64")]
    {
        use super::aarch64_asm::{Asm, Reg};
        let mut asm = Asm::with_capacity(16);
        asm.bti_c();
        asm.mov_imm32(Reg::X0, val);
        asm.ret();
        asm.finish().expect("assemble aarch64 ret")
    }
}

#[test]
fn tier0_pool_reclaims_slab_immediately_when_idle() {
    let pool = Tier0CodePool::new();
    let code = emit_ret_const(42);

    let (ptr, handle) = pool.emit_raw(&code).expect("alloc tier0");
    let stats_live = pool.stats();
    assert_eq!(stats_live.live_slabs, 1);
    assert_eq!(stats_live.retired_slabs, 0);
    assert_eq!(stats_live.reclaimed_slabs, 0);

    // Execute the emitted native code under an execution guard.
    let val = {
        let _guard = pool.enter_exec();
        let f: extern "C" fn() -> u32 = unsafe { core::mem::transmute(ptr) };
        f()
    };
    assert_eq!(val, 42);

    // Release the only function on the slab while no execution is active -> immediate unmap.
    pool.release(handle);
    let stats_after = pool.stats();
    assert_eq!(stats_after.live_slabs, 0);
    assert_eq!(stats_after.retired_slabs, 0);
    assert_eq!(stats_after.reclaimed_slabs, 1);
    assert!(stats_after.reclaimed_bytes >= 16 * 1024);
}

#[test]
fn tier0_pool_defers_reclamation_until_active_exec_guard_drops() {
    let pool = Arc::new(Tier0CodePool::new());
    let code = emit_ret_const(7);

    let (ptr, handle) = pool.emit_raw(&code).expect("alloc tier0");

    // Simulate an in-flight Tier 0 call when Tier 2 finishes upgrading and releases Tier 0.
    let guard = pool.enter_exec();
    pool.release(handle);

    let mid = pool.stats();
    assert_eq!(mid.live_slabs, 0, "slab should have left the live pool");
    assert_eq!(mid.retired_slabs, 1, "slab must remain mapped while active_execs > 0");
    assert_eq!(mid.reclaimed_slabs, 0, "must not unmap while Tier 0 frame is executing");

    // The in-flight frame can still safely execute code on the retired slab!
    let f: extern "C" fn() -> u32 = unsafe { core::mem::transmute(ptr) };
    assert_eq!(f(), 7);

    // Dropping the last active guard immediately reclaims the retired slab.
    drop(guard);
    let after = pool.stats();
    assert_eq!(after.retired_slabs, 0);
    assert_eq!(after.reclaimed_slabs, 1);
    assert!(after.reclaimed_bytes >= 16 * 1024);
}

#[test]
fn tier0_pool_keeps_slab_live_until_all_functions_upgraded() {
    let pool = Tier0CodePool::new();
    let code = emit_ret_const(0);

    let (_, h1) = pool.emit_raw(&code).expect("alloc 1");
    let (_, h2) = pool.emit_raw(&code).expect("alloc 2");
    assert_eq!(pool.stats().live_slabs, 1, "two tiny functions share one 16 KiB slab");

    pool.release(h1);
    let mid = pool.stats();
    assert_eq!(mid.live_slabs, 1, "slab still has 1 live function");
    assert_eq!(mid.reclaimed_slabs, 0);

    pool.release(h2);
    let after = pool.stats();
    assert_eq!(after.live_slabs, 0);
    assert_eq!(after.retired_slabs, 0);
    assert_eq!(after.reclaimed_slabs, 1);
}

#[cfg(target_arch = "x86_64")]
#[test]
fn x86_64_asm_branch_and_arith_loop() {
    use super::x86_64_asm::{Asm, Cond, Reg};
    use super::x86_64_helpers::ARG_REGS;

    let pool = Tier0CodePool::new();
    // Compute sum(1..=n) in native C ABI (`extern "C" fn(n: i64) -> i64`):
    // ARG_REGS[0] = n (Rdi on SysV, Rcx on Win64), Rax = acc (0), R8 = i (1).
    let mut asm = Asm::with_capacity(64);
    let loop_lbl = asm.new_label();
    let done_lbl = asm.new_label();
    asm.xor_zero(Reg::Rax);
    asm.mov_r32_imm(Reg::R8, 1);
    asm.bind(loop_lbl);
    asm.cmp_r64(Reg::R8, ARG_REGS[0]);
    asm.jcc(Cond::G, done_lbl);
    asm.add_r64(Reg::Rax, Reg::R8);
    asm.mov_r32_imm(Reg::R9, 1);
    asm.add_r64(Reg::R8, Reg::R9);
    asm.jmp(loop_lbl);
    asm.bind(done_lbl);
    asm.ret();

    let code = asm.finish().expect("assemble loop");
    let (ptr, handle) = pool.emit_raw(&code).expect("alloc");
    {
        let _guard = pool.enter_exec();
        let sum_fn: extern "C" fn(i64) -> i64 = unsafe { core::mem::transmute(ptr) };
        assert_eq!(sum_fn(0), 0);
        assert_eq!(sum_fn(10), 55);
        assert_eq!(sum_fn(100), 5050);
    }
    pool.release(handle);
    assert_eq!(pool.stats().reclaimed_slabs, 1);
}

#[cfg(target_arch = "aarch64")]
#[test]
fn aarch64_asm_branch_and_arith_loop() {
    use super::aarch64_asm::{Asm, Cond, Reg};

    let pool = Tier0CodePool::new();
    // Compute sum(1..=n) in AAPCS64 (`extern "C" fn(n: i64) -> i64`):
    // X0 = n -> moved to X1; X0 = acc (0), X9 = i (1), X10 = 1.
    let mut asm = Asm::with_capacity(64);
    let loop_lbl = asm.new_label();
    let done_lbl = asm.new_label();
    asm.bti_c();
    asm.mov_rr(Reg::X1, Reg::X0);
    asm.mov_imm32(Reg::X0, 0);
    asm.mov_imm32(Reg::X9, 1);
    asm.mov_imm32(Reg::X10, 1);
    asm.bind(loop_lbl);
    asm.cmp_r64(Reg::X9, Reg::X1);
    asm.b_cond(Cond::Gt, done_lbl);
    asm.add_r64(Reg::X0, Reg::X0, Reg::X9);
    asm.add_r64(Reg::X9, Reg::X9, Reg::X10);
    asm.b(loop_lbl);
    asm.bind(done_lbl);
    asm.ret();

    let code = asm.finish().expect("assemble aarch64 loop");
    let (ptr, handle) = pool.emit_raw(&code).expect("alloc");
    {
        let _guard = pool.enter_exec();
        let sum_fn: extern "C" fn(i64) -> i64 = unsafe { core::mem::transmute(ptr) };
        assert_eq!(sum_fn(0), 0);
        assert_eq!(sum_fn(10), 55);
        assert_eq!(sum_fn(100), 5050);
    }
    pool.release(handle);
    assert_eq!(pool.stats().reclaimed_slabs, 1);
}

#[test]
fn aarch64_asm_encodes_core_opcodes_and_patches_branches() {
    use super::aarch64_asm::{Asm, Cond, Reg};

    let words = |bytes: &[u8]| -> Vec<u32> {
        bytes
            .chunks_exact(4)
            .map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]]))
            .collect()
    };

    let mut a = Asm::with_capacity(64);
    a.bti_c();
    a.sub_sp_imm12(80);
    a.stp_sp(Reg::Fp, Reg::Lr, 32);
    a.add_reg_sp_imm12(Reg::Fp, 32);
    a.mov_rr(Reg::X19, Reg::X0);
    a.sxtw(Reg::X9, Reg::X9);
    a.uxtb(Reg::X0, Reg::X0);
    a.cset(Reg::X9, Cond::Eq);
    a.ldp_sp(Reg::Fp, Reg::Lr, 32);
    a.add_sp_imm12(80);
    a.ret();

    let code = a.finish().expect("finish core opcodes");
    assert_eq!(
        words(&code),
        vec![
            0xD503_245F, // bti c
            0xD101_43FF, // sub sp, sp, #80
            0xA902_7BFD, // stp x29, x30, [sp, #32]
            0x9100_83FD, // add x29, sp, #32
            0xAA00_03F3, // mov x19, x0
            0x9340_7D29, // sxtw x9, w9
            0x5300_1C00, // uxtb w0, w0
            0x9A9F_17E9, // cset x9, eq
            0xA942_7BFD, // ldp x29, x30, [sp, #32]
            0x9101_43FF, // add sp, sp, #80
            0xD65F_03C0, // ret
        ]
    );

    let mut b = Asm::with_capacity(32);
    let top = b.new_label();
    let done = b.new_label();
    b.bind(top);
    b.cmp_w_imm12(Reg::X0, 0);
    b.b_cond(Cond::Eq, done); // +2 insns
    b.b(top); // -2 insns
    b.bind(done);
    b.ret();

    let bcode = b.finish().expect("finish branches");
    assert_eq!(
        words(&bcode),
        vec![
            0x7100_001F, // cmp w0, #0
            0x5400_0040, // b.eq +8
            0x17FF_FFFE, // b -8
            0xD65F_03C0, // ret
        ]
    );

    let mut fp = Asm::with_capacity(40);
    fp.lslv_r64(Reg::X9, Reg::X9, Reg::X10);
    fp.asrv_r64(Reg::X9, Reg::X9, Reg::X10);
    fp.ldr_d(0, Reg::X21, 8);
    fp.ldr_d(1, Reg::X21, 24);
    fp.fadd_d(0, 0, 1);
    fp.fsub_d(0, 0, 1);
    fp.fmul_d(0, 0, 1);
    fp.fdiv_d(0, 0, 1);
    fp.fneg_d(0, 0);
    fp.fcmp_d(0, 1);
    fp.cset(Reg::X9, Cond::Mi);
    fp.scvtf_d_x(0, Reg::X9);
    fp.str_d(0, Reg::X21, 40);

    let fpcode = fp.finish().expect("finish fp/shift");
    assert_eq!(
        words(&fpcode),
        vec![
            0x9ACA_2129, // lslv x9, x9, x10
            0x9ACA_2929, // asrv x9, x9, x10
            0xFD40_06A0, // ldr d0, [x21, #8]
            0xFD40_0EA1, // ldr d1, [x21, #24]
            0x1E61_2800, // fadd d0, d0, d1
            0x1E61_3800, // fsub d0, d0, d1
            0x1E61_0800, // fmul d0, d0, d1
            0x1E61_1800, // fdiv d0, d0, d1
            0x1E61_4000, // fneg d0, d0
            0x1E61_2000, // fcmp d0, d1
            0x9A9F_57E9, // cset x9, mi
            0x9E62_0120, // scvtf d0, x9
            0xFD00_16A0, // str d0, [x21, #40]
        ]
    );
}

#[cfg(target_arch = "x86_64")]
#[test]
fn x86_64_asm_encodes_cvtsi2sd() {
    use super::x86_64_asm::{Asm, Reg};

    let mut asm = Asm::with_capacity(16);
    asm.cvtsi2sd_xmm0_r64(Reg::Rax);
    asm.cvtsi2sd_xmm0_r64(Reg::R9);
    let code = asm.finish().expect("finish cvtsi2sd");
    assert_eq!(
        code,
        vec![
            0xF2, 0x48, 0x0F, 0x2A, 0xC0, // cvtsi2sd xmm0, rax
            0xF2, 0x49, 0x0F, 0x2A, 0xC1, // cvtsi2sd xmm0, r9
        ]
    );
}
