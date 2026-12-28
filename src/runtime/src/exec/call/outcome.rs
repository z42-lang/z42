//! Result shared by all VM execution engines.
use crate::object::Value;
use crate::vm::VmContext;

/// Only for a callback that returned Suspended without a caller able to resume it.
/// The pending chain belongs to this invocation until it is handed to the driver.
#[cold]
pub(crate) fn discard_suspension(ctx: &VmContext) {
    #[cfg(feature = "interp")]
    if let Some((slot, cont)) = ctx.exec().take_async_suspend() {
        crate::tasks::abandon_wait_slot(ctx, slot);
        if let Some((head, _)) = cont {
            crate::tasks::abandon_wait(ctx, head);
        }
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

/// Only for callers that own synchronous completion. Forwarding calls must
/// leave Suspended and its pending chain for the caller to capture.
pub(crate) fn invoke_blocking(
    ctx: &VmContext, module: &crate::metadata::Module,
    call: impl FnOnce() -> anyhow::Result<ExecOutcome>,
) -> anyhow::Result<ExecOutcome> {
    use crate::exec::stack_guard::ensure_running;
    ensure_running(ctx).map_err(anyhow::Error::msg)?;
    let result = call();
    #[cfg(feature = "interp")]
    if matches!(result, Ok(ExecOutcome::Suspended)) {
        return crate::tasks::async_cont::block_on_continuation(ctx, module);
    }
    #[cfg(not(feature = "interp"))]
    let _ = module;
    ensure_running(ctx).map_err(anyhow::Error::msg)?;
    result
}

/// Adapters returning diagnostics instead of typed exceptions.
#[cfg(any(feature = "interp", test))]
pub(crate) fn diagnostic_entry(
    ctx: &VmContext, module: &crate::metadata::Module, name: &str,
    call: impl FnOnce() -> anyhow::Result<ExecOutcome>,
) -> anyhow::Result<Option<Value>> {
    match invoke_blocking(ctx, module, call)? {
        ExecOutcome::Returned(value) => Ok(value),
        ExecOutcome::Thrown(value) => {
            let _root = ctx.heap().pin_all([value]);
            anyhow::bail!("{}", crate::exec::exception::format_uncaught(&value, ctx, module))
        }
        ExecOutcome::Suspended => anyhow::bail!("entry `{name}` remained suspended"),
    }
}

