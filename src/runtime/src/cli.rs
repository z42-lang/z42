//! Process entry for the z42vm command-line host.

use anyhow::Result;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::OnceLock;
use crate::config::KNOWN_KNOBS;
use crate::tracing;

/// Reads the original OS argument vector and returns the process exit code.
/// No Rust values or allocations cross the launcher boundary.
#[unsafe(no_mangle)]
extern "C" fn z42_main_v1() -> i32 {
    match std::panic::catch_unwind(run_process) {
        Ok(Ok(())) => 0,
        Ok(Err(error)) => {
            eprintln!("Error: {error:?}");
            1
        }
        Err(_) => {
            eprintln!("z42vm: runtime panicked");
            1
        }
    }
}

fn run_process() -> Result<()> {
    let args = std::env::args_os();
    #[cfg(feature = "desktop-debugger")]
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--debug-adapter")) {
        return crate::host::desktop_debug::run(resolve_libs_dir());
    }
    run_from(args)
}

#[derive(Default)]
struct Cli {
    /// 要执行的字节码：`.zbc`（单文件）或 `.zpkg`（工程包）。自省命令下可省。
    file: Option<String>,
    /// 入口函数名，覆盖 zpkg 里烤好的 `Entry`。
    entry: Option<String>,
    /// 执行模式，覆盖本次运行的默认值。
    mode: Option<ExecMode>,
    /// 详细日志（等价于 `--set log=z42=info`）。
    verbose: bool,
    /// 为本次运行设置一个运行时旋钮，可重复：`--set gc-mode=stw`。
    set: Vec<String>,
    /// 把来自环境变量 / 配置文件的配置问题从警告升级为致命错误。
    strict_config: bool,
    /// 构建信息 + 完整旋钮快照，然后退出。
    info: bool,
    /// 有哪些旋钮（schema），然后退出。
    list_knobs: bool,
    /// 旋钮当前生效值与来源，然后退出。
    show_config: bool,
    /// 让 `--list-knobs` / `--show-config` 连不推荐 / 内部旋钮一起列出。
    all: bool,
    /// 让 `--list-knobs` / `--show-config` 输出 JSON 而非文本。
    json: bool,
    /// 程序正常退出后，把运行时计数器打到 stderr（`--stats` 或 `--stats=json`）。
    stats: Option<StatsFormat>,
    /// 传给被运行程序的参数（`--` 之后的一切）。
    args: Vec<String>,
}

#[derive(Debug, PartialEq, Eq)]
enum ParseExit {
    Help(String),
    Version(String),
    Error(String),
}

impl Cli {
    fn help_text() -> String {
        #[cfg(feature = "aot")]
        let modes = "interp, jit, aot";
        #[cfg(not(feature = "aot"))]
        let modes = "interp, jit";
        format!(
            "z42 Virtual Machine\n\
\n\
Usage: z42vm [OPTIONS] [FILE] [ENTRY] [-- <ARGS>...]\n\
\n\
Arguments:\n\
  [FILE]        要执行的字节码：`.zbc`（单文件）或 `.zpkg`（工程包）；自省命令下可省\n\
  [ENTRY]       入口函数名，覆盖 zpkg 里烤好的 `Entry`\n\
  [ARGS]...     传给被运行程序的参数（`--` 之后的一切）\n\
\n\
执行:\n\
      --mode <MODE>        执行模式，覆盖本次运行的默认值 [possible values: {modes}]\n\
  -v, --verbose            详细日志（等价于 `--set log=z42=info`）\n\
\n\
运行时配置:\n\
      --set <KEY=VALUE>    为本次运行设置一个运行时旋钮，可重复：`--set gc-mode=stw`\n\
      --strict-config      把来自环境变量 / 配置文件的配置问题从警告升级为致命错误\n\
\n\
自省:\n\
      --info               构建信息 + 完整旋钮快照，然后退出。提 bug 时贴这个\n\
      --list-knobs         有哪些旋钮：类型 / 可设置层 / 本 build 的可用性 / 默认值，然后退出\n\
      --show-config        旋钮当前是什么值、来自哪一层及未生效原因，然后退出\n\
      --all                让 `--list-knobs` / `--show-config` 连不推荐 / 内部旋钮一起列出\n\
      --json               让 `--list-knobs` / `--show-config` 输出 JSON 而非文本\n\
\n\
诊断:\n\
      --stats[=<FORMAT>]   程序正常退出后，把运行时计数器打到 stderr [possible values: text, json]\n\
\n\
Options:\n\
  -h, --help               Print help\n\
  -V, --version            Print version\n"
        )
    }

    fn try_parse_from<I, T>(iter: I) -> std::result::Result<Self, ParseExit>
    where
        I: IntoIterator<Item = T>,
        T: Into<OsString>,
    {
        let mut raw = iter.into_iter().map(Into::into);
        let _program = raw.next();
        let mut cli = Self::default();
        let mut positionals: Vec<String> = Vec::new();
        while let Some(arg) = raw.next() {
            let s = arg.into_string().map_err(|bad| {
                ParseExit::Error(format!("z42vm: invalid UTF-8 argument: {:?}", bad))
            })?;
            if s == "--" {
                for rest in raw {
                    cli.args.push(rest.into_string().map_err(|bad| {
                        ParseExit::Error(format!("z42vm: invalid UTF-8 argument: {:?}", bad))
                    })?);
                }
                break;
            }
            match s.as_str() {
                "-h" | "--help" => return Err(ParseExit::Help(Self::help_text())),
                "-V" | "--version" => {
                    return Err(ParseExit::Version(format!("z42vm {}\n", env!("CARGO_PKG_VERSION"))));
                }
                "-v" | "--verbose" => cli.verbose = true,
                "--strict-config" => cli.strict_config = true,
                "--info" => cli.info = true,
                "--list-knobs" => cli.list_knobs = true,
                "--show-config" => cli.show_config = true,
                "--all" => cli.all = true,
                "--json" => cli.json = true,
                "--stats" => cli.stats = Some(StatsFormat::Text),
                "--mode" => {
                    let value = next_value(&mut raw, "--mode")?;
                    cli.mode = Some(ExecMode::parse(&value)?);
                }
                "--set" => {
                    let value = next_value(&mut raw, "--set")?;
                    cli.set.push(value);
                }
                other => {
                    if let Some(value) = other.strip_prefix("--mode=") {
                        cli.mode = Some(ExecMode::parse(value)?);
                    } else if let Some(value) = other.strip_prefix("--set=") {
                        cli.set.push(value.to_owned());
                    } else if let Some(value) = other.strip_prefix("--stats=") {
                        cli.stats = Some(StatsFormat::parse(value)?);
                    } else if other.starts_with('-') && other.len() > 1 {
                        return Err(ParseExit::Error(format!(
                            "error: unexpected argument '{other}' found\n\nUsage: z42vm [OPTIONS] [FILE] [ENTRY] [-- <ARGS>...]\n\nFor more information, try '--help'."
                        )));
                    } else {
                        positionals.push(s);
                    }
                }
            }
        }
        let mut pos = positionals.into_iter();
        cli.file = pos.next();
        cli.entry = pos.next();
        if let Some(extra) = pos.next() {
            return Err(ParseExit::Error(format!(
                "error: unexpected argument '{extra}' found\n\nUsage: z42vm [OPTIONS] [FILE] [ENTRY] [-- <ARGS>...]\n\nFor more information, try '--help'."
            )));
        }
        Ok(cli)
    }
}

fn next_value(raw: &mut impl Iterator<Item = OsString>, flag: &str) -> std::result::Result<String, ParseExit> {
    let val = raw.next().ok_or_else(|| {
        ParseExit::Error(format!("error: a value is required for '{flag}' but none was supplied"))
    })?;
    val.into_string().map_err(|bad| {
        ParseExit::Error(format!("z42vm: invalid UTF-8 value for '{flag}': {:?}", bad))
    })
}

#[derive(Clone, PartialEq, Eq, Debug)]
enum StatsFormat {
    Text,
    Json,
}

impl StatsFormat {
    fn parse(s: &str) -> std::result::Result<Self, ParseExit> {
        match s {
            "text" => Ok(Self::Text),
            "json" => Ok(Self::Json),
            other => Err(ParseExit::Error(format!(
                "error: invalid value '{other}' for '--stats[=<FORMAT>]' [possible values: text, json]"
            ))),
        }
    }
}

#[derive(Clone, Debug)]
enum ExecMode {
    Interp,
    Jit,
    #[cfg(feature = "aot")]
    Aot,
}

impl ExecMode {
    fn parse(s: &str) -> std::result::Result<Self, ParseExit> {
        match s {
            "interp" => Ok(Self::Interp),
            "jit" => Ok(Self::Jit),
            #[cfg(feature = "aot")]
            "aot" => Ok(Self::Aot),
            other => {
                #[cfg(feature = "aot")]
                let possible = "interp, jit, aot";
                #[cfg(not(feature = "aot"))]
                let possible = "interp, jit";
                Err(ParseExit::Error(format!(
                    "error: invalid value '{other}' for '--mode <MODE>' [possible values: {possible}]"
                )))
            }
        }
    }
}

/// `--mode` value as the knob's string form — used to report a `--mode` /
/// `--set mode=` conflict in the user's own words.
fn exec_mode_name(m: &ExecMode) -> &'static str {
    match m {
        ExecMode::Interp => "interp",
        ExecMode::Jit => "jit",
        #[cfg(feature = "aot")]
        ExecMode::Aot => "aot",
    }
}

/// Resolve the config-driven default execution mode (`Z42_MODE` / `[runtime].mode`).
/// Sits below the `--mode` CLI flag and above the build default. Returns `None` to fall
/// through to the build default when: unset, an unrecognized value, or AOT not compiled
/// into this build — each non-empty invalid case warns once on stderr so it isn't silent.
fn resolve_config_mode(mode: Option<&str>) -> Option<crate::host::ExecMode> {
    match mode {
        None => None,
        Some("interp") => Some(crate::host::ExecMode::Interp),
        Some("jit") => Some(crate::host::ExecMode::Jit),
        Some("aot") => {
            #[cfg(feature = "aot")]
            { Some(crate::host::ExecMode::Aot) }
            #[cfg(not(feature = "aot"))]
            { eprintln!("z42: Z42_MODE/[runtime].mode=aot but this build has no aot feature; using build default"); None }
        }
        Some(other) => {
            eprintln!("z42: Z42_MODE/[runtime].mode={other:?} not recognized (interp/jit/aot); using build default");
            None
        }
    }
}

// The backend selector and RuntimeConfig queries must observe the same CLI layer.
fn cli_knob_inputs(cli: &Cli) -> std::result::Result<std::collections::BTreeMap<&'static str, String>, String> {
    let mut knobs = crate::config::parse_set_args(&cli.set)?;
    let mode = cli.mode.as_ref().map(exec_mode_name);
    crate::config::reject_flag_conflict(&knobs, "Z42_MODE", "--mode", mode)?;
    if let Some(mode) = mode {
        knobs.insert("Z42_MODE", mode.to_string());
    }
    Ok(knobs)
}

fn run_from(args: impl IntoIterator<Item = std::ffi::OsString>) -> Result<()> {
    // Heap profiling (`xtask profile --heap`): the dhat profiler must outlive the
    // whole run — held here so it flushes `dhat-heap.json` (in cwd) when it drops
    // at main() exit. Only present in the `dhat-heap` build.
    #[cfg(feature = "dhat-heap")]
    let _dhat_profiler = dhat::Profiler::new_heap();

    let cli = match Cli::try_parse_from(args) {
        Ok(cli) => cli,
        Err(ParseExit::Help(text)) | Err(ParseExit::Version(text)) => {
            print!("{text}");
            return Ok(());
        }
        Err(ParseExit::Error(msg)) => {
            eprintln!("{msg}");
            std::process::exit(2);
        }
    };

    // Centralized runtime config — single source of truth for Z42_* env vars
    // consumed at boot (docs/review.md Part 4 D1). Subsystem
    // reads go through the process-global runtime_config().
    //
    // Precedence chain (unify-run-modes P0): env > [runtime] TOML file > default.
    // The optional config-file layer is named by Z42_CONFIG; a malformed file
    // is fatal (explicit error, never silent-default). Install the resolved
    // config as the global BEFORE tracing / subsystems read it, so the
    // [runtime] layer is visible everywhere. Z42_CONFIG unset → resolve(env,
    // None) == the previous env-only from_env() (non-breaking).
    let getenv = |n: &str| std::env::var(n).ok();

    // CLI layer (complete-runtime-settings P2) — parsed before anything reads the
    // config, since `--set log=...` has to be visible to init_tracing below.
    let cli_knobs = match cli_knob_inputs(&cli) {
        Ok(m) => m,
        Err(msg) => { eprintln!("{msg}"); std::process::exit(2); }
    };

    // Two independent file layers: the user's own (`Z42_CONFIG`) and the app's
    // build-generated sidecar (`Z42_APP_CONFIG`). They merge per key with the user
    // winning — setting Z42_CONFIG must not discard what the app ships with.
    // `--all` / `--json` 只修饰两个自省命令。静默忽略是最坏的——用户以为拿到了 JSON。
    // 与 `--set` 未知 key 直接 exit 2 同一原则：命令行是「此刻手敲」的层，不猜、说出来。
    if (cli.all || cli.json) && !(cli.list_knobs || cli.show_config) {
        let which = if cli.json { "--json" } else { "--all" };
        eprintln!("z42: {which} only applies to --list-knobs / --show-config");
        std::process::exit(2);
    }

    let runtime_table = crate::config::load_runtime_toml(&getenv)
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    // app-config 层：显式 `Z42_APP_CONFIG` 优先，解析不出内容则回落到 app 自己旁边的
    // 侧车（app-config-follows-the-app）。推导必须发生在**装配**期——配置在
    // OnceLock 在 boot 后冻结，先读应用配置再加载程序。
    // app 侧车同时携带 `[runtime]`（旋钮）与 `[properties]`（应用自定义配置）。
    // 桌面侧车的查找与回落规则见 `config::load_app_config_tables`。
    let (app_table, app_props) = crate::config::load_app_config_tables(
        &getenv,
        cli.file.as_deref().map(std::path::Path::new),
    )
    .map_err(|e| anyhow::anyhow!("{e}"))?;
    // 属性归 app 所有，不参与分层——用户配置里写了它是无效的，但静默忽略会让人
    // debug 半天（add-app-properties）。
    if runtime_table.is_some() {
        if let Ok(p) = getenv("Z42_CONFIG").ok_or(()) {
            if let Ok((_, Some(_))) = crate::config::load_config_tables(
                std::path::Path::new(p.trim()), "Z42_CONFIG") {
                eprintln!("z42: [properties] in Z42_CONFIG is ignored — application properties \
belong to the app and come only from its <app>.runtimeconfig.toml sidecar.");
            }
        }
    }
    let build_ctx = crate::config::BuildCtx::current();
    let inputs = crate::config::Inputs {
        cli: cli_knobs,
        user_config: runtime_table.as_ref(),
        app_config: app_table.as_ref(),
    };
    let (cfg, mut resolution) =
        crate::config::RuntimeConfig::resolve_with(&getenv, &inputs, &build_ctx);

    // Unknown keys are only reported for layers whose namespace z42vm owns — the
    // `[runtime]` table here, and `--set` keys (P2). Environment variables are NOT
    // scanned: the `Z42_` prefix is shared with the launcher, the test harness and
    // embedders, so "unknown knob Z42_HOME" would fire on every single run.
    for (table, layer) in [
        (runtime_table.as_ref(), crate::config::Layer::UserConfig),
        (app_table.as_ref(), crate::config::Layer::AppConfig),
    ] {
        let Some(table) = table else { continue };
        for key in crate::config::unknown_table_keys(table) {
            resolution.diagnostics.push(crate::config::unknown_key_diagnostic(layer, &key));
        }
    }

    // Severity split (complete-runtime-settings design.md Decision 3): CLI problems
    // are always fatal; env / config-file problems warn and fall back, unless strict
    // mode is on. Exit code 2 distinguishes "your configuration is wrong" from a
    // normal runtime failure (1).
    let strict = cli.strict_config
        || getenv("Z42_STRICT_CONFIG").and_then(|s| crate::config::parse_bool(&s)).unwrap_or(false);
    if let Err(msg) = resolution.into_result(strict) {
        eprintln!("{msg}");
        std::process::exit(2);
    }
    let resolution = resolution;

    if crate::config::init_runtime_config(cfg.clone()).is_err() {
        eprintln!("z42: runtime config already initialised before main(); [runtime] layer may be ignored");
    }

    init_tracing(cli.verbose, &cfg);
    install_crash_reports();

    // Verbose-mode startup banner (docs/review.md D5 item 2).
    // One-line tracing::info — gated by EnvFilter / `--verbose` so the
    // default quiet boot is preserved. `--info` users get the full dump
    // from `print_build_info` instead.
    tracing::info!(
        "z42vm {} ({}) starting [pid={}]",
        env!("CARGO_PKG_VERSION"),
        build_feature_tag(),
        std::process::id(),
    );

    // Knob query surfaces (complete-runtime-settings P3). Like --info they run
    // before any module loading and do not need a <FILE>.
    if cli.list_knobs {
        print!("{}", if cli.json {
            crate::config::list_knobs_json(cli.all, &build_ctx)
        } else {
            crate::config::list_knobs_text(cli.all, &build_ctx)
        });
        return Ok(());
    }
    if cli.show_config {
        print!("{}", if cli.json {
            crate::config::show_config_json(&resolution, cli.all)
        } else {
            crate::config::show_config_text(&resolution, cli.all)
        });
        return Ok(());
    }

    // --info: print build info to stdout and exit before doing any module loading.
    if cli.info {
        print_build_info(&resolution, &build_ctx);
        return Ok(());
    }

    // `file` is required unless one of the introspection flags handled execution above.
    let file = cli.file.as_deref()
        .ok_or_else(|| anyhow::anyhow!(
            "missing required argument <FILE> (or pass --info / --list-knobs / --show-config)"))?;
    tracing::debug!("z42vm loading {}", file);

    // Locate stdlib libs directory.
    let libs_dir = resolve_libs_dir();

    // Publish the resolved dir into $Z42_LIBS so an in-process program (notably
    // the z42c compiler, which reads $Z42_LIBS directly for cross-package dep
    // resolution) sees the same libs dir the VM uses — SDK layout works with no
    // manual `Z42_LIBS=` set. Only fills an unset/empty var; explicit values
    // are respected.
    // "Did the user already specify libs?" must consult the RESOLVED knob, not the
    // raw env — otherwise `--set libs=/x` and `[runtime].libs` would be overwritten
    // by the auto-published value (adopt-inline-env-knobs).
    let user_libs = cfg.libs_dir.as_ref().map(|p| p.display().to_string());
    if let Some(val) = libs_env_to_publish(user_libs.as_deref(), libs_dir.as_deref()) {
        // Safety: z42 is single-threaded; no concurrent env reads during boot.
        unsafe { std::env::set_var("Z42_LIBS", &val); }
    }

    // Verbose libs-dir log (was inline before the former run sequence).
    if cli.verbose {
        match &libs_dir {
            Some(dir) => log_libs(dir),
            None => tracing::info!("libs dir: not configured (set Z42_LIBS or use a complete SDK)"),
        }
    }

    // Resolve effective execution mode ONCE: explicit `--mode` wins; else
    // config-driven (`Z42_MODE` / `[runtime].mode`, unify-run-modes P2); else the
    // build default (jit if compiled in, else interp). Feature-gated arms must
    // themselves be gated (constructor absent when the feature is off).
    let effective_mode: crate::host::ExecMode = match cli.mode {
        Some(ExecMode::Jit) => crate::host::ExecMode::Jit,
        #[cfg(feature = "aot")]
        Some(ExecMode::Aot) => crate::host::ExecMode::Aot,
        Some(ExecMode::Interp) => crate::host::ExecMode::Interp,
        None => resolve_config_mode(crate::config::runtime_config().mode.as_deref())
            .unwrap_or_else(|| {
                #[cfg(all(feature = "jit", z42_jit_supported))]
                { crate::host::ExecMode::Jit }
                #[cfg(not(all(feature = "jit", z42_jit_supported)))]
                { crate::host::ExecMode::Interp }
            }),
    };

    use crate::vm::program::{LoadOptions, LoadedProgram};
    let vfs = crate::pal::fs::default_vfs();
    let result = LoadedProgram::load_file_with_package_search(
        file,
        crate::vm::resolve_package_search(file, libs_dir.as_deref(), &*vfs, &cfg),
        app_props,
        LoadOptions {
            mode: effective_mode,
            vfs,
            ..Default::default()
        },
    ).and_then(|program| {
        program.set_program_args(cli.args.clone())?;
        program.configure_exit_report(cli.stats.is_some(), cli.stats == Some(StatsFormat::Json));
        let result = program.run_with_exit_report(|| program.run_entry(cli.entry.as_deref()));
        // The process is exiting. Let the OS reclaim this VM's resources.
        std::mem::forget(program);
        result
    });
    // runtime-audit P0-4: a fatal VM error (stack overflow) — whatever the run
    // returned — is reported with the z42 call stack and a fixed exit code.
    if let Some(report) = crate::exec::stack_guard::take_report() {
        eprintln!("{report}");
        std::process::exit(crate::exec::stack_guard::EXIT_CODE);
    }
    result
}

/// Resolve explicit settings or the deployed SDK layout. Development paths
/// are supplied by the build tool through the same configuration interface.
fn resolve_libs_dir() -> Option<PathBuf> {
    let executable = std::env::current_exe().ok();
    resolve_libs_dir_from(crate::config::runtime_config().libs_dir.as_deref(), executable.as_deref())
}

fn resolve_libs_dir_from(configured: Option<&Path>, executable: Option<&Path>) -> Option<PathBuf> {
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
fn libs_env_to_publish(current: Option<&str>, resolved: Option<&Path>) -> Option<String> {
    let unset = current.map_or(true, |v| v.trim().is_empty());
    if unset {
        resolved.map(|p| p.to_string_lossy().into_owned())
    } else {
        None
    }
}

/// Log discovered stdlib modules in libs_dir (verbose mode only).
fn log_libs(libs_dir: &Path) {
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
///      — comma-separated `target=level` directives
///      (e.g. `Z42_LOG=z42::jit=debug,z42::gc=trace,z42=warn`); a string `LogFilter`
///      cannot read falls back to 2 / 3 and says so
///   2. `--verbose` CLI flag — defaults to `z42=info`
///   3. Otherwise: `z42=warn` (errors + warnings only; quiet boot)
///
/// docs/review.md Part 4 D2  + D1 RuntimeConfig migration
/// : env var consumed via `RuntimeConfig` not inline read.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
#[allow(dead_code)]
#[repr(u8)]
pub(crate) enum LogLevel {
    Error = 1,
    Warn = 2,
    Info = 3,
    Debug = 4,
    Trace = 5,
}

impl LogLevel {
    const fn label(self) -> &'static str {
        match self {
            Self::Error => "ERROR",
            Self::Warn => "WARN",
            Self::Info => "INFO",
            Self::Debug => "DEBUG",
            Self::Trace => "TRACE",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
#[repr(u8)]
enum LevelFilter {
    Off = 0,
    Error = 1,
    Warn = 2,
    Info = 3,
    Debug = 4,
    Trace = 5,
}

impl std::str::FromStr for LevelFilter {
    type Err = ();
    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        if s.eq_ignore_ascii_case("off") || s == "0" {
            Ok(Self::Off)
        } else if s.eq_ignore_ascii_case("error") || s == "1" {
            Ok(Self::Error)
        } else if s.eq_ignore_ascii_case("warn") || s == "2" {
            Ok(Self::Warn)
        } else if s.eq_ignore_ascii_case("info") || s == "3" {
            Ok(Self::Info)
        } else if s.eq_ignore_ascii_case("debug") || s == "4" {
            Ok(Self::Debug)
        } else if s.eq_ignore_ascii_case("trace") || s == "5" {
            Ok(Self::Trace)
        } else {
            Err(())
        }
    }
}

static MAX_LOG_LEVEL: AtomicU8 = AtomicU8::new(0);
static INSTALLED_FILTER: OnceLock<LogFilter> = OnceLock::new();

#[inline]
pub(crate) fn log_enabled(level: LogLevel, target: &str) -> bool {
    if (level as u8) > MAX_LOG_LEVEL.load(Ordering::Relaxed) {
        return false;
    }
    INSTALLED_FILTER.get().is_some_and(|filter| filter.allows(target, level))
}

pub(crate) fn log_emit(level: LogLevel, target: &str, args: std::fmt::Arguments<'_>) {
    use std::io::Write;
    let mut stderr = std::io::stderr().lock();
    let _ = writeln!(stderr, "{:>5} {target}: {args}", level.label());
}

fn init_tracing(verbose: bool, cfg: &crate::config::RuntimeConfig) {
    let (filter, rejected) = log_filter_for(verbose, cfg.log_filter.as_deref());
    let max_level = filter.max_level() as u8;
    if INSTALLED_FILTER.set(filter).is_ok() {
        MAX_LOG_LEVEL.store(max_level, Ordering::Relaxed);
    }
    if let Some(s) = rejected {
        tracing::warn!("Z42_LOG `{s}` is not a `target=level` list; using {} instead", default_filter(verbose));
    }
}

/// The filter to install, and the `Z42_LOG` it replaces when that string cannot be read.
fn log_filter_for(verbose: bool, log_filter: Option<&str>) -> (LogFilter, Option<&str>) {
    let fallback = || LogFilter {
        directives: vec![(
            Some("z42".to_owned()),
            if verbose { LevelFilter::Info } else { LevelFilter::Warn },
        )],
    };
    match log_filter.map(LogFilter::parse) {
        Some(Ok(filter)) => (filter, None),
        Some(Err(_)) => (fallback(), log_filter),
        None => (fallback(), None),
    }
}

fn default_filter(verbose: bool) -> &'static str {
    if verbose { "z42=info" } else { "z42=warn" }
}

/// The `target=level` directives of `Z42_LOG`, read the way tracing-subscriber's `EnvFilter`
/// reads them. Span and field filters are rejected so the library ships without a regex parser.
#[derive(Debug)]
struct LogFilter {
    /// Longest target first, because the first one that prefixes an event's target decides;
    /// the directive without a target is the default and comes last.
    directives: Vec<(Option<String>, LevelFilter)>,
}

impl LogFilter {
    fn parse(directives: &str) -> Result<Self, &'static str> {
        let mut parsed: Vec<(Option<String>, LevelFilter)> = Vec::new();
        for directive in directives.split(',').filter(|s| !s.is_empty()) {
            let directive = Self::directive(directive)?;
            match parsed.iter_mut().find(|(target, _)| *target == directive.0) {
                // A later directive for the same target replaces the earlier one.
                Some(earlier) => *earlier = directive,
                None => parsed.push(directive),
            }
        }
        // Longest target first; the directive without a target has length zero and comes last.
        let length = |target: &Option<String>| target.as_ref().map_or(0, String::len);
        parsed.sort_by(|(a, _), (b, _)| length(b).cmp(&length(a)));
        Ok(Self { directives: parsed })
    }

    fn directive(directive: &str) -> Result<(Option<String>, LevelFilter), &'static str> {
        let first = directive.chars().next();
        if first.is_some_and(|c| !c.is_alphanumeric() && !matches!(c, '-' | ':' | '_')) {
            return Err("a directive starts with a target or a level");
        }
        if directive.contains('[') {
            return Err("span and field filters are not supported");
        }
        let mut parts = directive.split('=');
        let head = parts.next().unwrap_or("");
        match (parts.next(), parts.next()) {
            (Some(level), None) if !head.is_empty() => {
                let level = if level.is_empty() { Ok(LevelFilter::Trace) } else { level.parse() };
                Ok((Some(head.to_owned()), level.map_err(|_| "unknown level")?))
            }
            (None, None) => Ok(match head.parse() {
                Ok(level) => (None, level),
                // A bare word that is not a level is a target opened to `trace`.
                Err(_) => (Some(head.to_owned()), LevelFilter::Trace),
            }),
            _ => Err("a directive is `target=level` or a level"),
        }
    }

    /// The level a target may log at; `None` silences it.
    fn limit(&self, target: &str) -> Option<LevelFilter> {
        self.directives.iter()
            .find(|(prefix, _)| prefix.as_ref().map_or(true, |prefix| target.starts_with(prefix)))
            .map(|(_, level)| *level)
    }

    fn allows(&self, target: &str, level: LogLevel) -> bool {
        self.limit(target).is_some_and(|limit| (level as u8) <= (limit as u8))
    }

    fn max_level(&self) -> LevelFilter {
        self.directives.iter().map(|(_, level)| *level).max().unwrap_or(LevelFilter::Off)
    }
}

/// Compact comma-separated list of enabled build features for the verbose
/// startup banner — e.g. `"interp"`, `"interp,jit"`, `"interp,jit,native"`.
/// Mirrors the `features:` line in `--info` but in one short tag.
fn build_feature_tag() -> String {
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
fn print_build_info(resolution: &crate::config::Resolution, ctx: &crate::config::BuildCtx) {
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

fn install_crash_reports() {
    crate::diagnostics::install_panic_report(crate::config::runtime_config().crash_dir.as_deref());
    crate::host::signal::install();
}

#[cfg(test)]
mod tests {
    use super::{
        libs_env_to_publish, log_filter_for, resolve_config_mode, resolve_libs_dir_from,
        Cli, ExecMode, LevelFilter, LogFilter, LogLevel, ParseExit, StatsFormat,
    };
    use std::path::Path;

    #[test]
    fn explicit_libs_never_silently_switch_to_the_sdk_directory() {
        let root = std::env::temp_dir().join(format!("z42-explicit-libs-{}", std::process::id()));
        let sdk_libs = root.join("sdk/libs");
        let executable = root.join("sdk/bin/z42vm");
        std::fs::create_dir_all(&sdk_libs).unwrap();
        let missing = root.join("host-selected-missing");
        assert_eq!(resolve_libs_dir_from(Some(&missing), Some(&executable)), Some(missing));
        assert_eq!(resolve_libs_dir_from(None, Some(&executable)), Some(sdk_libs));
        assert_eq!(resolve_libs_dir_from(None, None), None);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn startup_does_not_probe_development_programs() {
        const MARKER: &str = "Z42_STARTUP_REPOSITORY_TRAP";
        if let Some(executable) = std::env::var_os(MARKER) {
            assert_eq!(resolve_libs_dir_from(None, Some(Path::new(&executable))), None);
            return;
        }
        let root = std::env::temp_dir().join(format!("z42-startup-programs-{}", std::process::id()));
        for profile in ["release", "debug"] {
            std::fs::create_dir_all(root.join("artifacts/intermediate/libraries/flat").join(profile)).unwrap();
        }
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["startup_does_not_probe_development_programs", "--nocapture"])
            .current_dir(&root).env(MARKER, root.join("unconfigured/bin/z42vm"))
            .output().unwrap();
        std::fs::remove_dir_all(root).unwrap();
        assert!(output.status.success(), "{}\n{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
        assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"), "child regression test was not executed");
    }

    #[test]
    fn unset_env_publishes_resolved_dir() {
        let got = libs_env_to_publish(None, Some(Path::new("/sdk/libs")));
        assert_eq!(got.as_deref(), Some("/sdk/libs"));
    }

    #[test]
    fn empty_env_is_treated_as_unset() {
        let got = libs_env_to_publish(Some("  "), Some(Path::new("/sdk/libs")));
        assert_eq!(got.as_deref(), Some("/sdk/libs"));
    }

    #[test]
    fn explicit_env_is_left_untouched() {
        assert_eq!(libs_env_to_publish(Some("/my/libs"), Some(Path::new("/sdk/libs"))), None);
    }

    #[test]
    fn no_resolution_publishes_nothing() {
        assert_eq!(libs_env_to_publish(None, None), None);
    }

    #[test]
    fn help_text_carries_no_internal_provenance() {
        let help = Cli::help_text();
        for needle in ["docs/review.md", "docs/spec", "complete-runtime-settings",
                       "script-profiling", "add-z42-launcher", "retire-z-codes",
                       "2026-05-", "2026-06-", "2026-09-"] {
            assert!(!help.contains(needle),
                "`--help` 泄漏了内部溯源信息 {needle:?} —— 它属于代码注释，不属于用户帮助");
        }
    }

    #[test]
    fn help_text_groups_options_by_responsibility() {
        let help = Cli::help_text();
        for heading in ["执行:", "运行时配置:", "自省:", "诊断:"] {
            assert!(help.contains(heading), "`--help` 缺少分组 {heading:?}");
        }
    }

    #[test]
    fn the_three_introspection_commands_are_distinguishable() {
        let help = Cli::help_text();
        assert!(help.contains("提 bug 时贴这个"), "--info 该说清它的用途");
        assert!(help.contains("有哪些旋钮"), "--list-knobs 该说清它列的是 schema");
        assert!(help.contains("当前是什么值"), "--show-config 该说清它列的是生效值");
    }

    #[test]
    fn cli_parser_handles_flags_stats_equals_passthrough_and_errors() {
        // Bare --stats followed by positional file must keep file as positional, not stats value.
        let cli = Cli::try_parse_from(["z42vm", "--stats", "app.zpkg", "Main", "--", "--flag", "x"]).unwrap();
        assert_eq!(cli.stats, Some(StatsFormat::Text));
        assert_eq!(cli.file.as_deref(), Some("app.zpkg"));
        assert_eq!(cli.entry.as_deref(), Some("Main"));
        assert_eq!(cli.args, vec!["--flag", "x"]);

        let cli = Cli::try_parse_from([
            "z42vm", "-v", "--mode=interp", "--set=a=1", "--set", "b=2",
            "--strict-config", "--stats=json", "prog.zbc",
        ]).unwrap();
        assert!(cli.verbose);
        assert!(matches!(cli.mode, Some(ExecMode::Interp)));
        assert_eq!(cli.set, vec!["a=1", "b=2"]);
        assert!(cli.strict_config);
        assert_eq!(cli.stats, Some(StatsFormat::Json));
        assert_eq!(cli.file.as_deref(), Some("prog.zbc"));

        assert!(matches!(Cli::try_parse_from(["z42vm", "--help"]), Err(ParseExit::Help(_))));
        assert!(matches!(Cli::try_parse_from(["z42vm", "-V"]), Err(ParseExit::Version(_))));
        assert!(matches!(Cli::try_parse_from(["z42vm", "--unknown"]), Err(ParseExit::Error(_))));
        assert!(matches!(Cli::try_parse_from(["z42vm", "--mode"]), Err(ParseExit::Error(_))));
        assert!(matches!(Cli::try_parse_from(["z42vm", "--mode=bogus"]), Err(ParseExit::Error(_))));
        assert!(matches!(Cli::try_parse_from(["z42vm", "--stats=xml"]), Err(ParseExit::Error(_))));
        assert!(matches!(Cli::try_parse_from(["z42vm", "a", "b", "c"]), Err(ParseExit::Error(_))));
    }

    #[test]
    fn explicit_mode_is_resolved_above_environment_and_sidecar() {
        use z42::config::{BuildCtx, Inputs, Layer, RuntimeConfig};
        let app: toml::Table = toml::from_str(r#"mode = "interp""#).unwrap();
        for mode in ["interp", "jit"] {
            let cli = Cli::try_parse_from(["z42vm", "--mode", mode]).unwrap();
            let knobs = super::cli_knob_inputs(&cli).unwrap();
            let (cfg, res) = RuntimeConfig::resolve_with(
                &|name: &str| (name == "Z42_MODE").then(|| "interp".to_string()),
                &Inputs { cli: knobs, app_config: Some(&app), ..Default::default() },
                &BuildCtx::current(),
            );
            assert_eq!(cfg.mode.as_deref(), Some(mode));
            assert_eq!(res.get("Z42_MODE").unwrap().source, Layer::Cli);
        }
    }

    #[test]
    fn mode_set_spelling_and_conflict_share_cli_assembly() {
        let cli = Cli::try_parse_from(["z42vm", "--set", "mode=interp"]).unwrap();
        assert_eq!(super::cli_knob_inputs(&cli).unwrap().get("Z42_MODE").map(String::as_str), Some("interp"));
        for mode in ["interp", "jit"] {
            let cli = Cli::try_parse_from(["z42vm", "--mode", mode, "--set", "mode=interp"]).unwrap();
            assert!(super::cli_knob_inputs(&cli).unwrap_err().contains("same precedence layer"));
        }
    }

    #[test]
    fn absent_mode_keeps_lower_priority_configuration() {
        use z42::config::{BuildCtx, Inputs, Layer, RuntimeConfig};
        let cli = Cli::try_parse_from(["z42vm"]).unwrap();
        let knobs = super::cli_knob_inputs(&cli).unwrap();
        assert!(!knobs.contains_key("Z42_MODE"));
        let (cfg, res) = RuntimeConfig::resolve_with(
            &|name: &str| (name == "Z42_MODE").then(|| "interp".to_string()),
            &Inputs { cli: knobs, ..Default::default() }, &BuildCtx::current(),
        );
        assert_eq!(cfg.mode.as_deref(), Some("interp"));
        assert_eq!(res.get("Z42_MODE").unwrap().source, Layer::Env);
    }

    #[test]
    fn jit_mode_request_survives_parsing_independently_of_static_linkage() {
        let parsed = Cli::try_parse_from(["z42vm", "app.zpkg", "--mode", "jit"]).unwrap();
        assert!(matches!(parsed.mode, Some(ExecMode::Jit)));
        assert_eq!(resolve_config_mode(Some("jit")), Some(z42::host::ExecMode::Jit));
    }

    #[test]
    fn cli_panic_report_chains_the_hook_and_persists_the_stderr_report() {
        const CHILD: &str = "Z42_TEST_CLI_PANIC_REPORT";
        const PREVIOUS: &str = "previous panic hook ran";
        const PAYLOAD: &str = "panic report test payload";
        if std::env::var_os(CHILD).is_some() {
            std::panic::set_hook(Box::new(|_| eprintln!("{PREVIOUS}")));
            super::run_from(["z42vm".into(), "--info".into()]).unwrap();
            assert!(std::panic::catch_unwind(|| panic!("{PAYLOAD}")).is_err());
            return;
        }

        let dir = std::env::temp_dir().join(format!("z42-cli-panic-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([std::thread::current().name().unwrap(), "--exact", "--nocapture"])
            .env(CHILD, "1")
            .env("Z42_CRASH_DIR", &dir)
            .output().unwrap();
        let mut reports = Vec::new();
        for entry in std::fs::read_dir(&dir).unwrap() {
            let entry = entry.unwrap();
            let report = std::fs::read_to_string(entry.path()).unwrap();
            // The signal handler can also open an empty file during startup.
            if !report.is_empty() {
                reports.push((entry.file_name(), report));
            }
        }
        std::fs::remove_dir_all(dir).unwrap();

        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{stderr}");
        let [(filename, report)] = reports.as_slice() else { panic!("expected one panic report: {stderr}") };
        let filename = filename.to_string_lossy();
        assert!(filename.starts_with("z42vm-crash-") && filename.ends_with(".txt"));
        let (_, after_previous) = stderr.split_once(PREVIOUS).expect("previous hook was called");
        assert!(after_previous.contains(report.as_str()), "{stderr}");
        assert!(report.contains("=== z42vm internal panic ==="));
        assert!(report.contains(&format!("payload: {PAYLOAD}")));
        assert!(report.contains("panic location:"));
        assert!(report.contains("rust backtrace:"));
    }

    #[test]
    fn log_filter_keeps_the_most_specific_directive_per_target() {
        use LevelFilter as L;
        let filter = LogFilter::parse("z42=info,z42::jit=debug,z42=debug,warn").unwrap();
        assert_eq!(filter.directives, [
            (Some("z42::jit".to_owned()), L::Debug),
            (Some("z42".to_owned()), L::Debug),
            (None, L::Warn),
        ]);
        assert_eq!(filter.limit("z42::jit::compile"), Some(L::Debug));
        assert_eq!(filter.limit("z42::gc"), Some(L::Debug));
        assert_eq!(filter.limit("other"), Some(L::Warn));
        assert_eq!(filter.max_level(), L::Debug);
        // A bare word that is not a level is a target opened to `trace`.
        assert_eq!(LogFilter::parse("warn,z42::gc").unwrap().directives, [
            (Some("z42::gc".to_owned()), L::Trace),
            (None, L::Warn),
        ]);
        // An empty string silences everything, as `EnvFilter::try_new("")` does.
        let empty = LogFilter::parse("").unwrap();
        assert_eq!(empty.limit("z42"), None);
        assert_eq!(empty.max_level(), L::Off);
    }

    #[test]
    fn log_filter_rejects_what_it_cannot_read() {
        use LevelFilter as L;
        for directives in ["z42[mark]=debug", "[{field=value}]=debug", "=warn", "z42=a=b", "z42=nope", "=debug"] {
            assert!(!LogFilter::parse(directives).unwrap_err().is_empty(), "{directives}");
        }
        // A level left empty is `trace`, and whitespace is part of the target, as in `EnvFilter`.
        assert_eq!(LogFilter::parse("z42=").unwrap().limit("z42::gc"), Some(L::Trace));
        assert_eq!(LogFilter::parse("z42 =debug").unwrap().limit("z42"), None);
        assert_eq!(LogFilter::parse("z42=OFF,z42::gc=2").unwrap().limit("z42::gc"), Some(L::Warn));
    }

    #[test]
    fn unreadable_log_filter_falls_back_to_the_default() {
        use LevelFilter as L;
        let (filter, rejected) = log_filter_for(true, Some("z42[mark]=debug"));
        assert_eq!(rejected, Some("z42[mark]=debug"));
        assert_eq!(filter.directives, [(Some("z42".to_owned()), L::Info)]);
        let (filter, rejected) = log_filter_for(false, Some("z42::gc"));
        assert_eq!(rejected, None);
        assert_eq!(filter.directives, [(Some("z42::gc".to_owned()), L::Trace)]);
        let (filter, rejected) = log_filter_for(false, None);
        assert_eq!(rejected, None);
        assert_eq!(filter.directives, [(Some("z42".to_owned()), L::Warn)]);
    }

    /// Captures what one reference subscriber writes, so a probe event can be observed.
    #[derive(Clone, Default)]
    struct Sink(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

    impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Sink {
        type Writer = &'a Sink;
        fn make_writer(&'a self) -> Self::Writer { self }
    }

    impl std::io::Write for &Sink {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> { Ok(()) }
    }

    /// Emits one probe under a scoped reference dispatcher and reports whether the sink got it.
    macro_rules! lets_through {
        ($subscriber:expr, $target:literal, $level:ident, $sink:expr) => {{
            $sink.0.lock().unwrap().clear();
            ::tracing::subscriber::with_default($subscriber.clone(), || {
                ::tracing::event!(target: $target, ::tracing::Level::$level, "probe")
            });
            !$sink.0.lock().unwrap().is_empty()
        }};
    }

    /// Compares our LogFilter against `tracing_subscriber::EnvFilter` on one level at every target.
    macro_rules! compare_target {
        ($directives:literal, $level:ident, $our_level:ident, $reference:expr, $ours:expr, $theirs:expr,
         $compared:expr, $passed:expr; [$($target:literal),*]) => {{
            $(
                {
                    let expected = lets_through!($reference, $target, $level, $theirs);
                    let actual = $ours.allows($target, LogLevel::$our_level);
                    assert_eq!(actual, expected, "{} @ {} {}", $directives, $target, stringify!($level));
                    $compared += 1;
                    $passed += expected as usize;
                }
            )*
        }};
    }

    /// Compares the two filters on every target and level.
    macro_rules! compare_on {
        ($directives:literal, $reference:expr, $ours:expr, $theirs:expr,
         $compared:expr, $passed:expr; $targets:tt, [$(($level:ident, $our_level:ident)),*]) => {
            $(compare_target!($directives, $level, $our_level, $reference, $ours, $theirs,
                             $compared, $passed; $targets);)*
        };
    }

    /// `Z42_LOG` used to be handed to `EnvFilter` verbatim. For the `target=level` part of its
    /// syntax our zero-dep `LogFilter` must keep making the same decisions.
    #[test]
    fn log_filter_agrees_with_env_filter() {
        use tracing_subscriber::layer::SubscriberExt;
        type Shared = std::sync::Arc<dyn ::tracing::Subscriber + Send + Sync>;
        let (mut compared, mut passed) = (0, 0);
        macro_rules! agree {
            ($directives:literal) => {{
                let ours = LogFilter::parse($directives).unwrap();
                let theirs = Sink::default();
                let reference: Shared = std::sync::Arc::new(
                    tracing_subscriber::fmt()
                        .with_max_level(::tracing::level_filters::LevelFilter::TRACE)
                        .with_writer(theirs.clone())
                        .finish()
                        .with(tracing_subscriber::EnvFilter::try_new($directives).unwrap()));
                compare_on!($directives, reference, ours, theirs, compared, passed;
                    ["z42", "z42::jit", "z42::jit::compile", "z42::jitty", "z42::gc", "z42::gc::mark", "z42_zpkg",
                     "z42_zpkg::index", "other", "a"],
                    [(TRACE, Trace), (DEBUG, Debug), (INFO, Info), (WARN, Warn), (ERROR, Error)]);
            }};
        }
        agree!("z42::jit=debug,z42=warn");
        agree!("z42=debug");
        agree!("z42::gc=trace,z42=off");
        agree!("warn");
        agree!("z42::jit");
        agree!("z42=info,z42=debug");
        agree!("z42=");
        agree!("3");
        agree!("z42::gc=off,z42=trace");
        agree!("z42_zpkg=debug,z42=off");
        agree!("z42::a=debug,z42::a::b=off");
        agree!("z42=OFF");
        agree!("z42::jit=Debug,z42=INFO");
        agree!("z42=debug,,z42::gc=info");
        agree!("");
        agree!("a=debug");
        agree!("z42 =debug");
        agree!("z42=0");
        assert_eq!(compared, 18 * 10 * 5);
        assert!(passed > 100, "the probes must reach both filters: {passed}");
    }
}
