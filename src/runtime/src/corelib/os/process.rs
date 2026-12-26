//! `Std.IO.Process` builtins — cross-platform command execution (builtin ABI v2).
//!
//! All Windows / macOS / Linux differences (PATH lookup, PATHEXT, CreateProcess vs
//! fork-exec, signals vs TerminateProcess) are delegated to `std::process::Command`.
//!
//! ## Architecture
//!
//! z42 `Process` is a pure facade: builder methods accumulate fields, `Run()` / `Spawn()`
//! make a single `[Native]` call that decodes the field bundle ([`CommandSpec`]) into a
//! `Command`. Live children launched by `Spawn` are kept in `process::ProcessState` keyed by a
//! monotonic slot id; the z42 `ProcessHandle` holds only that id.
//!
//! - **Failures throw from Rust** (the `typed` module) — no `[KIND, …]` arrays. The
//!   mapping is .NET-shaped; `Process.Start`'s `Win32Exception` does not exist in z42, so
//!   `ProcessStartException` takes its place under `IOException`:
//!
//!   | failure | exception (fallback when `z42.io` is not loaded) |
//!   |---|---|
//!   | the child could not be started (missing executable / cwd, permission, fork / exec) | `Std.IO.ProcessStartException : IOException` |
//!   | `Run()` exceeded `Timeout(ms)` (the child was killed and reaped) | `Std.IO.ProcessTimeoutException : TimeoutException`, `Program` / `TimeoutMs` set |
//!   | a handle already waited / disposed, or an unknown slot | `Std.IO.ProcessHandleInvalidException : InvalidOperationException` |
//!   | writing stdin that is not `Stdio.Pipe()` (or was closed) | `InvalidOperationException` (.NET: `StandardIn has not been redirected.`) |
//!   | `Stdio.ToFile` on stdin | `NotSupportedException` |
//!   | a `Stdio.ToFile` target cannot be created | the file-system mapping (`fs::fs_error`) |
//!   | an I/O error on a pipe (a dead child's stdin: `EPIPE`) | `IOException` |
//!   | a malformed field bundle (mode out of range, env keys / values of different length) | `ArgumentOutOfRangeException` / `ArgumentException` |
//!
//! - **Every call that waits on the child runs parked** — spawn, the one-shot stdin write,
//!   wait, drain, streaming reads and writes, the reap in `Dispose`. Pipes have their own
//!   locks ([`Pipe`]): a call clones the pipe out under the table lock and does the I/O
//!   after dropping it.
//!

#[derive(Default)]
pub(crate) struct ProcessState {
    slots: crate::corelib::resource_registry::ResourceRegistry<ProcessSlot>,
}

pub(super) fn state(ctx: &crate::vm::VmContext) -> Result<&ProcessState, crate::exec::builtin_abi::BuiltinError> {
    crate::corelib::resource_registry::state(ctx)
}

use crate::pal::process::ProcessTree;
use crate::exec::builtin_abi::{BuiltinError, CallResult, FieldInit, IntoRet, PlainRet, RetKind};
use crate::object::Value;
use crate::vm::VmContext;
use std::io::{Read, Write};
use std::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command, ExitStatus, Stdio};

pub(crate) const STDIO_NULL:    i64 = 0;
pub(crate) const STDIO_INHERIT: i64 = 1;
pub(crate) const STDIO_PIPE:    i64 = 2;
pub(crate) const STDIO_FILE:    i64 = 3;

/// One live spawned child plus optionally-captured stdio handles.
///
/// `child` is `Option` so methods that move the child out can leave the slot in a
/// consumed state; the next operation observes `None` and reports an invalid handle.
///
/// **fix-park-blocking-natives **: each pipe has its own lock. A streaming
/// read / stdin write blocks for as long as the child likes, and it must do so parked and
/// *outside* the process-table lock — any thread waiting on that shared lock is unparked,
/// so one blocked read would stall every collection. Callers clone the `Arc` under the
/// table lock, drop it, then lock the pipe parked.
pub(crate) struct ProcessSlot {
    /// The program the slot was spawned from (exception messages / `Program` fields).
    pub(crate) program:       String,
    pub(crate) child:         Option<Child>,
    pub(crate) tree:          ProcessTree,
    pub(crate) stdin_writer:  Option<Pipe<ChildStdin>>,
    pub(crate) stdout_reader: Option<Pipe<ChildStdout>>,
    pub(crate) stderr_reader: Option<Pipe<ChildStderr>>,
}

pub(crate) type Pipe<T> = std::sync::Arc<parking_lot::Mutex<T>>;

pub(crate) fn pipe<T>(end: Option<T>) -> Option<Pipe<T>> {
    end.map(|e| std::sync::Arc::new(parking_lot::Mutex::new(e)))
}

impl ProcessSlot {
    /// A freshly spawned child, its pipes moved into their own locks.
    pub(crate) fn spawned(program: String, mut child: Child, own_process_group: bool) -> Self {
        let tree = ProcessTree::attach(&child, own_process_group);
        ProcessSlot {
            program,
            tree,
            stdin_writer:  pipe(child.stdin.take()),
            stdout_reader: pipe(child.stdout.take()),
            stderr_reader: pipe(child.stderr.take()),
            child:         Some(child),
        }
    }
}

// ── the command ──────────────────────────────────────────────────────────

/// The field bundle a z42 `Process` builder passes (`Process.Run` / `Spawn`).
pub(crate) struct CommandSpec {
    pub(crate) program:     String,
    pub(crate) argv:        Vec<String>,
    pub(crate) env_keys:    Vec<String>,
    pub(crate) env_vals:    Vec<String>,
    pub(crate) env_remove:  Vec<String>,
    pub(crate) env_clear:   bool,
    pub(crate) cwd:         Option<String>,
    pub(crate) stdin_mode:  i64,
    pub(crate) stdout_mode: i64,
    pub(crate) stdout_path: Option<String>,
    pub(crate) stderr_mode: i64,
    pub(crate) stderr_path: Option<String>,
}

impl CommandSpec {
    /// The `Command`. Opens `Stdio.ToFile` targets — file I/O, so callers run it parked.
    pub(crate) fn command(&self) -> Result<Command, BuiltinError> {
        if self.env_keys.len() != self.env_vals.len() {
            return Err(BuiltinError::Argument(format!(
                "env keys / values length mismatch ({} vs {})", self.env_keys.len(), self.env_vals.len())));
        }
        let mut cmd = Command::new(&self.program);
        cmd.args(&self.argv);
        if self.env_clear { cmd.env_clear(); }
        for (k, v) in self.env_keys.iter().zip(self.env_vals.iter()) {
            cmd.env(k, v);
        }
        for k in &self.env_remove {
            cmd.env_remove(k);
        }
        if let Some(d) = &self.cwd {
            cmd.current_dir(d);
        }
        cmd.stdin(stdio_for_input(self.stdin_mode)?);
        cmd.stdout(stdio_for_output(self.stdout_mode, self.stdout_path.as_deref(), "stdout")?);
        cmd.stderr(stdio_for_output(self.stderr_mode, self.stderr_path.as_deref(), "stderr")?);
        Ok(cmd)
    }
}

fn mode_out_of_range(which: &str, mode: i64) -> BuiltinError {
    BuiltinError::ArgumentOutOfRange(format!(
        "{which} mode {mode} is out of range (0 = Null, 1 = Inherit, 2 = Pipe, 3 = ToFile)"))
}

fn stdio_for_input(mode: i64) -> Result<Stdio, BuiltinError> {
    match mode {
        STDIO_NULL    => Ok(Stdio::null()),
        STDIO_INHERIT => Ok(Stdio::inherit()),
        STDIO_PIPE    => Ok(Stdio::piped()),
        STDIO_FILE    => Err(BuiltinError::NotSupported(
            "Stdio.ToFile is not supported for stdin; read the file and pass it with StdinBytes".into())),
        _ => Err(mode_out_of_range("stdin", mode)),
    }
}

fn stdio_for_output(mode: i64, path: Option<&str>, which: &str) -> Result<Stdio, BuiltinError> {
    match mode {
        STDIO_NULL    => Ok(Stdio::null()),
        STDIO_INHERIT => Ok(Stdio::inherit()),
        STDIO_PIPE    => Ok(Stdio::piped()),
        STDIO_FILE    => {
            let p = path.ok_or_else(|| BuiltinError::ArgumentNull(format!(
                "Value cannot be null. (Parameter '{which}Path')")))?;
            std::fs::OpenOptions::new().write(true).create(true).truncate(true).open(p)
                .map(Stdio::from)
                .map_err(|e| crate::corelib::io::fs::fs_error(e, p, crate::corelib::io::fs::PathRole::Create))
        }
        _ => Err(mode_out_of_range(which, mode)),
    }
}

// ── outcomes ─────────────────────────────────────────────────────────────

/// An exited child's status and captured output — plain data, built into the result
/// array `[exitCode, stdout, stderr, stdoutBytes, stderrBytes]` only after unparking.
pub(crate) struct RunOutput {
    pub(crate) status: ExitStatus,
    pub(crate) stdout: Vec<u8>,
    pub(crate) stderr: Vec<u8>,
}

impl IntoRet for RunOutput {
    const KIND: RetKind = RetKind::Any;
    fn into_ret(self, ctx: &VmContext) -> CallResult {
        let out = Value::Str(String::from_utf8_lossy(&self.stdout).into_owned().into());
        let err = Value::Str(String::from_utf8_lossy(&self.stderr).into_owned().into());
        let out_bytes = ctx.heap().alloc_bytes(self.stdout);
        let err_bytes = ctx.heap().alloc_bytes(self.stderr);
        let code = Value::I64(crate::pal::process::exit_code(self.status));
        Ok(Some(ctx.heap().alloc_array(vec![code, out, err, out_bytes, err_bytes])))
    }
}
impl PlainRet for RunOutput {}

/// `TryWait`: `None` = still running (→ null).
pub(crate) struct MaybeExited(pub Option<RunOutput>);

impl IntoRet for MaybeExited {
    const KIND: RetKind = RetKind::Any;
    fn into_ret(self, ctx: &VmContext) -> CallResult {
        match self.0 {
            None => Ok(Some(Value::Null)),
            Some(out) => out.into_ret(ctx),
        }
    }
}
impl PlainRet for MaybeExited {}

/// Why a synchronous run produced no output.
pub(crate) enum RunFail {
    /// `Command::spawn` failed — the child never ran.
    Start(std::io::Error),
    /// The timeout fired; the child was killed and reaped.
    TimedOut,
    /// The calling task's cancellation token fired; the child was killed and reaped.
    Canceled,
    Other(BuiltinError),
}

impl From<BuiltinError> for RunFail {
    fn from(e: BuiltinError) -> Self { RunFail::Other(e) }
}

/// The start-failure text: `<program>: <OS error> (kind: <ErrorKind>)`.
pub(crate) fn start_message(program: &str, e: &std::io::Error) -> String {
    format!("{program}: {e} (kind: {:?})", e.kind())
}

pub(crate) fn start_error(program: &str, e: &std::io::Error) -> BuiltinError {
    BuiltinError::detailed(
        &["Std.IO.ProcessStartException", "Std.IO.IOException"], start_message(program, e), vec![])
}

pub(crate) fn timeout_error(program: &str, timeout_ms: i64) -> BuiltinError {
    BuiltinError::detailed(
        &["Std.IO.ProcessTimeoutException", "Std.TimeoutException"],
        format!("process `{program}` did not finish within {timeout_ms}ms"),
        vec![("Program", FieldInit::Str(program.to_string())), ("TimeoutMs", FieldInit::I64(timeout_ms))])
}

/// The handle has no child any more (already waited / disposed), or the slot is unknown.
pub(crate) fn handle_invalid(program: Option<&str>, slot: i64) -> BuiltinError {
    let (message, fields) = match program {
        Some(p) => (format!("process handle for `{p}` is no longer valid (already waited, killed, or disposed)"),
                    vec![("Program", FieldInit::Str(p.to_string()))]),
        None => (format!("process handle #{slot} is no longer valid (already waited, killed, or disposed)"), vec![]),
    };
    BuiltinError::detailed(
        &["Std.IO.ProcessHandleInvalidException", "Std.InvalidOperationException"], message, fields)
}

// ── running ──────────────────────────────────────────────────────────────

/// Synchronous run: spawn, concurrently feed one-shot stdin while draining piped stdout/stderr
/// (avoiding >64 KB OS pipe-buffer deadlocks), and wait with optional timeout and cancellation.
pub(crate) fn run_to_end_cancellable(
    spec: &CommandSpec,
    stdin_bytes: Option<Vec<u8>>,
    timeout_ms: i64,
    own_process_group: bool,
    can_cancel: bool,
    is_canceled: impl Fn() -> bool,
) -> Result<RunOutput, RunFail> {
    if can_cancel && is_canceled() {
        return Err(RunFail::Canceled);
    }
    let mut cmd = spec.command()?;
    if own_process_group {
        crate::pal::process::own_process_group(&mut cmd);
    }
    let mut child = cmd.spawn().map_err(RunFail::Start)?;
    let tree = ProcessTree::attach(&child, own_process_group);

    // Spawn stdout & stderr drainers BEFORE writing stdin so a child writing >64 KB output
    // while reading >64 KB stdin can never deadlock on full OS pipe buffers.
    let stdout_h = child.stdout.take().map(|r| std::thread::spawn(move || read_all(r)));
    let stderr_h = child.stderr.take().map(|r| std::thread::spawn(move || read_all(r)));

    let stdin_h = match (stdin_bytes, child.stdin.take()) {
        (Some(bytes), Some(mut sin)) => Some(std::thread::spawn(move || -> std::io::Result<()> {
            match sin.write_all(&bytes) {
                Ok(()) => Ok(()),
                // Early child exit before consuming full stdin is normal (e.g. `head -n 1`).
                Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe => Ok(()),
                Err(e) => Err(e),
            }
        })),
        (_, sin) => {
            drop(sin);
            None
        }
    };

    let wait_outcome = wait_with_timeout_and_cancel(&mut child, timeout_ms, &tree, can_cancel, &is_canceled)
        .map_err(|e| RunFail::Other(e.into()))?;
    let stdin_res = stdin_h.map(|h| h.join().unwrap_or(Ok(()))).transpose();
    let stdout = stdout_h.map(|h| h.join().unwrap_or_default()).unwrap_or_default();
    let stderr = stderr_h.map(|h| h.join().unwrap_or_default()).unwrap_or_default();

    match wait_outcome {
        WaitOutcome::Exited(status) => {
            if let Err(e) = stdin_res {
                return Err(RunFail::Other(e.into()));
            }
            Ok(RunOutput { status, stdout, stderr })
        }
        WaitOutcome::TimedOut => Err(RunFail::TimedOut),
        WaitOutcome::Canceled => Err(RunFail::Canceled),
    }
}

fn read_all(mut r: impl Read) -> Vec<u8> {
    let mut buf = Vec::new();
    let _ = r.read_to_end(&mut buf);
    buf
}

pub(crate) enum WaitOutcome {
    Exited(ExitStatus),
    TimedOut,
    Canceled,
}

fn wait_with_timeout_and_cancel(
    child: &mut Child,
    timeout_ms: i64,
    tree: &crate::pal::process::ProcessTree,
    can_cancel: bool,
    is_canceled: &dyn Fn() -> bool,
) -> std::io::Result<WaitOutcome> {
    if timeout_ms < 0 && !can_cancel {
        return Ok(WaitOutcome::Exited(child.wait()?));
    }
    let deadline = (timeout_ms >= 0)
        .then(|| std::time::Instant::now() + std::time::Duration::from_millis(timeout_ms as u64));
    let mut sleep_ms = 2u64;
    loop {
        if let Some(s) = child.try_wait()? {
            return Ok(WaitOutcome::Exited(s));
        }
        if can_cancel && is_canceled() {
            tree.kill(child);
            let _ = child.wait();
            return Ok(WaitOutcome::Canceled);
        }
        if let Some(dl) = deadline {
            let now = std::time::Instant::now();
            if now >= dl {
                tree.kill(child);
                let _ = child.wait()?;
                return Ok(WaitOutcome::TimedOut);
            }
            let rem = dl.saturating_duration_since(now);
            let step = std::time::Duration::from_millis(sleep_ms).min(rem);
            std::thread::sleep(step);
        } else {
            std::thread::sleep(std::time::Duration::from_millis(sleep_ms));
        }
        if sleep_ms < 16 {
            sleep_ms = (sleep_ms * 2).min(16);
        }
    }
}

/// Wait for a spawned child and drain any piped stdout / stderr concurrently so even a single
/// redirected pipe producing >64 KB cannot deadlock on a full OS pipe buffer.
/// Honors cooperative task cancellation by terminating and reaping the child process tree.
pub(crate) fn wait_and_drain_cancellable(
    mut child: Child,
    stdout: Option<Pipe<ChildStdout>>,
    stderr: Option<Pipe<ChildStderr>>,
    tree: &crate::pal::process::ProcessTree,
    can_cancel: bool,
    is_canceled: &dyn Fn() -> bool,
) -> Result<RunOutput, BuiltinError> {
    let h_o = stdout.map(|o| std::thread::spawn(move || read_all(&mut *o.lock())));
    let h_e = stderr.map(|e| std::thread::spawn(move || read_all(&mut *e.lock())));
    let outcome = wait_with_timeout_and_cancel(&mut child, -1, tree, can_cancel, is_canceled)?;
    let out_bytes = h_o.map(|h| h.join().unwrap_or_default()).unwrap_or_default();
    let err_bytes = h_e.map(|h| h.join().unwrap_or_default()).unwrap_or_default();
    match outcome {
        WaitOutcome::Exited(status) => Ok(RunOutput { status, stdout: out_bytes, stderr: err_bytes }),
        WaitOutcome::Canceled => Err(BuiltinError::Exception {
            class: "Std.OperationCanceledException",
            message: "The process wait was canceled.".into(),
        }),
        WaitOutcome::TimedOut => Err(BuiltinError::Exception {
            class: "Std.TimeoutException",
            message: "The process wait timed out.".into(),
        }),
    }
}

/// Drain the stdout / stderr readers into byte vecs (after the child exited).
pub(crate) fn drain_readers(
    stdout: Option<Pipe<ChildStdout>>, stderr: Option<Pipe<ChildStderr>>,
) -> std::io::Result<(Vec<u8>, Vec<u8>)> {
    let mut out = Vec::new();
    let mut err = Vec::new();
    if let Some(r) = stdout { r.lock().read_to_end(&mut out)?; }
    if let Some(r) = stderr { r.lock().read_to_end(&mut err)?; }
    Ok((out, err))
}

/// Read up to `count` bytes of a child's stdout / stderr into `buffer[offset..]`: the pipe
/// is cloned out under the table lock, read parked, copied into the `byte[]` unparked.
/// A pipe that was never piped (or was drained by a wait) reads as EOF.
fn read_pipe<R: Read + Send + 'static>(
    ctx: &VmContext, slot: i64, buffer: Value, offset: i64, count: i64,
    pick: fn(&ProcessSlot) -> Option<Pipe<R>>,
) -> Result<crate::exec::builtin_abi::Then<i64>, BuiltinError> {
    use crate::exec::builtin_abi::Blocking;
    let arr = crate::corelib::io::buffer::byte_array(&buffer, "buffer")?;
    let (off, n) = crate::corelib::io::buffer::check_buffer_range(offset, count, arr.borrow().len())?;
    let reader = state(ctx)?.slots.with_mut(slot as u64, |s| pick(s)).ok_or_else(|| handle_invalid(None, slot))?;
    let read = match reader {
        Some(r) if n > 0 => Blocking::new(move || {
            let mut tmp = vec![0u8; n];
            let got = r.lock().read(&mut tmp)?;
            tmp.truncate(got);
            Ok(tmp)
        }),
        _ => Blocking::ready(Vec::new()),
    };
    Ok(read.then(move |_ctx: &VmContext, bytes: Vec<u8>| {
        crate::corelib::io::buffer::write_byte_range(&arr.borrow(), off, &bytes);
        Ok(bytes.len() as i64)
    }))
}

/// The process builtins (builtin ABI v2): failures throw (module docs), waits run parked.
#[z42_rs::builtins]
pub(crate) mod typed {
    use super::{handle_invalid, start_error, timeout_error, CommandSpec, MaybeExited, ProcessSlot, RunFail, RunOutput};
    use crate::exec::builtin_abi::{Blocking, BuiltinError, Then};
    use crate::object::Value;
    use crate::vm::VmContext;
    use std::io::Write;

    /// `Process.Run()`: spawn, feed, wait, collect — runs parked and honors task cancellation.
    /// Returns `[exitCode, stdout, stderr, stdoutBytes, stderrBytes]`.
    #[allow(clippy::too_many_arguments)]
    #[builtin(name = "__process_run_sync")]
    pub(crate) fn process_run_sync(
        ctx: &VmContext,
        program: String, args: Vec<String>, env_keys: Vec<String>, env_vals: Vec<String>,
        env_remove: Vec<String>, env_clear: bool, cwd: Option<String>, stdin_mode: i64,
        stdin_bytes: Option<Vec<u8>>, stdout_mode: i64, stdout_path: Option<String>,
        stderr_mode: i64, stderr_path: Option<String>, timeout_ms: i64, own_process_group: bool,
    ) -> Blocking<RunOutput> {
        let cancel_node_id = ctx.core().exec().task_runtime.current_cancel_node(ctx.exec());
        let task_rt = ctx.core().exec().task_runtime.clone();
        Blocking::new(move || {
            let spec = CommandSpec {
                program, argv: args, env_keys, env_vals, env_remove, env_clear, cwd,
                stdin_mode, stdout_mode, stdout_path, stderr_mode, stderr_path,
            };
            super::run_to_end_cancellable(
                &spec,
                stdin_bytes,
                timeout_ms,
                own_process_group,
                cancel_node_id != 0,
                || task_rt.cancellation().is_canceled(cancel_node_id),
            ).map_err(|f| match f {
                RunFail::Start(e) => start_error(&spec.program, &e),
                RunFail::TimedOut => timeout_error(&spec.program, timeout_ms),
                RunFail::Canceled => BuiltinError::Exception {
                    class: "Std.OperationCanceledException",
                    message: "The process execution was canceled.".into(),
                },
                RunFail::Other(e) => e,
            })
        })
    }

    /// `Process.Spawn()` (legacy 12-arg entrypoint preserved for bootstrap seed compatibility).
    #[allow(clippy::too_many_arguments)]
    #[builtin(name = "__process_start")]
    pub(crate) fn process_start(
        program: String, args: Vec<String>, env_keys: Vec<String>, env_vals: Vec<String>,
        env_remove: Vec<String>, env_clear: bool, cwd: Option<String>, stdin_mode: i64,
        stdout_mode: i64, stdout_path: Option<String>, stderr_mode: i64, stderr_path: Option<String>,
    ) -> Then<i64> {
        process_start_grouped(
            program, args, env_keys, env_vals, env_remove, env_clear, cwd, stdin_mode,
            stdout_mode, stdout_path, stderr_mode, stderr_path, false,
        )
    }

    /// `Process.Spawn()` with explicit `own_process_group` tree ownership.
    #[allow(clippy::too_many_arguments)]
    #[builtin(name = "__process_start_grouped")]
    pub(crate) fn process_start_grouped(
        program: String, args: Vec<String>, env_keys: Vec<String>, env_vals: Vec<String>,
        env_remove: Vec<String>, env_clear: bool, cwd: Option<String>, stdin_mode: i64,
        stdout_mode: i64, stdout_path: Option<String>, stderr_mode: i64, stderr_path: Option<String>,
        own_process_group: bool,
    ) -> Then<i64> {
        let spec = CommandSpec {
            program, argv: args, env_keys, env_vals, env_remove, env_clear, cwd,
            stdin_mode, stdout_mode, stdout_path, stderr_mode, stderr_path,
        };
        Blocking::new(move || {
            let mut cmd = spec.command()?;
            if own_process_group {
                crate::pal::process::own_process_group(&mut cmd);
            }
            let child = cmd.spawn().map_err(|e| start_error(&spec.program, &e))?;
            Ok(ProcessSlot::spawned(spec.program, child, own_process_group))
        }).then(|ctx: &VmContext, slot| Ok(super::state(ctx)?.slots.insert_new(slot) as i64))
    }

    /// `ProcessHandle.Wait()` — consumes the slot; the wait + drain run parked and honor task cancellation.
    #[builtin(name = "__process_wait")]
    pub(crate) fn process_wait(ctx: &VmContext, slot: i64) -> Result<Blocking<RunOutput>, BuiltinError> {
        let mut s = super::state(ctx)?.slots.take(slot as u64).ok_or_else(|| handle_invalid(None, slot))?;
        let child = s.child.take().ok_or_else(|| handle_invalid(Some(&s.program), slot))?;
        // Close our stdin end first — a child reading its stdin to EOF would deadlock us.
        drop(s.stdin_writer.take());
        let (out, err) = (s.stdout_reader.take(), s.stderr_reader.take());
        let tree = s.tree;
        let cancel_node_id = ctx.core().exec().task_runtime.current_cancel_node(ctx.exec());
        let task_rt = ctx.core().exec().task_runtime.clone();
        Ok(Blocking::new(move || {
            super::wait_and_drain_cancellable(
                child,
                out,
                err,
                &tree,
                cancel_node_id != 0,
                &|| task_rt.cancellation().is_canceled(cancel_node_id),
            )
        }))
    }

    /// `TryWait()` — null while the child runs; once it exited, consumes the slot.
    #[builtin(name = "__process_try_wait")]
    pub(crate) fn process_try_wait(ctx: &VmContext, slot: i64) -> Result<Blocking<MaybeExited>, BuiltinError> {
        let polled = super::state(ctx)?.slots.with_mut(slot as u64, |s| match s.child.as_mut() {
            None => Err(handle_invalid(Some(&s.program), slot)),
            Some(c) => c.try_wait().map_err(BuiltinError::from),
        }).ok_or_else(|| handle_invalid(None, slot))??;
        let Some(status) = polled else { return Ok(Blocking::ready(MaybeExited(None))) };
        let mut s = super::state(ctx)?.slots.take(slot as u64).ok_or_else(|| handle_invalid(None, slot))?;
        drop(s.stdin_writer.take());
        let (out, err) = (s.stdout_reader.take(), s.stderr_reader.take());
        Ok(Blocking::new(move || {
            let (stdout, stderr) = super::drain_readers(out, err)?;
            Ok(MaybeExited(Some(RunOutput { status, stdout, stderr })))
        }))
    }

    /// `Kill()` (`force == false`: graceful `SIGTERM` on POSIX) vs `KillForce()` (`force == true`: `SIGKILL` / `TerminateProcess`).
    #[builtin(name = "__process_kill")]
    pub(crate) fn process_kill(ctx: &VmContext, slot: i64, force: bool) -> Result<(), BuiltinError> {
        super::state(ctx)?.slots.with_mut(slot as u64, |s| match s.child.as_mut() {
            None => Err(handle_invalid(Some(&s.program), slot)),
            Some(c) => {
                if let Ok(Some(_)) = c.try_wait() {
                    return Ok(());
                }
                s.tree.terminate(c, force);
                Ok(())
            }
        }).unwrap_or_else(|| Err(handle_invalid(None, slot)))
    }

    /// Write to the child's stdin (parked: a full pipe blocks). Stdin not piped, or
    /// already closed → `InvalidOperationException` (the handle stays valid).
    #[builtin(name = "__process_stdin_write")]
    pub(crate) fn process_stdin_write(ctx: &VmContext, slot: i64, bytes: Vec<u8>) -> Result<Blocking<()>, BuiltinError> {
        let writer = super::state(ctx)?.slots.with_mut(slot as u64, |s| s.stdin_writer.clone())
            .ok_or_else(|| handle_invalid(None, slot))?
            .ok_or_else(|| BuiltinError::InvalidOperation(
                "StandardIn has not been redirected (or was already closed).".into()))?;
        Ok(Blocking::new(move || writer.lock().write_all(&bytes).map_err(BuiltinError::from)))
    }

    /// Close our end of the child's stdin (the child sees EOF). Idempotent.
    #[builtin(name = "__process_stdin_close")]
    pub(crate) fn process_stdin_close(ctx: &VmContext, slot: i64) -> Result<(), BuiltinError> {
        let writer = super::state(ctx)?.slots.with_mut(slot as u64, |s| s.stdin_writer.take())
            .ok_or_else(|| handle_invalid(None, slot))?;
        // The descriptor closes outside the table lock, once no in-flight write holds a clone.
        drop(writer);
        Ok(())
    }

    #[builtin(name = "__process_pid")]
    pub(crate) fn process_pid(ctx: &VmContext, slot: i64) -> Result<i64, BuiltinError> {
        super::state(ctx)?.slots.with_mut(slot as u64, |s| match &s.child {
            Some(c) => Ok(c.id() as i64),
            None => Err(handle_invalid(Some(&s.program), slot)),
        }).unwrap_or_else(|| Err(handle_invalid(None, slot)))
    }

    /// `Dispose()` — idempotent; a live child (and its owned process group / job) is killed and reaped (parked).
    #[builtin(name = "__process_close")]
    pub(crate) fn process_close(ctx: &VmContext, slot: i64) -> Result<Blocking<()>, BuiltinError> {
        Ok(match super::state(ctx)?.slots.take(slot as u64) {
            None => Blocking::ready(()),
            Some(mut s) => match s.child.take() {
                None => Blocking::ready(()),
                Some(mut child) => {
                    let tree = s.tree;
                    Blocking::new(move || {
                        tree.kill(&mut child);
                        let _ = child.wait();
                        Ok(())
                    })
                }
            },
        })
    }

    /// `ReadStdout(buffer, offset, count) -> int` — 0 = EOF.
    #[builtin(name = "__process_stdout_read")]
    pub(crate) fn process_stdout_read(ctx: &VmContext, slot: i64, buffer: Value, offset: i64, count: i64) -> Result<Then<i64>, BuiltinError> {
        super::read_pipe(ctx, slot, buffer, offset, count, |s| s.stdout_reader.clone())
    }

    #[builtin(name = "__process_stderr_read")]
    pub(crate) fn process_stderr_read(ctx: &VmContext, slot: i64, buffer: Value, offset: i64, count: i64) -> Result<Then<i64>, BuiltinError> {
        super::read_pipe(ctx, slot, buffer, offset, count, |s| s.stderr_reader.clone())
    }

    /// `Process.Which(name)` — the resolved path, or null (rules at `pal::process::find_executable`).
    /// Stat-only (one `stat` per `PATH` entry): unparked, like `File.Exists`.
    #[builtin(name = "__process_which")]
    pub(crate) fn process_which(name: &str) -> Option<String> {
        crate::pal::process::find_executable(name)
    }
}

#[cfg(test)]
#[path = "process_tests.rs"]
mod process_tests;
