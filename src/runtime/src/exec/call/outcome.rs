//! Result shared by all VM execution engines.
use crate::object::Value;
use crate::vm::VmContext;

/// Only for a callback that returned Suspended without a caller able to resume it.
/// The pending chain belongs to this invocation until it is handed to the driver.
#[cold]
pub(crate) fn discard_suspension(ctx: &VmContext) {
    #[cfg(feature = "interp")]
    if let Some((head, _)) = ctx.exec().take_async_cont() {
        crate::exec::task_sched::abandon_wait(ctx, head);
    }
    #[cfg(not(feature = "interp"))]
    let _ = ctx;
}

#[cold]
pub(crate) fn reject_suspension(ctx: &VmContext, callback: &str) -> anyhow::Error {
    discard_suspension(ctx);
    anyhow::anyhow!("{callback} cannot suspend")
}

/// Outcome of executing a function.
/// User exceptions are value-based (no heap allocation), not anyhow errors.
///
/// Public so embedders (test-runner, REPL) can introspect thrown exception
/// values — necessary for [ShouldThrow<E>] type matching and TestFailure /
/// SkipSignal classification (rewrite-z42-test-runner-compile-time S3).
#[derive(Debug)]
pub enum ExecOutcome {
    /// Normal return (with optional return value).
    Returned(Option<Value>),
    /// User exception thrown and not caught within this function.
    Thrown(Value),
    /// Async callee suspended; captured `Continuation` chain lives in `ThreadExecState`.
    Suspended,
}

