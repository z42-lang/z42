//! Unit tests for Tier 0 baseline code pool reclamation and x86_64 code emission.

use std::sync::Arc;

use super::pool::Tier0CodePool;
use super::x86_64_asm::{Asm, Cond, Reg};

#[test]
fn tier0_pool_reclaims_slab_immediately_when_idle() {
    let pool = Tier0CodePool::new();
    let mut asm = Asm::with_capacity(16);
    asm.mov_r32_imm(Reg::Rax, 42);
    asm.ret();
    let code = asm.finish().expect("assemble simple ret");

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
    let mut asm = Asm::with_capacity(16);
    asm.mov_r32_imm(Reg::Rax, 7);
    asm.ret();
    let code = asm.finish().expect("assemble");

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
    let mut asm = Asm::with_capacity(16);
    asm.xor_zero(Reg::Rax);
    asm.ret();
    let code = asm.finish().expect("assemble");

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

#[test]
fn x86_64_asm_branch_and_arith_loop() {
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
