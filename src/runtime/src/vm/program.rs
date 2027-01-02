//! Program lifetime, loading and first-call preparation.
#[cfg(feature = "debugger-hooks")]
pub use crate::exec::engine::{DebugRegisterValue, DebugRegisters, DebugStopReason, DebugThreadId, DebugStepMode};
#[cfg(all(feature = "cli", feature = "debugger-hooks", not(target_arch = "wasm32")))]
pub(crate) use crate::components::api::DebugStop;
#[cfg(feature = "debugger-hooks")]
pub(crate) use crate::components::api::{DebugSession, RemoteDebug};
use crate::components::api::BackendSource;
use super::{
    assembly::{self, ComponentInputs},
    VmContext,
};
use crate::{
    exec::EntryError,
    loader::{self, program::PackageSearch, ImageCache, NativeLoading},
    metadata::Module,
    object::Value,
    pal::fs::Vfs,
    zpkg::ExecMode,
};
use anyhow::{anyhow, bail, Result};
use std::{
    pin::Pin,
    sync::{Arc, OnceLock},
};

enum ProgramSource<'a> {
    File {
        path: &'a str,
        search: PackageSearch,
        properties: Option<toml::Table>,
    },
    Bytes(&'a [u8], Option<&'a str>),
}

/// Host-provided inputs. A byte source has no implicit working-directory search.
pub struct LoadOptions {
    /// Allowed native deployment sources and search directories, captured per VM.
    pub native: NativeLoading,
    /// Permit optional sampling and heap inspection; false never activates a profiler.
    pub allow_profiling: bool,
    pub mode: ExecMode,
    pub vfs: Arc<dyn Vfs>,
    /// Supplies managed package dependencies by their declared names.
    pub file_resolver: Option<Arc<dyn loader::FileResolver>>,
}

impl Default for LoadOptions {
    fn default() -> Self {
        Self {
            native: Default::default(),
            allow_profiling: true,
            mode: default_mode(),
            vfs: crate::pal::fs::default_vfs(),
            file_resolver: None,
        }
    }
}

/// Build-default execution mode: JIT when compiled in (make-jit-default),
/// else Interp (jit-less builds — wasm / `--features interp-only`). Callers
/// without an explicit mode (embedding one-shot) use this.
pub fn default_mode() -> ExecMode {
    #[cfg(all(feature = "jit", z42_jit_supported))]
    {
        ExecMode::Jit
    }
    #[cfg(not(all(feature = "jit", z42_jit_supported)))]
    {
        ExecMode::Interp
    }
}

fn load_program(
    source: ProgramSource<'_>,
    request: LoadOptions,
    image_cache: Option<&ImageCache>,
    host_sinks: Option<&crate::pal::console::HostSinks>,
) -> Result<LoadedProgram> {
    let components = ComponentInputs {
        profiler: if request.allow_profiling {
            Default::default()
        } else {
            BackendSource::Disabled
        },
        ..Default::default()
    };
    let host_sinks = host_sinks.cloned().unwrap_or_default();
    load_program_with_components(source, request, image_cache, &components, host_sinks)
}

fn load_program_with_components(
    source: ProgramSource<'_>,
    request: LoadOptions,
    image_cache: Option<&ImageCache>,
    components: &ComponentInputs,
    host_sinks: crate::pal::console::HostSinks,
) -> Result<LoadedProgram> {
    let logical_name = match &source {
        ProgramSource::File { path, .. } => Some(*path),
        ProgramSource::Bytes(_, name) => *name,
    };
    let mut settings = match (logical_name, request.file_resolver.as_deref()) {
        (Some(name), Some(resolver)) => super::composition::resolve_app_config(name, resolver)?,
        _ => Default::default(),
    };
    let (decoded, path, search, native) = match source {
        ProgramSource::File { path, search, properties } => {
            use crate::loader::locate::search_paths;
            if properties.is_some() {
                settings.properties = properties;
            }
            let decoded = loader::package::decode_program_file(&*request.vfs, path)?;
            // A program's private native libraries ship flat beside it.
            let native = request.native.with_program_directory(search_paths::entry_directory(path));
            (decoded, Some(path), search, native)
        }
        ProgramSource::Bytes(bytes, _) => (
            loader::decode_program_bytes_cached(bytes, image_cache)?,
            None,
            PackageSearch::default(),
            request.native,
        ),
    };
    #[cfg(all(feature = "cli", feature = "debugger-hooks", not(target_arch = "wasm32")))]
    let debug_package_name = decoded.package_name.clone();
    let prepared = loader::prepare_startup(
        decoded,
        path,
        logical_name,
        &*request.vfs,
        search,
        request.file_resolver,
        request.mode.uses_aot(),
        image_cache,
    )?;
    let ctx = assembly::build(
        prepared.module,
        assembly::ProgramInputs {
            vfs: request.vfs,
            packages: prepared.packages,
            settings,
            host_sinks,
        },
        assembly::AssemblyOptions {
            native,
            mode: request.mode,
            components,
        },
        prepared.initial_events,
    )?;
    let program = LoadedProgram::new(ctx, request.mode, prepared.entry_hint)?;
    #[cfg(all(feature = "cli", feature = "debugger-hooks", not(target_arch = "wasm32")))]
    let program = LoadedProgram { debug_package_name, ..program };
    Ok(program)
}

/// Query whether this host can prepare an execution mode, without loading code
/// or constructing a VM. Component identities remain an internal concern.
pub fn execution_available(mode: ExecMode) -> bool {
    use crate::components::api::{self, ExecutionRole};
    match mode {
        ExecMode::Interp => api::execution_available(ExecutionRole::Baseline),
        ExecMode::Jit => api::execution_available(ExecutionRole::Optimizing),
        ExecMode::Aot => api::execution_available(ExecutionRole::Aot),
        ExecMode::AotJit => {
            api::execution_available(ExecutionRole::Aot)
                && api::execution_available(ExecutionRole::Optimizing)
        }
        ExecMode::AotInterp => {
            api::execution_available(ExecutionRole::Aot)
                && api::execution_available(ExecutionRole::Baseline)
        }
    }
}

/// One loaded module and its VM. Initialization is shared by all entry invocations.
/// Drive a context from one thread at a time; worker execution uses its own context.
pub struct LoadedProgram {
    ctx: Pin<Box<VmContext>>,
    module: Arc<Module>,
    mode: ExecMode,
    entry_hint: Option<String>,
    initialized: OnceLock<()>,
    #[cfg(all(feature = "cli", feature = "debugger-hooks", not(target_arch = "wasm32")))]
    pub(crate) debug_package_name: Option<String>,
}

impl LoadedProgram {
    /// Load an explicit entry path and any files belonging to its format on the
    /// supplied VFS. Supply managed dependencies through the file resolver.
    pub fn load_file(path: &str, options: LoadOptions) -> Result<Self> {
        Self::load_file_with_package_search(path, PackageSearch::default(), None, options)
    }

    pub(crate) fn load_file_with_package_search(
        path: &str,
        search: PackageSearch,
        properties: Option<toml::Table>,
        options: LoadOptions,
    ) -> Result<Self> {
        load_program(ProgramSource::File { path, search, properties }, options, None, None)
    }

    #[cfg(all(feature = "cli", feature = "debugger-hooks", not(target_arch = "wasm32")))]
    pub(crate) fn load_debug_file(
        path: &str,
        search: PackageSearch,
        options: LoadOptions,
        host_sinks: &crate::pal::console::HostSinks,
    ) -> Result<Self> {
        load_program(ProgramSource::File { path, search, properties: None }, options, None, Some(host_sinks))
    }

    pub fn load_bytes(bytes: &[u8], options: LoadOptions) -> Result<Self> {
        load_program(ProgramSource::Bytes(bytes, None), options, None, None)
    }

    pub(crate) fn load_resolved_app(
        name: &str,
        mut options: LoadOptions,
        image_cache: &ImageCache,
        host_sinks: &crate::pal::console::HostSinks,
    ) -> Result<Self> {
        let resolver = options.file_resolver.as_deref()
            .ok_or_else(|| anyhow!("application startup requires a file resolver"))?;
        let kind = loader::FileKind::for_dependency(name)?;
        anyhow::ensure!(kind == loader::FileKind::Zpkg, "expected a .zbin application name");
        let bytes = resolver.resolve(name, kind)?
            .ok_or_else(|| anyhow!("application package `{name}` was not found"))?;
        anyhow::ensure!(kind.validate_code(&bytes), "expected a .zbin application at `{name}`");
        if let Some(path) = resolver.local_package_path(name) {
            let root = path.parent().ok_or_else(|| anyhow!("missing application directory"))?;
            options.native.search_dirs = vec![root.to_owned()];
            options.native = options.native.with_program_directory(&root.join("libs"));
        }
        Self::load_named_bytes_with_cache(&bytes, Some(name), options, image_cache, host_sinks)
    }

    /// `host_sinks` is the embedding session's output sinks, cloned into the VM.
    pub(crate) fn load_named_bytes_with_cache(
        bytes: &[u8],
        name: Option<&str>,
        options: LoadOptions,
        image_cache: &ImageCache,
        host_sinks: &crate::pal::console::HostSinks,
    ) -> Result<Self> {
        load_program(ProgramSource::Bytes(bytes, name), options, Some(image_cache), Some(host_sinks))
    }

    pub fn load_bytes_with_cache(
        bytes: &[u8],
        options: LoadOptions,
        image_cache: &ImageCache,
    ) -> Result<Self> {
        load_program(ProgramSource::Bytes(bytes, None), options, Some(image_cache), None)
    }

    #[cfg(test)]
    pub(crate) fn load_bytes_with_components(
        bytes: &[u8],
        options: LoadOptions,
        components: ComponentInputs,
    ) -> Result<Self> {
        load_program_with_components(ProgramSource::Bytes(bytes, None), options, None, &components, Default::default())
    }

    pub(crate) fn new(
        ctx: Pin<Box<VmContext>>,
        mode: ExecMode,
        entry_hint: Option<String>,
    ) -> Result<Self> {
        let module = ctx
            .module()
            .cloned()
            .ok_or_else(|| anyhow!("loaded program has no module"))?;
        Ok(Self {
            ctx,
            module,
            mode,
            entry_hint,
            initialized: OnceLock::new(),
            #[cfg(all(feature = "cli", feature = "debugger-hooks", not(target_arch = "wasm32")))]
            debug_package_name: None,
        })
    }

    pub(crate) fn context(&self) -> &VmContext {
        &self.ctx
    }

    pub(crate) fn set_program_args(&self, args: Vec<String>) -> Result<()> {
        super::app_state::set_program_args(&self.ctx, args)
    }

    pub(crate) fn thread_stack_size(&self) -> usize {
        self.ctx.core().vm_thread_stack_size()
    }

    pub(crate) fn configure_exit_report(&self, print_stats: bool, stats_json: bool) {
        crate::diagnostics::configure_exit_report(&self.ctx, print_stats, stats_json);
    }

    pub fn module(&self) -> &Module {
        &self.module
    }

    pub fn resolve_entry(&self, name: &str) -> Result<usize> {
        resolve_fqn(self.module(), name)
    }

    /// Invoke an entry. Managed arguments are rooted across preparation and execution;
    /// callers retaining a managed return value must root it before subsequent VM calls.
    pub fn invoke(&self, name: &str, args: &[Value]) -> Result<Option<Value>> {
        self.invoke_index(self.resolve_entry(name)?, args)
            .map_err(EntryError::into_diagnostic)
    }

    pub(crate) fn resolve_app_entry(&self, entry: Option<&str>) -> Result<usize> {
        let entry = entry.or(self.entry_hint.as_deref()).ok_or_else(|| {
            anyhow!("no entry point: pass the function name or rebuild with an entry in the zpkg")
        })?;
        self.resolve_entry(entry)
    }

    #[cfg(all(feature = "debugger-hooks", feature = "static-embedding"))]
    pub(crate) fn observe_breakpoints(
        &mut self, observer: crate::components::api::StopObserver,
    ) -> Result<DebugSession> {
        anyhow::ensure!(self.mode == ExecMode::Interp, "debugging requires interpreter mode");
        anyhow::ensure!(self.initialized.get().is_none(), "debugging must start before execution");
        // SAFETY: the caller holds exclusive access before publishing the program.
        unsafe { crate::components::api::prepare_observed_debugger(&self.ctx, crate::components::api::DebugTarget::Observer(observer)) }
    }

    #[cfg(feature = "debugger-hooks")]
    pub(crate) fn prepare_remote_debugger(&mut self, config: RemoteDebug) -> Result<DebugSession> {
        use crate::components::api::{prepare_observed_debugger, DebugTarget};
        anyhow::ensure!(self.mode == ExecMode::Interp, "debugging requires interpreter mode");
        anyhow::ensure!(self.initialized.get().is_none(), "debugging must start before execution");
        // Exclusive access before the program is published to the host.
        unsafe { prepare_observed_debugger(&self.ctx, DebugTarget::Remote(config)) }
    }

    /// Prepare a debugger before running an interpreter-mode program.
    #[cfg(feature = "debugger-hooks")]
    pub fn prepare_debugger(&mut self) -> Result<DebugSession> {
        anyhow::ensure!(self.mode == ExecMode::Interp, "debugging requires interpreter mode");
        anyhow::ensure!(self.initialized.get().is_none(), "prepare the debugger before executing the program");
        // This program is exclusively borrowed and managed code has not run.
        unsafe { crate::components::api::prepare_debugger(&self.ctx) }
    }

    pub fn run_entry(&self, entry: Option<&str>) -> Result<()> {
        self.invoke_index(self.resolve_app_entry(entry)?, &[])
            .map(|_| ())
            .map_err(EntryError::into_diagnostic)
    }

    pub(crate) fn run_with_exit_report<T>(&self, run: impl FnOnce() -> T) -> T {
        let result = run();
        super::composition::report_on_exit(&self.ctx);
        result
    }

    pub(crate) fn invoke_index(
        &self,
        index: usize,
        args: &[Value],
    ) -> Result<Option<Value>, EntryError> {
        let ctx = &self.ctx;
        crate::exec::invoke_entry(ctx, self.module(), self.mode, index, args, || {
            self.initialized.get_or_init(|| {
                ctx.statics().clear_for_rerun();
                ctx.loader().drain_pending_type_loads();
            });
        })
    }

    /// Non-blocking bounded poll of ready async tasks and due timers on this loaded program.
    pub(crate) fn poll_tasks(&self, budget: u32) -> Result<u32, EntryError> {
        #[cfg(feature = "interp")]
        {
            let ctx = &self.ctx;
            let _guard = crate::gc::ambient::HeapGuard::enter(ctx.heap());
            ctx.core()
                .exec()
                .task_runtime
                .poll_budget(ctx, self.module(), budget)
                .map_err(|err| {
                    if crate::exec::stack_guard::is_fatal(ctx) {
                        EntryError::Fatal(err.to_string())
                    } else {
                        EntryError::Internal(err)
                    }
                })
        }
        #[cfg(not(feature = "interp"))]
        {
            let _ = budget;
            Ok(0)
        }
    }
}

/// Look up a fully-qualified function name in the program module's function
/// table. Accepts both the dot form `"namespace.Type.method"` and the
/// `::` form `"namespace.Type::method"` (the spec uses the latter for
/// readability; the bytecode currently records the former).
fn resolve_fqn(module: &Module, fqn: &str) -> Result<usize> {
    if fqn.is_empty() {
        bail!("fqn is empty");
    }
    if let Some((idx, _)) = module.function_row(fqn) {
        return Ok(idx);
    }
    // Tolerate the "ns.Type::method" form by normalising `::` → `.`.
    if fqn.contains("::") {
        let normalised = fqn.replace("::", ".");
        if let Some((idx, _)) = module.function_row(&normalised) {
            return Ok(idx);
        }
    }
    Err(anyhow!(
        "function `{fqn}` not found in module `{}`",
        module.name
    ))
}
