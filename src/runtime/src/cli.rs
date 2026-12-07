//! Process entry for the z42vm command-line host.

use anyhow::Result;
use clap::{Parser, ValueEnum};
use std::path::{Path, PathBuf};
use tracing::{level_filters::LevelFilter, Metadata};
use crate::config::KNOWN_KNOBS;

/// Reads the original OS argument vector and returns the process exit code.
/// No Rust values or allocations cross the launcher boundary.
#[unsafe(no_mangle)]
extern "C" fn z42_main_v1() -> i32 {
    match std::panic::catch_unwind(|| run_from(std::env::args_os())) {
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

#[derive(Parser)]
#[command(name = "z42vm", about = "z42 Virtual Machine", version)]
struct Cli {
    /// 要执行的字节码：`.zbc`（单文件）或 `.zpkg`（工程包）。
    /// 自省命令（`--info` / `--list-knobs` / `--show-config`）下可省。
    file: Option<String>,

    /// 入口函数名，覆盖 zpkg 里烤好的 `Entry`。
    ///
    /// 平时不用给——`z42c build` 会把 `Main()` 烤进 zpkg。裸 `.zbc`（无 zpkg 元数据）
    /// 必须给。主要消费方是测试运行器：每个 `[Test]` fork 一次 `z42vm <file> <test>`。
    entry: Option<String>,

    // ── 执行 ────────────────────────────────────────────────────────────
    /// 执行模式，覆盖本次运行的默认值。
    #[arg(long, value_enum, help_heading = "执行")]
    mode: Option<ExecMode>,

    /// 详细日志（等价于 `--set log=z42=info`）。
    #[arg(short, long, help_heading = "执行")]
    verbose: bool,

    // ── 运行时配置 ──────────────────────────────────────────────────────
    /// 为本次运行设置一个运行时旋钮，可重复：`--set gc-mode=stw`。
    ///
    /// 优先级最高（压过 `Z42_*` 环境变量与配置文件）。旋钮名见 `--list-knobs`。
    #[arg(long = "set", value_name = "KEY=VALUE", help_heading = "运行时配置")]
    set: Vec<String>,

    /// 把来自环境变量 / 配置文件的配置问题从警告升级为致命错误。
    ///
    /// 命令行（`--set`）的问题一律致命，不受此开关影响。CI 用它把配置漂移变成硬失败。
    // 等价 `Z42_STRICT_CONFIG=1`。引入：complete-runtime-settings P1。
    #[arg(long, help_heading = "运行时配置")]
    strict_config: bool,

    // ── 自省 ────────────────────────────────────────────────────────────
    /// 构建信息 + 完整旋钮快照，然后退出。**提 bug 时贴这个。**
    // 引入：docs/review.md Part 4 D5。
    #[arg(long, help_heading = "自省")]
    info: bool,

    /// **有哪些旋钮**：类型 / 可设置层 / 本 build 的可用性 / 默认值，然后退出。
    #[arg(long, help_heading = "自省")]
    list_knobs: bool,

    /// **旋钮当前是什么值**、来自哪一层，以及某一层的值为什么没生效，然后退出。
    #[arg(long, help_heading = "自省")]
    show_config: bool,

    /// 让上面两个命令连不推荐 / 内部旋钮一起列出。
    #[arg(long, help_heading = "自省")]
    all: bool,

    /// 让上面两个命令输出 JSON 而非文本。
    #[arg(long, help_heading = "自省")]
    json: bool,

    // ── 诊断 ────────────────────────────────────────────────────────────
    /// 程序正常退出后，把运行时计数器打到 stderr。
    ///
    /// `--stats` = 人读的文本块；`--stats=json` = 单行 JSON（供工具抓取）。
    // 引入：docs/review.md Part 4 D6；JSON 形态来自 script-profiling P0。
    //
    // `require_equals`：可选值必须写成 `--stats=json`。不加的话 clap 会把紧跟其后的
    // 位置参数当成它的值——`z42vm --stats app.zpkg` 会报「invalid value 'app.zpkg'
    // for '--stats'」。这是带可选值的 flag 的通病，`--color=always` 同款解法。
    #[arg(long, value_name = "FORMAT", num_args = 0..=1, require_equals = true,
          default_missing_value = "text", help_heading = "诊断")]
    stats: Option<StatsFormat>,

    /// 传给被运行程序的参数（`--` 之后的一切）。z42vm 自己不解析它们，
    /// z42 代码经 `Std.IO.Environment.GetCommandLineArgs()` 读到。
    #[arg(last = true)]
    args: Vec<String>,
}

// retire-z-codes: `--explain` / `--list-errors` were removed
// alongside the Rust-side `diagnostics` catalog. Use `z42c explain E####`
// for compile-time codes; runtime errors are typed z42 exceptions now.

// Mode requests are parsed independently of linkage. The host reports missing
// or unsupported backends after selecting the runtime component sources.
/// `--stats-format` selector (script-profiling P0). `Text` is the historical
/// human block; `Json` is a single-line object for tooling.
#[derive(Clone, PartialEq, Eq, ValueEnum)]
enum StatsFormat {
    Text,
    Json,
}

#[derive(Clone, ValueEnum)]
enum ExecMode {
    Interp,
    Jit,
    #[cfg(feature = "aot")]
    Aot,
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

/// Resolve the config-driven default execution mode (`Z42_MODE` / `[runtime].mode`,
/// unify-run-modes P2). Sits below the `--mode` CLI flag and above the build
/// default. Returns `None` to fall through to the build default when: unset, an
/// unrecognized value, or AOT not compiled into this build — each non-empty invalid case warns once on stderr so it isn't silent.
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
    // Heap profiling (script-profiling P0, `xtask profile --heap`): the dhat
    // profiler must outlive the whole run — held here so it flushes `dhat-heap.json`
    // (in cwd) when it drops at main() exit. Only present in the `dhat-heap` build.
    #[cfg(feature = "dhat-heap")]
    let _dhat_profiler = dhat::Profiler::new_heap();

    let cli = Cli::parse_from(args);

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

    // `file` is required when not in --info mode. clap can't express "required
    // unless --info" cleanly, so enforce it here.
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
fn init_tracing(verbose: bool, cfg: &crate::config::RuntimeConfig) {
    use tracing_subscriber::{layer::SubscriberExt, util::SubscriberInitExt};

    let (filter, rejected) = log_filter_for(verbose, cfg.log_filter.as_deref());
    let max_level = filter.max_level();
    let _ = tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .finish()
        .with(tracing_subscriber::filter::filter_fn(move |metadata| filter.allows(metadata))
            .with_max_level_hint(max_level))
        .try_init();
    if let Some(s) = rejected {
        tracing::warn!("Z42_LOG `{s}` is not a `target=level` list; using {} instead", default_filter(verbose));
    }
}

/// The filter to install, and the `Z42_LOG` it replaces when that string cannot be read.
fn log_filter_for(verbose: bool, log_filter: Option<&str>) -> (LogFilter, Option<&str>) {
    let fallback = || LogFilter::parse(default_filter(verbose)).expect("the default filter is a valid directive list");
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
/// reads them. Span and field filters are what `EnvFilter` needs a regex for; they are rejected
/// here so the library ships without that parser.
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
        // Span and field filters are what `EnvFilter` needs a regex for.
        if directive.contains('[') {
            return Err("span and field filters are not supported");
        }
        let mut parts = directive.split('=');
        let head = parts.next().unwrap_or("");
        match (parts.next(), parts.next()) {
            (Some(level), None) if !head.is_empty() => {
                let level = if level.is_empty() { Ok(LevelFilter::TRACE) } else { level.parse() };
                Ok((Some(head.to_owned()), level.map_err(|_| "unknown level")?))
            }
            (None, None) => Ok(match head.parse() {
                Ok(level) => (None, level),
                // A bare word that is not a level is a target opened to `trace`.
                Err(_) => (Some(head.to_owned()), LevelFilter::TRACE),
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

    fn allows(&self, metadata: &Metadata<'_>) -> bool {
        self.limit(metadata.target()).is_some_and(|level| *metadata.level() <= level)
    }

    fn max_level(&self) -> LevelFilter {
        self.directives.iter().map(|(_, level)| *level).max().unwrap_or(LevelFilter::OFF)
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
    use super::{libs_env_to_publish, log_filter_for, resolve_config_mode, resolve_libs_dir_from, Cli, ExecMode, LogFilter};
    use clap::Parser;
    use std::path::Path;
    use tracing::Level;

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

    // VM resolved a dir and Z42_LIBS is unset → publish the resolved dir so the
    // in-process z42c sees the same libs dir (SDK layout works with no env set).
    #[test]
    fn unset_env_publishes_resolved_dir() {
        let got = libs_env_to_publish(None, Some(Path::new("/sdk/libs")));
        assert_eq!(got.as_deref(), Some("/sdk/libs"));
    }

    // Empty string counts as unset (mirrors RuntimeConfig env handling).
    #[test]
    fn empty_env_is_treated_as_unset() {
        let got = libs_env_to_publish(Some("  "), Some(Path::new("/sdk/libs")));
        assert_eq!(got.as_deref(), Some("/sdk/libs"));
    }

    // Explicit Z42_LIBS is the caller's deliberate choice → never overridden.
    #[test]
    fn explicit_env_is_left_untouched() {
        assert_eq!(libs_env_to_publish(Some("/my/libs"), Some(Path::new("/sdk/libs"))), None);
    }

    // Nothing resolved anywhere → nothing to publish (z42c keeps its no-deps
    // degraded path, unchanged from before).
    #[test]
    fn no_resolution_publishes_nothing() {
        assert_eq!(libs_env_to_publish(None, None), None);
    }

    // ── tidy-z42vm-cli: 帮助文本是用户文档 ──────────────────────────────────────

    /// `--help` 里不该出现内部溯源信息。曾经的样子：
    ///   `--info    ... Useful for bug reports and CI preflight. docs/review.md Part 4 D5 `
    ///   `--strict-config  ... complete-runtime-settings P1  — the CI config-drift gate`
    /// 那是给维护者的，对着 `--help` 的人不需要，还挤掉了真正该说的内容。溯源移进了
    /// 紧邻的 `//` 注释（信息一条不丢，只是换了读者）——这条门守住不再漂回去。
    #[test]
    fn help_text_carries_no_internal_provenance() {
        use clap::CommandFactory;
        let mut cmd = Cli::command();
        let help = cmd.render_long_help().to_string();

        for needle in ["docs/review.md", "docs/spec", "complete-runtime-settings",
                       "script-profiling", "add-z42-launcher", "retire-z-codes",
                       "2026-05-", "2026-06-", "2026-09-"] {
            assert!(!help.contains(needle),
                "`--help` 泄漏了内部溯源信息 {needle:?} —— 它属于代码注释，不属于用户帮助");
        }
    }

    #[test]
    fn help_text_groups_options_by_responsibility() {
        use clap::CommandFactory;
        let mut cmd = Cli::command();
        let help = cmd.render_long_help().to_string();
        for heading in ["执行:", "运行时配置:", "自省:", "诊断:"] {
            assert!(help.contains(heading), "`--help` 缺少分组 {heading:?}");
        }
    }

    #[test]
    fn the_three_introspection_commands_are_distinguishable() {
        // 从前三条帮助都以 "Print ..." 开头，看不出区别。
        use clap::CommandFactory;
        let mut cmd = Cli::command();
        let help = cmd.render_long_help().to_string();
        assert!(help.contains("提 bug 时贴这个"), "--info 该说清它的用途");
        assert!(help.contains("有哪些旋钮"), "--list-knobs 该说清它列的是 schema");
        assert!(help.contains("当前是什么值"), "--show-config 该说清它列的是生效值");
    }

    #[test]
    fn explicit_mode_is_resolved_above_environment_and_sidecar() {
        use clap::Parser;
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
        use clap::Parser;
        let cli = Cli::try_parse_from(["z42vm", "--set", "mode=interp"]).unwrap();
        assert_eq!(super::cli_knob_inputs(&cli).unwrap().get("Z42_MODE").map(String::as_str), Some("interp"));
        for mode in ["interp", "jit"] {
            let cli = Cli::try_parse_from(["z42vm", "--mode", mode, "--set", "mode=interp"]).unwrap();
            assert!(super::cli_knob_inputs(&cli).unwrap_err().contains("same precedence layer"));
        }
    }

    #[test]
    fn absent_mode_keeps_lower_priority_configuration() {
        use clap::Parser;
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
        use tracing::level_filters::LevelFilter as L;
        let filter = LogFilter::parse("z42=info,z42::jit=debug,z42=debug,warn").unwrap();
        assert_eq!(filter.directives, [
            (Some("z42::jit".to_owned()), L::DEBUG),
            (Some("z42".to_owned()), L::DEBUG),
            (None, L::WARN),
        ]);
        assert_eq!(filter.limit("z42::jit::compile"), Some(L::DEBUG));
        assert_eq!(filter.limit("z42::gc"), Some(L::DEBUG));
        assert_eq!(filter.limit("other"), Some(L::WARN));
        assert_eq!(filter.max_level(), L::DEBUG);
        // A bare word that is not a level is a target opened to `trace`.
        assert_eq!(LogFilter::parse("warn,z42::gc").unwrap().directives, [
            (Some("z42::gc".to_owned()), L::TRACE),
            (None, L::WARN),
        ]);
        // An empty string silences everything, as `EnvFilter::try_new("")` does.
        let empty = LogFilter::parse("").unwrap();
        assert_eq!(empty.limit("z42"), None);
        assert_eq!(empty.max_level(), L::OFF);
    }

    #[test]
    fn log_filter_rejects_what_it_cannot_read() {
        use tracing::level_filters::LevelFilter as L;
        for directives in ["z42[mark]=debug", "[{field=value}]=debug", "=warn", "z42=a=b", "z42=nope", "=debug"] {
            assert!(!LogFilter::parse(directives).unwrap_err().is_empty(), "{directives}");
        }
        // A level left empty is `trace`, and whitespace is part of the target, as in `EnvFilter`.
        assert_eq!(LogFilter::parse("z42=").unwrap().limit("z42::gc"), Some(L::TRACE));
        assert_eq!(LogFilter::parse("z42 =debug").unwrap().limit("z42"), None);
        assert_eq!(LogFilter::parse("z42=OFF,z42::gc=2").unwrap().limit("z42::gc"), Some(L::WARN));
    }

    #[test]
    fn unreadable_log_filter_falls_back_to_the_default() {
        use tracing::level_filters::LevelFilter as L;
        let (filter, rejected) = log_filter_for(true, Some("z42[mark]=debug"));
        assert_eq!(rejected, Some("z42[mark]=debug"));
        assert_eq!(filter.directives, [(Some("z42".to_owned()), L::INFO)]);
        let (filter, rejected) = log_filter_for(false, Some("z42::gc"));
        assert_eq!(rejected, None);
        assert_eq!(filter.directives, [(Some("z42::gc".to_owned()), L::TRACE)]);
        let (filter, rejected) = log_filter_for(false, None);
        assert_eq!(rejected, None);
        assert_eq!(filter.directives, [(Some("z42".to_owned()), L::WARN)]);
    }

    /// Captures what one subscriber writes, so a probe event can be observed.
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

    /// Emits one probe under a scoped default dispatcher and reports whether the sink got it.
    macro_rules! lets_through {
        ($subscriber:expr, $target:literal, $level:ident, $sink:expr) => {{
            $sink.0.lock().unwrap().clear();
            tracing::subscriber::with_default($subscriber.clone(), || {
                tracing::event!(target: $target, Level::$level, "probe")
            });
            !$sink.0.lock().unwrap().is_empty()
        }};
    }

    /// Compares the two subscribers on one level at every target.
    macro_rules! compare_target {
        ($directives:literal, $level:ident, $reference:expr, $installed:expr, $theirs:expr, $mine:expr,
         $compared:expr, $passed:expr; [$($target:literal),*]) => {{
            $(
                {
                    let expected = lets_through!($reference, $target, $level, $theirs);
                    let actual = lets_through!($installed, $target, $level, $mine);
                    assert_eq!(actual, expected, "{} @ {} {}", $directives, $target, stringify!($level));
                    $compared += 1;
                    $passed += expected as usize;
                }
            )*
        }};
    }

    /// Compares the two subscribers on every target and level. A call site caches the interest
    /// the first dispatcher shows in it, so each set of directives gets its own expansion.
    macro_rules! compare_on {
        ($directives:literal, $reference:expr, $installed:expr, $theirs:expr, $mine:expr,
         $compared:expr, $passed:expr; $targets:tt, [$($level:ident),*]) => {
            $(compare_target!($directives, $level, $reference, $installed, $theirs, $mine,
                             $compared, $passed; $targets);)*
        };
    }

    /// `Z42_LOG` used to be handed to `EnvFilter` verbatim. For the `target=level` part of its
    /// syntax the installed filter must keep making the same decisions.
    #[test]
    fn log_filter_agrees_with_env_filter() {
        use tracing_subscriber::{filter::filter_fn, layer::SubscriberExt};
        type Shared = std::sync::Arc<dyn tracing::Subscriber + Send + Sync>;
        let (mut compared, mut passed) = (0, 0);
        macro_rules! agree {
            ($directives:literal) => {{
                let ours = LogFilter::parse($directives).unwrap();
                let max_level = ours.max_level();
                let (theirs, mine) = (Sink::default(), Sink::default());
                let reference: Shared = std::sync::Arc::new(
                    tracing_subscriber::fmt().with_writer(theirs.clone()).finish()
                        .with(tracing_subscriber::EnvFilter::try_new($directives).unwrap()));
                let installed: Shared = std::sync::Arc::new(
                    tracing_subscriber::fmt().with_writer(mine.clone()).finish()
                        .with(filter_fn(move |metadata| ours.allows(metadata)).with_max_level_hint(max_level)));
                compare_on!($directives, reference, installed, theirs, mine, compared, passed;
                    ["z42", "z42::jit", "z42::jit::compile", "z42::jitty", "z42::gc", "z42::gc::mark", "z42_zpkg",
                     "z42_zpkg::index", "other", "a"],
                    [TRACE, DEBUG, INFO, WARN, ERROR]);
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
        assert!(passed > 100, "the probes must reach both subscribers: {passed}");
    }
}
