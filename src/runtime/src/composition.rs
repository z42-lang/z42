//! Default runtime composition for hosts and low-level VM constructors.
use crate::corelib;
use crate::loader::program::PackageSearch;
use crate::vm::{ExtensionState, VmExtensions, VmContext};
use std::{path::PathBuf, sync::Arc};
use crate::pal::fs::Vfs;

pub(crate) fn freeze(extensions: VmExtensions) -> ExtensionState {
    let mut defaults = VmExtensions::new();
    // Cache logical resolutions per VM; loader/code retains images independently.
    #[cfg(any(feature = "native-interop", feature = "component-loading"))]
    add(&mut defaults, crate::loader::native::Libraries::default());
    // Interop providers must outlive heap, engines, user state and core-library resources.
    add(&mut defaults, crate::interop::state_for_vm(crate::interop::providers::registry()));
    add(&mut defaults, crate::exec::builtins::NativeProviderServices { invoke: crate::interop::invoke_export });
    #[cfg(feature = "native-interop")]
    add(&mut defaults, crate::exec::native::NativeServices {
        call: crate::interop::call_registered,
        pin_owned_buffer: crate::interop::pin_owned_buffer,
        release_owned_buffer: crate::interop::release_owned_buffer,
    });
    #[cfg(any(feature = "native-interop", feature = "component-loading"))]
    add(&mut defaults, crate::loader::native::SearchPaths(native_candidates));
    add(&mut defaults, corelib::application::Services { run_isolated, report_on_exit });
    // The service owns only Rust arguments, never the core, so this sharing cannot form a cycle.
    let application = crate::vm::app_state::state_for_vm();
    add(&mut defaults, application.clone());
    add(&mut defaults, corelib::os::process::State::default());
    add(&mut defaults, corelib::core::threading::State::default());
    add(&mut defaults, corelib::io::fs::State::new(application));
    #[cfg(feature = "net")]
    {
        add(&mut defaults, corelib::net::tcp::State::default());
        add(&mut defaults, corelib::net::udp::State::default());
    }
    #[cfg(feature = "tls")]
    add(&mut defaults, corelib::net::tls::State::default());
    extensions.with_defaults(defaults).freeze()
}

pub(crate) fn report_on_exit(ctx: &VmContext) {
    crate::diagnostics::report_on_exit(ctx, || {
        let config = crate::vm::app_state::runtime_config(ctx);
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
    pub fn with_module_and_vfs(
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
        extensions: crate::vm::VmExtensions,
    ) -> std::pin::Pin<Box<Self>> {
        crate::vm::defaults::construct(
            module,
            vfs,
            extensions,
            crate::components::api::engine_registry(),
            freeze,
            Default::default(),
            crate::config::runtime_config().vm_config(),
            crate::loader::FUSION_INPUTS,
        )
    }

    /// Instantiate shared package definitions with fresh per-VM types and caches.
    pub fn with_image(
        image: Arc<crate::zpkg::image::PackageImage>,
    ) -> anyhow::Result<std::pin::Pin<Box<Self>>> {
        Self::with_image_and_vfs(image, crate::pal::fs::default_vfs())
    }

    /// Instantiate an image using this VM's file system for subsequent loads.
    pub fn with_image_and_vfs(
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

#[cfg(any(feature = "native-interop", feature = "component-loading"))]
fn repl_candidates() -> Vec<std::path::PathBuf> {
    let file = crate::pal::dynlib::file_name("z42_repl");
    let mut out = Vec::new();
    if let Some(over) = crate::config::runtime_config().repl_native.as_ref() {
        let p = over.clone();
        // Accept either a direct file path or a directory containing the lib.
        out.push(p.join(&file));
        out.push(p);
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            out.push(dir.join(&file));
            // <sdk>/programs/z42i/ (beside the interactive payload), via the
            // shared colocated-native-dependency resolver.
            if let Some(sdk_root) = dir.parent() {
                let z42i_dir = sdk_root.join("programs").join("z42i");
                if let Some(p) = crate::pal::dynlib::resolve_native_beside(&z42i_dir, "z42_repl") {
                    out.push(p);
                }
            }
        }
    }
    out
}

#[cfg(any(feature = "native-interop", feature = "component-loading"))]
fn native_candidates(name: &str, policy: &crate::loader::NativeLoading) -> Vec<std::path::PathBuf> {
    if name == "z42_repl" { return repl_candidates(); }
    crate::loader::native_paths::candidates(name, policy)
}

#[cfg(all(test, any(feature = "native-interop", feature = "component-loading")))]
#[path = "composition_tests.rs"]
mod tests;

fn configured_crash_dir() -> Option<&'static std::path::Path> {
    crate::config::runtime_config().crash_dir.as_deref()
}

/// Install the process fatal-signal reporter using the configured crash directory.
pub fn install_crash_report() {
    crate::diagnostics::install_crash_report(configured_crash_dir);
}

#[cfg(feature = "cli")]
pub(crate) fn install_cli_crash_reports() {
    crate::diagnostics::install_panic_report(configured_crash_dir());
    install_crash_report();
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
    use crate::vm::program::{LoadOptions, LoadedProgram};
    let search = resolve_package_search(path, libs.as_deref(), &**vfs, crate::config::runtime_config());
    let program = LoadedProgram::load_file_with_package_search(
        path,
        search,
        None,
        LoadOptions { mode: crate::zpkg::ExecMode::Interp, vfs: Arc::clone(vfs), ..Default::default() },
    )?;
    program.run_with_exit_report(|| program.run_entry(entry))
}

/// Resolve the entry program's settings for the VM being assembled.
pub(crate) fn resolve_app_config(
    name: &str,
    resolver: &dyn crate::loader::FileResolver,
) -> anyhow::Result<crate::vm::app_state::Settings> {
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
    Ok(crate::vm::app_state::Settings { runtime: Some(config), properties: props })
}
