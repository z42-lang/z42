//! One local DAP session per desktop debugger subprocess.

mod target;
mod wire;

use std::collections::BTreeMap;
use std::io::{BufReader, Write};
use std::path::PathBuf;
use std::sync::mpsc::{self, RecvTimeoutError, SyncSender};
use std::time::Duration;

use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Value};

use crate::host::{DebugRegisterValue, DebugStopReason, DebugThreadId, DebugStepMode};
use crate::vm::program::{DebugSession, DebugStop};
use target::{Launch, Ready};
use wire::{Output, Request};

enum Event {
    Request(Request),
    InputClosed(Result<()>),
    Ready(Result<Ready>),
    Output(&'static str, String),
    Exited(Result<()>),
}

pub(crate) fn run(libs: Option<PathBuf>) -> Result<()> {
    let (input, output) = crate::pal::console::reserve_debug_stdio()?;
    let (send, receive) = mpsc::sync_channel(128);
    let input_events = send.clone();
    std::thread::Builder::new()
        .name("z42-dap-input".into())
        .spawn(move || {
            let result = read_input(BufReader::new(input), &input_events);
            let _ = input_events.send(Event::InputClosed(result));
        })?;
    let mut adapter = Adapter::new(output);
    loop {
        match receive.recv_timeout(Duration::from_millis(10)) {
            Ok(Event::Request(request)) => {
                if adapter.request(request, &libs, &send)? {
                    // A launched target belongs to this process. Exit while it is
                    // still stopped so dropping its handles cannot resume it.
                    std::process::exit(0);
                }
            }
            Ok(Event::InputClosed(Ok(()))) => std::process::exit(0),
            Ok(Event::InputClosed(result)) => return result,
            Ok(Event::Ready(result)) => adapter.ready(result)?,
            Ok(Event::Output(category, text)) => adapter
                .output
                .event("output", json!({ "category": category, "output": text }))?,
            Ok(Event::Exited(result)) => return adapter.exited(result),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return Ok(()),
        }
        adapter.collect_stops()?;
    }
}

fn read_input(mut input: impl std::io::BufRead, send: &SyncSender<Event>) -> Result<()> {
    while let Some(request) = wire::read_request(&mut input)? {
        if send.send(Event::Request(request)).is_err() {
            break;
        }
    }
    Ok(())
}

struct Adapter<W> {
    output: Output<W>,
    coordinates: Option<Coordinates>,
    target: Option<Ready>,
    pending_launch: Option<Request>,
    start: Option<mpsc::Sender<()>>,
    running: bool,
    threads: BTreeMap<u64, i32>,
    stops: BTreeMap<i32, Stopped>,
    next_frame: i32,
}

struct Stopped {
    stop: DebugStop,
    first_frame: i32,
}

impl<W: Write> Adapter<W> {
    fn new(output: W) -> Self {
        Self {
            output: Output::new(output),
            coordinates: None,
            target: None,
            pending_launch: None,
            start: None,
            running: false,
            threads: BTreeMap::new(),
            stops: BTreeMap::new(),
            next_frame: 1,
        }
    }

    fn request(
        &mut self,
        request: Request,
        libs: &Option<PathBuf>,
        events: &SyncSender<Event>,
    ) -> Result<bool> {
        if request.command == "disconnect" {
            self.output.respond(&request, Ok(json!({})))?;
            self.output.event("terminated", json!({}))?;
            return Ok(true);
        }
        if request.command == "launch" {
            match self.launch(&request.arguments, libs.clone(), events.clone()) {
                Ok(()) => self.pending_launch = Some(request),
                Err(error) => self.output.respond(&request, Err(error))?,
            }
            return Ok(false);
        }
        let result = self.dispatch(&request);
        self.output.respond(&request, result)?;
        Ok(false)
    }

    fn launch(
        &mut self,
        arguments: &Value,
        libs: Option<PathBuf>,
        events: SyncSender<Event>,
    ) -> Result<()> {
        ensure!(
            self.coordinates.is_some(),
            "initialize the adapter before launching"
        );
        ensure!(
            self.start.is_none() && self.target.is_none(),
            "the adapter already has a target"
        );
        let launch = Launch::parse(arguments)?;
        let (start, wait) = mpsc::channel();
        let stack = crate::config::runtime_config().vm_thread_stack_size();
        std::thread::Builder::new()
            .name("z42-debug-target".into())
            .stack_size(stack)
            .spawn(move || {
                match std::panic::catch_unwind(|| target::run(launch, libs, &events, wait)) {
                    Ok(()) => {}
                    Err(_) => {
                        let _ = events
                            .send(Event::Exited(Err(anyhow::anyhow!("debug target panicked"))));
                    }
                }
            })?;
        self.start = Some(start);
        Ok(())
    }

    fn ready(&mut self, result: Result<Ready>) -> Result<()> {
        let request = self
            .pending_launch
            .take()
            .context("missing launch request")?;
        match result {
            Ok(ready) => {
                self.target = Some(ready);
                self.output.respond(&request, Ok(json!({})))?;
                self.output.event("initialized", json!({}))
            }
            Err(error) => {
                self.start = None;
                self.output.respond(&request, Err(error))
            }
        }
    }

    fn exited(&mut self, result: Result<()>) -> Result<()> {
        if let Some(pending) = self.pending_launch.take() {
            self.output.respond(&pending, result.map(|()| json!({})))?;
            return self.output.event("terminated", json!({}));
        }
        let exit_code = if let Err(error) = result {
            self.output.event(
                "output",
                json!({"category":"stderr","output":format!("{error:#}\n")}),
            )?;
            1
        } else {
            0
        };
        self.output
            .event("exited", json!({ "exitCode": exit_code }))?;
        self.output.event("terminated", json!({}))
    }

    fn dispatch(&mut self, request: &Request) -> Result<Value> {
        let arguments = &request.arguments;
        match request.command.as_str() {
            "initialize" => self.initialize(arguments),
            "configurationDone" => {
                ensure!(self.target.is_some(), "target is not ready");
                self.start.take().context("already configured")?.send(())?;
                self.running = true;
                Ok(json!({}))
            }
            "setBreakpoints" => self.set_breakpoints(arguments),
            "setExceptionBreakpoints" => Ok(json!({ "breakpoints": [] })),
            "threads" => self.list_threads(),
            "z42/tasks" => {
                let scheduler = self.session()?.scheduler.upgrade().context("target exited")?;
                let (rows, truncated) = scheduler.debug_tasks(1024);
                let tasks: Vec<_> = rows.iter().map(|task| json!({
                    "id": task.id.to_string(), "scopeId": task.scope_id.to_string(),
                    "state": task.state, "cancelRequested": task.cancel_requested,
                    "waiters": task.waiters,
                })).collect();
                Ok(json!({ "tasks": tasks, "truncated": truncated }))
            }
            "stackTrace" => self.stack(arguments),
            "scopes" => self.scopes(arguments),
            "variables" => self.variables(arguments),
            "pause" => {
                let thread = self.vm_thread(id(arguments, "threadId")?)?;
                ensure!(
                    self.session()?.request_thread_pause(thread),
                    "thread has already exited"
                );
                Ok(json!({}))
            }
            "continue" => self.resume(arguments, None),
            "next" => self.resume(arguments, Some(DebugStepMode::Over)),
            "stepIn" => self.resume(arguments, Some(DebugStepMode::Into)),
            "stepOut" => self.resume(arguments, Some(DebugStepMode::Out)),
            command => bail!("unsupported debug request: {command}"),
        }
    }

    fn initialize(&mut self, arguments: &Value) -> Result<Value> {
        ensure!(
            self.coordinates.is_none(),
            "the adapter is already initialized"
        );
        ensure!(
            arguments["pathFormat"].as_str().unwrap_or("path") == "path",
            "pathFormat must be path"
        );
        self.coordinates = Some(Coordinates {
            lines_at_one: arguments["linesStartAt1"].as_bool().unwrap_or(true),
            columns_at_one: arguments["columnsStartAt1"].as_bool().unwrap_or(true),
        });
        Ok(
            json!({ "supportsConfigurationDoneRequest": true, "supportsSingleThreadExecutionRequests": true }),
        )
    }

    fn set_breakpoints(&self, arguments: &Value) -> Result<Value> {
        let target = self.target.as_ref().context("target is not ready")?;
        let coordinates = self.coordinates.context("adapter is not initialized")?;
        let path = arguments["source"]["path"]
            .as_str()
            .context("breakpoints require source.path")?;
        let key = target.sources.key_for_path(path);
        let modified = arguments["sourceModified"].as_bool() == Some(true);
        let mut verified = Vec::new();
        let mut response = Vec::new();
        if let Some(breakpoints) = arguments["breakpoints"].as_array() {
            for breakpoint in breakpoints {
                let line = breakpoint["line"]
                    .as_u64()
                    .and_then(|line| coordinates.vm_line(line));
                let supported = ["condition", "hitCondition", "logMessage"]
                    .iter()
                    .all(|key| breakpoint.get(*key).is_none());
                let binding = line.filter(|line| {
                    supported
                        && !modified
                        && key
                            .as_ref()
                            .is_some_and(|key| target.sources.contains(key, *line))
                });
                if let Some(line) = binding {
                    verified.push(line);
                    response.push(json!({ "verified": true, "line": coordinates.line(line) }));
                } else {
                    let message = if !supported {
                        "conditional breakpoints and logpoints are unavailable"
                    } else if modified {
                        "rebuild the package after changing this source"
                    } else {
                        "no executable code at this source line"
                    };
                    response.push(json!({ "verified": false, "line": breakpoint["line"], "message": message }));
                }
            }
        }
        if let Some(key) = key {
            target.session.set_breakpoints(key, verified);
        }
        Ok(json!({ "breakpoints": response }))
    }

    fn session(&self) -> Result<&DebugSession> {
        Ok(&self.target.as_ref().context("target is not ready")?.session)
    }

    fn thread_id(&mut self, thread: DebugThreadId) -> Result<i32> {
        let next = i32::try_from(self.threads.len() + 1)?;
        Ok(*self.threads.entry(thread.get()).or_insert(next))
    }

    fn vm_thread(&self, id: i32) -> Result<DebugThreadId> {
        let active = self.session()?.threads();
        active
            .into_iter()
            .find(|thread| self.threads.get(&thread.get()) == Some(&id))
            .context("unknown thread")
    }

    fn list_threads(&mut self) -> Result<Value> {
        let active = self.session()?.threads();
        let mut threads = Vec::with_capacity(active.len());
        for thread in active {
            let id = self.thread_id(thread)?;
            let mut name = format!("z42 thread {id}");
            if let Some(task) = self.stops.get(&id).and_then(|s| s.stop.task_id()) {
                name.push_str(&format!(" (task {task})"));
            }
            threads.push(json!({ "id": id, "name": name }));
        }
        Ok(json!({ "threads": threads }))
    }

    fn collect_stops(&mut self) -> Result<()> {
        if !self.running {
            return Ok(());
        }
        while let Some(stop) = self.session()?.wait_for_stop(Duration::ZERO) {
            let id = self.thread_id(stop.thread_id())?;
            let reason = match stop.reason() {
                DebugStopReason::Breakpoint => "breakpoint",
                DebugStopReason::Step => "step",
                DebugStopReason::Pause | DebugStopReason::PauseAll => "pause",
            };
            let first_frame = self.next_frame;
            let count = i32::try_from(stop.stack().len().max(1))?;
            self.next_frame = first_frame
                .checked_add(count)
                .context("debug frame identifiers exhausted")?;
            let mut body = json!({ "reason": reason, "threadId": id, "allThreadsStopped": false });
            if let Some(task) = stop.task_id() {
                body["description"] = json!(format!("{reason} in task {task}"));
                body["z42TaskId"] = json!(task.to_string());
            }
            self.stops.insert(id, Stopped { stop, first_frame });
            self.output.event("stopped", body)?;
        }
        Ok(())
    }

    fn stack(&self, arguments: &Value) -> Result<Value> {
        let target = self.target.as_ref().context("target is not ready")?;
        let id = id(arguments, "threadId")?;
        let stopped = self.stops.get(&id).context("thread is not stopped")?;
        let coordinates = self.coordinates.context("adapter is not initialized")?;
        let start = arguments["startFrame"]
            .as_u64()
            .unwrap_or(0)
            .try_into()
            .unwrap_or(usize::MAX);
        let levels = arguments["levels"]
            .as_u64()
            .unwrap_or(0)
            .try_into()
            .unwrap_or(usize::MAX);
        let total = stopped.stop.stack().len();
        let mut frames = Vec::new();
        for (i, frame) in stopped
            .stop
            .stack()
            .iter()
            .rev()
            .enumerate()
            .skip(start)
            .take(if levels == 0 { total } else { levels })
        {
            let mut location = json!({
                "id": stopped.first_frame + i as i32, "name": frame.func_name.as_ref(),
                "line": coordinates.line(frame.line), "column": coordinates.column(frame.column),
            });
            if let Some(path) = target.sources.path_for_key(&frame.file) {
                location["source"] = json!({ "name": path.file_name().map(|name| name.to_string_lossy()), "path": path });
            }
            frames.push(location);
        }
        Ok(json!({ "stackFrames": frames, "totalFrames": total }))
    }

    fn scopes(&self, arguments: &Value) -> Result<Value> {
        let frame = id(arguments, "frameId")?;
        let stopped = self
            .stops
            .values()
            .find(|stop| {
                frame >= stop.first_frame
                    && ((frame - stop.first_frame) as usize) < stop.stop.stack().len()
            })
            .context("unknown or resumed frame")?;
        let scopes = if stopped.first_frame == frame {
            let count = stopped.stop.registers().values.len();
            json!([{ "name": "Bytecode registers", "variablesReference": frame, "namedVariables": count, "expensive": false }])
        } else {
            json!([])
        };
        Ok(json!({ "scopes": scopes }))
    }

    fn variables(&self, arguments: &Value) -> Result<Value> {
        let reference = id(arguments, "variablesReference")?;
        let stopped = self
            .stops
            .values()
            .find(|stop| stop.first_frame == reference)
            .context("unknown or resumed scope")?;
        let start = arguments["start"]
            .as_u64()
            .unwrap_or(0)
            .try_into()
            .unwrap_or(usize::MAX);
        let count = arguments["count"]
            .as_u64()
            .unwrap_or(0)
            .try_into()
            .unwrap_or(usize::MAX);
        let registers = &stopped.stop.registers().values;
        let variables: Vec<_> = registers.iter().enumerate().skip(start).take(if count == 0 { registers.len() } else { count })
            .map(|(i, value)| json!({ "name": format!("r{i}"), "value": display_value(value), "variablesReference": 0 }))
            .collect();
        Ok(json!({ "variables": variables }))
    }

    fn resume(&mut self, arguments: &Value, step: Option<DebugStepMode>) -> Result<Value> {
        let id = id(arguments, "threadId")?;
        let single = arguments["singleThread"].as_bool() == Some(true);
        let stopped = self.stops.remove(&id).context("thread is not stopped")?;
        match step {
            Some(mode) => {
                if !single {
                    self.stops.clear();
                }
                stopped.stop.step(mode);
            }
            None if single => stopped.stop.resume(),
            None => {
                self.session()?.resume_all();
                self.stops.clear();
            }
        }
        Ok(json!({ "allThreadsContinued": !single }))
    }
}

fn id(arguments: &Value, key: &str) -> Result<i32> {
    arguments[key]
        .as_i64()
        .and_then(|id| i32::try_from(id).ok())
        .filter(|id| *id > 0)
        .with_context(|| format!("invalid {key}"))
}

fn display_value(value: &DebugRegisterValue) -> String {
    match value {
        DebugRegisterValue::Null => "null".into(),
        DebugRegisterValue::Bool(value) => value.to_string(),
        DebugRegisterValue::I64(value) => value.to_string(),
        DebugRegisterValue::F64(value) => value.to_string(),
        DebugRegisterValue::Char(value) => format!("{value:?}"),
        DebugRegisterValue::String { text, truncated } => {
            let marker = if *truncated { "…" } else { "" };
            format!("{text:?}{marker}")
        }
        DebugRegisterValue::Opaque => "<reference>".into(),
    }
}

#[derive(Clone, Copy)]
struct Coordinates {
    lines_at_one: bool,
    columns_at_one: bool,
}

impl Coordinates {
    fn vm_line(self, line: u64) -> Option<u32> {
        let offset = u64::from(!self.lines_at_one);
        u32::try_from(line.checked_add(offset)?)
            .ok()
            .filter(|line| *line != 0)
    }

    fn line(self, line: u32) -> u32 {
        line.saturating_sub(u32::from(!self.lines_at_one))
    }

    fn column(self, column: u32) -> u32 {
        column.saturating_sub(u32::from(!self.columns_at_one))
    }
}
