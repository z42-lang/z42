//! `KNOWN_KNOBS` —— 每个 `Z42_*` 运行时旋钮的**唯一登记处**。
//!
//! 新增一个旋钮 = 这里加一行 + 在 `consumed_by` 处读它。CLI（`--set`）、环境变量、
//! 两个配置文件层、`--info` / `--list-knobs` / `--show-config`、以及 z42 脚本的
//! `Std.Runtime.RuntimeConfig` 全部由本表驱动，没有第二处需要改。
//!
//! **不变式**（由 `config_tests.rs` 守）：按 `name` 字母序、无重复；`requires` 里
//! 的 feature 名都在 `availability::KNOWN_FEATURES` 内；元旋钮（`toml_key` 空）的
//! `tier` 必为 `Internal` 且 `sources ⊆ {Cli, Env}`；`aliases` 全局唯一、不与任何
//! `toml_key` 冲突。
//!
//! 每条只写**偏离基线的字段**（`..PUBLIC` / `..TUNING` / `..META`），读表时一眼看到
//! 的就是"这个旋钮哪里特殊"。基线定义见 [`super::knobs`]。
//!
//! complete-runtime-settings P0：自 knobs.rs 拆出并扩为完整 schema。

use super::knobs::*;

/// `Z42_GC_MODE` 的合法取值（含 `-mark-sweep` 全称别名）。与
/// `config/parse.rs::parse_gc_mode` 的 match 臂一一对应。
const GC_MODES: &[&str] = &[
    "stw", "stw-mark-sweep",
    "generational", "generational-mark-sweep",
];

/// `Z42_MODE` 的合法取值。jit / aot 的**逐值** feature 门控由
/// `cli.rs::resolve_config_mode` 负责（interp 在任何 build 都可用），
/// 故本旋钮的 `requires` 为空——见 design.md Decision 2 的例外说明。
const EXEC_MODES: &[&str] = &["interp", "jit", "aot"];

/// 采样 profiler / native 扩展不适用的平台。wasm 无后台线程、无 dlopen。
const NOT_WASM: PlatformAvail = PlatformAvail::Except(&["wasm"]);

/// `Z42_STACKALLOC` 的可辨识取值（其余一切值 → on，见 exec/call/stack_alloc.rs）。
const STACKALLOC_MODES: &[&str] = &["on", "off", "0", "heap", "stats"];

/// `Z42_AOT_FALLBACK` 的合法取值（AOT 模式下缺失 AOT 镜像/函数的回退引擎）。
const AOT_FALLBACK_MODES: &[&str] = &["auto", "jit", "interp"];

/// `Z42_DEBUG_SYMBOLS` 的合法取值（默认 `auto`；`off` 彻底禁用 `.zsym` 侧车探测）。
const DEBUG_SYMBOLS_MODES: &[&str] = &["auto", "off"];

/// 机制内部件 / 调试开关：四层可设，但默认视图隐藏。
///
/// adopt-inline-env-knobs：这些旋钮此前是 `ENV_ONLY`——它们在各自
/// `consumed_by` 处直接 `std::env::var`，CLI 与配置文件层到不了那行代码，标成四层
/// 全收会让 `--list-knobs` 说谎。消费点改读 `runtime_config()` 后限制解除。
const DEBUG_KNOB: KnobSpec = KnobSpec { tier: Tier::Internal, ..PUBLIC };

pub(crate) const KNOWN_KNOBS: &[KnobSpec] = &[
    KnobSpec {
        name: "Z42_AOT_AR",
        toml_key: "aot-ar",
        value: ValueKind::Path,
        requires: &["aot"],
        platforms: NOT_WASM,
        description: "override static archiver executable invoked by `z42vm --compile-aot --emit staticlib` (falls back to `$AR`, then `lib.exe` / `ar`)",
        default_hint: "unset; `$AR` or host default archiver",
        consumed_by: "vm/aot_compile.rs",
        ..DEBUG_KNOB
    },
    KnobSpec {
        name: "Z42_AOT_CC",
        toml_key: "aot-cc",
        value: ValueKind::Path,
        requires: &["aot"],
        platforms: NOT_WASM,
        description: "override C compiler / linker driver invoked by `z42vm --compile-aot --emit shared` (falls back to `$CC`, then host C toolchain)",
        default_hint: "unset; `$CC` or host default C compiler",
        consumed_by: "vm/aot_compile.rs",
        ..DEBUG_KNOB
    },
    KnobSpec {
        name: "Z42_AOT_FALLBACK",
        toml_key: "aot-fallback",
        value: ValueKind::Enum(AOT_FALLBACK_MODES),
        requires: &["aot"],
        description: "fallback execution engine in `--mode aot` when a package has no AOT image or a function uses baseline-only opcodes (`auto` prefers `jit` when supported, else `interp`)",
        default_hint: "auto (jit when supported, else interp)",
        consumed_by: "components/api.rs + exec/engine/aot.rs",
        ..PUBLIC
    },
    KnobSpec {
        name: "Z42_APP_CONFIG",
        value: ValueKind::Path,
        description: "optional explicit path to an application's `<app>.runtimeconfig.toml` sidecar; its `[runtime]` table forms the lowest config layer (user `Z42_CONFIG` wins per key). Describes ONE app — do not export it globally, child processes inherit it",
        default_hint: "unset; the VM derives the sidecar from the app file itself (a dangling explicit path warns, then falls back to that)",
        consumed_by: "config/source.rs + toolchain launcher",
        ..META
    },
    KnobSpec {
        name: "Z42_ASYNC_WORKERS",
        toml_key: "async-workers",
        value: ValueKind::Int { min: 0, max: 256 },
        platforms: NOT_WASM,
        description: "target concurrency for the M:N async task work-stealing pool; 0 or 1 runs cooperatively on the caller thread with zero background worker threads",
        default_hint: "unset; available CPU cores (1 on single-core hosts)",
        consumed_by: "vm/mod.rs → tasks/task_sched/worker_pool.rs",
        ..PUBLIC
    },
    KnobSpec {
        name: "Z42_BLOCKING_MAX_THREADS",
        toml_key: "blocking-max-threads",
        value: ValueKind::Int { min: 1, max: 4096 },
        platforms: NOT_WASM,
        description: "maximum worker threads in the elastic blocking offload pool (Task.RunBlocking, file I/O, DNS, and blocking FFI)",
        default_hint: "unset; clamp(available CPU cores * 8, 64, 512)",
        consumed_by: "vm/mod.rs → tasks/task_sched/blocking_pool.rs",
        ..PUBLIC
    },
    KnobSpec {
        name: "Z42_CONFIG",
        value: ValueKind::Path,
        description: "path to a TOML file whose `[runtime]` table supplies knob values (CLI and env still win)",
        default_hint: "unset; no user config-file layer",
        consumed_by: "config/source.rs + main.rs",
        ..META
    },
    KnobSpec {
        name: "Z42_CRASH_DIR",
        toml_key: "crash-dir",
        value: ValueKind::Path,
        description: "directory for panic + signal crash report files",
        default_hint: "unset; reports go to stderr only",
        consumed_by: "diagnostics (CLI panic and fatal signal reports)",
        ..PUBLIC
    },
    KnobSpec {
        name: "Z42_DEBUG_SYMBOLS",
        toml_key: "debug-symbols",
        value: ValueKind::Enum(DEBUG_SYMBOLS_MODES),
        description: "control runtime `.zsym` sidecar symbol discovery: `auto` (lazy on demand) or `off` (disable `.zsym` lookup)",
        default_hint: "auto; `.zsym` is read lazily only when stack traces or debugger query line/local tables",
        consumed_by: "loader/package/decode.rs",
        ..PUBLIC
    },
    KnobSpec {
        name: "Z42_DEBUG_TOKEN",
        value: ValueKind::Str,
        sources: LayerMask::ENV_ONLY,
        description: "one-time remote debugger credential, redacted in configuration output",
        default_hint: "unset; required by --debug",
        consumed_by: "cli.rs",
        ..META
    },
    KnobSpec {
        name: "Z42_FUSION_DEBUG",
        toml_key: "fusion-debug",
        value: ValueKind::Bool,
        description: "dump superinstruction fusion decisions to stderr",
        default_hint: "unset; no fusion dump",
        consumed_by: "loader/package/indices.rs",
        ..DEBUG_KNOB
    },
    KnobSpec {
        name: "Z42_GC_ADAPTIVE_PROMOTION",
        toml_key: "gc-adaptive-promotion",
        value: ValueKind::Bool,
        description: "let the minor sweep lower the promotion age by one tier when that tier is measured to reclaim nothing (survival of the tier below the configured age >= 95%), and restore it when it stops being true; set 0 to pin the configured age",
        default_hint: "unset; on",
        consumed_by: "gc/heap/promotion_policy.rs, decided at each minor sweep",
        ..TUNING
    },
    KnobSpec {
        name: "Z42_GC_INCREMENTAL",
        toml_key: "gc-incremental",
        value: ValueKind::Bool,
        description: "generational only: run a major collection as bounded stop-the-world slices (budget Z42_GC_SLICE_MS) with mutators and minors running in between, so the longest pause does not grow with the heap; set 0 to run each major in one pause",
        default_hint: "unset; on",
        consumed_by: "gc/heap/incremental.rs",
        ..TUNING
    },
    KnobSpec {
        name: "Z42_GC_LOH_BYTES",
        toml_key: "gc-loh-bytes",
        // 同 Z42_GC_MAX_BYTES：接受带单位后缀的写法。
        value: ValueKind::Str,
        description: "block-footprint threshold above which a variable-length GC block gets its own exactly-sized chunk (whose memory goes straight back to the allocator when the block dies). Capped at the 64 KB bump-chunk size",
        default_hint: "unset; defaults to 64K (the bump-chunk size, which is also the ceiling)",
        consumed_by: "gc/heap/construct.rs (per-heap), gc/var_region/chunk.rs (classification)",
        ..TUNING
    },
    KnobSpec {
        name: "Z42_GC_MAX_BYTES",
        toml_key: "gc-max-bytes",
        // 不是 Int：接受 `512MB` / `2G` 这类带单位后缀的写法（parse_gc_max_bytes 解析）。
        value: ValueKind::Str,
        description: "soft heap cap: squeezes the collection allowance and adds a near-limit trip. NOT the arming switch since arm-gc-by-default — the collector's thresholds are relative and it runs without one. Accepts a byte count or a K/KB/M/MB/G/GB suffix (512MB, 2G)",
        default_hint: "unset; no cap (the collector still runs, on relative-growth thresholds)",
        consumed_by: "vm/mod.rs (set_max_heap_bytes) → gc/heap/alloc.rs",
        ..PUBLIC
    },
    KnobSpec {
        name: "Z42_GC_MINOR_THRESHOLD",
        toml_key: "gc-minor-threshold",
        value: ValueKind::Float { min: 0.0, max: 1.0 },
        description: "fraction (0.0–1.0) of young entries surviving minor GC above which the next collect escalates to major immediately",
        default_hint: "unset; defaults to 0.75 (survival ratio)",
        consumed_by: "gc/heap.rs",
        ..TUNING
    },
    KnobSpec {
        name: "Z42_GC_MODE",
        toml_key: "gc-mode",
        value: ValueKind::Enum(GC_MODES),
        description: "GC algorithm: `stw` / `generational` (with `-mark-sweep` aliases)",
        default_hint: "unset; defaults to `generational-mark-sweep`",
        consumed_by: "config/subsystem_inputs.rs → gc/heap/construct.rs",
        ..PUBLIC
    },
    KnobSpec {
        name: "Z42_GC_NEAR_LIMIT_RATIO",
        toml_key: "gc-near-limit-ratio",
        value: ValueKind::Float { min: 0.0, max: 1.0 },
        description: "heap-used fraction (0.0–1.0) of the max-bytes limit at/above which an auto-collect trips and a NearHeapLimit event fires",
        default_hint: "unset; defaults to 0.90",
        consumed_by: "gc/heap/alloc.rs",
        ..TUNING
    },
    KnobSpec {
        name: "Z42_GC_NURSERY_BYTES",
        toml_key: "gc-nursery-bytes",
        // 同 Z42_GC_MAX_BYTES：接受带单位后缀的写法。
        value: ValueKind::Str,
        description: "the unit the auto-collect policy is denominated in: bytes allocated before a MINOR trips (generational), and x4 the floor under a major's allowance (both modes). Accepts a byte count or a K/KB/M/MB/G/GB suffix",
        default_hint: "unset; defaults to 16M (Mono SGen uses 4M). Moves with Z42_GC_PROMOTION_AGE — a smaller nursery promotes more eagerly",
        consumed_by: "gc/heap/auto_collect.rs",
        ..TUNING
    },
    KnobSpec {
        name: "Z42_GC_PAUSE_TARGET_MS",
        toml_key: "gc-pause-target-ms",
        value: ValueKind::Float { min: 0.0, max: 1000.0 },
        description: "generational only: target maximum minor pause in milliseconds — the nursery is sized from the measured cost of collecting it instead of being a constant; 0 disables the adaptation, and an explicit Z42_GC_NURSERY_BYTES disables it too",
        default_hint: "unset; defaults to 10",
        consumed_by: "gc/heap/pause_budget.rs",
        ..TUNING
    },
    KnobSpec {
        name: "Z42_GC_PAUSE_WINDOW",
        toml_key: "gc-pause-window",
        value: ValueKind::Int { min: 1, max: 65536 },
        description: "capacity (entries) of the per-heap rolling GC pause-time deque, clamped to [1, 65536]",
        default_hint: "unset; defaults to 1024",
        consumed_by: "gc/types.rs",
        ..TUNING
    },
    KnobSpec {
        name: "Z42_GC_PHASES",
        toml_key: "gc-phases",
        value: ValueKind::Bool,
        description: "break each collection's pause down on stderr — one line per phase (reset marks, full mark, each half of sweep, aging) with duration and entries handled",
        default_hint: "unset; off. The timers never read the clock when off (zero cost)",
        consumed_by: "gc/phase_timer.rs, read at each phase boundary in gc/heap/",
        ..DEBUG_KNOB
    },
    KnobSpec {
        name: "Z42_GC_PRESSURE_RATIO",
        toml_key: "gc-pressure-ratio",
        value: ValueKind::Float { min: 0.0, max: 1.0 },
        description: "heap-used fraction (0.0–1.0) in [pressure, near) that fires an AllocationPressure event; stays below the near-limit ratio",
        default_hint: "unset; defaults to 0.75",
        consumed_by: "gc/heap/alloc.rs",
        ..TUNING
    },
    KnobSpec {
        name: "Z42_GC_PROMOTION_AGE",
        toml_key: "gc-promotion-age",
        value: ValueKind::Int { min: 1, max: 3 },
        description: "generational only: how many minor GCs an entry must survive before it is promoted to the old generation. Capped at 3 — the age is packed into two spare bits of the variable-length block header",
        default_hint: "unset; defaults to 3 — which is also the cap, so this knob can be lowered but not raised (retune-gc-nursery-and-promotion-age; was 2)",
        consumed_by: "gc/config.rs (GcConfig::promotion_age, read once per heap)",
        ..TUNING
    },
    KnobSpec {
        name: "Z42_GC_SLICE_MS",
        toml_key: "gc-slice-ms",
        value: ValueKind::Float { min: 0.01, max: 1000.0 },
        description: "time budget of one incremental major slice in milliseconds (Z42_GC_INCREMENTAL); tiny values like 0.05 are a stress setting that maximises how often mutators run mid-major",
        default_hint: "unset; defaults to 2",
        consumed_by: "gc/heap/incremental.rs",
        ..TUNING
    },
    KnobSpec {
        name: "Z42_GC_SOFT_THRESHOLD",
        toml_key: "gc-soft-threshold",
        value: ValueKind::Float { min: 0.0, max: 1.0 },
        description: "heap pressure ratio (0.0–1.0) above which SoftHandle refs become GC-eligible",
        default_hint: "unset; defaults to 0.80",
        consumed_by: "gc/soft_registry.rs",
        ..TUNING
    },
    KnobSpec {
        name: "Z42_GC_THROTTLE_RATIO",
        toml_key: "gc-throttle-ratio",
        value: ValueKind::Float { min: 0.0, max: 1.0 },
        description: "INERT since arm-gc-by-default (2026-09-09): the auto-collect growth gate is now a relative allowance, not a fraction of the budget. Still parsed and reported so an existing setting is not a hard error",
        default_hint: "unset; defaults to 0.10 — but nothing reads it any more",
        consumed_by: "(nothing — see description)",
        ..TUNING
    },
    KnobSpec {
        name: "Z42_GC_TRACE",
        toml_key: "gc-trace",
        value: ValueKind::Bool,
        description: "print one stderr line per collection (kind, heap used before/after, bytes reclaimed, pause ms) plus near-limit / over-budget edges",
        default_hint: "unset; off. No observer installed when off (zero cost)",
        consumed_by: "gc/trace.rs, installed by vm/mod.rs",
        ..PUBLIC
    },
    KnobSpec {
        name: "Z42_GC_VERIFY_CARDS",
        toml_key: "gc-verify-cards",
        value: ValueKind::Bool,
        description: "generational only: before every minor, check from scratch that every old object holding a young reference sits on a dirty card, and panic naming the owner if not — a missing write barrier caught at the store's first minor instead of as a later use-after-free. O(old heap) per minor",
        default_hint: "unset; off",
        consumed_by: "gc/heap/card_verify.rs, at the start of each minor",
        ..DEBUG_KNOB
    },
    KnobSpec {
        name: "Z42_HOME",
        value: ValueKind::Path,
        // SDK 安装根，由 launcher / installer 设。VM 只在一处读它：把 probing-paths 里的
        // `${Z42_HOME}` 换成本机目录（relocate-compiler-domain-libs §5.3.1）。
        //
        // 元旋钮（`..META` = CLI_ENV + Internal + 无 `toml_key`）：它说的不是「这个应用要怎么跑」
        // 而是「这台机器上 SDK 装在哪」，从配置文件里设它是自指的。读取同 `Z42_APP_CONFIG`
        // —— 消费点 inline `std::env::var`，这是元旋钮的既定形态。
        description: "SDK install root; `${Z42_HOME}` in `probing-paths` expands to it",
        default_hint: "unset; then derived from $Z42_PORTABLE_VM, else from the running z42vm's own location",
        consumed_by: "loader/locate/probing.rs (`${Z42_HOME}` expansion) + toolchain launcher/installer",
        ..META
    },
    KnobSpec {
        name: "Z42_JIT_DEBUG_PROMOTE",
        toml_key: "jit-debug-promote",
        value: ValueKind::Bool,
        requires: &["jit"],
        description: "log every interp->JIT promotion decision",
        default_hint: "unset; promotions are silent",
        consumed_by: "jit/translate/mod.rs",
        ..DEBUG_KNOB
    },
    KnobSpec {
        name: "Z42_JIT_INTERP_TIERUP",
        toml_key: "jit-interp-tierup",
        value: ValueKind::Int { min: 0, max: u32::MAX as i64 },
        requires: &["jit"],
        description: "let the interpreter's central divert tier up too: 0 = peek only (default), N = compile on the Nth interp entry",
        default_hint: "unset; 0 (off) — a workload trade, see the field doc in config.rs",
        consumed_by: "jit/engine.rs",
        ..TUNING
    },
    KnobSpec {
        name: "Z42_JIT_PROFILE",
        toml_key: "jit-profile",
        value: ValueKind::Bool,
        requires: &["jit"],
        description: "enable JIT compilation profiling (boolean: true/false, 1/0, yes/no, on/off)",
        default_hint: "unset; JIT profiling off",
        consumed_by: "jit/compile/mod.rs",
        ..PUBLIC
    },
    KnobSpec {
        name: "Z42_JIT_THRESHOLD",
        toml_key: "jit-threshold",
        value: ValueKind::Int { min: 1, max: u32::MAX as i64 },
        requires: &["jit"],
        description: "call count at which a function is queued for JIT compilation",
        default_hint: "unset; defaults to 2 (lower-jit-threshold-default)",
        consumed_by: "jit/mod.rs",
        ..TUNING
    },
    KnobSpec {
        name: "Z42_LIBS",
        toml_key: "libs",
        value: ValueKind::Path,
        description: "stdlib zpkg search directory",
        default_hint: "unset; falls back to <z42vm dir>/../libs, then ./artifacts/intermediate/libraries/flat/{release,debug}",
        consumed_by: "main.rs",
        ..PUBLIC
    },
    KnobSpec {
        name: "Z42_LOG",
        toml_key: "log",
        value: ValueKind::Str,
        description: "log directives `target=level`, comma-separated (e.g. z42::jit=debug,z42=warn)",
        default_hint: "unset; defaults to z42=warn (or z42=info under --verbose)",
        consumed_by: "main.rs (init_tracing)",
        ..PUBLIC
    },
    KnobSpec {
        name: "Z42_MODE",
        toml_key: "mode",
        value: ValueKind::Enum(EXEC_MODES),
        description: "default execution mode: `interp` / `jit` / `aot` (below `--mode` CLI, above the build default)",
        default_hint: "unset; build default (jit if compiled in, else interp)",
        consumed_by: "main.rs (effective_mode)",
        ..PUBLIC
    },
    KnobSpec {
        name: "Z42_NATIVE_PATH",
        toml_key: "native-path",
        value: ValueKind::PathList,
        requires: &["native-interop"],
        platforms: NOT_WASM,
        description: "search path for native .dylib/.so/.dll modules (platform-separated)",
        default_hint: "unset; falls back to package-relative search",
        consumed_by: "loader/native_library.rs",
        ..PUBLIC
    },
    KnobSpec {
        name: "Z42_NO_FUSION",
        toml_key: "no-fusion",
        value: ValueKind::Bool,
        description: "disable interpreter superinstruction fusion (kill-switch / A-B knob)",
        default_hint: "unset; fusion enabled",
        consumed_by: "loader/package/indices.rs",
        ..DEBUG_KNOB
    },
    KnobSpec {
        name: "Z42_NO_NATIVE_LOAD",
        toml_key: "no-native-load",
        value: ValueKind::Bool,
        description: "disable VM runtime loading of native libraries",
        default_hint: "false; source allowed",
        consumed_by: "loader/native_policy.rs",
        ..PUBLIC
    },
    KnobSpec {
        name: "Z42_NO_NATIVE_SHARED",
        toml_key: "no-native-shared",
        value: ValueKind::Bool,
        description: "disable activation of shared-link native providers",
        default_hint: "false; source allowed",
        consumed_by: "loader/native_policy.rs",
        ..PUBLIC
    },
    KnobSpec {
        name: "Z42_NO_NATIVE_STATIC",
        toml_key: "no-native-static",
        value: ValueKind::Bool,
        description: "disable activation of statically linked native providers",
        default_hint: "false; source allowed",
        consumed_by: "loader/native_policy.rs",
        ..PUBLIC
    },
    KnobSpec {
        name: "Z42_NO_TYPED_FUSION",
        toml_key: "no-typed-fusion",
        value: ValueKind::Bool,
        description: "disable the type-specialised half of superinstruction fusion",
        default_hint: "unset; typed fusion enabled",
        consumed_by: "loader/package/indices.rs",
        ..DEBUG_KNOB
    },
    KnobSpec {
        name: "Z42_OSR_THRESHOLD",
        toml_key: "osr-threshold",
        value: ValueKind::Int { min: 1, max: u32::MAX as i64 },
        requires: &["jit"],
        description: "back-edge count that triggers on-stack replacement of a running interp activation",
        default_hint: "unset; defaults to 10000",
        consumed_by: "jit/mod.rs",
        ..TUNING
    },
    // add-deployment-model 批 3：zpkg **依赖**的额外搜索目录。
    //
    // 📌 本旋钮曾刻意不叫 `path`：那个名字当时被 `Z42_PATH`（`.zbc` **模块**搜索路径）占着，
    // 而那条旋钮解析出来只进日志、五个调用方全传空 —— retire-z42-path 已把它
    // 连同整条死路径一并退役。`path` 现在是空着的名字；要不要改名是**用户可见的决定**，
    // 留给需要它的时候再说，别顺手做。
    KnobSpec {
        name: "Z42_PORTABLE_VM",
        value: ValueKind::Path,
        // 指向一个 z42vm（`<sdk-root>/bin/z42vm`）。launcher 与 apphost 用它选 VM；
        // VM 自己只把它当作**反推 SDK 根**的第二档（上两级），给 `${Z42_HOME}` 用。
        // 同上一条：元旋钮，不是应用设置。
        description: "path to the z42vm to run (`<sdk-root>/bin/z42vm`); the VM itself only uses it to derive the SDK root for `${Z42_HOME}`",
        default_hint: "unset; the launcher/apphost sets it when it picks a VM",
        consumed_by: "loader/locate/probing.rs (SDK-root derivation) + toolchain launcher/apphost",
        ..META
    },
    KnobSpec {
        name: "Z42_PROBING_PATHS",
        toml_key: "probing-paths",
        value: ValueKind::PathList,
        description: "extra zpkg dependency search dirs (platform-separated; relative to the entry zpkg's dir; `*` / `**` allowed)",
        default_hint: "unset; search order is [entry-zpkg dir, libs]",
        consumed_by: "app.rs",
        ..PUBLIC
    },
    KnobSpec {
        name: "Z42_RUNTIME_LIBRARY",
        value: ValueKind::Path,
        sources: LayerMask::ENV_ONLY,
        description: "explicit Core image loaded by the process entry before runtime configuration; missing or incompatible images fail without fallback",
        default_hint: "unset; executable-relative native/ or colocated Core",
        consumed_by: "main.rs (before Core is loaded)",
        ..META
    },
    KnobSpec {
        name: "Z42_SAFEPOINT_THROTTLE",
        toml_key: "safepoint-throttle",
        value: ValueKind::Int { min: 1, max: u32::MAX as i64 },
        description: "per-thread safepoint check throttle (skip N safepoints between heap polls)",
        default_hint: "unset; defaults to 1024",
        consumed_by: "gc/safepoint.rs",
        ..TUNING
    },
    KnobSpec {
        name: "Z42_SAMPLE_HZ",
        toml_key: "sample-hz",
        value: ValueKind::Int { min: 1, max: u32::MAX as i64 },
        platforms: NOT_WASM,
        description: "safepoint sampling-profiler frequency (Hz); any value ≥1 turns z42-level CPU sampling on",
        default_hint: "unset; sampling off (zero-cost — no background thread, hot path unchanged)",
        consumed_by: "profiler/cpu.rs (via vm/mod.rs)",
        ..PUBLIC
    },
    KnobSpec {
        name: "Z42_SAMPLE_OUT",
        toml_key: "sample-out",
        value: ValueKind::Path,
        platforms: NOT_WASM,
        description: "folded-stacks output path for the sampling flamegraph (inferno format)",
        default_hint: "unset; defaults to z42-samples.folded (only written when Z42_SAMPLE_HZ set)",
        consumed_by: "app.rs (flush) + profiler/cpu.rs",
        ..PUBLIC
    },
    KnobSpec {
        name: "Z42_SPAWN_ENV_DELAY_MS",
        toml_key: "spawn-env-delay-ms",
        value: ValueKind::Int { min: 0, max: i64::MAX },
        // 故障注入：把 `Thread.Start` 的「捕获环境已交给 worker、worker 还没把它装进帧」
        // 那一段人为拉长，好让 fix-spawn-env-gc-root 的回归测试稳定判红。
        // 测试脚手架，所以同 `Z42_STRESS_ITERS`：不进 CLI 表面（那等于暗示它是个正经旋钮）。
        //
        // ⚠️ 这一条**故意不走 `runtime_config()`**（inline `std::env::var`，每次 spawn 读一次）：
        // 消费它的测试用 `Environment.SetEnvironmentVariable` 在**进程跑起来之后**才打开它，
        // 而 `runtime_config()` 是启动时定死的 `OnceLock`，看不见这次改动。
        sources: LayerMask::ENV_ONLY,
        tier: Tier::Internal,
        description: "milliseconds a freshly spawned thread sleeps before installing its captured environment — fault injection for the spawn-window GC-root regression test",
        default_hint: "unset; no delay",
        consumed_by: "corelib/core/threading.rs (env-only scaffolding, read per spawn)",
        ..PUBLIC
    },
    KnobSpec {
        name: "Z42_STACKALLOC",
        toml_key: "stackalloc",
        value: ValueKind::Enum(STACKALLOC_MODES),
        description: "escape-analysis stack allocation: `off`/`0`/`heap` disables, `stats` prints per-run counts, anything else enables",
        default_hint: "unset; stack allocation on",
        consumed_by: "exec/call/stack_alloc.rs",
        ..TUNING
    },
    KnobSpec {
        name: "Z42_STRESS_ITERS",
        toml_key: "stress-iters",
        value: ValueKind::Int { min: 1, max: i64::MAX },
        // 测试脚手架：不进 CLI 表面（那等于暗示它是个正经旋钮），也不随产物分发。
        sources: LayerMask::ENV_ONLY,
        build: BuildAvail::DebugOnly,
        tier: Tier::Internal,
        description: "iteration count for GC stress tests (test code only)",
        default_hint: "unset; defaults to 100",
        consumed_by: "gc/heap_tests/stress.rs",
        ..PUBLIC
    },
    KnobSpec {
        name: "Z42_STRICT_CONFIG",
        value: ValueKind::Bool,
        description: "escalate config warnings (unknown / unavailable / invalid knob values from env or config files) to fatal errors — CI drift gate",
        default_hint: "unset; non-CLI config problems warn and fall back to the default",
        consumed_by: "config/resolve.rs (diagnostic severity)",
        ..META
    },
    KnobSpec {
        name: "Z42_TARGET",
        toml_key: "target",
        value: ValueKind::Str,
        tier: Tier::Internal,
        description: "reserved: cross-compilation / execution target selector (not yet implemented)",
        default_hint: "unset; reserved",
        consumed_by: "reserved (not yet implemented)",
        ..PUBLIC
    },
    KnobSpec {
        name: "Z42_TASK_DUMP",
        toml_key: "task-dump",
        value: ValueKind::Bool,
        description: "dump live async task scheduler counts and counters to stderr on exit",
        default_hint: "unset; no task dump",
        consumed_by: "diagnostics/exit_report.rs",
        ..DEBUG_KNOB
    },
    KnobSpec {
        name: "Z42_THREAD_STACK_BYTES",
        toml_key: "thread-stack-bytes",
        // 同 Z42_GC_MAX_BYTES：接受带单位后缀的写法。
        value: ValueKind::Str,
        platforms: NOT_WASM,
        description: "native stack size of every thread the VM creates (Std.Threading.Thread, the embedded app-run thread). z42 calls recurse on the native stack and running out is a fatal error, so this bounds how deep a program may recurse. Accepts a byte count or a K/KB/M/MB/G/GB suffix (64M)",
        default_hint: "unset; 16M",
        consumed_by: "corelib/core/threading.rs + host/mod.rs (z42_host_run_app)",
        ..PUBLIC
    },
    KnobSpec {
        name: "Z42_TRACE_OUT",
        toml_key: "trace-out",
        value: ValueKind::Path,
        platforms: NOT_WASM,
        description: "chrome/perfetto sample-trace JSON output path; set → also record a per-sample timeline",
        default_hint: "unset; no trace written (folded flamegraph still produced)",
        consumed_by: "app.rs (flush) + profiler/cpu.rs",
        ..PUBLIC
    },
];

/// 按完整 key 或显式 alias 查旋钮（`--set` 与 `[runtime]` 表用）。
/// **不**接受 `Z42_*` env 名形式——那是 env 层的写法。
pub(crate) fn knob_by_key(key: &str) -> Option<&'static KnobSpec> {
    KNOWN_KNOBS.iter().find(|k| k.matches_key(key))
}

/// 按环境变量名查旋钮。
pub(crate) fn knob_by_env_name(name: &str) -> Option<&'static KnobSpec> {
    KNOWN_KNOBS.iter().find(|k| k.name == name)
}
