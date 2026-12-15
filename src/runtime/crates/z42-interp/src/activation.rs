//! One interpreter activation over a borrowed host frame. All transfers,
//! including resume, pass through the same instruction and terminator loop.
use crate::engine::{branch, instructions, BlockStep};
use crate::{decode_exit, BlockExit, SuperInstr};
use z42_zpkg::ir::{CmpOp, Function, Instruction, Reg};

/// VM services needed during one synchronous activation. Keeping the host
/// generic permits inlining without a virtual call per instruction.
pub trait Host {
    type Value;
    type Outcome;
    type Error;

    fn bad_block(&self, block: usize) -> Self::Error;
    fn locate(&self, error: Self::Error, block: usize, pc: usize) -> Self::Error;
    fn probe(&self, block: usize, pc: usize);
    fn instruction(&mut self, block: usize, pc: usize, op: &Instruction) -> Result<Option<Self::Value>, Self::Error>;
    fn exit(&mut self, block: &mut usize, value: Self::Value) -> Result<Option<Self::Outcome>, Self::Error>;
    fn compare(&self, op: CmpOp, a: Reg, b: Reg, unsigned: bool) -> Result<bool, Self::Error>;
    fn set_bool(&mut self, dst: Reg, value: bool);
    fn get_i64(&self, reg: Reg) -> Option<i64>;
    fn set_i64(&mut self, dst: Reg, value: i64);
    fn condition(&self, reg: Reg) -> Result<bool, Self::Error>;
    fn label(&self, label: &str) -> Result<usize, Self::Error>;
    fn finish(&mut self, result: Option<Reg>) -> Result<Self::Outcome, Self::Error>;
    fn throw(&mut self, block: &mut usize, reg: Reg) -> Result<Option<Self::Outcome>, Self::Error>;
    fn backedge(&mut self, target: usize) -> Option<Result<Self::Outcome, Self::Error>>;
}

type Step<H> = Result<usize, Result<<H as Host>::Outcome, <H as Host>::Error>>;

/// Return a callback usable by either the external driver or local dispatch.
#[inline(always)]
pub fn activation<'a, const DEBUG: bool, H: Host + 'a>(
    body: &'a Function, tails: &'a [Option<SuperInstr>], mut host: H,
) -> impl FnMut(usize, usize) -> Step<H> + 'a {
    #[cfg_attr(not(debug_assertions), inline(always))]
    move |mut block, offset| {
        match execute_block::<DEBUG, H>(body, tails, &mut host, &mut block, offset) {
            Ok(None) => Ok(block),
            Ok(Some(done)) => Err(Ok(done)),
            Err(error) => Err(Err(error)),
        }
    }
}

#[inline(always)]
fn execute_block<const DEBUG: bool, H: Host>(
    body: &Function, tails: &[Option<SuperInstr>], host: &mut H, block: &mut usize, offset: usize,
) -> Result<Option<H::Outcome>, H::Error> {
    let index = *block;
    let current = body.blocks.get(index).ok_or_else(|| host.bad_block(index))?;
    let step = instructions::<DEBUG, _, _>(current, tails, index, offset,
        #[cfg_attr(not(debug_assertions), inline(always))]
        |pc, op| {
            if DEBUG { host.probe(index, pc); }
            host.instruction(index, pc, op)
        });
    let (end, fused) = match step {
        Ok(BlockStep::Exit(value)) => return host.exit(block, value),
        Ok(BlockStep::Tail { offset, fused }) => (offset, fused),
        Err((pc, error)) => return Err(host.locate(error, index, pc)),
    };
    let target = match fused {
        Some(&SuperInstr::CmpBr { op, a, b, dst, t_blk, f_blk, typed, unsigned }) => {
            let cond = match typed.then(|| host.get_i64(a).zip(host.get_i64(b))).flatten() {
                Some((x, y)) if unsigned => compare_int(op, x as u64, y as u64),
                Some((x, y)) => compare_int(op, x, y),
                None => host.compare(op, a, b, unsigned)?,
            };
            host.set_bool(dst, cond);
            if cond { t_blk } else { f_blk }
        }
        Some(&SuperInstr::AddBr { dst, a, b, target }) => {
            if let (Some(x), Some(y)) = (host.get_i64(a), host.get_i64(b)) {
                host.set_i64(dst, x.wrapping_add(y));
            } else {
                let pc = current.instructions.len() - 1;
                if let Some(value) = retry_add(host, index, pc, &current.instructions[pc])? {
                    return host.exit(block, value);
                }
            }
            target
        }
        None => {
            if DEBUG { host.probe(index, end); }
            match decode_exit(&current.terminator, &body.branch_targets, index,
                |reg| host.condition(reg), |label| host.label(label))? {
                BlockExit::ReturnVoid => return host.finish(None).map(Some),
                BlockExit::Return(reg) => return host.finish(Some(reg)).map(Some),
                BlockExit::Throw(reg) => return host.throw(block, reg),
                BlockExit::Branch(target) => target,
            }
        }
    };
    branch(block, target, || host.backedge(target)).transpose()
}

// Keep the full instruction dispatcher out of the fused integer backedge.
// The fallback still observes the original instruction's exception location.
#[cold]
#[inline(never)]
fn retry_add<H: Host>(
    host: &mut H, block: usize, pc: usize, op: &Instruction,
) -> Result<Option<H::Value>, H::Error> {
    host.instruction(block, pc, op).map_err(|error| host.locate(error, block, pc))
}

#[inline(always)]
fn compare_int<T: Ord>(op: CmpOp, x: T, y: T) -> bool {
    match op {
        CmpOp::Lt => x < y,
        CmpOp::Le => x <= y,
        CmpOp::Gt => x > y,
        CmpOp::Ge => x >= y,
        CmpOp::Eq => x == y,
        CmpOp::Ne => x != y,
    }
}

#[test]
fn integer_branch_uses_the_selected_ordering_and_bit_equality() {
    for (op, signed, unsigned) in [
        (CmpOp::Lt, true, false), (CmpOp::Le, true, false),
        (CmpOp::Gt, false, true), (CmpOp::Ge, false, true),
        (CmpOp::Eq, false, false), (CmpOp::Ne, true, true),
    ] {
        assert_eq!(compare_int(op, -1_i64, 0), signed);
        assert_eq!(compare_int(op, u64::MAX, 0), unsigned);
    }
    assert!(compare_int(CmpOp::Eq, u64::MAX, u64::MAX));
}
