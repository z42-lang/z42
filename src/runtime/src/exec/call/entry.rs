//! Execute a program entry at the managed call boundary.
use crate::gc::ambient::HeapGuard;
use super::outcome::ExecOutcome;
use crate::{metadata::Module, object::Value, vm::VmContext, zpkg::ExecMode};
use anyhow::{Error, anyhow};

pub(crate) enum EntryError {
    ArgMismatch(String),
    Uncaught(String),
    Fatal(String),
    Internal(Error),
}

impl EntryError {
    pub(crate) fn into_diagnostic(self) -> Error {
        match self {
            Self::ArgMismatch(message) | Self::Uncaught(message) | Self::Fatal(message) => {
                Error::msg(message)
            }
            Self::Internal(error) => error,
        }
    }
}

pub(crate) fn invoke_entry(
    ctx: &VmContext,
    module: &Module,
    mode: ExecMode,
    index: usize,
    args: &[Value],
    prepare: impl FnOnce(),
) -> Result<Option<Value>, EntryError> {
    let func = module
        .functions
        .get(index)
        .ok_or_else(|| EntryError::Internal(anyhow!("entry function index out of bounds")))?;
    if args.len() != func.param_count {
        return Err(EntryError::ArgMismatch(format!(
            "arg-count-mismatch: function `{}` expects {} arg(s), got {}",
            func.name,
            func.param_count,
            args.len()
        )));
    }
    #[cfg(feature = "native-interop")]
    let _vm_guard = crate::exec::VmGuard::enter(ctx);
    let _heap_guard = HeapGuard::enter(ctx.heap());
    let _roots = ctx.heap().pin_all(args.iter().copied());
    prepare();
    let outcome = crate::exec::invoke_mode(ctx, mode, module, func, args);
    if crate::exec::stack_guard::is_fatal(ctx) {
        let report = crate::exec::stack_guard::report()
            .unwrap_or_else(|| format!("{}stack overflow", crate::exec::stack_guard::FATAL_PREFIX));
        return Err(EntryError::Fatal(report));
    }
    #[cfg_attr(not(feature = "interp"), allow(unused_mut))]
    let mut outcome = outcome.map_err(EntryError::Internal)?;
    #[cfg(feature = "interp")]
    if matches!(outcome, ExecOutcome::Suspended) {
        outcome = crate::exec::async_cont::block_on_continuation(ctx, module)
            .map_err(EntryError::Internal)?;
    }
    #[cfg(feature = "interp")]
    ctx.core()
        .exec()
        .task_runtime
        .shutdown_detached_tasks(ctx, module);
    match outcome {
        ExecOutcome::Returned(value) => Ok(value),
        ExecOutcome::Thrown(value) => Err(EntryError::Uncaught(
            crate::exec::exception::format_uncaught(&value, ctx, module),
        )),
        ExecOutcome::Suspended => Err(EntryError::Internal(anyhow!(
            "entry function `{}` suspended without an async resumer",
            func.name
        ))),
    }
}
