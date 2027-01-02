//! Shared transactions for the process-wide embedding session.

use crate::pal::thread::RunError;
use std::collections::HashMap;
use std::sync::{Arc, RwLock, RwLockReadGuard, RwLockWriteGuard};

use super::{ExecMode, LoadedProgram, Z42HostStatus as Status};
use crate::exec::EntryError;
use crate::loader::ImageCache;
use crate::object::Value;
use crate::pal::console::{HostSinks, OutputSink};
use crate::pal::fs::Vfs;

type Token = usize;
type Result<T> = std::result::Result<T, Failure>;

pub(super) struct Failure {
    pub(super) status: Status,
    pub(super) message: String,
}

impl Failure {
    pub(super) fn new(status: Status, message: impl Into<String>) -> Self {
        Self {
            status,
            message: message.into(),
        }
    }

    pub(super) fn not_initialized() -> Self {
        Self::new(
            Status::NotInit,
            "VM is not initialized or the session ended during the call",
        )
    }
}

/// Owned configuration for a host session.
pub(super) struct SessionConfig {
    pub(super) exec_mode: Option<ExecMode>,
    pub(super) file_resolver: Option<Arc<dyn super::FileResolver>>,
    pub(super) vfs: Arc<dyn Vfs>,
}

/// Build-time eligibility at host initialization. Components are prepared on load.
pub(super) fn mode_supported(mode: Option<ExecMode>) -> bool {
    match mode {
        None | Some(ExecMode::Interp) => true,
        Some(ExecMode::Jit) => cfg!(all(feature = "jit", z42_jit_supported)),
        Some(ExecMode::Aot) => cfg!(all(feature = "aot", z42_aot_supported)),
        Some(ExecMode::AotJit) => {
            cfg!(all(feature = "aot", z42_aot_supported, feature = "jit", z42_jit_supported))
        }
        Some(ExecMode::AotInterp) => {
            cfg!(all(feature = "aot", z42_aot_supported, feature = "interp"))
        }
    }
}

impl SessionConfig {
    pub(super) fn load_options(&self) -> crate::host::LoadOptions {
        crate::host::LoadOptions {
            native: Default::default(),
            allow_profiling: true,
            mode: self.exec_mode.unwrap_or_else(super::default_mode),
            vfs: Arc::clone(&self.vfs),
            file_resolver: self.file_resolver.clone(),
        }
    }
}

impl std::fmt::Debug for SessionConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionConfig")
            .field("exec_mode", &self.exec_mode)
            .field("file_resolver", &self.file_resolver.is_some())
            .finish()
    }
}

#[derive(Clone, Copy)]
struct Entry {
    module: Token,
    function: usize,
}

struct Session {
    token: Token,
    config: SessionConfig,
    image_cache: Arc<ImageCache>,
    /// The host's output sinks; every VM the session loads holds a clone.
    sinks: HostSinks,
    #[cfg(all(feature = "static-embedding", feature = "debugger-hooks"))]
    debug: HostDebug,
    modules: HashMap<Token, Arc<LoadedProgram>>,
    entries: HashMap<Token, Entry>,
}

struct Registry {
    next: Token,
    session: Option<Session>,
}

impl Registry {
    // Tokens cross the ABI as opaque non-null pointers and are never dereferenced.
    // Issuing them across sessions prevents a stale token from aliasing a new one.
    fn allocate(&mut self) -> Result<Token> {
        let token = self.next;
        self.next = token
            .checked_add(1)
            .ok_or_else(|| Failure::new(Status::Internal, "host handles exhausted"))?;
        Ok(token)
    }

    fn session(&self, token: Token) -> Result<&Session> {
        self.session
            .as_ref()
            .filter(|session| session.token == token)
            .ok_or_else(Failure::not_initialized)
    }

    fn session_mut(&mut self, token: Token) -> Result<&mut Session> {
        self.session
            .as_mut()
            .filter(|session| session.token == token)
            .ok_or_else(Failure::not_initialized)
    }
}

static HOST: RwLock<Registry> = RwLock::new(Registry {
    next: 1,
    session: None,
});

fn read() -> Result<RwLockReadGuard<'static, Registry>> {
    HOST.read()
        .map_err(|_| Failure::new(Status::Internal, "host state lock poisoned"))
}

fn write() -> Result<RwLockWriteGuard<'static, Registry>> {
    HOST.write()
        .map_err(|_| Failure::new(Status::Internal, "host state lock poisoned"))
}

pub(super) fn current() -> Result<Token> {
    read()?
        .session
        .as_ref()
        .map(|session| session.token)
        .ok_or_else(Failure::not_initialized)
}

pub(super) fn initialize(config: SessionConfig, sinks: HostSinks) -> Result<Token> {
    #[cfg(feature = "native-interop")]
    crate::interop::install_native_panic_forwarder();

    let mut registry = write()?;
    if registry.session.is_some() {
        return Err(Failure::new(
            Status::AlreadyInit,
            "VM is already initialized",
        ));
    }
    let token = registry.allocate()?;
    registry.session = Some(Session {
        token,
        config,
        image_cache: Arc::new(ImageCache::default()),
        sinks,
        #[cfg(all(feature = "static-embedding", feature = "debugger-hooks"))]
        debug: HostDebug::default(),
        modules: HashMap::new(),
        entries: HashMap::new(),
    });
    drop(registry);
    Ok(token)
}

pub(super) fn shutdown(token: Token) -> Result<()> {
    let mut registry = write()?;
    registry.session(token)?;
    let retired = registry.session.take();
    drop(registry);
    // Resource and Rust callback destructors can re-enter the host.
    let sinks = retired.as_ref().map(|session| session.sinks.clear());
    drop(retired);
    drop(sinks);
    Ok(())
}

#[cfg(all(feature = "static-embedding", feature = "debugger-hooks"))]
#[derive(Default)]
struct HostDebug {
    remote: Option<crate::vm::program::RemoteDebug>,
    callback: Option<(BreakpointCallback, usize)>,
    lines: HashMap<String, Vec<u32>>,
    // Keep each loaded module's controller alive until the session shuts down.
    controllers: Vec<crate::vm::program::DebugSession>,
}

#[cfg(all(feature = "static-embedding", feature = "debugger-hooks"))]
pub(super) type BreakpointCallback = z42_abi::host::Z42BreakpointFn;

#[cfg(all(feature = "static-embedding", feature = "debugger-hooks", not(target_arch = "wasm32")))]
pub(super) fn remote_debug(token: Token, config: crate::vm::program::RemoteDebug) -> Result<()> {
    let mut registry = write()?;
    let session = registry.session_mut(token)?;
    if !session.modules.is_empty() || session.debug.callback.is_some() || session.debug.remote.is_some() {
        return Err(Failure::new(Status::BadConfig, "configure one debugger before loading modules"));
    }
    session.debug.remote = Some(config);
    Ok(())
}

#[cfg(all(feature = "static-embedding", feature = "debugger-hooks"))]
pub(super) fn breakpoint(token: Token, file: &str, line: u32, callback: BreakpointCallback, cookie: usize) -> Result<()> {
    if file.is_empty() || line == 0 {
        return Err(Failure::new(Status::BadConfig, "expected a source file and a positive line"));
    }
    let mut registry = write()?;
    let session = registry.session_mut(token)?;
    if session.debug.remote.is_some() {
        return Err(Failure::new(Status::BadConfig, "remote debugger already configured"));
    }
    if !session.modules.is_empty() {
        return Err(Failure::new(Status::BadConfig, "register breakpoints before loading modules"));
    }
    if let Some((prev, context)) = session.debug.callback {
        if context != cookie || !std::ptr::fn_addr_eq(prev, callback) {
            return Err(Failure::new(Status::BadConfig, "use one breakpoint callback per host"));
        }
    }
    session.debug.callback = Some((callback, cookie));
    session.debug.lines.entry(file.to_owned()).or_default().push(line);
    Ok(())
}

#[cfg(all(feature = "static-embedding", feature = "debugger-hooks"))]
fn attach(token: Token, program: &mut LoadedProgram) -> Result<Option<crate::vm::program::DebugSession>> {
    let (lines, callback, cookie) = {
        let registry = read()?;
        let debug = &registry.session(token)?.debug;
        if let Some(config) = debug.remote.clone() {
            // Never hold the host registry lock across a network handshake.
            drop(registry);
            return program.prepare_remote_debugger(config).map(Some)
                .map_err(|e| Failure::new(Status::BadConfig, format!("preparing debugger: {e:#}")));
        }
        let Some((callback, cookie)) = debug.callback else { return Ok(None); };
        (debug.lines.clone(), callback, cookie)
    };
    let controller = program.observe_breakpoints(Arc::new(move |file, line, column, name| {
        // SAFETY: the host guarantees callback lifetime and borrows both slices only for this call.
        unsafe { callback(cookie, file.as_ptr(), file.len(), line, column, name.as_ptr(), name.len()); }
    }))
        .map_err(|e| Failure::new(Status::BadConfig, format!("preparing debugger: {e:#}")))?;
    for (file, lines) in lines { controller.set_breakpoints(file, lines); }
    Ok(Some(controller))
}

pub(super) fn load(token: Token, name: Option<&str>, bytes: &[u8]) -> Result<Token> {
    let (options, cache, sinks) = {
        let registry = read()?;
        let session = registry.session(token)?;
        (
            session.config.load_options(),
            Arc::clone(&session.image_cache),
            session.sinks.clone(),
        )
    };
    let program = LoadedProgram::load_named_bytes_with_cache(bytes, name, options, &cache, &sinks)
        .map_err(|error| Failure::new(Status::BadZbc, format!("{error:#}")))?;
    #[cfg(all(feature = "static-embedding", feature = "debugger-hooks"))]
    let (program, controller) = {
        let mut program = program;
        let controller = attach(token, &mut program)?;
        (program, controller)
    };

    let mut registry = write()?;
    registry.session(token)?;
    let module = registry.allocate()?;
    let session = registry.session_mut(token)?;
    #[cfg(all(feature = "static-embedding", feature = "debugger-hooks"))]
    session.debug.controllers.extend(controller);
    session.modules.insert(module, Arc::new(program));
    Ok(module)
}

pub(super) fn run_app(
    token: Token,
    name: &str,
    entry: Option<&str>,
    arguments: Vec<String>,
) -> Result<()> {
    let (options, cache, sinks) = {
        let registry = read()?;
        let session = registry.session(token)?;
        (
            session.config.load_options(),
            Arc::clone(&session.image_cache),
            session.sinks.clone(),
        )
    };
    if options.file_resolver.is_none() {
        return Err(Failure::new(Status::BadConfig, "application startup requires a file resolver"));
    }
    let program = LoadedProgram::load_resolved_app(name, options, &cache, &sinks)
        .map_err(|error| Failure::new(Status::BadZbc, format!("{error:#}")))?;
    #[cfg(all(feature = "static-embedding", feature = "debugger-hooks"))]
    let (program, _controller) = {
        let mut program = program;
        let controller = attach(token, &mut program)?;
        (program, controller)
    };
    let function = program.resolve_app_entry(entry)
        .map_err(|error| Failure::new(Status::EntryNotFound, format!("{error:#}")))?;
    program.set_program_args(arguments)
        .map_err(|error| Failure::new(Status::Internal, format!("{error:#}")))?;

    let stack = program.thread_stack_size();
    match crate::pal::thread::run_with_stack("z42-embedded-run", stack, move || {
        read()?.session(token)?;
        program.run_with_exit_report(|| {
            program.invoke_index(function, &[]).map_err(|error| invocation_failure(&program, error)).map(|_| ())
        })
    }) {
        Ok(outcome) => outcome,
        Err(RunError::Panicked) => {
            Err(Failure::new(Status::Internal, "application VM thread panicked"))
        }
        Err(RunError::Spawn(error)) => {
            Err(Failure::new(Status::Internal, format!("starting application VM thread: {error}")))
        }
    }
}

pub(super) fn resolve(token: Token, module: Token, fqn: &str) -> Result<Token> {
    let mut registry = write()?;
    let session = registry.session(token)?;
    if module < session.token {
        return Err(Failure::not_initialized());
    }
    let program = session
        .modules
        .get(&module)
        .ok_or_else(|| Failure::new(Status::EntryNotFound, "module handle is stale or invalid"))?;
    let function = program
        .resolve_entry(fqn)
        .map_err(|error| Failure::new(Status::EntryNotFound, format!("{error:#}")))?;
    let entry = registry.allocate()?;
    registry
        .session_mut(token)?
        .entries
        .insert(entry, Entry { module, function });
    Ok(entry)
}

pub(super) fn invoke(
    token: Token,
    entry: Token,
    arguments: impl FnOnce() -> Result<Vec<Value>>,
) -> Result<Option<Value>> {
    let (program, function) = {
        let registry = read()?;
        let session = registry.session(token)?;
        if entry < session.token {
            return Err(Failure::not_initialized());
        }
        let entry = session.entries.get(&entry).ok_or_else(|| {
            Failure::new(Status::EntryNotFound, "entry handle is stale or invalid")
        })?;
        let program = session.modules.get(&entry.module).ok_or_else(|| {
            Failure::new(Status::Internal, "module backing this entry is missing")
        })?;
        (Arc::clone(program), entry.function)
    };
    let args = arguments()?;
    program.invoke_index(function, &args).map_err(|error| invocation_failure(&program, error))
}

pub(super) fn poll(token: Token, module: Token, budget: u32) -> Result<u32> {
    let program = {
        let registry = read()?;
        let session = registry.session(token)?;
        if module < session.token {
            return Err(Failure::not_initialized());
        }
        Arc::clone(session.modules.get(&module).ok_or_else(|| {
            Failure::new(Status::EntryNotFound, "module handle is stale or invalid")
        })?)
    };
    program
        .poll_tasks(budget)
        .map_err(|error| invocation_failure(&program, error))
}

fn invocation_failure(program: &LoadedProgram, error: EntryError) -> Failure {
    let status = match &error {
        EntryError::ArgMismatch(_) => Status::ArgMismatch,
        EntryError::Uncaught(_) => Status::VmException,
        EntryError::Fatal(_) => {
            let _ = crate::exec::stack_guard::take_report(program.context());
            Status::Fatal
        }
        EntryError::Internal(_) => Status::Internal,
    };
    Failure::new(status, format!("{:#}", error.into_diagnostic()))
}

pub(super) fn set_sink(token: Token, stderr: bool, sink: Option<OutputSink>) -> Result<()> {
    let registry = read()?;
    let session = registry.session(token)?;
    // Replaced in the one cell every VM of the session holds, so it takes effect for
    // programs already loaded; the previous sink is dropped outside the registry lock.
    let previous = session.sinks.replace(stderr, sink);
    drop(registry);
    drop(previous);
    Ok(())
}

pub(super) fn set_vfs(token: Token, vfs: Arc<dyn Vfs>) -> Result<()> {
    let retired = std::mem::replace(&mut write()?.session_mut(token)?.config.vfs, vfs);
    drop(retired);
    Ok(())
}

/// The session's sinks, for tests that check which callbacks a session kept.
#[cfg(test)]
pub(super) fn sinks_for_test(token: Token) -> Result<HostSinks> {
    Ok(read()?.session(token)?.sinks.clone())
}
