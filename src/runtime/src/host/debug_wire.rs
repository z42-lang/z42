//! Authenticated loopback debug-session wire (`Z42/2`) for out-of-process toolchains (`z42d`).
//!
//! Keeps DAP JSON framing, coordinate translation, and source mapping strictly in the toolchain
//! while exposing `DebugSession` control (breakpoints, stepping, stack/register snapshots, and
//! scheduler task inspection) over a tab-delimited text protocol on `127.0.0.1`.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, TcpStream};
use std::path::{Component, Path, PathBuf};
use std::sync::mpsc::{self, RecvTimeoutError, SyncSender};
use std::time::Duration;

use anyhow::{bail, ensure, Context, Result};

use crate::host::{DebugRegisterValue, DebugStepMode, DebugStopReason, DebugThreadId};
use crate::pal::console::HostSinks;
use crate::vm::program::{DebugSession, DebugStop, LoadOptions, LoadedProgram, RemoteDebug};
use crate::zpkg::ExecMode;

const MAX_RECORD_BYTES: u64 = 65536;

enum Event {
    Cmd(String),
    InputClosed,
    Exited(Result<()>),
}

pub(crate) fn run(
    file: &str,
    entry: Option<String>,
    args: Vec<String>,
    libs_dir: Option<PathBuf>,
    config: RemoteDebug,
) -> Result<()> {
    let vfs = crate::pal::fs::default_vfs();
    let search = crate::vm::resolve_package_search(
        file,
        libs_dir.as_deref(),
        &*vfs,
        crate::config::runtime_config(),
    );
    let options = LoadOptions {
        mode: ExecMode::Interp,
        vfs,
        ..Default::default()
    };
    let mut program = LoadedProgram::load_debug_file(file, search, options, &HostSinks::default())?;
    program.resolve_app_entry(entry.as_deref())?;
    program.set_program_args(args)?;
    let package = program
        .debug_package_name
        .clone()
        .context("program is missing package metadata")?;
    let lines = collect_breakpoint_lines(&package, program.module());
    let session = program.prepare_debugger()?;

    let timeout = Duration::from_millis(config.timeout_ms.into());
    let mut writer = TcpStream::connect_timeout(&(Ipv4Addr::LOCALHOST, config.port).into(), timeout)
        .with_context(|| format!("debug session failed to connect to 127.0.0.1:{}", config.port))?;
    writer.set_write_timeout(Some(timeout))?;
    writer.set_nodelay(true)?;
    let reader_stream = writer.try_clone()?;

    // Handshake: authenticate and publish package name + valid breakpoint lines.
    writeln!(writer, "Z42/2\t{}", config.token)?;
    writeln!(writer, "PKG\t{}", escape_field(&package))?;
    for (file_key, file_lines) in &lines {
        let csv = join_u32(file_lines.iter().copied());
        writeln!(writer, "LINES\t{}\t{csv}", escape_field(file_key))?;
    }
    writeln!(writer, "READY")?;
    writer.flush()?;

    let (send, receive) = mpsc::sync_channel(128);
    let reader_send = send.clone();
    let reader_handle = std::thread::Builder::new()
        .name("z42-debug-wire-in".into())
        .spawn(move || read_commands(BufReader::new(reader_stream), &reader_send))?;

    let mut host = WireHost {
        writer,
        session,
        program: Some((program, entry)),
        running: false,
        stops: BTreeMap::new(),
    };

    loop {
        match receive.recv_timeout(Duration::from_millis(10)) {
            Ok(Event::Cmd(line)) => {
                if host.handle_command(&line, &send)? {
                    std::process::exit(0);
                }
            }
            Ok(Event::InputClosed) => std::process::exit(0),
            Ok(Event::Exited(result)) => {
                let _ = io::stdout().flush();
                let _ = io::stderr().flush();
                match result {
                    Ok(()) => writeln!(host.writer, "EXIT\t0\t")?,
                    Err(err) => writeln!(host.writer, "EXIT\t1\t{}", escape_field(&format!("{err:#}")))?,
                }
                let _ = host.writer.flush();
                finish_graceful_wire_exit(&host.writer, &receive, reader_handle);
                return Ok(());
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return Ok(()),
        }
        host.collect_stops()?;
    }
}

/// Half-close the outbound wire (`FIN`) and wait for the adapter to close its end before
/// returning to process exit; otherwise an active `ReadFile`/`WSARecv` on `reader_stream`
/// during Windows `ExitProcess` triggers an abortive `RST` that discards unread `EXIT` bytes.
fn finish_graceful_wire_exit(
    writer: &TcpStream,
    receive: &mpsc::Receiver<Event>,
    reader_handle: std::thread::JoinHandle<()>,
) {
    let _ = writer.shutdown(std::net::Shutdown::Write);
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    let mut input_closed = false;
    while let Some(rem) = deadline.checked_duration_since(std::time::Instant::now()) {
        match receive.recv_timeout(rem) {
            Ok(Event::InputClosed) | Err(RecvTimeoutError::Disconnected) => {
                input_closed = true;
                break;
            }
            Ok(Event::Cmd(line)) if line.starts_with("DISCONNECT") => {
                if matches!(
                    receive.recv_timeout(Duration::from_millis(100)),
                    Ok(Event::InputClosed) | Err(RecvTimeoutError::Disconnected)
                ) {
                    input_closed = true;
                }
                break;
            }
            Err(RecvTimeoutError::Timeout) => break,
            Ok(_) => {}
        }
    }
    if input_closed {
        let _ = reader_handle.join();
    }
}

struct WireHost {
    writer: TcpStream,
    session: DebugSession,
    program: Option<(LoadedProgram, Option<String>)>,
    running: bool,
    stops: BTreeMap<u64, DebugStop>,
}

impl WireHost {
    fn handle_command(&mut self, line: &str, events: &SyncSender<Event>) -> Result<bool> {
        let mut parts = line.split('\t');
        let Some(cmd) = parts.next() else {
            return Ok(false);
        };
        match cmd {
            "DISCONNECT" => return Ok(true),
            "START" => {
                let Some((program, entry)) = self.program.take() else {
                    writeln!(self.writer, "ERR\talready started")?;
                    self.writer.flush()?;
                    return Ok(false);
                };
                self.running = true;
                let tx = events.clone();
                let stack = crate::config::runtime_config().vm_thread_stack_size();
                std::thread::Builder::new()
                    .name("z42-debug-target".into())
                    .stack_size(stack)
                    .spawn(move || {
                        let res = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            program.run_entry(entry.as_deref())
                        })) {
                            Ok(r) => r,
                            Err(_) => Err(anyhow::anyhow!("debug target panicked")),
                        };
                        let _ = tx.send(Event::Exited(res));
                        std::mem::forget(program);
                    })?;
                writeln!(self.writer, "OK")?;
            }
            "SETBP" => {
                let file = unescape_field(parts.next().unwrap_or(""))?;
                let csv = parts.next().unwrap_or("");
                let lines = parse_u32_csv(csv)?;
                self.session.set_breakpoints(file, lines);
                writeln!(self.writer, "OK")?;
            }
            "THREADS" => {
                let ids: Vec<u64> = self.session.threads().into_iter().map(|t| t.get()).collect();
                writeln!(self.writer, "THREADS\t{}", join_u64(ids))?;
            }
            "TASKS" => {
                let Some(scheduler) = self.session.scheduler.upgrade() else {
                    writeln!(self.writer, "ERR\ttarget exited")?;
                    self.writer.flush()?;
                    return Ok(false);
                };
                let (rows, truncated) = scheduler.debug_tasks(1024);
                writeln!(self.writer, "TASKS\t{}\t{}", u8::from(truncated), rows.len())?;
                for task in &rows {
                    writeln!(
                        self.writer,
                        "TASK\t{}\t{}\t{}\t{}\t{}",
                        task.id,
                        task.scope_id,
                        escape_field(task.state),
                        u8::from(task.cancel_requested),
                        task.waiters,
                    )?;
                }
            }
            "PAUSE" => {
                let tid: u64 = parts
                    .next()
                    .and_then(|s| s.parse().ok())
                    .context("invalid PAUSE thread id")?;
                if self.session.request_thread_pause(DebugThreadId(tid)) {
                    writeln!(self.writer, "OK")?;
                } else {
                    writeln!(self.writer, "ERR\tthread has already exited")?;
                }
            }
            "RESUME" => {
                let tid: u64 = parts
                    .next()
                    .and_then(|s| s.parse().ok())
                    .context("invalid RESUME thread id")?;
                let single = parts.next() == Some("1");
                let step = match parts.next().unwrap_or("cont") {
                    "cont" => None,
                    "over" => Some(DebugStepMode::Over),
                    "into" => Some(DebugStepMode::Into),
                    "out" => Some(DebugStepMode::Out),
                    other => bail!("invalid RESUME mode: {other}"),
                };
                let Some(stopped) = self.stops.remove(&tid) else {
                    writeln!(self.writer, "ERR\tthread is not stopped")?;
                    self.writer.flush()?;
                    return Ok(false);
                };
                match step {
                    Some(mode) => {
                        if !single {
                            self.stops.clear();
                        }
                        stopped.step(mode);
                    }
                    None if single => stopped.resume(),
                    None => {
                        self.session.resume_all();
                        self.stops.clear();
                    }
                }
                writeln!(self.writer, "OK")?;
            }
            other => {
                writeln!(self.writer, "ERR\tunsupported wire command: {}", escape_field(other))?;
            }
        }
        self.writer.flush()?;
        Ok(false)
    }

    fn collect_stops(&mut self) -> Result<()> {
        if !self.running {
            return Ok(());
        }
        while let Some(stop) = self.session.wait_for_stop(Duration::ZERO) {
            let tid = stop.thread_id().get();
            let reason = match stop.reason() {
                DebugStopReason::Breakpoint => "breakpoint",
                DebugStopReason::Step => "step",
                DebugStopReason::Pause | DebugStopReason::PauseAll => "pause",
            };
            let task = stop.task_id().map(|id| id.to_string()).unwrap_or_default();
            let frames = stop.stack();
            let regs = &stop.registers().values;
            writeln!(
                self.writer,
                "STOP\t{tid}\t{reason}\t{task}\t{}\t{}",
                frames.len(),
                regs.len()
            )?;
            for frame in frames.iter().rev() {
                writeln!(
                    self.writer,
                    "FRAME\t{}\t{}\t{}\t{}",
                    frame.line,
                    frame.column,
                    escape_field(&frame.file),
                    escape_field(&frame.func_name),
                )?;
            }
            for reg in regs {
                writeln!(self.writer, "REG\t{}", escape_field(&display_value(reg)))?;
            }
            self.writer.flush()?;
            self.stops.insert(tid, stop);
        }
        Ok(())
    }
}

fn read_commands(mut input: impl BufRead, send: &SyncSender<Event>) {
    loop {
        let mut row = String::new();
        let Ok(n) = (&mut input).take(MAX_RECORD_BYTES + 1).read_line(&mut row) else {
            break;
        };
        if n == 0 || row.pop() != Some('\n') || row.contains(['\r', '\0']) {
            break;
        }
        if send.send(Event::Cmd(row)).is_err() {
            break;
        }
    }
    let _ = send.send(Event::InputClosed);
}

fn collect_breakpoint_lines(
    package: &str,
    module: &crate::metadata::Module,
) -> BTreeMap<String, BTreeSet<u32>> {
    let prefix = format!("{package}:/");
    let mut lines: BTreeMap<String, BTreeSet<u32>> = BTreeMap::new();
    for function in &module.functions {
        let table = function.line_table();
        for index in 0..table.len() {
            let Some(entry) = crate::zpkg::debug::breakpoint_line(table, index) else {
                continue;
            };
            let Some(file) = &entry.file else { continue };
            let Some(relative) = file.strip_prefix(&prefix) else {
                continue;
            };
            if !valid_relative(relative) {
                continue;
            }
            lines.entry(file.clone()).or_default().insert(entry.line);
        }
    }
    lines
}

fn valid_relative(path: &str) -> bool {
    !path.is_empty()
        && Path::new(path)
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
}

fn display_value(value: &DebugRegisterValue) -> String {
    match value {
        DebugRegisterValue::Null => "null".into(),
        DebugRegisterValue::Bool(v) => v.to_string(),
        DebugRegisterValue::I64(v) => v.to_string(),
        DebugRegisterValue::F64(v) => v.to_string(),
        DebugRegisterValue::Char(v) => format!("{v:?}"),
        DebugRegisterValue::String { text, truncated } => {
            let marker = if *truncated { "…" } else { "" };
            format!("{text:?}{marker}")
        }
        DebugRegisterValue::Opaque => "<reference>".into(),
    }
}

pub(crate) fn escape_field(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            other => out.push(other),
        }
    }
    out
}

pub(crate) fn unescape_field(s: &str) -> Result<String> {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        let Some(esc) = chars.next() else {
            bail!("trailing escape in debug wire field");
        };
        match esc {
            '\\' => out.push('\\'),
            't' => out.push('\t'),
            'n' => out.push('\n'),
            'r' => out.push('\r'),
            other => bail!("unknown escape `\\{other}` in debug wire field"),
        }
    }
    Ok(out)
}

fn join_u32(iter: impl IntoIterator<Item = u32>) -> String {
    let mut out = String::new();
    for (i, v) in iter.into_iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        out.push_str(&v.to_string());
    }
    out
}

fn join_u64(iter: impl IntoIterator<Item = u64>) -> String {
    let mut out = String::new();
    for (i, v) in iter.into_iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        out.push_str(&v.to_string());
    }
    out
}

fn parse_u32_csv(csv: &str) -> Result<Vec<u32>> {
    if csv.is_empty() {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    for part in csv.split(',') {
        let line: u32 = part
            .parse()
            .with_context(|| format!("invalid line number `{part}`"))?;
        ensure!(line != 0, "line number must be >= 1");
        out.push(line);
    }
    Ok(out)
}

#[cfg(test)]
#[path = "debug_wire_tests.rs"]
mod tests;
