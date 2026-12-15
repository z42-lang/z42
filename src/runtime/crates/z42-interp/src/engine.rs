//! Bytecode execution policy. The host supplies the instruction and safepoint callbacks.
use crate::{dispatch_range, SuperInstr};
use z42_zpkg::ir::{BasicBlock, Instruction};

pub struct Interpreter;

/// An early instruction exit skips the terminator, even if the host subsequently
/// catches the exception and transfers to a different block.
pub enum BlockStep<'a, V> {
    Exit(V),
    Tail { offset: usize, fused: Option<&'a SuperInstr> },
}

#[inline(always)]
pub fn instructions<'a, const DEBUG: bool, V, E>(
    block: &BasicBlock, tails: &'a [Option<SuperInstr>], index: usize, start: usize,
    mut step: impl FnMut(usize, &Instruction) -> Result<Option<V>, E>,
) -> Result<BlockStep<'a, V>, (usize, E)> {
    let (range, fused) = dispatch_range::<DEBUG>(block, tails, index, start);
    let first = range.start;
    let end = range.end;
    for (offset, instruction) in block.instructions[range].iter().enumerate() {
        let pc = first + offset;
        if let Some(exit) = step(pc, instruction).map_err(|error| (pc, error))? {
            return Ok(BlockStep::Exit(exit));
        }
    }
    Ok(BlockStep::Tail { offset: end, fused })
}

/// Poll after committing branch operands. A successful handoff finishes this
/// activation without changing its suspended bytecode position.
#[inline(always)]
pub fn branch<T>(block: &mut usize, target: usize, poll: impl FnOnce() -> Option<T>) -> Option<T> {
    if target <= *block {
        if let Some(done) = poll() {
            return Some(done);
        }
    }
    *block = target;
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_backedges_poll_and_handoff_preserves_the_source() {
        let mut pc = 1;
        assert_eq!(branch::<u8>(&mut pc, 5, || panic!("forward")), None);
        assert_eq!(pc, 5);
        assert_eq!(branch(&mut pc, 5, || Some(1)), Some(1));
        assert_eq!(branch(&mut pc, 2, || Some(2)), Some(2));
        assert_eq!(pc, 5);
        assert_eq!(branch::<u8>(&mut pc, 2, || None), None);
        assert_eq!(pc, 2);
    }
}

/// Specialize a resolved call before allocating its bytecode frame. A generic
/// call needs its method bindings, so only the optimizing tier may take it.
/// A handled exception is a hit too. Only a miss falls through to the caller.
#[inline(always)]
pub fn specialize<F, R>(
    frame: &mut F, method_args: &[String], callee: Option<usize>,
    read: impl FnOnce(&mut F) -> Option<R>,
    fold: impl FnOnce(&mut F) -> Option<R>,
    tier: impl FnOnce(&mut F, usize) -> Option<R>,
) -> Option<R> {
    if method_args.is_empty() {
        if let Some(result) = read(frame) { return Some(result); }
        if let Some(result) = fold(frame) { return Some(result); }
    }
    tier(frame, callee?)
}

#[cfg(test)]
mod call_tests {
    use super::specialize;

    #[test]
    fn generic_arguments_reach_the_tier_without_shortcuts() {
        let outcome = specialize(&mut (), &["T".into()], Some(7),
            |_| panic!("reader loses types"), |_| panic!("fold loses types"), |_, id| Some(id));
        assert_eq!(outcome, Some(7));
    }

    #[test]
    fn handled_errors_never_reexecute_and_misses_do_not_require_an_id() {
        let mut calls = Vec::new();
        let outcome = specialize(&mut calls, &[], Some(4),
            |v| { v.push(1); None }, |v| { v.push(2); Some(Err::<(), _>(5)) },
            |_, _| panic!("already threw"));
        assert_eq!(calls, [1, 2]);
        assert_eq!(outcome, Some(Err(5)));
        assert_eq!(specialize(&mut (), &[], None, |_| Some(3), |_| panic!(), |_, _| panic!()), Some(3));
        assert_eq!(specialize(&mut (), &[], None, |_| None, |_| None, |_, _| panic!()), None::<u8>);
    }
}
