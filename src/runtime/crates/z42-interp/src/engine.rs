//! Select an activation shape without materializing a temporary argument vector.
use z42_engine::{CallArgs, Engine, Host, Outcome};

pub struct Interpreter;

pub trait InterpreterHost: Host {
    fn plain(ctx: &Self::Context, module: &Self::Module, func: &Self::Function,
        values: &[Self::Value]) -> Outcome<Self>;
    fn generic(ctx: &Self::Context, module: &Self::Module, func: &Self::Function,
        values: &[Self::Value], types: &[Self::TypeArg]) -> Outcome<Self>;
    fn registers(ctx: &Self::Context, module: &Self::Module, func: &Self::Function,
        regs: &[Self::Value], indices: &[u32], types: &[Self::TypeArg]) -> Outcome<Self>;
    fn receiver(ctx: &Self::Context, module: &Self::Module, func: &Self::Function,
        receiver: &Self::Value, regs: &[Self::Value], indices: &[u32],
        types: &[Self::TypeArg]) -> Outcome<Self>;
}

impl<H: InterpreterHost> Engine<H> for Interpreter {
    #[inline]
    fn invoke(&self, ctx: &H::Context, module: &H::Module, func: &H::Function,
        args: CallArgs<'_, H::Value>, types: &[H::TypeArg]) -> Outcome<H> {
        match args {
            CallArgs::Values(v) if types.is_empty() => H::plain(ctx, module, func, v),
            CallArgs::Values(v) => H::generic(ctx, module, func, v, types),
            CallArgs::Registers { regs, indices } => H::registers(ctx, module, func, regs, indices, types),
            CallArgs::Receiver { receiver, regs, indices } =>
                H::receiver(ctx, module, func, &receiver, regs, indices, types),
        }
    }
}

use crate::{dispatch_range, SuperInstr};
use z42_zpkg::ir::{BasicBlock, Instruction};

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
