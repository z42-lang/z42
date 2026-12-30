//! Offline AOT package compilation driver (`z42vm --compile-aot`).
//!
//! Decodes a `.zpkg` (packed or indexed) or bare `.zbc` without instantiating a VM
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
        let detail = if !stderr.trim().is_empty() {
            stderr.trim()
        } else {
            stdout.trim()
        };
        bail!(
            "{label} `{:?}` failed ({}): {detail}",
            cmd.get_program(),
            output.status
        );
    }
    Ok(())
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
        .or_else(|| std::env::var("AR").ok());
    if let Some(ar) = ar_override {
        if !ar.trim().is_empty() {
            let mut cmd = Command::new(ar.trim());
            cmd.arg("crs").arg(out_path).arg(obj_path);
            return run_tool(cmd, "AOT archiver");
        }
    }
    if target_os == TargetOs::Windows && cfg!(windows) {
        let mut out_arg = std::ffi::OsString::from("/OUT:");
        out_arg.push(out_path.as_os_str());
        let mut lib_cmd = Command::new("lib.exe");
        lib_cmd.arg("/NOLOGO").arg(out_arg).arg(obj_path);
        if lib_cmd.output().is_ok_and(|o| o.status.success()) {
            return Ok(());
        }
    }
    let mut cmd = Command::new("ar");
    cmd.arg("crs").arg(out_path).arg(obj_path);
    run_tool(cmd, "AOT archiver")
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
        .filter(|s| !s.trim().is_empty());

    if target_os == TargetOs::Windows {
        let slug_sym = format!("z42_aot_image_{pkg_slug}_v1");
        let cc = cc_env.as_deref().map(str::trim).unwrap_or(if cfg!(windows) {
            "cl.exe"
        } else {
            "clang"
        });
        let lower_cc = Path::new(cc)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(cc)
            .to_ascii_lowercase();
        if lower_cc == "cl" || lower_cc == "cl.exe" {
            let mut fe = std::ffi::OsString::from("/Fe:");
            fe.push(out_path.as_os_str());
            let mut cmd = Command::new(cc);
            cmd.arg("/nologo")
                .arg("/LD")
                .arg(obj_path)
                .arg(fe)
                .arg("/link")
                .arg("/EXPORT:z42_aot_image_v1")
                .arg(format!("/EXPORT:{slug_sym}"));
            return run_tool(cmd, "AOT shared linker");
        }
        let mut cmd = Command::new(cc);
        if !is_host_target(target) {
            if let Some(spec) = target {
                cmd.arg(format!("--target={}", map_rid_to_triple(spec)));
            }
        }
        cmd.arg("-shared")
            .arg("-o")
            .arg(out_path)
            .arg(obj_path)
            .arg("-Wl,--export-all-symbols");
        return run_tool(cmd, "AOT shared linker");
    }

    let cc = cc_env.as_deref().map(str::trim).unwrap_or("cc");
    let mut cmd = Command::new(cc);
    if !is_host_target(target) {
        if let Some(spec) = target {
            cmd.arg("-target").arg(map_rid_to_triple(spec));
        }
    }
    match target_os {
        TargetOs::MacOs | TargetOs::Ios => {
            cmd.arg("-dynamiclib");
        }
        TargetOs::Linux | TargetOs::Android | TargetOs::Windows => {
            cmd.arg("-shared");
        }
    }
    cmd.arg("-o").arg(out_path).arg(obj_path);
    run_tool(cmd, "AOT shared linker")
}

/// Compile a `.zpkg` or `.zbc` file ahead-of-time into a native `.o`, `.a`/`.lib`,
/// or `.aot.{so,dylib,dll}` artifact and return the written output path.
pub fn compile_aot_package(opts: &AotCompileOptions) -> Result<PathBuf> {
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

    let mut lowered_funcs: Vec<(u32, bool, LoweredFunction)> =
        Vec::with_capacity(decoded.module.functions.len());
    for (idx, func) in decoded.module.functions.iter().enumerate() {
        if let Some((lf, is_async)) = crate::exec::ir_lower::offline::lower_function_for_aot(func)
            .with_context(|| format!("lowering function `{}` for AOT", func.name))?
        {
            lowered_funcs.push((idx as u32, is_async, lf));
        }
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
