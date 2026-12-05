//! Command-line host startup policy; explicit inputs and deployed relative paths only.
use std::path::{Path, PathBuf};
use crate::config::KNOWN_KNOBS;

/// Resolve explicit settings or the deployed SDK layout. Development paths
/// are supplied by the build tool through the same configuration interface.
pub(super) fn resolve_libs_dir() -> Option<PathBuf> {
    let executable = std::env::current_exe().ok();
    resolve_libs_dir_from(crate::config::runtime_config().libs_dir.as_deref(), executable.as_deref())
}

pub(super) fn resolve_libs_dir_from(configured: Option<&Path>, executable: Option<&Path>) -> Option<PathBuf> {
    if let Some(path) = configured.filter(|path| !path.as_os_str().is_empty()) {
        // Preserve even a missing explicit path: silently using another SDK
        // would give the VM and its child compiler different library worlds.
        return Some(path.to_path_buf());
    }
    let directory = executable?.parent()?;
    let libs = directory.parent().unwrap_or(directory).join("libs");
    libs.is_dir().then_some(libs)
}

/// Decide the value to publish into `$Z42_LIBS` so an in-process program
/// (notably the z42c compiler) resolves stdlib/deps from the same directory the
/// VM resolved — no manual `Z42_LIBS=` needed in SDK layout.
///
/// Rule: fill only an unset/empty var with the VM-resolved dir. An explicit
/// value is left untouched (a valid one is already what `resolve_libs_dir`
/// returns; an explicit-but-broken one is the caller's deliberate choice).
/// Empty string counts as unset (mirrors `RuntimeConfig` env handling).
pub(super) fn libs_env_to_publish(current: Option<&str>, resolved: Option<&Path>) -> Option<String> {
    let unset = current.map_or(true, |v| v.trim().is_empty());
    if unset {
        resolved.map(|p| p.to_string_lossy().into_owned())
    } else {
        None
    }
}

/// Log discovered stdlib modules in libs_dir (verbose mode only).
pub(super) fn log_libs(libs_dir: &Path) {
    tracing::info!("libs dir: {}", libs_dir.display());
    match std::fs::read_dir(libs_dir) {
        Ok(entries) => {
            let mut found = Vec::new();
            for entry in entries.flatten() {
                let path = entry.path();
                if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
                    if ext == "zpkg" || ext == "zbc" {
                        if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                            found.push(name.to_owned());
                        }
                    }
                }
            }
            found.sort();
            for name in &found {
                tracing::info!("  stdlib module: {name}");
            }
            if found.is_empty() {
                tracing::info!("  (no .zbc/.zpkg files found — stdlib not yet compiled)");
            }
        }
        Err(e) => tracing::warn!("cannot read libs dir: {e}"),
    }
}

/// Initialize the tracing subscriber. Precedence (highest wins):
///   1. `cfg.log_filter` (sourced from `Z42_LOG` env var via `RuntimeConfig`)
///      — `tracing-subscriber` directive syntax
///      (e.g. `Z42_LOG=z42::jit=debug,z42::gc=trace,z42=warn`)
///   2. `--verbose` CLI flag — defaults to `z42=info`
///   3. Otherwise: `z42=warn` (errors + warnings only; quiet boot)
///
/// docs/review.md Part 4 D2  + D1 RuntimeConfig migration
/// : env var consumed via `RuntimeConfig` not inline read.
pub(super) fn init_tracing(verbose: bool, cfg: &crate::config::RuntimeConfig) {
    use tracing_subscriber::EnvFilter;

    let filter = match cfg.log_filter.as_deref() {
        Some(s) => EnvFilter::try_new(s)
            .unwrap_or_else(|_| EnvFilter::new(default_filter(verbose))),
        None => EnvFilter::new(default_filter(verbose)),
    };
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .try_init();
}

fn default_filter(verbose: bool) -> &'static str {
    if verbose { "z42=info" } else { "z42=warn" }
}

/// Compact comma-separated list of enabled build features for the verbose
/// startup banner — e.g. `"interp"`, `"interp,jit"`, `"interp,jit,native"`.
/// Mirrors the `features:` line in `--info` but in one short tag.
pub(super) fn build_feature_tag() -> String {
    let mut tags: Vec<&str> = vec!["interp"];
    #[cfg(all(feature = "jit", z42_jit_supported))]            tags.push("jit");
    #[cfg(feature = "aot")]            tags.push("aot");
    #[cfg(feature = "native-interop")] tags.push("native");
    tags.join(",")
}

/// Print runtime build information to stdout. Triggered by `--info`.
/// Output is intentionally human-readable + grep-friendly (one `key: value`
/// per line). docs/review.md Part 4 D5  + D1 RuntimeConfig
/// migration : enumerates `config::KNOWN_KNOBS` so adding a
/// new knob is one table edit instead of also updating this function.
pub(super) fn print_build_info(resolution: &crate::config::Resolution, ctx: &crate::config::BuildCtx) {
    println!("z42vm {}", env!("CARGO_PKG_VERSION"));
    println!("target: {}", std::env::consts::OS);
    println!("arch: {}", std::env::consts::ARCH);
    println!("build profile: {}", if cfg!(debug_assertions) { "debug" } else { "release" });

    // Enabled feature flags
    let mut features: Vec<&str> = Vec::new();
    #[cfg(all(feature = "jit", z42_jit_supported))]            features.push("jit");
    #[cfg(feature = "aot")]            features.push("aot");
    #[cfg(feature = "native-interop")] features.push("native-interop");
    println!("features: {}", if features.is_empty() { "(none)".to_string() } else { features.join(", ") });

    // Exec modes actually available (function of feature flags)
    let mut modes: Vec<&str> = Vec::new();
    if crate::host::execution_available(crate::host::ExecMode::Interp) { modes.push("interp"); }
    if crate::host::execution_available(crate::host::ExecMode::Jit) { modes.push("jit"); }
    #[cfg(feature = "aot")] modes.push("aot");
    println!("exec modes: {}", modes.join(", "));

    // Config-file layers actually in play.
    for (var, label) in [("Z42_CONFIG", "user config"), ("Z42_APP_CONFIG", "app config")] {
        match std::env::var(var) {
            Ok(p) if !p.trim().is_empty() => println!("{label}: {p}"),
            _ => println!("{label}: (unset)"),
        }
    }

    // Knob block — rendered from the SAME Resolution the VM is actually running
    // with, by the same renderer --show-config uses. It used to re-read the
    // environment here and re-derive provenance, which meant the precedence chain
    // had two implementations that could drift (complete-runtime-settings P3).
    println!("--- runtime knobs ({}) ---", KNOWN_KNOBS.len());
    print!("{}", crate::config::show_config_text(resolution, true));
    println!("---");
    let unavailable: Vec<&str> = KNOWN_KNOBS.iter()
        .filter(|k| !crate::config::is_available(k, ctx))
        .map(|k| if k.toml_key.is_empty() { k.name } else { k.toml_key })
        .collect();
    if !unavailable.is_empty() {
        println!("unavailable in this build: {}", unavailable.join(", "));
    }

    // Effective libs dir lookup result.
    match resolve_libs_dir() {
        Some(dir) => println!("libs dir: {}", dir.display()),
        None => println!("libs dir: (not configured; set Z42_LIBS or use a complete SDK)"),
    }
}

pub(super) fn install_crash_reports() {
    crate::diagnostics::install_panic_report(crate::config::runtime_config().crash_dir.as_deref());
    crate::host::signal::install();
}
