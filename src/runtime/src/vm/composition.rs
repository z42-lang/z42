//! Default runtime composition for hosts and low-level VM constructors.
#[cfg(any(feature = "native-interop", feature = "component-loading"))]
use crate::loader::native_library::Libraries;
use crate::corelib;
use crate::loader::program::PackageSearch;
use super::{ExtensionState, VmExtensions, VmContext};
use std::{path::PathBuf, sync::Arc};
use crate::pal::fs::Vfs;

/// Freeze core-library builtin descriptors once per process without loading independent modules.
pub(crate) fn core_registry() -> &'static crate::interop::providers::NativeRegistry {
    static REGISTRY: std::sync::OnceLock<crate::interop::providers::NativeRegistry> =
        std::sync::OnceLock::new();
    REGISTRY.get_or_init(|| crate::interop::providers::freeze_providers(corelib::builtin_registry::PROVIDERS))
}

pub(crate) fn core_functions() -> &'static [crate::exec::builtin_abi::BuiltinDesc] {
    core_registry().functions()
}

pub(crate) fn core_catalog() -> &'static crate::metadata::builtin_catalog::BuiltinCatalog {
    core_registry().catalog()
}

fn interp_available(ctx: &VmContext) -> bool {
    use crate::components::api::{execution_available, execution_registered, ExecutionRole};
    execution_registered(ctx, crate::zpkg::ExecMode::Interp)
        || execution_available(ExecutionRole::Baseline)
}

fn jit_available(ctx: &VmContext) -> bool {
    use crate::components::api::{execution_available, execution_registered, ExecutionRole};
    execution_registered(ctx, crate::zpkg::ExecMode::Jit)
        || execution_available(ExecutionRole::Optimizing)
}

pub(crate) fn freeze(extensions: VmExtensions) -> ExtensionState {
    let mut defaults = VmExtensions::new();
    // Cache logical resolutions per VM; loader/code retains images independently.
    #[cfg(any(feature = "native-interop", feature = "component-loading"))]
    add(&mut defaults, Libraries::default());
    // Interop providers must outlive heap, engines, user state and core-library resources.
    add(&mut defaults, crate::interop::state_for_vm(core_registry()));
    add(&mut defaults, crate::exec::builtin_dispatch::NativeProviderServices { invoke: crate::interop::invoke_export });
    #[cfg(feature = "native-interop")]
    add(&mut defaults, crate::exec::native_call_services::NativeServices {
        call: crate::interop::call_registered,
        pin_owned_buffer: crate::interop::pin_owned_buffer,
        release_owned_buffer: crate::interop::release_owned_buffer,
        release_owned_buffer_on_core: crate::interop::release_owned_buffer_on_core,
    });
    #[cfg(any(feature = "native-interop", feature = "component-loading"))]
    add(&mut defaults, crate::loader::native_library::SearchPaths(crate::loader::native_paths::candidates));
    add(&mut defaults, corelib::application::Services {
        run_isolated,
        with_plugin,
        report_on_exit,
        interp_available,
        jit_available,
    });
    // The service owns only Rust arguments, never the core, so this sharing cannot form a cycle.
    let application = super::app_state::state_for_vm();
    add(&mut defaults, application.clone());
    add(&mut defaults, corelib::os::process::ProcessState::default());
    add(&mut defaults, corelib::core::threading::ThreadingState::default());
    add(&mut defaults, corelib::io::fs::FsState::new(application));
    #[cfg(feature = "net")]
    {
        add(&mut defaults, corelib::net::tcp::TcpState::default());
        add(&mut defaults, corelib::net::udp::UdpState::default());
    }
    extensions.with_defaults(defaults).freeze()
}

pub(crate) fn report_on_exit(ctx: &VmContext) {
    crate::diagnostics::report_on_exit(ctx, || {
        let config = super::app_state::runtime_config(ctx);
        (&config.sample_out, config.trace_out.as_deref())
    });
}

fn add<T: std::any::Any + Send + Sync>(extensions: &mut VmExtensions, state: T) {
    // Only this assembly can register these private types; duplicates are a wiring error.
    assert!(extensions.register(state).is_ok(), "duplicate built-in VM extension type");
}


impl VmContext {
    /// Bare context without an entry module, useful for testing VM services.
    /// Hosts loading callable programs use `host::LoadedProgram`.
    pub fn new() -> std::pin::Pin<Box<Self>> {
        Self::with_extensions(None, crate::pal::fs::default_vfs(), Default::default())
    }

    /// [`new`](Self::new) on the file system `vfs` instead of the default one.
    pub fn with_vfs(vfs: Arc<dyn crate::pal::fs::Vfs>) -> std::pin::Pin<Box<Self>> {
        Self::with_extensions(None, vfs, Default::default())
    }

    /// Low-level context construction with the user's compiled
    /// Module wrapped in `Arc` for cross-thread sharing. Required by any
    /// path that may invoke `__thread_spawn` (which dispatches into the
    /// shared module from the spawned thread).
    pub fn with_module(module: crate::metadata::Module) -> std::pin::Pin<Box<Self>> {
        Self::with_module_and_vfs(module, crate::pal::fs::default_vfs())
    }

    /// [`with_module`](Self::with_module) on the file system `vfs`: every path-based file
    /// builtin and every package load of this VM goes through it.
    pub(crate) fn with_module_and_vfs(
        module: crate::metadata::Module,
        vfs: Arc<dyn crate::pal::fs::Vfs>,
    ) -> std::pin::Pin<Box<Self>> {
        Self::with_extensions(Some(module), vfs, Default::default())
    }

    /// Create a VM with owned extension registrations, frozen for its entire lifetime.
    /// `None` omits the entry module, as in [`Self::new`]. Module linkage is reset
    /// exactly as in [`Self::with_module_and_vfs`]. Worker contexts share this state.
    pub fn with_extensions(
        module: Option<crate::metadata::Module>,
        vfs: Arc<dyn crate::pal::fs::Vfs>,
        extensions: VmExtensions,
    ) -> std::pin::Pin<Box<Self>> {
        super::defaults::construct(
            module,
            vfs,
            extensions,
            crate::components::api::engine_registry(),
            freeze,
            Default::default(),
            crate::config::runtime_config().vm_config(),
        )
    }

    /// Instantiate shared package definitions with fresh per-VM types and caches.
    #[cfg(test)]
    pub(crate) fn with_image(
        image: Arc<crate::zpkg::image::PackageImage>,
    ) -> anyhow::Result<std::pin::Pin<Box<Self>>> {
        Self::with_image_and_vfs(image, crate::pal::fs::default_vfs())
    }

    /// Instantiate an image using this VM's file system for subsequent loads.
    #[cfg(test)]
    pub(crate) fn with_image_and_vfs(
        image: Arc<crate::zpkg::image::PackageImage>,
        vfs: Arc<dyn crate::pal::fs::Vfs>,
    ) -> anyhow::Result<std::pin::Pin<Box<Self>>> {
        let mut module = crate::metadata::Module::from_image(image);
        crate::metadata::types::build_package_type_registry(&mut module)?;
        crate::metadata::types::verify_constraints(&module)?;
        crate::loader::build_block_indices(&mut module);
        Ok(Self::with_module_and_vfs(module, vfs))
    }
}

pub(crate) fn resolve_package_search(
    file: &str, libs: Option<&std::path::Path>, vfs: &dyn crate::pal::fs::Vfs,
    config: &crate::config::RuntimeConfig,
) -> PackageSearch {
    use crate::loader::locate::{probing, search_paths};
    let entry = search_paths::entry_directory(file);
    let extra = probing::expand_probing_paths(entry, &config.probing_paths);
    let unresolved = probing::unresolved_z42_home_patterns(entry, &config.probing_paths);
    PackageSearch {
        dirs: search_paths::program_search_dirs(vfs, file, &extra, libs),
        missing_sdk_hint: probing::format_sdk_missing_hint(&unresolved).map(String::into_boxed_str),
    }
}

fn run_isolated(path: &str, entry: Option<&str>, libs: Option<PathBuf>, vfs: &Arc<dyn Vfs>) -> anyhow::Result<()> {
    let program = load_isolated(path, libs, vfs)?;
    program.run_with_exit_report(|| program.run_entry(entry))
}

fn with_plugin(
    path: &str, libs: Option<PathBuf>, vfs: &Arc<dyn Vfs>, run: &mut dyn FnMut(&VmContext) -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    let program = load_isolated(path, libs, vfs)?;
    let ctx = program.context();
    #[cfg(feature = "native-interop")]
    let _vm = crate::exec::VmGuard::enter(ctx);
    let _heap = crate::gc::ambient::HeapGuard::enter(ctx.heap());
    ctx.loader().drain_pending_type_loads();
    run(ctx)
}

fn load_isolated(
    path: &str, libs: Option<PathBuf>, vfs: &Arc<dyn Vfs>,
) -> anyhow::Result<super::program::LoadedProgram> {
    use super::program::{LoadOptions, LoadedProgram};
    let search = resolve_package_search(path, libs.as_deref(), &**vfs, crate::config::runtime_config());
    LoadedProgram::load_file_with_package_search(
        path,
        search,
        None,
        LoadOptions { mode: crate::zpkg::ExecMode::Interp, vfs: Arc::clone(vfs), ..Default::default() },
    )
}

/// Resolve the entry program's settings for the VM being assembled.
pub(crate) fn resolve_app_config(
    name: &str,
    resolver: &dyn crate::loader::FileResolver,
) -> anyhow::Result<super::app_state::Settings> {
    let path = std::path::Path::new(name).with_extension("runtimeconfig.toml");
    let sidecar_name = path.to_str().ok_or_else(|| anyhow::anyhow!("invalid runtimeconfig name"))?;
    let (app, props) = match resolver.resolve(sidecar_name, crate::loader::FileKind::RuntimeConfig)? {
        Some(bytes) => {
            let text = std::str::from_utf8(&bytes)
                .map_err(|err| anyhow::anyhow!("invalid UTF-8 in `{sidecar_name}`: {err}"))?;
            crate::config::parse_config_tables(text, sidecar_name).map_err(anyhow::Error::msg)?
        }
        None => (None, None),
    };
    let getenv = |key: &str| std::env::var(key).ok();
    let user = crate::config::load_layer_lenient(&getenv, "Z42_CONFIG");
    let inputs = crate::config::Inputs {
        user_config: user.as_ref(),
        app_config: app.as_ref(),
        ..Default::default()
    };
    let (config, resolution) =
        crate::config::RuntimeConfig::resolve_with(&getenv, &inputs, &crate::config::BuildCtx::current());
    resolution.into_result(false).map_err(anyhow::Error::msg)?;
    Ok(super::app_state::Settings { runtime: Some(config), properties: props })
}
