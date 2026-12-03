//! Execution-side hook for an opted-in same-build debugger backend.

use crate::exec::stack::FrameSnapshot;
use crate::metadata::Function;
use crate::threads::safepoint::NativeParkGuard;
use crate::vm::VmContext;

pub trait DebuggerBackend: Send + Sync {
    /// Decide whether to stop before executing this bytecode position.
    /// Runs on the mutator and must return without waiting for the tool.
    fn should_stop(&self, function: &Function, block: u32, instruction: u32) -> bool;

    /// Called with the current mutator parked for GC. May wait for a resume
    /// request. The snapshot contains only owned Rust data.
    fn stopped(&self, stack: Vec<FrameSnapshot>);
}

/// Bind a backend before managed execution starts.
///
/// # Safety
/// The backend and its code must remain valid until the Core is destroyed.
/// The caller must complete installation before starting any VM worker.
pub unsafe fn install_debugger_backend(
    ctx: &VmContext,
    backend: Box<dyn DebuggerBackend>,
) -> anyhow::Result<()> {
    ctx.core()
        .exec()
        .debugger
        .set(backend)
        .map_err(|_| anyhow::anyhow!("debugger backend already installed"))
}

#[inline]
pub fn debugger_backend(ctx: &VmContext) -> Option<&dyn DebuggerBackend> {
    ctx.core().exec().debugger.get().map(Box::as_ref)
}

pub fn probe_debugger(
    ctx: &VmContext,
    backend: &dyn DebuggerBackend,
    function: &Function,
    block: u32,
    instruction: u32,
) {
    if backend.should_stop(function, block, instruction) {
        ctx.exec()
            .set_top_frame_pc(function.linear_offset(block, instruction));
        let stack = ctx.exec().snapshot_call_stack();
        let _park = NativeParkGuard::enter(ctx);
        backend.stopped(stack);
    }
}
