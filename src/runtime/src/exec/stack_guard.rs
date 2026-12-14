//! Native stack budget for z42 frames — stack overflow is a **fatal** error.
//!
//! Both engines recurse on the native stack (one or more Rust / machine frames
//! per z42 call). Without a check, deep recursion runs into the guard page and
//! the process dies with no message. Every z42 frame entry now compares the
//! stack pointer with a per-thread limit — `exec_function_body` in the
//! interpreter, the prologue of every JIT function — and below it the VM:
//!
//! 1. records the z42 call stack and sets the VM's [`is_fatal`] flag (one per
//!    `VmCore`: every thread of that VM, no other VM in the process);
//! 2. stops: the interpreter returns an internal error, a JIT function returns
//!    the "thrown" code;
//! 3. while the flag is set, no z42 handler runs (`find_handler` and the JIT
//!    catch dispatch decline) and no error is turned into a z42 exception, so
//!    the failure unwinds to the outermost entry;
//! 4. that entry reports it — `z42vm` prints [`take_report`] and exits with
//!    [`EXIT_CODE`], the embedding API returns an error status.
//!
//! Not catchable by design (runtime-audit decision): some paths
//! between two checks run unbounded native recursion, re-entry points used to
//! flatten exceptions, and JIT helpers are `extern "C"` — a catchable overflow
//! could not be made reliable, so it is not offered at all.

use std::cell::Cell;
use std::sync::atomic::Ordering;

/// Process exit code of `z42vm` after a fatal VM error (1 = uncaught z42
/// exception / runtime error, 2 = configuration error).
pub const EXIT_CODE: i32 = 3;

/// First words of every fatal report; the embedding API classifies by it.
pub const FATAL_PREFIX: &str = "fatal error: ";

/// Headroom kept below the limit for the native work between two checks
/// (builtins, a lazy JIT compile, formatting the report). An eighth of the
/// stack, clamped to 256 KiB – 1 MiB.
fn margin(size: usize) -> usize {
    (size / 8).clamp(256 * 1024, 1024 * 1024)
}

thread_local! {
    /// Lowest stack address a z42 frame may start at. `0` = not computed yet;
    /// `1` = no answer from the platform (check disabled: `sp < 1` never holds).
    static LIMIT: Cell<usize> = const { Cell::new(0) };
}

/// The calling thread's limit.
#[inline]
pub fn limit() -> usize {
    LIMIT.with(|l| {
        let v = l.get();
        if v != 0 { return v; }
        let v = match crate::pal::thread::current_thread_stack() {
            Some((low, high)) => low + margin(high - low),
            None => 1,
        };
        l.set(v);
        v
    })
}

/// Approximate stack pointer of the caller.
#[inline(always)]
fn current_sp() -> usize {
    let probe = 0u8;
    std::hint::black_box(&probe) as *const u8 as usize
}

/// Interpreter frame entry: `Err` once the stack is used up.
#[inline(always)]
pub fn check(ctx: &crate::vm::VmContext) -> anyhow::Result<()> {
    if current_sp() < limit() {
        return Err(overflow(ctx));
    }
    Ok(())
}

/// Record a stack overflow on this thread: set the fatal flag, keep the z42
/// call stack for the report. Returns the error the interpreter propagates.
#[cold]
#[inline(never)]
pub fn overflow(ctx: &crate::vm::VmContext) -> anyhow::Error {
    record(ctx, |n| format!("stack overflow ({n} z42 frames)"));
    anyhow::anyhow!("stack overflow")
}

/// Record a fatal VM error, such as an internal builtin or object operation error.
/// Uses the same VM flag, stack report, and unwinding as a stack overflow.
#[cold]
#[inline(never)]
pub(crate) fn fatal_error(ctx: &crate::vm::VmContext, what: &str) -> anyhow::Error {
    record(ctx, |_| what.to_string());
    anyhow::anyhow!("{FATAL_PREFIX}{what}")
}

/// Set the fatal flag; the first fatal error of the VM keeps its report.
fn record(ctx: &crate::vm::VmContext, what: impl FnOnce(usize) -> String) {
    // A reader that sees the fatal flag must wait for the first writer's trace.
    let mut slot = ctx.core.threads.fatal_report.lock();
    if !ctx.core.threads.fatal.swap(true, Ordering::SeqCst) {
        let frames = ctx.exec().snapshot_call_stack();
        *slot = Some(format!("{FATAL_PREFIX}{}\n{}", what(frames.len()), format_trace(&frames)));
    }
}

/// Same order as an exception's stack trace (innermost frame first). A very
/// deep stack keeps its two ends: the innermost frames, then the outermost
/// ones down to the entry point.
fn format_trace(frames: &[crate::exec::stack::FrameSnapshot]) -> String {
    const OUTER: usize = 10;
    const INNER: usize = 30;
    if frames.len() <= OUTER + INNER {
        return crate::exec::stack::format_stack_trace(frames);
    }
    format!(
        "{}\n  ... {} frames omitted ...\n{}",
        crate::exec::stack::format_stack_trace(&frames[frames.len() - INNER..]),
        frames.len() - OUTER - INNER,
        crate::exec::stack::format_stack_trace(&frames[..OUTER]),
    )
}

/// Whether a fatal VM error is unwinding in this VM. Checked by every place
/// that would otherwise run a z42 handler or turn an error into a z42 exception.
#[inline(always)]
pub fn is_fatal(ctx: &crate::vm::VmContext) -> bool {
    ctx.core.threads.fatal.load(Ordering::Relaxed)
}

/// An entry must not consume the report needed by the outer host.
#[inline]
pub(crate) fn ensure_running(ctx: &crate::vm::VmContext) -> Result<(), String> {
    if is_fatal(ctx) {
        return Err(report(ctx).unwrap_or_else(|| format!("{FATAL_PREFIX}VM already terminated")));
    }
    Ok(())
}

/// Snapshot this VM's report while leaving it available to its entry adapter.
pub fn report(ctx: &crate::vm::VmContext) -> Option<String> {
    ctx.core.threads.fatal_report.lock().clone()
}

/// Take this VM's first fatal report once for final reporting.
pub fn take_report(ctx: &crate::vm::VmContext) -> Option<String> {
    ctx.core.threads.fatal_report.lock().take()
}


#[cfg(all(test, z42_test_facade))]
#[path = "stack_guard_tests.rs"]
mod stack_guard_tests;
