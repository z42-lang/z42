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
