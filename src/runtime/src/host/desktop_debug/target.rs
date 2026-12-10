use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};
use std::sync::mpsc::{Receiver, SyncSender};

use anyhow::{ensure, Context, Result};
use serde_json::Value;

use super::Event;
use crate::pal::console::{HostSinks, OutputSink};
use crate::vm::program::{DebugSession, LoadOptions, LoadedProgram};
use crate::zpkg::ExecMode;

pub(super) struct Launch {
    program: PathBuf,
    root: PathBuf,
    canonical_root: PathBuf,
    cwd: PathBuf,
    args: Vec<String>,
}

impl Launch {
    pub(super) fn parse(arguments: &Value) -> Result<Self> {
        let cwd = canonical_dir(
            &arguments["cwd"]
                .as_str()
                .map(PathBuf::from)
                .unwrap_or(std::env::current_dir()?),
        )?;
        let program = cwd.join(
            arguments["program"]
                .as_str()
                .context("launch requires program")?,
        );
        ensure!(
            program.extension().is_some_and(|ext| ext == "zpkg"),
            "program must be a built .zpkg"
        );
        let root = std::path::absolute(cwd.join(arguments["sourceRoot"].as_str().unwrap_or(".")))?;
        let canonical_root = canonical_dir(&root)?;
        let mut args = Vec::new();
        if let Some(values) = arguments.get("args") {
            for arg in values
                .as_array()
                .context("args must be an array of strings")?
            {
                args.push(
                    arg.as_str()
                        .context("args must be an array of strings")?
                        .to_owned(),
                );
            }
        }
        Ok(Self {
            program,
            root,
            canonical_root,
            cwd,
            args,
        })
    }
}

fn canonical_dir(path: &Path) -> Result<PathBuf> {
    let path = path
        .canonicalize()
        .with_context(|| format!("cannot resolve {}", path.display()))?;
    ensure!(path.is_dir(), "{} must be a directory", path.display());
    Ok(path)
}

pub(super) struct Ready {
    pub(super) session: DebugSession,
    pub(super) sources: Sources,
}

pub(super) fn run(
    launch: Launch,
    libs: Option<PathBuf>,
    events: &SyncSender<Event>,
    start: Receiver<()>,
) {
    let cwd = launch.cwd.clone();
    let (program, ready) = match load(launch, libs, events) {
        Ok(pair) => pair,
        Err(error) => {
            let _ = events.send(Event::Ready(Err(error)));
            return;
        }
    };
    if events.send(Event::Ready(Ok(ready))).is_err() || start.recv().is_err() {
        return;
    }
    let result = std::env::set_current_dir(&cwd)
        .with_context(|| format!("cannot enter {}", cwd.display()))
        .and_then(|()| program.run_entry(None));
    let _ = events.send(Event::Exited(result));
    // The adapter exits with this target. Other VM threads can still be running.
    std::mem::forget(program);
}

fn load(
    launch: Launch,
    libs: Option<PathBuf>,
    events: &SyncSender<Event>,
) -> Result<(LoadedProgram, Ready)> {
    let file = launch
        .program
        .to_str()
        .context("program path must be UTF-8")?;
    let vfs = crate::pal::fs::default_vfs();
    let search = crate::vm::resolve_package_search(
        file,
        libs.as_deref(),
        &*vfs,
        crate::config::runtime_config(),
    );
    let sinks = HostSinks::new(Some(sink(events, "stdout")), Some(sink(events, "stderr")));
    let options = LoadOptions {
        mode: ExecMode::Interp,
        vfs,
        ..Default::default()
    };
    let mut program = LoadedProgram::load_debug_file(file, search, options, &sinks)?;
    program.resolve_app_entry(None)?;
    program.set_program_args(launch.args)?;
    let package = program
        .debug_package_name
        .as_deref()
        .context("program is missing package metadata")?;
    let sources = Sources::new(
        launch.root,
        launch.canonical_root,
        package,
        program.module(),
    );
    let session = program.prepare_debugger()?;
    Ok((program, Ready { session, sources }))
}

fn sink(events: &SyncSender<Event>, category: &'static str) -> OutputSink {
    let events = events.clone();
    OutputSink::rust(move |bytes| {
        let _ = events.send(Event::Output(
            category,
            String::from_utf8_lossy(bytes).into_owned(),
        ));
    })
}

pub(super) struct Sources {
    root: PathBuf,
    canonical_root: PathBuf,
    package: String,
    lines: BTreeMap<String, BTreeSet<u32>>,
}

impl Sources {
    fn new(
        root: PathBuf,
        canonical_root: PathBuf,
        package: &str,
        module: &crate::metadata::Module,
    ) -> Self {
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
        Self {
            root,
            canonical_root,
            package: prefix,
            lines,
        }
    }

    pub(super) fn key_for_path(&self, path: &str) -> Option<String> {
        let full = self.root.join(path).canonicalize().ok()?;
        let relative = full.strip_prefix(&self.canonical_root).ok()?.to_str()?;
        let relative = if cfg!(windows) {
            relative.replace('\\', "/")
        } else {
            relative.to_owned()
        };
        valid_relative(&relative).then(|| format!("{}{relative}", self.package))
    }

    pub(super) fn contains(&self, key: &str, line: u32) -> bool {
        self.lines
            .get(key)
            .is_some_and(|lines| lines.contains(&line))
    }

    pub(super) fn path_for_key(&self, key: &str) -> Option<PathBuf> {
        let relative = key.strip_prefix(&self.package)?;
        if !valid_relative(relative) {
            return None;
        }
        let path = self.root.join(relative);
        path.is_file().then_some(path)
    }
}

fn valid_relative(path: &str) -> bool {
    !path.is_empty()
        && Path::new(path)
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
}
