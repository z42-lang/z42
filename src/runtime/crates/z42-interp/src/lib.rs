//! Interpreter execution plans and control flow over decoded bytecode.
#![deny(unsafe_code)]
#[cfg(any(test, feature = "driver"))]
#[allow(unsafe_code)]
pub mod driver;
pub mod engine;
pub mod activation;
pub mod dispatch;
pub mod frame;
pub mod resume;
pub mod unwind;


#[cfg(any(test, feature = "dynamic"))]
#[allow(unsafe_code)]
mod component;

/// A continuation may begin halfway through a block. Every subsequent
/// transfer, including a backedge to that same block, starts at instruction 0.
/// Keep a single loop per step type for entry and resume. The block callback
/// can inline into that loop without duplicating it in the frame constructors.
#[cfg_attr(not(debug_assertions), inline(never))]
pub fn dispatch<T>(
    mut block: usize, mut offset: usize, mut step: impl FnMut(usize, usize) -> Result<usize, T>,
) -> T {
    loop {
        match step(block, offset) {
            Ok(next) => block = next,
            Err(done) => return done,
        }
        offset = 0;
    }
}

/// Bound each component round trip without skipping any block's polling,
/// debugger, exception or suspension handling. A backedge is a normal transfer.
#[inline(always)]
pub fn dispatch_slice<T>(
    mut block: usize, mut offset: usize, mut step: impl FnMut(usize, usize) -> Result<usize, T>,
) -> Result<usize, T> {
    for _ in 0..64 {
        block = step(block, offset)?;
        offset = 0;
    }
    Ok(block)
}

mod control;
pub use control::{decode_exit, BlockExit};

use z42_zpkg::ir::{BasicBlock, BranchTargets, CmpOp, Instruction, Reg, Terminator};
use z42_zpkg::IrType;

/// Keep one slot per block, even if a hand-built function lacks resolved targets.
pub fn plan_tails(
    blocks: &[BasicBlock],
    targets: &[BranchTargets],
    reg_types: &[IrType],
    typing_enabled: bool,
) -> Vec<Option<SuperInstr>> {
    blocks.iter().enumerate().map(|(i, block)| {
        SuperInstr::recognize(block, targets.get(i)?, reg_types, typing_enabled)
    }).collect()
}

/// Original instruction indices to dispatch before the (possibly fused) tail.
/// A partial resume runs the raw suffix, even when it starts at the terminator.
/// Debugger probes must see every instruction, including the fusion candidate.
#[inline(always)]
pub fn dispatch_range<'a, const DEBUG: bool>(
    block: &BasicBlock,
    tails: &'a [Option<SuperInstr>],
    block_idx: usize,
    start: usize,
) -> (std::ops::Range<usize>, Option<&'a SuperInstr>) {
    let fused = if DEBUG || start != 0 {
        None
    } else {
        tails.get(block_idx).and_then(Option::as_ref)
    };
    let end = block.instructions.len() - usize::from(fused.is_some());
    (start.min(end)..end, fused)
}

/// A fused block-tail super-instruction. Extend with new variants as rules grow.
#[derive(Debug, Clone)]
pub enum SuperInstr {
    /// A statically integer Add followed by a resolved, unconditional branch.
    AddBr { dst: Reg, a: Reg, b: Reg, target: usize },
    /// Block's last instruction is `cmp dst, a, b` and its terminator is
    /// `BrCond(dst)`. Fused execution: evaluate the comparison and jump to
    /// `t_blk`/`f_blk` directly, skipping the separate `BrCond` dispatch + the
    /// bool re-read. `dst` is still written so unrelated readers are unaffected.
    ///
    /// Integer metadata selects a fast comparison when the runtime operands
    /// are also integers. Other values use the host comparison rules.
    ///
    /// fix-u64-semantics: `unsigned` is set when either operand is statically
    /// `U64` — both typed and dynamic comparisons use that domain (mirrors the
    /// standalone handlers' `scalar::pair_u64` dispatch; without it a fused
    /// `while (hi > limit)` loop would silently bypass the unsigned fix).
    CmpBr {
        op: CmpOp,
        a: Reg,
        b: Reg,
        dst: Reg,
        t_blk: usize,
        f_blk: usize,
        typed: bool,
        unsigned: bool,
    },
}

impl SuperInstr {
    /// Recognizer rule table. `targets` is the block's pre-resolved branch targets
    /// (must be index-resolved — fusion is skipped for label-fallback blocks, which
    /// are cold/hand-built). `reg_types` is the function's per-register static type
    /// table (empty when unavailable → all fusions stay untyped). Returns the fused
    /// tail or `None`.
    pub fn recognize(block: &BasicBlock, targets: &BranchTargets, reg_types: &[IrType], typing_enabled: bool) -> Option<SuperInstr> {
        // ── rule: cmp + BrCond → CmpBr ──────────────────────────────────────
        if let (Terminator::BrCond { cond, .. }, BranchTargets::BrCond(t, f)) =
            (&block.terminator, targets)
        {
            if let Some((op, dst, a, b)) = as_cmp(block.instructions.last()?) {
                if dst == *cond {
                    // All integer widths use the same register representation.
                    // The activation checks both values before comparing.
                    //
                    // `typing_enabled` is the `Z42_NO_TYPED_FUSION` A/B knob
                    // (parallel to `Z42_NO_FUSION`), read once at load — forces the
                    // untyped path so the typed win can be measured on the same
                    // binary without a rebuild.
                    let typed = typing_enabled && is_int(reg_types, a) && is_int(reg_types, b);
                    // Disabling typed loads must not change the comparison domain.
                    let unsigned = is_u64(reg_types, a) || is_u64(reg_types, b);
                    return Some(SuperInstr::CmpBr { op, a, b, dst, t_blk: *t, f_blk: *f, typed, unsigned });
                }
            }
        }
        if let (Terminator::Br { .. }, BranchTargets::Br(target), Some(Instruction::Add { dst, a, b })) =
            (&block.terminator, targets, block.instructions.last())
        {
            if typing_enabled && is_int(reg_types, *a) && is_int(reg_types, *b) {
                return Some(SuperInstr::AddBr { dst: *dst, a: *a, b: *b, target: *target });
            }
        }
        None
    }
}

/// True iff `reg_types[r]` is an integer type (I8..U64) — all stored as
/// `Value::I64` at runtime (out-of-range / unavailable → false).
#[inline]
fn is_int(reg_types: &[IrType], r: Reg) -> bool {
    reg_types.get(r as usize).copied().map(|t| t.is_integer()).unwrap_or(false)
}

/// fix-u64-semantics: `reg_types[r]` 静态为 `U64`（判据与
/// `exec::ops::scalar::reg_is_u64` 同源；融合计划只依赖静态 IR）。
#[inline]
fn is_u64(reg_types: &[IrType], r: Reg) -> bool {
    reg_types.get(r as usize).copied() == Some(IrType::U64)
}

/// If `ins` is a comparison, return `(op, dst, a, b)` (all `Reg` = `u32`).
fn as_cmp(ins: &Instruction) -> Option<(CmpOp, Reg, Reg, Reg)> {
    match ins {
        Instruction::Lt { dst, a, b } => Some((CmpOp::Lt, *dst, *a, *b)),
        Instruction::Le { dst, a, b } => Some((CmpOp::Le, *dst, *a, *b)),
        Instruction::Gt { dst, a, b } => Some((CmpOp::Gt, *dst, *a, *b)),
        Instruction::Ge { dst, a, b } => Some((CmpOp::Ge, *dst, *a, *b)),
        Instruction::Eq { dst, a, b } => Some((CmpOp::Eq, *dst, *a, *b)),
        Instruction::Ne { dst, a, b } => Some((CmpOp::Ne, *dst, *a, *b)),
        _ => None,
    }
}

#[cfg(test)]
mod fusion_tests;

#[cfg(test)]
mod control_tests;

/// Called on first execution, after the host has resolved branch targets.
#[cold]
pub fn prepare_tails(body: &z42_zpkg::ir::Function, typed: bool, debug: bool) -> Vec<Option<SuperInstr>> {
    let out = plan_tails(&body.blocks, &body.branch_targets, &body.reg_types, typed);
    if debug {
        let n = out.iter().flatten().count();
        let typed = out.iter().filter(|o| matches!(o, Some(SuperInstr::CmpBr { typed: true, .. }))).count();
        let adds = out.iter().filter(|o| matches!(o, Some(SuperInstr::AddBr { .. }))).count();
        if n > 0 { eprintln!("[FUSION] {} of {} blocks fused (CmpBr: {} typed i64; AddBr: {})", n, out.len(), typed, adds); }
    }
    out
}
