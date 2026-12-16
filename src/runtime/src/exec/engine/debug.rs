//! Debugger backend, session controller, stop snapshot, and activation probes.

#[cfg(feature = "debugger-hooks")]
use crate::object::Value;
#[cfg(feature = "debugger-hooks")]
use crate::vm::VmContext;

#[cfg(feature = "debugger-hooks")]
#[derive(Clone, Copy)]
pub struct DebugThread {
    pub id: DebugThreadId,
    pub depth: usize,
}

/// A stable identity of one VM execution context.
#[cfg(feature = "debugger-hooks")]
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct DebugThreadId(pub(crate) u64);

#[cfg(feature = "debugger-hooks")]
impl DebugThreadId {
    pub fn get(self) -> u64 {
        self.0
    }
}

#[cfg(feature = "debugger-hooks")]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DebugStepMode {
    Into,
    Over,
    Out,
}

#[cfg(feature = "debugger-hooks")]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DebugStopReason {
    Pause,
    PauseAll,
    Breakpoint,
    Step,
}

/// Owned register contents. GC and frame-arena references remain opaque.
#[cfg(feature = "debugger-hooks")]
#[derive(Clone, Debug, PartialEq)]
pub enum DebugRegisterValue {
    Null,
    I64(i64),
    F64(f64),
    Bool(bool),
    Char(char),
    String { text: String, truncated: bool },
    Opaque,
}

/// A bounded snapshot of the current interpreter frame's bytecode registers.
#[cfg(feature = "debugger-hooks")]
pub struct DebugRegisters {
    /// The full register count, including entries omitted from the snapshot.
    pub total: usize,
    /// The captured prefix. The index is the bytecode register number.
    pub values: Vec<DebugRegisterValue>,
}

#[cfg(feature = "debugger-hooks")]
impl DebugRegisters {
    pub(crate) fn capture(registers: &[Value]) -> Self {
        const MAX_REGISTERS: usize = 256;
        const MAX_STRING_BYTES: usize = 256;
        let values = registers.iter().take(MAX_REGISTERS).map(|value| {
            match value {
                Value::Null => DebugRegisterValue::Null,
                Value::I64(value) => DebugRegisterValue::I64(*value),
                Value::F64(value) => DebugRegisterValue::F64(*value),
                Value::Bool(value) => DebugRegisterValue::Bool(*value),
                Value::Char(value) => DebugRegisterValue::Char(*value),
                Value::Str(value) => {
                    let text = value.as_str();
                    let end = text.floor_char_boundary(MAX_STRING_BYTES);
                    DebugRegisterValue::String {
                        text: text[..end].to_owned(),
                        truncated: end < text.len(),
                    }
                }
                _ => DebugRegisterValue::Opaque,
            }
        }).collect();
        Self { total: registers.len(), values }
    }
}

#[cfg(feature = "debugger-hooks")]
pub struct DebugSnapshot {
    pub task_id: Option<u64>,
    pub stack: Vec<crate::exec::stack::FrameSnapshot>,
    pub registers: DebugRegisters,
}

#[cfg(feature = "debugger-hooks")]
pub trait DebuggerBackend: Send + Sync {
    fn open_session(&self) -> Option<Box<dyn DebuggerController>>;

    fn is_enabled(&self) -> bool;

    /// Decide whether to stop before executing this bytecode position.
    /// Runs on the mutator and must return without waiting for the tool.
    fn stop_reason(
        &self,
        thread: DebugThread,
        lines: &[crate::zpkg::debug::LineEntry],
        block: u32,
        instruction: u32,
    ) -> Option<DebugStopReason>;

    /// Called with the current mutator parked for GC. May wait for a resume
    /// request. The snapshot contains only owned Rust data.
    fn stopped(&self, thread: DebugThread, reason: DebugStopReason, snapshot: DebugSnapshot);

    fn execution_started(&self, thread: DebugThreadId);
    fn execution_finished(&self, thread: DebugThreadId);
}

#[cfg(feature = "debugger-hooks")]
pub trait DebuggerController: Send + Sync {
    fn set_breakpoints(&self, file: String, lines: Vec<u32>);
    fn request_pause(&self);
    fn request_pause_all(&self);
    fn wait_until_all_paused(&self, timeout: std::time::Duration) -> bool;
    fn resume_all(&self);
    fn threads(&self) -> Vec<DebugThreadId>;
    fn request_thread_pause(&self, thread: DebugThreadId) -> bool;
    fn wait_for_stop(&self, timeout: std::time::Duration) -> Option<Box<dyn DebuggerStop>>;
}

#[cfg(feature = "debugger-hooks")]
pub trait DebuggerStop: Send {
    fn snapshot(&self) -> &DebugSnapshot;
    fn reason(&self) -> DebugStopReason;
    fn thread_id(&self) -> DebugThreadId;
    fn arm_step(&mut self, mode: DebugStepMode);
}

#[cfg(feature = "debugger-hooks")]
#[inline]
pub fn debugger_backend(ctx: &VmContext) -> Option<&dyn DebuggerBackend> {
    ctx.core().exec().debugger.get().map(Box::as_ref)
}

#[cfg(feature = "debugger-hooks")]
pub struct DebuggerActivation<'vm> {
    pub backend: &'vm dyn DebuggerBackend,
    pub thread: DebugThread,
}

#[cfg(feature = "debugger-hooks")]
impl Drop for DebuggerActivation<'_> {
    fn drop(&mut self) {
        if self.thread.depth == 1 {
            self.backend.execution_finished(self.thread.id);
        }
    }
}

#[cfg(feature = "debugger-hooks")]
#[inline(always)]
pub fn debugger_activation(ctx: &VmContext) -> Option<DebuggerActivation<'_>> {
    activate_attached(ctx, debugger_backend(ctx)?)
}

#[cfg(feature = "debugger-hooks")]
#[cold]
#[inline(never)]
fn activate_attached<'a>(
    ctx: &VmContext, backend: &'a dyn DebuggerBackend,
) -> Option<DebuggerActivation<'a>> {
    if !backend.is_enabled() {
        return None;
    }
    let thread = DebugThread {
        id: DebugThreadId(ctx.threads().debug_id()),
        depth: ctx.exec().frame_stack_depth(),
    };
    if thread.depth == 1 {
        backend.execution_started(thread.id);
    }
    Some(DebuggerActivation { backend, thread })
}

#[cfg(feature = "debugger-hooks")]
pub fn probe_debugger(
    ctx: &VmContext,
    backend: &dyn DebuggerBackend,
    thread: DebugThread,
    function: &crate::metadata::Function,
    registers: &[crate::object::Value],
    block: u32,
    instruction: u32,
) {
    if let Some(reason) = backend.stop_reason(thread, function.line_table(), block, instruction) {
        ctx.exec()
            .set_top_frame_pc(function.linear_offset(block, instruction));
        let snapshot = DebugSnapshot {
            task_id: std::num::NonZeroU64::new(ctx.exec().current_task_id()).map(|id| id.get()),
            stack: ctx.exec().logical_stack(),
            registers: DebugRegisters::capture(registers),
        };
        let _park = crate::threads::safepoint::NativeParkGuard::enter(ctx);
        backend.stopped(thread, reason, snapshot);
    }
}
