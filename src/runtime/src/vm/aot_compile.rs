//! Offline AOT package compilation driver (`z42vm --compile-aot`).
//!
//! Decodes a `.zbin` (packed or indexed) or bare `.zbc` without instantiating a VM
//! or running static constructors, lowers every eligible function via
//! [`crate::exec::ir_lower::offline::lower_function_for_aot`], emits a zero-undefined-symbol
//! relocatable object file via [`crate::components::aot::compile_aot_object`], and produces
//! an `.o`/`.obj`, static archive (`.a`/`.lib`), or dynamic sidecar (`.aot.{so,dylib,dll}`).

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{bail, ensure, Context, Result};

use crate::components::abi::AbiAotCompileUnit;
use crate::components::aot::{compile_aot_object, sanitize_symbol_slug, strip_program_ext};
use crate::metadata::lowered_ir::LoweredFunction;
use crate::pal::process::find_executable;

/// Output artifact format emitted by [`compile_aot_package`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AotEmitKind {
    /// Dynamic sidecar shared library (`<stem>.aot.{so,dylib,dll}`).
    #[default]
    Shared,
    /// Static archive (`lib<slug>_aot.a` / `<slug>_aot.lib`) for static linking / iOS.
    StaticLib,
    /// Relocatable object file (`<stem>.o` / `<stem>.obj`).
    Obj,
}

/// Offline AOT compilation request.
#[derive(Clone, Debug)]
pub struct AotCompileOptions {
    pub input: PathBuf,
    pub output: Option<PathBuf>,
    /// Optional target RID (`linux-x64`, `ios-arm64`, ...) or target triple; `None` = host.
    pub target: Option<String>,
    pub emit: AotEmitKind,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TargetOs {
    Linux,
    MacOs,
    Windows,
    Android,
    Ios,
}

fn classify_target_os(target: Option<&str>) -> TargetOs {
    match target.map(str::trim).filter(|s| !s.is_empty()) {
        None => {
            if cfg!(target_os = "windows") {
                TargetOs::Windows
            } else if cfg!(target_os = "macos") {
                TargetOs::MacOs
            } else if cfg!(target_os = "ios") {
                TargetOs::Ios
            } else if cfg!(target_os = "android") {
                TargetOs::Android
            } else {
                TargetOs::Linux
            }
        }
        Some(spec) => {
            let lower = spec.to_ascii_lowercase();
            if lower.contains("windows") {
                TargetOs::Windows
            } else if lower.starts_with("ios") || lower.contains("-ios") {
                TargetOs::Ios
            } else if lower.starts_with("macos") || lower.contains("darwin") {
                TargetOs::MacOs
            } else if lower.contains("android") {
                TargetOs::Android
            } else {
                TargetOs::Linux
            }
        }
    }
}

fn map_rid_to_triple(spec: &str) -> &str {
    match spec {
        "linux-x64" => "x86_64-unknown-linux-gnu",
        "linux-arm64" => "aarch64-unknown-linux-gnu",
        "macos-arm64" => "aarch64-apple-darwin",
        "macos-x64" => "x86_64-apple-darwin",
        "windows-x64" => "x86_64-pc-windows-msvc",
        "windows-arm64" => "aarch64-pc-windows-msvc",
        "android-arm64" => "aarch64-linux-android",
        "android-x64" => "x86_64-linux-android",
        "ios-arm64" => "aarch64-apple-ios",
        "iossim-arm64" => "aarch64-apple-ios-sim",
        other => other,
    }
}

fn is_host_target(target: Option<&str>) -> bool {
    let Some(spec) = target.map(str::trim).filter(|s| !s.is_empty()) else {
        return true;
    };
    let triple = map_rid_to_triple(spec);
    let arch_matches = (cfg!(target_arch = "x86_64") && triple.starts_with("x86_64-"))
        || (cfg!(target_arch = "aarch64") && triple.starts_with("aarch64-"));
    let os_matches = match classify_target_os(Some(triple)) {
        TargetOs::Linux => cfg!(target_os = "linux"),
        TargetOs::MacOs => cfg!(target_os = "macos"),
        TargetOs::Windows => cfg!(target_os = "windows"),
        TargetOs::Android => cfg!(target_os = "android"),
        TargetOs::Ios => cfg!(target_os = "ios"),
    };
    arch_matches && os_matches
}

fn tool_basename_lower(tool: &str) -> String {
    Path::new(tool)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(tool)
        .to_ascii_lowercase()
}

fn is_msvc_lib_tool(tool: &str) -> bool {
    matches!(
        tool_basename_lower(tool).as_str(),
        "lib" | "lib.exe" | "llvm-lib" | "llvm-lib.exe"
    )
}

fn is_msvc_link_tool(tool: &str) -> bool {
    matches!(
        tool_basename_lower(tool).as_str(),
        "link" | "link.exe" | "lld-link" | "lld-link.exe"
    )
}

fn is_msvc_cl_tool(tool: &str) -> bool {
    matches!(tool_basename_lower(tool).as_str(), "cl" | "cl.exe")
}

fn is_clang_tool(tool: &str) -> bool {
    let base = tool_basename_lower(tool);
    base == "clang" || base == "clang.exe" || base.starts_with("clang-")
}

fn newest_subdir(parent: &Path) -> Option<PathBuf> {
    let mut dirs: Vec<PathBuf> = std::fs::read_dir(parent)
        .ok()?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.is_dir())
        .collect();
    dirs.sort();
    dirs.pop()
}

fn find_android_ndk_bin(tool_name: &str) -> Option<PathBuf> {
    let mut ndk_roots: Vec<PathBuf> = Vec::new();
    for env_key in ["ANDROID_NDK_HOME", "ANDROID_NDK_ROOT"] {
        if let Ok(val) = std::env::var(env_key) {
            if !val.trim().is_empty() {
                ndk_roots.push(PathBuf::from(val.trim()));
            }
        }
    }
    for sdk_key in ["ANDROID_HOME", "ANDROID_SDK_ROOT"] {
        if let Ok(val) = std::env::var(sdk_key) {
            if !val.trim().is_empty() {
                if let Some(ndk) = newest_subdir(&PathBuf::from(val.trim()).join("ndk")) {
                    ndk_roots.push(ndk);
                }
            }
        }
    }
    if let Some(ndk) = newest_subdir(Path::new("artifacts/tools/android-sdk/ndk")) {
        ndk_roots.push(ndk);
    }

    let prebuilt_hosts: &[&str] = if cfg!(target_os = "windows") {
        &["windows-x86_64"]
    } else if cfg!(target_os = "macos") {
        &["darwin-x86_64", "darwin-aarch64"]
    } else if cfg!(target_arch = "aarch64") {
        &["linux-aarch64", "linux-x86_64"]
    } else {
        &["linux-x86_64"]
    };
    let bin_name = if cfg!(windows) {
        format!("{tool_name}.exe")
    } else {
        tool_name.to_string()
    };

    for root in ndk_roots {
        for host in prebuilt_hosts {
            let candidate = root
                .join("toolchains")
                .join("llvm")
                .join("prebuilt")
                .join(host)
                .join("bin")
                .join(&bin_name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

fn default_output_path(
    input: &Path,
    stem: &str,
    pkg_slug: &str,
    emit: AotEmitKind,
    target_os: TargetOs,
) -> PathBuf {
    let dir = input
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let file_name = match emit {
        AotEmitKind::Obj => match target_os {
            TargetOs::Windows => format!("{stem}.obj"),
            _ => format!("{stem}.o"),
        },
        AotEmitKind::StaticLib => match target_os {
            TargetOs::Windows => format!("{pkg_slug}_aot.lib"),
            _ => format!("lib{pkg_slug}_aot.a"),
        },
        AotEmitKind::Shared => match target_os {
            TargetOs::Windows => format!("{stem}.aot.dll"),
            TargetOs::MacOs | TargetOs::Ios => format!("{stem}.aot.dylib"),
            TargetOs::Linux | TargetOs::Android => format!("{stem}.aot.so"),
        },
    };
    dir.join(file_name)
}

struct TempFileGuard(PathBuf);

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn write_temp_object(out_path: &Path, obj_bytes: &[u8], target_os: TargetOs) -> Result<TempFileGuard> {
    static SEQ: AtomicU64 = AtomicU64::new(1);
    let dir = out_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(dir)
        .with_context(|| format!("cannot create output directory `{}`", dir.display()))?;
    let ext = if target_os == TargetOs::Windows { "obj" } else { "o" };
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_path = dir.join(format!(".z42_aot_{}_{n}.{ext}", std::process::id()));
    std::fs::write(&tmp_path, obj_bytes)
        .with_context(|| format!("cannot write temporary object `{}`", tmp_path.display()))?;
    Ok(TempFileGuard(tmp_path))
}

fn run_tool(mut cmd: Command, label: &str) -> Result<()> {
    let output = cmd
        .output()
        .with_context(|| format!("failed to invoke {label} `{:?}`", cmd.get_program()))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stdout = String::from_utf8_lossy(&output.stdout);
        let detail = match (stderr.trim(), stdout.trim()) {
            ("", out) => out.to_string(),
            (err, "") => err.to_string(),
            (err, out) => format!("{err}\n{out}"),
        };
        bail!(
            "{label} `{:?}` failed ({}): {detail}",
            cmd.get_program(),
            output.status
        );
    }
    Ok(())
}

fn run_archiver_tool(tool: &str, obj_path: &Path, out_path: &Path) -> Result<()> {
    let mut cmd = Command::new(tool);
    if is_msvc_lib_tool(tool) {
        let mut out_arg = std::ffi::OsString::from("/OUT:");
        out_arg.push(out_path.as_os_str());
        cmd.arg("/NOLOGO").arg(out_arg).arg(obj_path);
    } else {
        cmd.arg("crs").arg(out_path).arg(obj_path);
    }
    run_tool(cmd, "AOT archiver")
}

fn archive_static_lib(
    obj_path: &Path,
    out_path: &Path,
    target_os: TargetOs,
) -> Result<()> {
    let _ = std::fs::remove_file(out_path);
    let ar_override = crate::config::runtime_config()
        .aot_ar
        .clone()
        .or_else(|| std::env::var("AR").ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    if let Some(ar) = ar_override {
        return run_archiver_tool(&ar, obj_path, out_path);
    }
    match target_os {
        TargetOs::Windows => {
            if cfg!(windows) {
                for cand in ["lib.exe", "llvm-lib", "llvm-ar", "ar"] {
                    if let Some(found) = find_executable(cand) {
                        return run_archiver_tool(&found, obj_path, out_path);
                    }
                }
            } else {
                for cand in ["llvm-lib", "llvm-ar", "ar"] {
                    if let Some(found) = find_executable(cand) {
                        return run_archiver_tool(&found, obj_path, out_path);
                    }
                }
            }
            bail!(
                "no AOT archiver found for Windows target (tried lib.exe, llvm-lib, llvm-ar, ar; \
                 install LLVM/MSVC tools or set aot-ar / AR)"
            );
        }
        TargetOs::Ios => {
            if cfg!(target_os = "macos") {
                let mut cmd = Command::new("xcrun");
                cmd.arg("ar").arg("crs").arg(out_path).arg(obj_path);
                return run_tool(cmd, "AOT archiver");
            }
            bail!(
                "AOT staticlib archiving for iOS requires a macOS host with Xcode \
                 (or set aot-ar / AR); use `--emit obj` for cross-host object emission"
            );
        }
        TargetOs::Android => {
            if let Some(ndk_ar) = find_android_ndk_bin("llvm-ar") {
                let mut cmd = Command::new(ndk_ar);
                cmd.arg("crs").arg(out_path).arg(obj_path);
                return run_tool(cmd, "AOT archiver");
            }
            for cand in ["llvm-ar", "ar"] {
                if let Some(found) = find_executable(cand) {
                    return run_archiver_tool(&found, obj_path, out_path);
                }
            }
            bail!(
                "no AOT archiver found for Android target (tried Android NDK llvm-ar, llvm-ar, ar; \
                 set ANDROID_NDK_HOME or aot-ar / AR)"
            );
        }
        TargetOs::Linux | TargetOs::MacOs => {
            for cand in ["ar", "llvm-ar"] {
                if let Some(found) = find_executable(cand) {
                    return run_archiver_tool(&found, obj_path, out_path);
                }
            }
            run_archiver_tool("ar", obj_path, out_path)
        }
    }
}

fn link_windows_shared(
    obj_path: &Path,
    out_path: &Path,
    pkg_slug: &str,
    target: Option<&str>,
    cc_override: Option<&str>,
) -> Result<()> {
    let slug_sym = format!("z42_aot_image_{pkg_slug}_v1");
    let cc = match cc_override {
        Some(c) => c.to_string(),
        None => {
            let candidates: &[&str] = if cfg!(windows) {
                &["lld-link", "clang", "cl.exe", "gcc"]
            } else {
                &["lld-link", "clang"]
            };
            candidates
                .iter()
                .find_map(|c| find_executable(c))
                .ok_or_else(|| {
                    anyhow::anyhow!(
                        "no AOT shared linker found for Windows target (tried {}; \
                         install LLVM (lld-link/clang) or Visual Studio Build Tools, or set aot-cc / CC)",
                        candidates.join(", ")
                    )
                })?
        }
    };

    if is_msvc_cl_tool(&cc) {
        let mut fe = std::ffi::OsString::from("/Fe:");
        fe.push(out_path.as_os_str());
        let mut cmd = Command::new(&cc);
        cmd.arg("/nologo")
            .arg("/LD")
            .arg(obj_path)
            .arg(fe)
            .arg("/link")
            .arg("/NOENTRY")
            .arg("/NODEFAULTLIB")
            .arg("/EXPORT:z42_aot_image_v1,DATA")
            .arg(format!("/EXPORT:{slug_sym},DATA"));
        return run_tool(cmd, "AOT shared linker");
    }

    if is_msvc_link_tool(&cc) {
        let mut out_arg = std::ffi::OsString::from("/OUT:");
        out_arg.push(out_path.as_os_str());
        let mut cmd = Command::new(&cc);
        cmd.arg("/NOLOGO")
            .arg("/DLL")
            .arg("/NOENTRY")
            .arg(out_arg)
            .arg("/EXPORT:z42_aot_image_v1,DATA")
            .arg(format!("/EXPORT:{slug_sym},DATA"));
        if tool_basename_lower(&cc).starts_with("lld-link") {
            cmd.arg("/NOIMPLIB");
        }
        cmd.arg(obj_path);
        return run_tool(cmd, "AOT shared linker");
    }

    let mut cmd = Command::new(&cc);
    let triple = target
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(map_rid_to_triple);
    if !is_host_target(target) {
        if let Some(t) = triple {
            cmd.arg(format!("--target={t}"));
        }
    }
    let is_msvc_target =
        triple.map_or(cfg!(windows), |t| t.to_ascii_lowercase().contains("msvc"));
    if is_clang_tool(&cc) && is_msvc_target {
        cmd.arg("-shared")
            .arg("-nostdlib")
            .arg("-Wl,/NOENTRY")
            .arg("-Wl,/EXPORT:z42_aot_image_v1,DATA")
            .arg(format!("-Wl,/EXPORT:{slug_sym},DATA"))
            .arg("-o")
            .arg(out_path)
            .arg(obj_path);
    } else {
        cmd.arg("-shared")
            .arg("-o")
            .arg(out_path)
            .arg(obj_path)
            .arg("-Wl,--export-all-symbols");
    }
    run_tool(cmd, "AOT shared linker")
}

fn link_android_shared(
    obj_path: &Path,
    out_path: &Path,
    target: Option<&str>,
    cc_override: Option<&str>,
) -> Result<()> {
    let spec_lower = target.unwrap_or("").to_ascii_lowercase();
    let android_triple = if spec_lower.contains("x64") || spec_lower.contains("x86_64") {
        "x86_64-linux-android23"
    } else {
        "aarch64-linux-android23"
    };

    if let Some(cc) = cc_override {
        let mut cmd = Command::new(cc);
        cmd.arg(format!("--target={android_triple}"))
            .arg("-shared")
            .arg("-Wl,-z,max-page-size=16384")
            .arg("-o")
            .arg(out_path)
            .arg(obj_path);
        return run_tool(cmd, "AOT shared linker");
    }

    if let Some(ndk_clang) = find_android_ndk_bin("clang") {
        let mut cmd = Command::new(ndk_clang);
        cmd.arg(format!("--target={android_triple}"))
            .arg("-shared")
            .arg("-Wl,-z,max-page-size=16384")
            .arg("-o")
            .arg(out_path)
            .arg(obj_path);
        return run_tool(cmd, "AOT shared linker");
    }

    if let Some(clang) = find_executable("clang") {
        let mut cmd = Command::new(clang);
        cmd.arg(format!("--target={android_triple}"))
            .arg("-fuse-ld=lld")
            .arg("-nostdlib")
            .arg("-shared")
            .arg("-Wl,-z,max-page-size=16384")
            .arg("-o")
            .arg(out_path)
            .arg(obj_path);
        return run_tool(cmd, "AOT shared linker");
    }

    if let Some(lld) = find_executable("ld.lld") {
        let mut cmd = Command::new(lld);
        cmd.arg("-shared")
            .arg("-Bsymbolic")
            .arg("--no-undefined")
            .arg("-z")
            .arg("max-page-size=16384")
            .arg("-o")
            .arg(out_path)
            .arg(obj_path);
        return run_tool(cmd, "AOT shared linker");
    }

    if let Some(rust_lld) = find_executable("rust-lld") {
        let mut cmd = Command::new(rust_lld);
        cmd.arg("-flavor")
            .arg("gnu")
            .arg("-shared")
            .arg("-Bsymbolic")
            .arg("--no-undefined")
            .arg("-z")
            .arg("max-page-size=16384")
            .arg("-o")
            .arg(out_path)
            .arg(obj_path);
        return run_tool(cmd, "AOT shared linker");
    }

    bail!(
        "no AOT shared linker found for Android target `{android_triple}` \
         (tried Android NDK clang, clang+lld, ld.lld, rust-lld; set ANDROID_NDK_HOME or aot-cc / CC)"
    )
}

fn link_ios_shared(
    obj_path: &Path,
    out_path: &Path,
    target: Option<&str>,
    cc_override: Option<&str>,
) -> Result<()> {
    let is_sim = target.is_some_and(|t| t.to_ascii_lowercase().contains("sim"));
    let ios_triple = if is_sim {
        "arm64-apple-ios16.0-simulator"
    } else {
        "arm64-apple-ios16.0"
    };

    if let Some(cc) = cc_override {
        let mut cmd = Command::new(cc);
        cmd.arg("-target")
            .arg(ios_triple)
            .arg("-dynamiclib")
            .arg("-o")
            .arg(out_path)
            .arg(obj_path);
        return run_tool(cmd, "AOT shared linker");
    }

    if cfg!(target_os = "macos") {
        let sdk = if is_sim { "iphonesimulator" } else { "iphoneos" };
        let mut cmd = Command::new("xcrun");
        cmd.arg("--sdk")
            .arg(sdk)
            .arg("clang")
            .arg("-target")
            .arg(ios_triple)
            .arg("-dynamiclib")
            .arg("-o")
            .arg(out_path)
            .arg(obj_path);
        return run_tool(cmd, "AOT shared linker");
    }

    bail!(
        "AOT shared linking for iOS requires a macOS host with Xcode \
         (or set aot-cc / CC); use `--emit obj` for cross-host object emission"
    )
}

fn link_shared_lib(
    obj_path: &Path,
    out_path: &Path,
    pkg_slug: &str,
    target: Option<&str>,
    target_os: TargetOs,
) -> Result<()> {
    let cc_env = crate::config::runtime_config()
        .aot_cc
        .clone()
        .or_else(|| std::env::var("CC").ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    match target_os {
        TargetOs::Windows => {
            return link_windows_shared(obj_path, out_path, pkg_slug, target, cc_env.as_deref());
        }
        TargetOs::Android => {
            return link_android_shared(obj_path, out_path, target, cc_env.as_deref());
        }
        TargetOs::Ios => {
            return link_ios_shared(obj_path, out_path, target, cc_env.as_deref());
        }
        TargetOs::Linux | TargetOs::MacOs => {}
    }

    let cc = match cc_env {
        Some(c) => c,
        None => ["cc", "clang", "gcc"]
            .into_iter()
            .find_map(find_executable)
            .unwrap_or_else(|| "cc".to_string()),
    };
    let mut cmd = Command::new(cc);
    if !is_host_target(target) {
        if let Some(spec) = target {
            cmd.arg("-target").arg(map_rid_to_triple(spec));
        }
    }
    match target_os {
        TargetOs::MacOs => {
            cmd.arg("-dynamiclib");
        }
        TargetOs::Linux => {
            cmd.arg("-shared");
        }
        TargetOs::Windows | TargetOs::Android | TargetOs::Ios => unreachable!(),
    }
    cmd.arg("-o").arg(out_path).arg(obj_path);
    if target_os == TargetOs::Linux {
        cmd.arg("-lm");
    }
    run_tool(cmd, "AOT shared linker")
}

/// Compile a `.zbin`, `.zpkg`, or `.zbc` file ahead-of-time into a native `.o`, `.a`/`.lib`,
/// or `.aot.{so,dylib,dll}` artifact and return the written output path.
pub fn compile_aot_package(opts: &AotCompileOptions) -> Result<PathBuf> {
    compile_selected(opts, None, &[], false)
}

pub(crate) fn compile_selected(
    opts: &AotCompileOptions,
    roots: Option<&[String]>,
    consumers: &[String],
    require_native: bool,
) -> Result<PathBuf> {
    let input_str = opts
        .input
        .to_str()
        .ok_or_else(|| anyhow::anyhow!("AOT input path `{}` is not valid UTF-8", opts.input.display()))?;
    let raw = std::fs::read(&opts.input)
        .with_context(|| format!("cannot read AOT input `{}`", opts.input.display()))?;
    ensure!(!raw.is_empty(), "AOT input `{}` is empty", opts.input.display());

    let digest = blake3::hash(&raw);
    let mut pkg_hash = [0u8; 16];
    pkg_hash.copy_from_slice(&digest.as_bytes()[..16]);

    let vfs = crate::pal::fs::default_vfs();
    let decoded = crate::loader::decode_program_file(&*vfs, input_str)
        .with_context(|| format!("decoding `{}` for AOT compilation", opts.input.display()))?;

    let file_name = opts
        .input
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("module");
    let stem = strip_program_ext(file_name);
    let pkg_name = decoded
        .package_name
        .as_deref()
        .filter(|s| !s.is_empty())
        .unwrap_or(stem);
    let pkg_slug = sanitize_symbol_slug(pkg_name);

    let selected = roots.map(|names| {
        super::aot_trim::select(&decoded.module.functions, decoded.entry_hint.as_deref(), names, consumers)
    }).transpose()?;
    let mut lowered_funcs: Vec<(u32, bool, LoweredFunction)> =
        Vec::with_capacity(decoded.module.functions.len());
    for (idx, func) in decoded.module.functions.iter().enumerate() {
        // Site cookies and runtime dispatch use the original, possibly sparse, indices.
        if selected.as_ref().is_some_and(|live| !live[idx]) {
            continue;
        }
        if let Some((lf, is_async)) = crate::exec::ir_lower::offline::lower_function_for_aot(func)
            .with_context(|| format!("lowering function `{}` for AOT", func.name))?
        {
            lowered_funcs.push((idx as u32, is_async, lf));
        } else if require_native {
            bail!("AOT function '{}' requires interpreter or JIT fallback", func.name);
        }
    }
    if let Some(live) = selected {
        let reachable = live.iter().filter(|&&v| v).count();
        eprintln!("AOT {pkg_name}: {} functions, {reachable} selected, {} native, {} selected requiring fallback",
            live.len(), lowered_funcs.len(), reachable - lowered_funcs.len());
    }

    let ir_headers: Vec<z42_rs::engine::ir::IrFunction> = lowered_funcs
        .iter()
        .map(|(_, _, lf)| lf.as_ir())
        .collect();
    let units: Vec<AbiAotCompileUnit> = lowered_funcs
        .iter()
        .zip(ir_headers.iter())
        .map(|(&(local_fn_idx, is_async, _), ir)| AbiAotCompileUnit {
            local_fn_idx,
            is_async: u8::from(is_async),
            _pad: [0; 3],
            ir_ptr: (ir as *const z42_rs::engine::ir::IrFunction).cast(),
        })
        .collect();

    let target_spec = opts.target.as_deref().unwrap_or("");
    let export_generic = matches!(opts.emit, AotEmitKind::Shared);
    let obj_bytes = compile_aot_object(
        target_spec,
        pkg_name,
        &pkg_slug,
        export_generic,
        &pkg_hash,
        &units,
    )?;

    let target_os = classify_target_os(opts.target.as_deref());
    let out_path = opts
        .output
        .clone()
        .unwrap_or_else(|| default_output_path(&opts.input, stem, &pkg_slug, opts.emit, target_os));
    if let Some(parent) = out_path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("cannot create output directory `{}`", parent.display()))?;
    }

    match opts.emit {
        AotEmitKind::Obj => {
            std::fs::write(&out_path, &obj_bytes)
                .with_context(|| format!("cannot write AOT object `{}`", out_path.display()))?;
        }
        AotEmitKind::StaticLib => {
            let tmp = write_temp_object(&out_path, &obj_bytes, target_os)?;
            archive_static_lib(&tmp.0, &out_path, target_os)?;
        }
        AotEmitKind::Shared => {
            let tmp = write_temp_object(&out_path, &obj_bytes, target_os)?;
            link_shared_lib(&tmp.0, &out_path, &pkg_slug, opts.target.as_deref(), target_os)?;
        }
    }

    Ok(out_path)
}
