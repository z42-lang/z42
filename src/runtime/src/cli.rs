//! Process entry for the z42vm command-line host.

use anyhow::Result;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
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
    run_from(std::env::args_os())
}

#[derive(Default)]
struct Cli {
    debug: bool,
    debug_session: bool,
    debug_port: Option<u16>,
    debug_timeout_ms: Option<u32>,
    debug_transport: Option<String>,
    compile_aot: bool,
    aot_trim: bool,
    aot_roots: Vec<String>,
    aot_consumers: Vec<String>,
    aot_require_native: bool,
    output: Option<PathBuf>,
    target: Option<String>,
    emit: Option<crate::host::AotEmitKind>,
    /// 要执行的字节码：`.zbc`（单文件）或 `.zbin`（工程包）。自省命令下可省。
    file: Option<String>,
    /// 入口函数名，覆盖 zpkg 里烤好的 `Entry`。
    entry: Option<String>,
    /// 执行模式，覆盖本次运行的默认值。
    mode: Option<crate::host::ExecMode>,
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
        let modes = "interp, jit, aot";
        let debug = if cfg!(feature = "debugger-hooks") {
            "      --debug                连接本机远程调试适配器，使用解释器和 Z42_DEBUG_TOKEN\n\
             --debug-port <PORT>    调试端口，默认 4711\n\
             --debug-transport tcp  原生调试传输\n\
             --debug-timeout-ms <MS> 读写超时，默认 15000\n"
        } else { "" };
        format!(
            "z42 Virtual Machine\n\
\n\
Usage: z42vm [OPTIONS] [FILE] [ENTRY] [-- <ARGS>...]\n\
\n\
Arguments:\n\
  [FILE]        要执行或离线编译的字节码：`.zbc`（单文件）或 `.zbin`（工程包）；自省命令下可省\n\
  [ENTRY]       入口函数名，覆盖 zbin 里烤好的 `Entry`\n\
  [ARGS]...     传给被运行程序的参数（`--` 之后的一切）\n\
\n\
执行:\n\
      --mode <MODE>        执行模式，覆盖本次运行的默认值 [possible values: {modes}]\n\
{debug}  -v, --verbose            详细日志（等价于 `--set log=z42=info`）\n\
\n\
AOT 离线编译:\n\
      --compile-aot        将输入 `.zbin` / `.zbc` 离线编译为原生机器码产物并退出\n\
      --aot-trim           仅为入口和保留函数的包内调用闭包生成原生码\n\
      --aot-root <NAME>    额外的包内函数全名，可重复（需 --aot-trim）\n\
      --aot-consumer <FILE> 从消费包的调用推导类库原生入口，可重复（需 --aot-trim）\n\
      --aot-require-native 任一函数需回退则拒绝生成完整镜像（不可与 --aot-trim 合用）\n\
  -o, --output <PATH>      AOT 产物输出路径（默认同目录侧车或静态库）\n\
      --target <TARGET>    目标平台 RID 或 target triple（默认宿主平台）\n\
      --emit <KIND>        产物形态 [possible values: shared, staticlib, obj]\n\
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
                "--compile-aot" => cli.compile_aot = true,
                "--aot-trim" => cli.aot_trim = true,
                "--aot-require-native" => cli.aot_require_native = true,
                "--aot-root" => cli.aot_roots.push(next_value(&mut raw, "--aot-root")?),
                "--aot-consumer" => cli.aot_consumers.push(next_value(&mut raw, "--aot-consumer")?),
                "-o" | "--output" => cli.output = Some(PathBuf::from(next_value(&mut raw, &s)?)),
                "--target" => cli.target = Some(next_value(&mut raw, "--target")?),
                "--emit" => cli.emit = Some(parse_aot_emit_kind(&next_value(&mut raw, "--emit")?)?),
                "--debug" => cli.debug = true,
                "--debug-session" => cli.debug_session = true,
                "--debug-port" => cli.debug_port = Some(next_value(&mut raw, &s)?.parse()
                    .map_err(|_| ParseExit::Error("invalid --debug-port".into()))?),
                "--debug-timeout-ms" => cli.debug_timeout_ms = Some(next_value(&mut raw, &s)?.parse()
                    .map_err(|_| ParseExit::Error("invalid --debug-timeout-ms".into()))?),
                "--debug-transport" => cli.debug_transport = Some(next_value(&mut raw, &s)?),
                "--mode" => {
                    let value = next_value(&mut raw, "--mode")?;
                    cli.mode = Some(parse_cli_exec_mode(&value)?);
                }
                "--set" => {
                    let value = next_value(&mut raw, "--set")?;
                    cli.set.push(value);
                }
                other => {
                    if let Some(value) = other.strip_prefix("--mode=") {
                        cli.mode = Some(parse_cli_exec_mode(value)?);
                    } else if let Some(value) = other.strip_prefix("--compile-aot=") {
                        cli.compile_aot = true;
                        positionals.push(value.to_owned());
                    } else if let Some(value) = other.strip_prefix("--aot-consumer=") {
                        cli.aot_consumers.push(value.to_owned());
                    } else if let Some(value) = other.strip_prefix("--aot-root=") {
                        cli.aot_roots.push(value.to_owned());
                    } else if let Some(value) = other.strip_prefix("--output=") {
                        cli.output = Some(PathBuf::from(value));
                    } else if let Some(value) = other.strip_prefix("--target=") {
                        cli.target = Some(value.to_owned());
                    } else if let Some(value) = other.strip_prefix("--emit=") {
                        cli.emit = Some(parse_aot_emit_kind(value)?);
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
        if (!cli.aot_roots.is_empty() || !cli.aot_consumers.is_empty()) && !cli.aot_trim {
            return Err(ParseExit::Error("--aot-root and --aot-consumer require --aot-trim".into()));
        }
        if cli.aot_trim && cli.aot_require_native {
            return Err(ParseExit::Error("--aot-trim requires a fallback tier".into()));
        }
        if !cli.compile_aot && (cli.aot_trim || cli.aot_require_native) {
            return Err(ParseExit::Error("AOT selection requires --compile-aot".into()));
        }
        if cli.compile_aot {
            if cli.file.is_none() {
                return Err(ParseExit::Error("error: --compile-aot requires an input <FILE> (.zpkg or .zbc)".into()));
            }
            if cli.entry.is_some() || !cli.args.is_empty() {
                return Err(ParseExit::Error("error: --compile-aot does not accept [ENTRY] or program arguments".into()));
            }
            if cli.mode.is_some() || cli.debug || cli.debug_session || cli.info || cli.list_knobs || cli.show_config || cli.stats.is_some() {
                return Err(ParseExit::Error("error: --compile-aot cannot be combined with execution or introspection flags".into()));
            }
        } else if cli.output.is_some() || cli.target.is_some() || cli.emit.is_some() {
            return Err(ParseExit::Error("error: -o/--output, --target, and --emit require --compile-aot".into()));
        }
        if cli.debug && cli.debug_session {
            return Err(ParseExit::Error("--debug and --debug-session cannot be combined".into()));
        }
        if cli.debug || cli.debug_session {
            if !cfg!(feature = "debugger-hooks") {
                return Err(ParseExit::Error("this runtime has no debugger hooks".into()));
            }
            if cli.debug_session && cfg!(target_arch = "wasm32") {
                return Err(ParseExit::Error("--debug-session is not supported on wasm32".into()));
            }
            if cli.debug_transport.as_deref().unwrap_or("tcp") != "tcp"
                || cli.debug_port == Some(0)
                || !(3000..=120000).contains(&cli.debug_timeout_ms.unwrap_or(15000)) {
                return Err(ParseExit::Error("expected tcp, port 1..65535 and timeout 3000..120000 ms".into()));
            }
            if cli.mode.as_ref().is_some_and(|mode| exec_mode_name(mode) != "interp") {
                return Err(ParseExit::Error("--debug requires interpreter mode".into()));
            }
            cli.mode = Some(crate::host::ExecMode::Interp);
        } else if cli.debug_port.is_some() || cli.debug_timeout_ms.is_some() || cli.debug_transport.is_some() {
            return Err(ParseExit::Error("debug options require --debug".into()));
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

fn parse_aot_emit_kind(s: &str) -> std::result::Result<crate::host::AotEmitKind, ParseExit> {
    match s {
        "shared" => Ok(crate::host::AotEmitKind::Shared),
        "staticlib" => Ok(crate::host::AotEmitKind::StaticLib),
        "obj" => Ok(crate::host::AotEmitKind::Obj),
        other => Err(ParseExit::Error(format!(
            "error: invalid value '{other}' for '--emit <KIND>' [possible values: shared, staticlib, obj]"
        ))),
    }
}

fn parse_cli_exec_mode(s: &str) -> std::result::Result<crate::host::ExecMode, ParseExit> {
    match s {
        "interp" => Ok(crate::host::ExecMode::Interp),
        "jit" => Ok(crate::host::ExecMode::Jit),
        "aot" => Ok(crate::host::ExecMode::Aot),
        other => Err(ParseExit::Error(format!(
            "error: invalid value '{other}' for '--mode <MODE>' [possible values: interp, jit, aot]"
        ))),
    }
}

/// `--mode` value as the knob's string form — used to report a `--mode` /
/// `--set mode=` conflict in the user's own words.
fn exec_mode_name(m: &crate::host::ExecMode) -> &'static str {
    match m {
        crate::host::ExecMode::Interp => "interp",
        crate::host::ExecMode::Jit => "jit",
        crate::host::ExecMode::Aot => "aot",
    }
}

/// Resolve the config-driven default execution mode (`Z42_MODE` / `[runtime].mode`).
/// Sits below the `--mode` CLI flag and above the build default. Returns `None` to fall
/// through to the build default when unset, unrecognized, or unsupported — each non-empty
/// invalid case warns once on stderr so it isn't silent.
fn resolve_config_mode(mode: Option<&str>) -> Option<crate::host::ExecMode> {
    match mode {
        None => None,
        Some("interp") => Some(crate::host::ExecMode::Interp),
        Some("jit") => Some(crate::host::ExecMode::Jit),
        Some("aot") => Some(crate::host::ExecMode::Aot),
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

    crate::diagnostics::log_filter::init_tracing(cli.verbose, cfg.log_filter.as_deref());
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

    if cli.compile_aot {
        let opts = crate::host::AotCompileOptions {
            input: PathBuf::from(file),
            output: cli.output,
            target: cli.target,
            emit: cli.emit.unwrap_or_default(),
        };
        let out = crate::vm::aot_compile::compile_selected(
            &opts, cli.aot_trim.then_some(cli.aot_roots.as_slice()), &cli.aot_consumers, cli.aot_require_native,
        )?;
        tracing::info!("compiled AOT artifact: {}", out.display());
        return Ok(());
    }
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

    #[cfg(all(feature = "debugger-hooks", not(target_arch = "wasm32")))]
    if cli.debug_session {
        let token = getenv("Z42_DEBUG_TOKEN").ok_or_else(|| anyhow::anyhow!("missing Z42_DEBUG_TOKEN"))?;
        let options = crate::vm::program::RemoteDebug::new(
            cli.debug_port.unwrap_or(4711),
            cli.debug_timeout_ms.unwrap_or(15000),
            token,
        )?;
        return crate::host::debug_wire::run(file, cli.entry, cli.args, libs_dir, options);
    }

    // Resolve effective execution mode ONCE: explicit `--mode` wins; else
    // config-driven (`Z42_MODE` / `[runtime].mode`, unify-run-modes P2); else the
    // build default (jit if compiled in, else interp). Feature-gated arms must
    // themselves be gated (constructor absent when the feature is off).
    let effective_mode: crate::host::ExecMode = cli
        .mode
        .or_else(|| resolve_config_mode(crate::config::runtime_config().mode.as_deref()))
        .unwrap_or_else(|| {
            #[cfg(all(feature = "jit", z42_jit_supported))]
            { crate::host::ExecMode::Jit }
            #[cfg(not(all(feature = "jit", z42_jit_supported)))]
            { crate::host::ExecMode::Interp }
        });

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
        #[cfg(feature = "debugger-hooks")]
        let mut program = program;
        #[cfg(feature = "debugger-hooks")]
        let _remote = if cli.debug {
            let token = getenv("Z42_DEBUG_TOKEN").ok_or_else(|| anyhow::anyhow!("missing Z42_DEBUG_TOKEN"))?;
            let options = crate::vm::program::RemoteDebug::new(
                cli.debug_port.unwrap_or(4711), cli.debug_timeout_ms.unwrap_or(15000), token,
            )?;
            Some(program.prepare_remote_debugger(options)?)
        } else { None };
        program.set_program_args(cli.args.clone())?;
        program.configure_exit_report(cli.stats.is_some(), cli.stats == Some(StatsFormat::Json));
        let result = program.run_with_exit_report(|| program.run_entry(cli.entry.as_deref()));
        if let Some(report) = crate::exec::stack_guard::take_report(program.context()) {
            eprintln!("{report}");
            std::process::exit(crate::exec::stack_guard::EXIT_CODE);
        }
        // The process is exiting. Let the OS reclaim this VM's resources.
        std::mem::forget(program);
        result
    });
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
                    if matches!(ext, "zbin" | "zbc") {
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
                tracing::info!("  (no .zbc/.zbin files found — stdlib not yet compiled)");
            }
        }
        Err(e) => tracing::warn!("cannot read libs dir: {e}"),
    }
}

/// Compact comma-separated list of enabled build features for the verbose
/// startup banner — e.g. `"interp"`, `"interp,jit"`, `"interp,jit,native"`.
/// Mirrors the `features:` line in `--info` but in one short tag.
fn build_feature_tag() -> String {
    let mut tags: Vec<&str> = vec!["interp"];
    #[cfg(all(feature = "jit", z42_jit_supported))]            tags.push("jit");
    #[cfg(all(feature = "aot", z42_aot_supported))]            tags.push("aot");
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
    #[cfg(all(feature = "aot", z42_aot_supported))]            features.push("aot");
    #[cfg(feature = "native-interop")] features.push("native-interop");
    println!("features: {}", if features.is_empty() { "(none)".to_string() } else { features.join(", ") });

    // Exec modes actually available (function of feature flags)
    let mut modes: Vec<&str> = Vec::new();
    if crate::host::execution_available(crate::host::ExecMode::Interp) { modes.push("interp"); }
    if crate::host::execution_available(crate::host::ExecMode::Jit) { modes.push("jit"); }
    if crate::host::execution_available(crate::host::ExecMode::Aot) { modes.push("aot"); }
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
        libs_env_to_publish, resolve_config_mode, resolve_libs_dir_from,
        Cli, ParseExit, StatsFormat,
    };
    use crate::host::ExecMode;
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
    #[cfg(feature = "debugger-hooks")]
    fn debug_flags_require_explicit_opt_in_and_preserve_app_args() {
        let cli = Cli::try_parse_from(["z42vm", "app.zbin", "--debug", "--debug-port", "5012",
            "--debug-transport", "tcp", "--debug-timeout-ms", "4000", "--", "--debug"]).unwrap();
        assert_eq!(cli.debug_port, Some(5012));
        assert_eq!(cli.debug_timeout_ms, Some(4000));
        assert!(matches!(cli.mode, Some(ExecMode::Interp)));
        assert_eq!(cli.args, ["--debug"]);
        let session = Cli::try_parse_from(["z42vm", "app.zbin", "--debug-session", "--debug-port", "5013", "--", "arg1"]).unwrap();
        assert!(session.debug_session);
        assert_eq!(session.debug_port, Some(5013));
        assert!(matches!(session.mode, Some(ExecMode::Interp)));
        assert_eq!(session.args, ["arg1"]);
        for args in [
            vec!["--debug-port", "1234"], vec!["--debug", "--debug-port", "0"],
            vec!["--debug", "--debug-transport", "udp"], vec!["--debug", "--mode", "jit"],
            vec!["--debug", "--debug-timeout-ms", "1"],
            vec!["--debug-session", "--mode", "jit"],
            vec!["--debug", "--debug-session"],
        ] {
            assert!(Cli::try_parse_from(std::iter::once("z42vm").chain(args)).is_err());
        }
    }

    #[test]
    fn cli_parser_handles_flags_stats_equals_passthrough_and_errors() {
        // Bare --stats followed by positional file must keep file as positional, not stats value.
        let cli = Cli::try_parse_from(["z42vm", "--stats", "app.zbin", "Main", "--", "--flag", "x"]).unwrap();
        assert_eq!(cli.stats, Some(StatsFormat::Text));
        assert_eq!(cli.file.as_deref(), Some("app.zbin"));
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
    fn jit_and_aot_mode_requests_survive_parsing_independently_of_static_linkage() {
        let parsed = Cli::try_parse_from(["z42vm", "app.zbin", "--mode", "jit"]).unwrap();
        assert!(matches!(parsed.mode, Some(ExecMode::Jit)));
        assert_eq!(resolve_config_mode(Some("jit")), Some(z42::host::ExecMode::Jit));
        let aot = Cli::try_parse_from(["z42vm", "app.zpkg", "--mode", "aot"]).unwrap();
        assert!(matches!(aot.mode, Some(ExecMode::Aot)));
        assert_eq!(resolve_config_mode(Some("aot")), Some(z42::host::ExecMode::Aot));
    }

    #[test]
    fn compile_aot_cli_flags_and_conflicts_are_validated() {
        let c1 = Cli::try_parse_from([
            "z42vm", "--compile-aot", "app.zpkg", "-o", "out.aot.so", "--target", "linux-arm64", "--emit", "obj",
        ]).unwrap();
        assert!(c1.compile_aot);
        assert_eq!(c1.file.as_deref(), Some("app.zpkg"));
        assert_eq!(c1.output.as_deref(), Some(Path::new("out.aot.so")));
        assert_eq!(c1.target.as_deref(), Some("linux-arm64"));
        assert_eq!(c1.emit, Some(z42::host::AotEmitKind::Obj));

        let c2 = Cli::try_parse_from(["z42vm", "--compile-aot=prog.zbc", "--emit=staticlib"]).unwrap();
        assert!(c2.compile_aot);
        assert_eq!(c2.file.as_deref(), Some("prog.zbc"));
        assert_eq!(c2.emit, Some(z42::host::AotEmitKind::StaticLib));

        for bad in [
            vec!["--compile-aot"],
            vec!["--compile-aot", "app.zpkg", "Main"],
            vec!["--compile-aot", "app.zpkg", "--", "arg1"],
            vec!["--compile-aot", "app.zpkg", "--mode", "aot"],
            vec!["--compile-aot", "app.zpkg", "--emit", "wasm"],
            vec!["app.zpkg", "-o", "out.so"],
            vec!["app.zpkg", "--target", "ios-arm64"],
            vec!["app.zpkg", "--emit", "obj"],
        ] {
            assert!(matches!(Cli::try_parse_from(std::iter::once("z42vm").chain(bad)), Err(ParseExit::Error(_))));
        }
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
}
