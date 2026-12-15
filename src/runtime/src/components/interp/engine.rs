//! The interpreter requests a rooted activation through its host interface.
use crate::exec::{engine::Core, outcome::ExecOutcome};
use crate::metadata::{Function, Module};
use crate::object::Value;
use crate::vm::VmContext;
use anyhow::Result;
pub(super) use z42_interp::engine::Interpreter;

pub static ENGINE: Interpreter = Interpreter;

impl z42_interp::engine::InterpreterHost for Core {
    fn plain(ctx: &VmContext, module: &Module, func: &Function, values: &[Value]) -> Result<ExecOutcome> {
        super::run::exec_function(ctx, module, func, values)
    }

    fn generic(ctx: &VmContext, module: &Module, func: &Function, values: &[Value],
        types: &[String]) -> Result<ExecOutcome> {
        super::run::exec_function_with_type_args(ctx, module, func, values, types)
    }

    fn registers(ctx: &VmContext, module: &Module, func: &Function, regs: &[Value],
        indices: &[u32], types: &[String]) -> Result<ExecOutcome> {
        super::run::exec_function_from_regs(ctx, module, func, regs, indices, types)
    }

    fn receiver(ctx: &VmContext, module: &Module, func: &Function, receiver: &Value,
        regs: &[Value], indices: &[u32], types: &[String]) -> Result<ExecOutcome> {
        super::run::exec_function_from_receiver_regs(ctx, module, func, receiver, regs, indices, types)
    }
}
