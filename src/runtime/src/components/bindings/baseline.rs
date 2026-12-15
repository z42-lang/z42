//! Bind Core's borrowed arguments to interpreter frame constructors.
use super::run;
use crate::exec::{args::CallArgs, outcome::ExecOutcome, Engine};
use crate::metadata::{Function, Module};
use crate::vm::VmContext;
use anyhow::Result;
pub(super) use z42_interp::engine::Interpreter;

pub static ENGINE: Interpreter = Interpreter;

impl Engine for Interpreter {
    fn invoke(&self, ctx: &VmContext, module: &Module, func: &Function,
        args: CallArgs<'_>, types: &[String]) -> Result<ExecOutcome> {
        match args {
            CallArgs::Values(v) if types.is_empty() => run::exec_function(ctx, module, func, v),
            CallArgs::Values(v) => run::exec_function_with_type_args(ctx, module, func, v, types),
            CallArgs::Registers { regs, indices } =>
                run::exec_function_from_regs(ctx, module, func, regs, indices, types),
            CallArgs::Receiver { receiver, regs, indices } =>
                run::exec_function_from_receiver_regs(ctx, module, func, &receiver, regs, indices, types),
        }
    }
}

/// The VM owns the lifetime. Only this binding produces and reads the payload.
/// A hand-built function with no loader settings remains unfused.
#[inline]
pub(super) fn tails(func: &Function) -> &[Option<z42_interp::SuperInstr>] {
    let Some(options) = func.fusion_inputs else { return &[] };
    if options.no_fusion { return &[]; }
    func.baseline_plan.get_or_init(|| {
        Box::new(z42_interp::prepare_tails(func, !options.no_typed_fusion, options.fusion_debug))
    }).downcast_ref::<Vec<Option<z42_interp::SuperInstr>>>()
        .expect("baseline plan must belong to the registered interpreter")
}
