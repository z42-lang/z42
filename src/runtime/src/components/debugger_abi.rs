//! Core-side C ABI adapter bridging `DebuggerApi` to internal `DebuggerBackend` traits.

use core::ffi::c_void;
use std::sync::Arc;
use std::time::Duration;

use super::abi::{
    DebugSnapshotHandle, DebugSourceLine, DebugStepModeCode, DebugStopReasonCode, DebugThreadInfo,
    DebuggerApi, DebuggerHandle, DebuggerControllerHandle, DebuggerStopHandle,
};
use crate::exec::engine::{
    DebugSnapshot, DebugStopReason, DebugThread, DebugThreadId, DebuggerBackend,
    DebuggerController, DebuggerStop, DebugStepMode,
};
use crate::vm::VmContext;
use crate::zpkg::debug::LineEntry;

fn encode_stop_reason(reason: DebugStopReason) -> u32 {
    match reason {
        DebugStopReason::Pause => DebugStopReasonCode::Pause as u32,
        DebugStopReason::PauseAll => DebugStopReasonCode::PauseAll as u32,
        DebugStopReason::Breakpoint => DebugStopReasonCode::Breakpoint as u32,
        DebugStopReason::Step => DebugStopReasonCode::Step as u32,
    }
}

fn decode_stop_reason(code: u32) -> Option<DebugStopReason> {
    if code == DebugStopReasonCode::Pause as u32 {
        Some(DebugStopReason::Pause)
    } else if code == DebugStopReasonCode::PauseAll as u32 {
        Some(DebugStopReason::PauseAll)
    } else if code == DebugStopReasonCode::Breakpoint as u32 {
        Some(DebugStopReason::Breakpoint)
    } else if code == DebugStopReasonCode::Step as u32 {
        Some(DebugStopReason::Step)
    } else {
        None
    }
}

fn encode_step_mode(mode: DebugStepMode) -> u32 {
    match mode {
        DebugStepMode::Into => DebugStepModeCode::Into as u32,
        DebugStepMode::Over => DebugStepModeCode::Over as u32,
        DebugStepMode::Out => DebugStepModeCode::Out as u32,
    }
}

fn duration_to_ns(timeout: Duration) -> u64 {
    timeout.as_nanos().min(u64::MAX as u128) as u64
}

fn resolve_source_line(table: &[LineEntry], block: u32, instruction: u32) -> DebugSourceLine {
    let end = table.partition_point(|entry| (entry.block, entry.instr) <= (block, instruction));
    let Some(index) = end.checked_sub(1) else {
        return DebugSourceLine::NONE;
    };
    if (table[index].block, table[index].instr) != (block, instruction) {
        return DebugSourceLine::NONE;
    }
    let Some(entry) = crate::zpkg::debug::breakpoint_line(table, index) else {
        return DebugSourceLine::NONE;
    };
    let Some(file) = entry.file.as_deref() else {
        return DebugSourceLine::NONE;
    };
    DebugSourceLine {
        file_ptr: file.as_ptr(),
        file_len: file.len(),
        line: entry.line,
    }
}

unsafe extern "C" fn drop_debug_snapshot(ptr: DebugSnapshotHandle) {
    if !ptr.is_null() {
        drop(unsafe { Box::from_raw(ptr.cast::<DebugSnapshot>()) });
    }
}

unsafe extern "C" fn collect_thread_id(ctx: *mut c_void, thread_id: u64) {
    if !ctx.is_null() {
        let out = unsafe { &mut *ctx.cast::<Vec<DebugThreadId>>() };
        out.push(DebugThreadId(thread_id));
    }
}

struct CabiDebuggerBackend {
    remote: bool,
    observer: Option<super::api::StopObserver>,
    api: DebuggerApi,
    handle: DebuggerHandle,
    // Declared last so `Drop` releases `handle` while component code is still loaded.
    code: Arc<dyn Send + Sync>,
}

// SAFETY: `DebuggerApi` backend handles are thread-safe per component contract.
unsafe impl Send for CabiDebuggerBackend {}
unsafe impl Sync for CabiDebuggerBackend {}

impl Drop for CabiDebuggerBackend {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            unsafe { (self.api.destroy_backend)(self.handle) };
        }
    }
}

impl DebuggerBackend for CabiDebuggerBackend {
    fn open_session(&self) -> Option<Box<dyn DebuggerController>> {
        let handle = unsafe { (self.api.controller_create)(self.handle) };
        if handle.is_null() {
            return None;
        }
        Some(Box::new(CabiDebuggerController {
            api: self.api,
            handle,
            code: Arc::clone(&self.code),
        }))
    }

    fn is_enabled(&self) -> bool {
        unsafe { (self.api.is_enabled)(self.handle) != 0 }
    }

    fn stop_reason(
        &self,
        thread: DebugThread,
        lines: &[LineEntry],
        block: u32,
        instruction: u32,
    ) -> Option<DebugStopReason> {
        let source_line = resolve_source_line(lines, block, instruction);
        let info = DebugThreadInfo {
            thread_id: thread.id.get(),
            depth: thread.depth,
        };
        let code = unsafe { (self.api.stop_reason)(self.handle, info, source_line) };
        decode_stop_reason(code)
    }

    fn stopped(&self, thread: DebugThread, reason: DebugStopReason, snapshot: DebugSnapshot) {
        if self.remote {
            if let Some(frame) = snapshot.stack.last() {
                let source = DebugSourceLine {
                    file_ptr: frame.file.as_ptr(), file_len: frame.file.len(), line: frame.line,
                };
                // The component borrows frame data only for this synchronous call.
                unsafe { (self.api.remote_stop)(self.handle, source, frame.column,
                    frame.func_name.as_ptr(), frame.func_name.len()) };
            }
            return;
        }
        // Embedded hosts consume the stop synchronously. In particular a Web
        // host has no second thread to drive a blocking desktop controller.
        if let Some(observer) = &self.observer {
            if let Some(frame) = snapshot.stack.last() {
                observer(&frame.file, frame.line, frame.column, &frame.func_name);
            }
            return;
        }
        let info = DebugThreadInfo {
            thread_id: thread.id.get(),
            depth: thread.depth,
        };
        let snapshot_ptr = Box::into_raw(Box::new(snapshot)).cast::<c_void>();
        unsafe {
            (self.api.stopped)(
                self.handle,
                info,
                encode_stop_reason(reason),
                snapshot_ptr,
                drop_debug_snapshot,
            )
        };
    }

    fn execution_started(&self, thread: DebugThreadId) {
        unsafe { (self.api.execution_started)(self.handle, thread.get()) };
    }

    fn execution_finished(&self, thread: DebugThreadId) {
        unsafe { (self.api.execution_finished)(self.handle, thread.get()) };
    }
}

struct CabiDebuggerController {
    api: DebuggerApi,
    handle: DebuggerControllerHandle,
    // Declared last so `Drop` releases `handle` while component code is still loaded.
    code: Arc<dyn Send + Sync>,
}

// SAFETY: `DebuggerApi` controller handles are thread-safe per component contract.
unsafe impl Send for CabiDebuggerController {}
unsafe impl Sync for CabiDebuggerController {}

impl Drop for CabiDebuggerController {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            unsafe { (self.api.controller_destroy)(self.handle) };
        }
    }
}

impl DebuggerController for CabiDebuggerController {
    fn set_breakpoints(&self, file: String, lines: Vec<u32>) {
        unsafe {
            (self.api.controller_set_breakpoints)(
                self.handle,
                file.as_ptr(),
                file.len(),
                lines.as_ptr(),
                lines.len(),
            )
        };
    }

    fn request_pause(&self) {
        unsafe { (self.api.controller_request_pause)(self.handle) };
    }

    fn request_pause_all(&self) {
        unsafe { (self.api.controller_request_pause_all)(self.handle) };
    }

    fn wait_until_all_paused(&self, timeout: Duration) -> bool {
        unsafe { (self.api.controller_wait_until_all_paused)(self.handle, duration_to_ns(timeout)) != 0 }
    }

    fn resume_all(&self) {
        unsafe { (self.api.controller_resume_all)(self.handle) };
    }

    fn threads(&self) -> Vec<DebugThreadId> {
        let mut out = Vec::new();
        let ctx = (&mut out as *mut Vec<DebugThreadId>).cast::<c_void>();
        unsafe { (self.api.controller_threads)(self.handle, collect_thread_id, ctx) };
        out
    }

    fn request_thread_pause(&self, thread: DebugThreadId) -> bool {
        unsafe { (self.api.controller_request_thread_pause)(self.handle, thread.get()) != 0 }
    }

    fn wait_for_stop(&self, timeout: Duration) -> Option<Box<dyn DebuggerStop>> {
        let handle = unsafe { (self.api.controller_wait_for_stop)(self.handle, duration_to_ns(timeout)) };
        if handle.is_null() {
            return None;
        }
        let snapshot = unsafe { (self.api.stop_snapshot)(handle) }.cast::<DebugSnapshot>();
        let reason = decode_stop_reason(unsafe { (self.api.stop_reason_get)(handle) });
        let thread_id = DebugThreadId(unsafe { (self.api.stop_thread_id)(handle) });
        let Some(reason) = reason else {
            unsafe { (self.api.stop_destroy)(handle) };
            return None;
        };
        if snapshot.is_null() {
            unsafe { (self.api.stop_destroy)(handle) };
            return None;
        }
        Some(Box::new(CabiDebuggerStop {
            api: self.api,
            handle,
            snapshot,
            reason,
            thread_id,
            _code: Arc::clone(&self.code),
        }))
    }
}

struct CabiDebuggerStop {
    api: DebuggerApi,
    handle: DebuggerStopHandle,
    snapshot: *const DebugSnapshot,
    reason: DebugStopReason,
    thread_id: DebugThreadId,
    // Declared last so `Drop` releases `handle` while component code is still loaded.
    _code: Arc<dyn Send + Sync>,
}

// SAFETY: `CabiDebuggerStop` uniquely owns `handle` and borrows Core's `Send` `DebugSnapshot`
// until `stop_destroy` invokes `drop_debug_snapshot`.
unsafe impl Send for CabiDebuggerStop {}

impl Drop for CabiDebuggerStop {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            unsafe { (self.api.stop_destroy)(self.handle) };
        }
    }
}

impl DebuggerStop for CabiDebuggerStop {
    fn snapshot(&self) -> &DebugSnapshot {
        // SAFETY: `self.snapshot` was validated non-null in `wait_for_stop` and remains
        // owned by `self.handle` until `self.drop()` calls `stop_destroy`.
        unsafe { &*self.snapshot }
    }

    fn reason(&self) -> DebugStopReason {
        self.reason
    }

    fn thread_id(&self) -> DebugThreadId {
        self.thread_id
    }

    fn arm_step(&mut self, mode: DebugStepMode) {
        unsafe { (self.api.stop_arm_step)(self.handle, encode_step_mode(mode)) };
    }
}

pub(super) fn install(
    ctx: &VmContext,
    api: DebuggerApi,
    code: Arc<dyn Send + Sync>,
    target: super::api::DebugTarget,
) -> anyhow::Result<Box<dyn DebuggerController>> {
    use super::api::DebugTarget;
    let handle = unsafe { (api.create_backend)() };
    anyhow::ensure!(!handle.is_null(), "debugger component returned null backend handle");
    let mut backend = Box::new(CabiDebuggerBackend {
        observer: None,
        remote: false,
        api,
        handle,
        code,
    });
    match target {
        DebugTarget::Local => {}
        #[cfg(feature = "static-embedding")]
        DebugTarget::Observer(observer) => backend.observer = Some(observer),
        DebugTarget::Remote(config) => {
            // Do the handshake before publishing the backend to executing threads.
            let ok = unsafe { (api.connect_remote)(handle, config.port, config.timeout_ms,
                config.token.as_ptr(), config.token.len()) };
            anyhow::ensure!(ok != 0, "remote debugger handshake failed on 127.0.0.1:{}", config.port);
            backend.remote = true;
        }
    }
    ctx.core()
        .exec()
        .debugger
        .set(backend)
        .map_err(|_| anyhow::anyhow!("debugger backend already installed"))?;
    let controller = ctx
        .core()
        .exec()
        .debugger
        .get()
        .and_then(|backend| backend.open_session())
        .ok_or_else(|| anyhow::anyhow!("debugger component did not open a session"))?;
    Ok(controller)
}

/// Rust control connection for an installed debugger. Keep the code alive for
/// the controller's destructor and for any stops retained by the tool.
pub struct DebugSession {
    #[cfg(all(feature = "cli", feature = "debugger-hooks", not(target_arch = "wasm32")))]
    pub(crate) scheduler: std::sync::Weak<crate::tasks::task_sched::TaskRuntime>,
    pub(super) controller: Box<dyn DebuggerController>,
    pub(super) code: Arc<dyn Send + Sync>,
}

impl DebugSession {
    /// Request a stop at the next bytecode boundary reached by an interpreter thread.
    /// Multiple outstanding requests coalesce into one stop.
    pub fn request_pause(&self) {
        self.controller.request_pause();
    }

    /// Ask each active or newly entering interpreter thread to park at a bytecode boundary.
    pub fn request_pause_all(&self) {
        self.controller.request_pause_all();
    }

    /// Wait for all active interpreter threads to park or finish. An armed
    /// pause with no active threads is complete and still holds future entrants.
    pub fn wait_until_all_paused(&self, timeout: Duration) -> bool {
        self.controller.wait_until_all_paused(timeout)
    }

    /// Release all stopped interpreter threads and cancel outstanding pause requests.
    pub fn resume_all(&self) {
        self.controller.resume_all();
    }

    /// Snapshot of the interpreter threads currently executing or stopped.
    pub fn threads(&self) -> Vec<DebugThreadId> {
        self.controller.threads()
    }

    /// Pause this active thread at its next bytecode boundary. Returns false
    /// for an unknown or finished thread.
    pub fn request_thread_pause(&self, thread: DebugThreadId) -> bool {
        self.controller.request_thread_pause(thread)
    }

    pub fn set_breakpoints(&self, file: String, lines: impl IntoIterator<Item = u32>) {
        self.controller.set_breakpoints(file, lines.into_iter().collect());
    }

    pub fn wait_for_stop(&self, timeout: Duration) -> Option<DebugStop> {
        Some(DebugStop {
            stop: self.controller.wait_for_stop(timeout)?,
            _code: self.code.clone(),
        })
    }
}

pub struct DebugStop {
    stop: Box<dyn DebuggerStop>,
    _code: Arc<dyn Send + Sync>,
}

impl DebugStop {
    pub fn thread_id(&self) -> DebugThreadId {
        self.stop.thread_id()
    }

    /// Scheduler identity at the stop, absent for ordinary thread execution.
    pub fn task_id(&self) -> Option<u64> {
        self.stop.snapshot().task_id
    }

    pub fn reason(&self) -> DebugStopReason {
        self.stop.reason()
    }

    pub fn stack(&self) -> &[crate::exec::stack::FrameSnapshot] {
        &self.stop.snapshot().stack
    }

    /// The raw bytecode registers of the innermost frame at this stop.
    pub fn registers(&self) -> &crate::exec::engine::DebugRegisters {
        &self.stop.snapshot().registers
    }

    /// Release the stopped mutator. Dropping this handle has the same effect.
    pub fn resume(self) {}

    /// Resume this thread and stop at the next source position selected by the mode.
    pub fn step(mut self, mode: DebugStepMode) {
        self.stop.arm_step(mode);
    }
}

#[cfg(test)]
#[path = "debugger_abi_tests.rs"]
mod tests;
