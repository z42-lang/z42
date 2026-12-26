pub(crate) mod buffer;
pub(crate) mod fs;
pub(crate) use fs::ProgramArgs;

use crate::exec::builtin_abi::Blocking;
use crate::vm::VmContext;
use std::cell::RefCell;

// ── R2 完整版 — TestIO sink dispatch ───────────────────────────────────────
//
// thread-local stack of capture buffers. install_*_sink pushes a fresh Vec;
// take_*_buffer pops the top and returns it as a String. While a sink is
// active, builtin_println / builtin_print / builtin_eprintln / builtin_eprint
// route to the top buffer instead of the process stdio.
//
// Stack semantics let nested TestIO.captureStdout calls work intuitively
// (inner capture sees inner output only; outer sees outer pre + post but
// not inner). See 变更 extend-z42-test-library scenario 5.

use parking_lot::Mutex;
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::LazyLock;

thread_local! {
    static STDOUT_SINKS: RefCell<Vec<Vec<u8>>> = const { RefCell::new(Vec::new()) };
    static STDERR_SINKS: RefCell<Vec<Vec<u8>>> = const { RefCell::new(Vec::new()) };
}

static ACTIVE_TASK_SINKS: AtomicUsize = AtomicUsize::new(0);
static TASK_STDOUT_SINKS: LazyLock<Mutex<HashMap<u64, Vec<Vec<u8>>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
static TASK_STDERR_SINKS: LazyLock<Mutex<HashMap<u64, Vec<Vec<u8>>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn push_task_sink(stream: Stream, tid: u64) {
    let map = match stream {
        Stream::Stdout => &TASK_STDOUT_SINKS,
        Stream::Stderr => &TASK_STDERR_SINKS,
    };
    map.lock().entry(tid).or_default().push(Vec::new());
    ACTIVE_TASK_SINKS.fetch_add(1, Ordering::Release);
}

fn take_task_sink(stream: Stream, tid: u64) -> Vec<u8> {
    let map = match stream {
        Stream::Stdout => &TASK_STDOUT_SINKS,
        Stream::Stderr => &TASK_STDERR_SINKS,
    };
    let mut g = map.lock();
    let popped = g.get_mut(&tid).and_then(|stack| stack.pop());
    if g.get(&tid).is_some_and(|stack| stack.is_empty()) {
        g.remove(&tid);
    }
    drop(g);
    if popped.is_some() {
        ACTIVE_TASK_SINKS.fetch_sub(1, Ordering::AcqRel);
    }
    popped.unwrap_or_default()
}

fn try_capture_task_sink(tid: u64, stream: Stream, text: &str, append_newline: bool) -> bool {
    if tid == 0 || ACTIVE_TASK_SINKS.load(Ordering::Acquire) == 0 {
        return false;
    }
    let map = match stream {
        Stream::Stdout => &TASK_STDOUT_SINKS,
        Stream::Stderr => &TASK_STDERR_SINKS,
    };
    let mut g = map.lock();
    if let Some(top) = g.get_mut(&tid).and_then(|stack| stack.last_mut()) {
        top.extend_from_slice(text.as_bytes());
        if append_newline {
            top.push(b'\n');
        }
        return true;
    }
    false
}

fn dispatch_host_sink(ctx: &VmContext, text: &str, append_newline: bool, stream: Stream) -> bool {
    // Cloned out before the call: host code may re-enter the host API and replace the sink.
    let Some(sink) = ctx.core().host_sinks().get(stream == Stream::Stderr) else { return false };
    if append_newline {
        let mut combined = String::with_capacity(text.len() + 1);
        combined.push_str(text);
        combined.push('\n');
        sink.write(combined.as_bytes());
    } else {
        sink.write(text.as_bytes());
    }
    true
}

#[derive(Clone, Copy, PartialEq)]
enum Stream {
    Stdout,
    Stderr,
}

/// Route a `Console.Write*` text. A capture sink — the embedding host's sink when the VM
/// has one, otherwise the innermost TestIO buffer — takes it right here, unparked:
/// a buffer append does not block, and the host callback may re-enter the host API (so it
/// must not run parked). Only a write to the process's own stdout / stderr can block — a
/// pipe whose reader stalls fills up — and that part is returned as a [`Blocking`] write,
/// run parked.
fn route(ctx: &VmContext, stream: Stream, text: String, append_newline: bool) -> Blocking<()> {
    if dispatch_host_sink(ctx, &text, append_newline, stream) {
        return Blocking::ready(());
    }
    if try_capture_task_sink(ctx.exec().current_task_id(), stream, &text, append_newline) {
        return Blocking::ready(());
    }
    let sinks = match stream {
        Stream::Stdout => &STDOUT_SINKS,
        Stream::Stderr => &STDERR_SINKS,
    };
    let captured = sinks.with(|sinks| match sinks.borrow_mut().last_mut() {
        Some(top) => {
            top.extend_from_slice(text.as_bytes());
            if append_newline { top.push(b'\n'); }
            true
        }
        None => false,
    });
    if captured {
        return Blocking::ready(());
    }
    Blocking::new(move || {
        // A pipe reader (e.g. a DAP client) can exit between messages.
        // print! would panic across the builtin ABI instead of raising IOException.
        match stream {
            Stream::Stdout => write_console(std::io::stdout().lock(), &text, append_newline)?,
            Stream::Stderr => write_console(std::io::stderr().lock(), &text, append_newline)?,
        }
        Ok(())
    })
}

fn write_console(mut out: impl std::io::Write, text: &str, newline: bool) -> std::io::Result<()> {
    out.write_all(text.as_bytes())?;
    if newline {
        out.write_all(b"\n")?;
    }
    Ok(())
}

/// One line from `r` without its line terminator; `""` at end of input (the
/// `Console.ReadLine` shape the stdlib declares — `string`, not `string?`).
fn read_line_from(r: &mut impl std::io::BufRead) -> std::io::Result<String> {
    let mut line = String::new();
    r.read_line(&mut line)?;
    Ok(line.trim_end_matches(['\n', '\r']).to_string())
}

/// `Console` builtins (builtin ABI v2).
///
/// `Write` / `WriteLine` stringify their argument through the user's `ToString` (z42
/// code: `reenters`), then route it ([`route`]): the process-stream write runs parked.
/// `ReadLine` waits for input for as long as the user likes — the whole read is parked.
/// The TestIO sinks push / pop this thread's capture stack ([`push_stdout_sink`] and
/// friends): no heap access, no blocking.
#[z42_rs::builtins]
pub(crate) mod typed {
    use super::{route, Stream};
    use crate::exec::builtin_abi::{Blocking, BuiltinError};
    use crate::object::Value;
    use crate::vm::VmContext;

    /// dispatch-tostring-in-native-stringify: the same string interpolation / `ToString()`
    /// produce — a user `ToString` is dispatched (boxed structs, record synthesis, enum
    /// member names), the short type name only without one.
    fn stringify(ctx: &VmContext, value: &Value) -> Result<String, BuiltinError> {
        crate::exec::ops::stringify_dispatch(ctx, value).map_err(BuiltinError::from_exception)
    }

    #[builtin(name = "__println", reenters)]
    pub(crate) fn println(ctx: &VmContext, value: &Value) -> Result<Blocking<()>, BuiltinError> {
        Ok(route(ctx, Stream::Stdout, stringify(ctx, value)?, true))
    }

    #[builtin(name = "__print", reenters)]
    pub(crate) fn print(ctx: &VmContext, value: &Value) -> Result<Blocking<()>, BuiltinError> {
        Ok(route(ctx, Stream::Stdout, stringify(ctx, value)?, false))
    }

    #[builtin(name = "__eprintln", reenters)]
    pub(crate) fn eprintln(ctx: &VmContext, value: &Value) -> Result<Blocking<()>, BuiltinError> {
        Ok(route(ctx, Stream::Stderr, stringify(ctx, value)?, true))
    }

    #[builtin(name = "__eprint", reenters)]
    pub(crate) fn eprint(ctx: &VmContext, value: &Value) -> Result<Blocking<()>, BuiltinError> {
        Ok(route(ctx, Stream::Stderr, stringify(ctx, value)?, false))
    }

    /// `Console.ReadLine()` — one line without its terminator; `""` at end of input.
    #[builtin(name = "__readline", blocking)]
    pub(crate) fn readline() -> Result<String, BuiltinError> {
        super::read_line_from(&mut std::io::stdin().lock()).map_err(BuiltinError::from)
    }

    #[builtin(name = "__console_read_bytes", blocking)]
    pub(crate) fn console_read_bytes(max_count: i64) -> Result<Vec<u8>, BuiltinError> {
        use std::io::Read;
        if max_count < 0 {
            return Err(BuiltinError::ArgumentOutOfRange("maxCount must be non-negative".into()));
        }
        if max_count == 0 { return Ok(Vec::new()); }
        let mut buf = vec![0; max_count.min(8192) as usize];
        let mut input = std::io::stdin().lock();
        let n = loop {
            match input.read(&mut buf) {
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                result => break result?,
            }
        };
        buf.truncate(n);
        Ok(buf)
    }

    #[builtin(name = "__console_flush", blocking)]
    pub(crate) fn console_flush() -> Result<(), BuiltinError> {
        use std::io::Write;
        std::io::stdout().flush().map_err(BuiltinError::from)
    }

}

#[z42_rs::builtins]
pub(crate) mod harness {
    use super::{push_task_sink, take_task_sink, Stream};
    use crate::vm::VmContext;

    #[builtin(name = "__test_io_install_stdout_sink")]
    pub(crate) fn test_io_install_stdout_sink(ctx: &VmContext) {
        let tid = ctx.exec().current_task_id();
        if tid != 0 {
            push_task_sink(Stream::Stdout, tid);
        } else {
            super::push_stdout_sink();
        }
    }

    #[builtin(name = "__test_io_take_stdout_buffer")]
    pub(crate) fn test_io_take_stdout_buffer(ctx: &VmContext) -> String {
        let tid = ctx.exec().current_task_id();
        let bytes = if tid != 0 {
            take_task_sink(Stream::Stdout, tid)
        } else {
            super::take_stdout_sink()
        };
        String::from_utf8_lossy(&bytes).into_owned()
    }

    #[builtin(name = "__test_io_install_stderr_sink")]
    pub(crate) fn test_io_install_stderr_sink(ctx: &VmContext) {
        let tid = ctx.exec().current_task_id();
        if tid != 0 {
            push_task_sink(Stream::Stderr, tid);
        } else {
            super::push_stderr_sink();
        }
    }

    #[builtin(name = "__test_io_take_stderr_buffer")]
    pub(crate) fn test_io_take_stderr_buffer(ctx: &VmContext) -> String {
        let tid = ctx.exec().current_task_id();
        let bytes = if tid != 0 {
            take_task_sink(Stream::Stderr, tid)
        } else {
            super::take_stderr_sink()
        };
        String::from_utf8_lossy(&bytes).into_owned()
    }
}

/// bench-stats-in-process-capture : Rust-side push of a
/// stdout-capture sink — the same thing the `__test_io_install_stdout_sink`
/// builtin does, for callers (test-runner) that don't have a z42 VmContext
/// to invoke the builtin through.
///
/// While installed, any subsequent `println` / `print` from z42 code on
/// this thread routes into the buffer instead of process stdout. Stack
/// semantics: pushing while one is already active nests — the inner
/// captures only its own output.
pub(crate) fn push_stdout_sink() {
    STDOUT_SINKS.with(|s| s.borrow_mut().push(Vec::new()));
}

/// bench-stats-in-process-capture : Rust-side pop of the
/// most-recent stdout sink. Returns the captured bytes (empty Vec when
/// no sink was installed). Caller may re-emit to process stdout if it
/// wants the user to still see the output in their terminal.
pub(crate) fn take_stdout_sink() -> Vec<u8> {
    STDOUT_SINKS.with(|s| s.borrow_mut().pop().unwrap_or_default())
}

/// The stderr counterpart of [`push_stdout_sink`].
pub(crate) fn push_stderr_sink() {
    STDERR_SINKS.with(|s| s.borrow_mut().push(Vec::new()));
}

/// The stderr counterpart of [`take_stdout_sink`].
pub(crate) fn take_stderr_sink() -> Vec<u8> {
    STDERR_SINKS.with(|s| s.borrow_mut().pop().unwrap_or_default())
}

#[cfg(test)]
mod io_tests;
