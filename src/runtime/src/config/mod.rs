//! Runtime settings, layered resolution and process configuration publication.
//!
//! Hosts install resolved settings before constructing VM services. The installed
//! value is immutable; ordinary consumers retain lazy initialization as a fallback.
//! Capability queries use temporary snapshots until the host publishes its value.
//! Knob metadata provides discovery, validation and configuration diagnostics.

//! External consumers use `RuntimeConfig`, `VmConfig`, `runtime_config`, and `init_runtime_config`;
//! knob tables, parsers, and layered resolution internals stay crate-private:
//! ```
//! use z42::config::{init_runtime_config, runtime_config, RuntimeConfig, VmConfig};
//! let cfg = RuntimeConfig::from_getter(|_| None);
//! let _ = (cfg, runtime_config, init_runtime_config, std::any::type_name::<VmConfig>());
//! ```
//! ```compile_fail
//! use z42::config::KnobSpec;
//! ```
//! ```compile_fail
//! use z42::config::resolve_knobs;
//! ```
//! ```compile_fail
//! use z42::config::load_config_file;
//! ```

use crate::gc::GcMode;
use std::path::PathBuf;
use std::sync::OnceLock;

mod availability;
/// The launcher's command-line parsing and rendering: only a build with the launcher has them.
#[cfg(feature = "cli")]
mod cli;
mod knob_table;
mod knobs;
mod parse;
#[cfg(feature = "cli")]
mod render;
mod source;
mod resolve;
mod subsystem_inputs;
mod vm_config {
    //! Resolved construction inputs; parsing and default selection belong to the facade.

    use crate::gc::GcConfig;

    #[derive(Debug, Clone, Copy, PartialEq)]
    pub struct VmConfig {
        pub safepoint_throttle: u32,
        pub stack_alloc: crate::exec::stack_alloc::StackAllocPolicy,
        pub gc: GcConfig,
        pub gc_max_bytes: Option<u64>,
        pub gc_trace: bool,
        pub sample_hz: Option<u32>,
        pub trace_timeline: bool,
        /// Worker-thread stack size, captured at construction (runtime-audit P0-4:
        /// z42 recursion on the native stack is fatal, so spawned workers take this
        /// instead of std's 2 MiB default).
        pub vm_thread_stack_size: usize,
        /// Target concurrency for the M:N async work-stealing pool (`0`/`1` = single-threaded).
        pub async_workers: usize,
        /// Maximum worker threads in the elastic blocking offload pool.
        pub blocking_max_threads: usize,
    }
}

pub(crate) use availability::{evaluate, is_available, BuildCtx, Rejection};
#[cfg(test)]
pub(crate) use availability::{feature_enabled, KNOWN_FEATURES};
#[cfg(feature = "cli")]
pub(crate) use cli::{parse_set_args, reject_flag_conflict};
pub(crate) use knob_table::{knob_by_env_name, knob_by_key, KNOWN_KNOBS};
pub(crate) use knobs::{KnobSpec, Layer, ValueKind};
#[cfg(test)]
pub(crate) use knobs::{LayerMask, PlatformAvail, Tier};
#[cfg(feature = "cli")]
pub(crate) use render::{list_knobs_json, list_knobs_text, show_config_json, show_config_text};
pub(crate) use resolve::{
    parse_bool, resolve_knobs, unknown_key_diagnostic, unknown_table_keys,
    IgnoreReason, Inputs, Resolution, ResolvedKnob,
};
#[cfg(test)]
pub(crate) use resolve::{validate, IgnoredValue};
pub(crate) use source::{
    load_app_config_tables, load_config_tables, load_layer_lenient, load_runtime_toml,
};
#[cfg(test)]
pub(crate) use source::{load_app_config, load_config_file, sidecar_for};
pub(crate) use source::parse_config_tables;
pub use vm_config::VmConfig;
use parse::*;

/// Resolved values of **every `Z42_*` runtime knob the runtime consumes**.
///
/// Phase 1 (refactor-runtime-config) introduced the 4 startup
/// knobs (`Z42_LIBS` / `Z42_LOG` / `Z42_CRASH_DIR`) — read
/// once at `main()` and threaded through setup.
///
/// Phase 2 (runtime-config-phase2) folded in the 6 subsystem-
/// local knobs (`Z42_GC_MODE` / `Z42_GC_MINOR_THRESHOLD` /
/// `Z42_GC_PAUSE_WINDOW` / `Z42_GC_SOFT_THRESHOLD` / `Z42_SAFEPOINT_THROTTLE` /
/// `Z42_NATIVE_PATH`) that previously each kept their own
/// `OnceLock` cache + `eprintln` warning. They now share this struct +
/// the single global [`runtime_config()`] accessor; warnings collapse
/// into one place.
///
/// Test-only knobs (`Z42_STRESS_ITERS` / `Z42_STRESS_SEED`) intentionally
/// stay inline in their test files — they don't deserve a slot in the
/// production config.
#[derive(Debug, Clone)]
pub struct RuntimeConfig {
    // ── Phase 1: startup knobs (main.rs paths / tracing init) ────────────
    /// `Z42_LIBS` — stdlib zpkg search dir override. `None` = use fallback.
    pub libs_dir: Option<PathBuf>,
    /// `Z42_PROBING_PATHS` — extra zpkg **dependency** search dirs, platform-separated.
    /// Relative entries resolve against the entry zpkg's directory (not cwd); `*` / `**`
    /// expand at resolution time. Empty = search order stays `[entry-dir, libs]`.
    pub probing_paths: Vec<PathBuf>,
    /// `Z42_LOG` — tracing-subscriber filter directive. `None` = use default.
    pub log_filter: Option<String>,
    /// `Z42_CRASH_DIR` — panic / signal crash report directory. `None` = stderr only.
    pub crash_dir: Option<PathBuf>,

    // ── Phase 2: subsystem knobs (read via [`runtime_config()`]) ─────────
    /// `Z42_GC_MODE` — algorithm selector. Default `generational`
    /// (flip-gc-default-to-generational); `stw` is opt-in.
    pub gc_mode: GcMode,
    /// `Z42_GC_MINOR_THRESHOLD` (0.0–1.0) — fraction of young entries
    /// surviving minor GC above which the next collect escalates to
    /// major immediately. Falls back to 0.75 on missing / invalid.
    pub gc_minor_threshold: f32,
    /// `Z42_GC_PAUSE_WINDOW` — capacity of the per-heap rolling pause-
    /// time deque (entries × 8 bytes). Clamped to `[1, 65536]`.
    /// Falls back to 1024 on missing / invalid.
    pub gc_pause_window: usize,
    /// `Z42_GC_SOFT_THRESHOLD` (0.0–1.0) — heap pressure ratio above
    /// which SoftHandle refs become GC-eligible. Falls back to 0.80 on
    /// missing / invalid.
    pub gc_soft_threshold: f64,
    /// `Z42_GC_MAX_BYTES` — **soft heap cap** (add-gc-runtime-knobs).
    ///
    /// **arm-gc-by-default **: this is no longer the arming switch. It used to be
    /// — `maybe_auto_collect` bailed out while it was unset, so by default a long-running
    /// program grew until it exited. The policy's thresholds are relative now (Mono SGen's
    /// shape), so it runs without a cap; setting one only squeezes the collection allowance
    /// and adds a near-limit trip. Accepts `512MB` / `2G` / a plain byte count.
    pub gc_max_bytes: Option<u64>,
    /// `Z42_GC_NURSERY_BYTES` — the unit the auto-collect policy is denominated in
    /// (add-bounded-nursery; made absolute by arm-gc-by-default):
    /// bytes allocated before a **minor** trips, and — times `ALLOWANCE_NURSERY_RATIO` — the
    /// floor under a **major**'s allowance in either mode. `None` = 16 MB
    /// (retune-gc-nursery-and-promotion-age; was 32 MB).
    pub gc_nursery_bytes: Option<u64>,
    /// `Z42_GC_PROMOTION_AGE` — minor GCs an entry must survive before promotion
    /// (add-promotion-age-knob). `None` = the compile-time default
    /// (`PROMOTION_THRESHOLD` = 3, raised from 2 alongside the smaller nursery). Read **once per
    /// heap at construction**, never on the
    /// write-barrier hot path. Clamped to `1..=MAX_GEN_AGE` at that read.
    pub gc_promotion_age: Option<u8>,
    /// `Z42_GC_LOH_BYTES` — block-footprint threshold above which a variable-length block gets
    /// its own exactly-sized chunk (add-loh-bytes-knob). `None` = the bump-chunk
    /// size (64 KiB), which is also the hard ceiling. Captured for each heap at construction.
    pub gc_loh_bytes: Option<u64>,
    /// `Z42_THREAD_STACK_BYTES` — stack size of VM-created threads; `None` = 16 MiB.
    /// Read through [`RuntimeConfig::vm_thread_stack_size`].
    pub thread_stack_bytes: Option<u64>,
    /// `Z42_ASYNC_WORKERS` — target concurrency for the M:N async work-stealing pool;
    /// `None` = available CPU cores, `0`/`1` = single-threaded cooperative mode.
    /// Read through [`RuntimeConfig::async_workers`].
    pub async_workers: Option<usize>,
    /// `Z42_BLOCKING_MAX_THREADS` — maximum threads in the elastic blocking offload pool;
    /// `None` = `clamp(available_parallelism * 8, 64, 512)`.
    /// Read through [`RuntimeConfig::blocking_max_threads`].
    pub blocking_max_threads: Option<usize>,
    /// `Z42_GC_ADAPTIVE_PROMOTION` — whether the minor sweep may lower the promotion age by
    /// one tier when that tier is measured to reclaim nothing (adaptive-promotion).
    /// Default on; `0` pins the configured age. See
    /// `gc/heap/promotion_policy.rs` for the measurements behind the rule.
    pub gc_adaptive_promotion: bool,
    /// `Z42_GC_INCREMENTAL` — whether a generational major runs as bounded STW slices with
    /// mutators (and minors) running between them (add-incremental-major-gc M2b). Default on;
    /// `0` runs every major in one pause. See `gc/heap/incremental.rs`.
    pub gc_incremental: bool,
    /// `Z42_GC_PAUSE_TARGET_MS` — target maximum **minor** pause in milliseconds
    /// (add-pause-budget-nursery). The nursery is sized from the measured cost of collecting it
    /// rather than being a constant; `0` turns that off, and an explicit `Z42_GC_NURSERY_BYTES`
    /// turns it off too (manual override wins). See `gc/heap/pause_budget.rs`.
    pub gc_pause_target_ms: f64,
    /// `Z42_GC_SLICE_MS` — the time budget of one incremental major slice, in milliseconds
    /// (add-incremental-major-gc M2b). Default 2. Tiny values (e.g. 0.05) are a stress knob:
    /// they maximise how often mutators and minors run in the middle of a major.
    pub gc_slice_ms: f64,
    /// `Z42_GC_PHASES` — per-phase pause breakdown on stderr (add-gc-phase-timing):
    /// one indented line per GC phase (reset marks / full mark / each half of
    /// sweep / aging …) with its duration and, where it means something, how many entries it
    /// handled. `Z42_GC_TRACE` says how long a collection took; this says where it went.
    /// Off = zero cost (the timers never read the clock).
    pub gc_phases: bool,
    /// `Z42_GC_TRACE` — per-collection stderr trace (add-gc-runtime-knobs):
    /// one line per cycle with kind, heap used before/after,
    /// bytes reclaimed and pause µs. Any non-empty value except `0`/`false`
    /// turns it on. Off = zero cost (no observer installed).
    pub gc_trace: bool,
    /// `Z42_GC_VERIFY_CARDS` — debug knob (fix-missing-write-barriers): at the start
    /// of every minor, re-derive the card-table invariant from scratch (every old entry holding
    /// a young reference sits on a dirty card) and panic naming the owner if it does not hold.
    /// That is exactly what a missing write barrier breaks — a clean miss here, instead of a
    /// use-after-free several collections later. O(old heap) per minor; off by default.
    pub gc_verify_cards: bool,
    /// `Z42_GC_NEAR_LIMIT_RATIO` (0.0–1.0) — heap-used fraction of the
    /// max-bytes limit at/above which the allocator trips an auto-collect
    /// and fires `NearHeapLimit`. Falls back to 0.90; clamped to `[0,1]`.
    pub gc_near_limit_ratio: f64,
    /// `Z42_GC_PRESSURE_RATIO` (0.0–1.0) — heap-used fraction in
    /// `[pressure, near)` that fires `AllocationPressure`. Expected below
    /// `gc_near_limit_ratio`. Falls back to 0.75; clamped to `[0,1]`.
    pub gc_pressure_ratio: f64,
    /// `Z42_GC_THROTTLE_RATIO` (0.0–1.0) — minimum heap-used growth (as a
    /// fraction of the max-bytes limit) since the last auto-collect before
    /// another may trip; debounces back-to-back collects. Falls back to
    /// 0.10; clamped to `[0,1]`.
    pub gc_throttle_ratio: f64,
    /// `Z42_SAFEPOINT_THROTTLE` — per-thread fast-path counter; every
    /// Nth check runs the real Mutex-lock poll. `1` disables throttling.
    /// Falls back to 1024 on missing / invalid.
    pub safepoint_throttle: u32,
    /// `Z42_NATIVE_PATH` — pre-split search paths for native modules.
    /// Empty list = no override (consumer applies SDK-relative fallback).
    pub native_search_paths: Vec<PathBuf>,
    pub no_native_static: bool,
    pub no_native_shared: bool,
    pub no_native_load: bool,
    /// `Z42_JIT_PROFILE` — enable JIT compilation profiling. A proper boolean
    /// (`true/false`, `1/0`, `yes/no`, `on/off`); anything else is rejected with
    /// a diagnostic and falls back to off. Read by `jit/compile/mod.rs`.
    ///
    /// complete-runtime-settings P1 fixed a doc/impl divergence here: the field
    /// doc always promised `false` = off, but the implementation was
    /// `.is_some()` on a non-empty string — so `Z42_JIT_PROFILE=false` turned
    /// profiling **on**. Now that the knob declares `ValueKind::Bool`, the value
    /// is actually parsed.
    pub jit_profile: bool,
    /// `Z42_MODE` — default execution mode (`interp` / `jit` / `aot`), raw
    /// (unvalidated) string. `None` = unset. Sits below `--mode` CLI and above
    /// the build default; `main.rs` validates the value + feature-gates jit/aot.
    pub mode: Option<String>,

    // ── script-profiling P2: safepoint sampling profiler ─────────────────
    /// `Z42_SAMPLE_HZ` — safepoint sampling frequency (Hz). `None` = sampling
    /// off (zero-cost). `Some(hz)` (hz ≥ 1) starts the background timer thread
    /// + z42-level CPU sampling. Read once at `VmCore::new_internal`.
    pub sample_hz: Option<u32>,
    /// `Z42_SAMPLE_OUT` — folded-stacks output path (inferno flamegraph input).
    /// Defaults to `z42-samples.folded`; only written when `sample_hz` is set.
    pub sample_out: PathBuf,
    /// `Z42_TRACE_OUT` — chrome/perfetto sample-trace JSON output path. `None`
    /// = no trace (folded still produced). `Some` → additionally record a
    /// per-sample `(ts, stack)` timeline and serialize it on exit.
    pub trace_out: Option<PathBuf>,

    // ── adopt-inline-env-knobs : 收编的 8 个旋钮 ─────────────
    // 此前它们各自在 `consumed_by` 处 `std::env::var`，于是只有 env 层能设。
    // 收编后四层全收，且比原来**更快**——`env::var` 每次要加锁 + 查环境块 +
    // 分配 String，这里是 OnceLock 的一次 acquire load + 字段读。
    /// `Z42_JIT_THRESHOLD` — 函数被排入 JIT 编译的调用次数。clamp ≥ 1。
    pub jit_threshold: u32,
    /// `Z42_OSR_THRESHOLD` — 触发 OSR（把运行中的 interp 帧换成 JIT 帧）的回边次数。clamp ≥ 1。
    pub osr_threshold: u32,
    /// `Z42_JIT_INTERP_TIERUP` — 让**解释器的中央 divert** 也参与 tier-up 计数：
    /// 0（默认）= 只 peek「是否已编译」，与历史行为一致；N ≥ 1 = 在解释器里第 N 次
    /// 进入某函数时把它编译掉。
    ///
    /// 为什么需要它：tier-up 计数原本只发生在**从 JIT 代码发起的调用**上，而程序是从
    /// 解释器起跑的 —— 于是形成鸡生蛋，实测 z42c 编一个包全程只有 58 个方法被编译，
    /// 其余全程解释。打开后（N=2）编译 1325 个方法。
    ///
    /// 为什么默认关：这是一笔**按负载而定**的交易。实测 z42c 编 z42c.semantics
    /// （95 文件、约 6 秒）指令数 −10%、墙钟 −10%；但编 z42.core（约 1.7 秒）
    /// 反而 +36% —— 编译 1300 个方法的固定成本（约 900 ms / 7.5 G 指令 / +85 MB RSS）
    /// 只有长任务摊得回。中间阈值没有用武之地：N=4 时只编 300 个，大负载的收益就塌回 −2.5%
    /// （那 1000 个函数「只被调用 2-3 次、但每次跑很久」，按调用次数分不开大小负载）。
    ///
    /// 那笔固定成本里很大一块来自 cranelift-jit 的 `finalize_definitions()`：本 VM 每编
    /// 一个函数就调一次，而它每次都 `finish_current()` —— 于是**每个函数独占一个内存块**
    /// （1325 × 64 KB ≈ 85 MB，正好对上 RSS 增量），并各付一次 mmap + mprotect + icache
    /// 清理。批量化编译能把这块砍掉，届时可以重新评估默认值。
    pub jit_interp_tierup: u32,
    /// `Z42_JIT_DEBUG_PROMOTE` — 打印每次 interp→JIT 晋升决策。
    pub jit_debug_promote: bool,
    /// `Z42_NO_FUSION` — 关掉解释器超级指令融合（kill-switch / A-B 用）。
    pub no_fusion: bool,
    /// `Z42_NO_TYPED_FUSION` — 只关掉融合里的类型特化那一半。
    ///
    /// 字段名跟着**旋钮名**（反向），不存正向的 `typed_fusion_enabled`：表里的名字
    /// 是唯一 SoT，`--show-config` 打印 `no-typed-fusion`，结构体叫别的会让读代码的
    /// 人每次都要在脑子里反转一遍。反转只发生在真正需要它的那一行。
    pub no_typed_fusion: bool,
    /// `Z42_FUSION_DEBUG` — 把融合识别结果打到 stderr。
    pub fusion_debug: bool,
    /// `Z42_TASK_DUMP` — 退出时向 stderr 输出异步任务调度器状态摘要。
    pub task_dump: bool,
    /// `Z42_STACKALLOC` — 逃逸分析栈上分配的开关 / 统计。原样存字符串，五路 match
    /// 留在消费点（`exec/call/stack_alloc.rs`），那里还有一层 `AtomicU32` 缓存。
    pub stackalloc: Option<String>,
    /// `Z42_DEBUG_SYMBOLS` — 运行时 `.zsym` 调试符号侧车探测策略（`auto` | `off`）。
    pub debug_symbols: Option<String>,
    /// `Z42_AOT_AR` — `--compile-aot --emit staticlib` 静态归档工具路径覆盖。
    pub aot_ar: Option<String>,
    /// `Z42_AOT_CC` — `--compile-aot --emit shared` C 编译器/链接器驱动覆盖。
    pub aot_cc: Option<String>,
    /// `Z42_AOT_FALLBACK` — AOT 模式下缺失 AOT 镜像或函数的回退引擎（`auto` | `jit` | `interp`）。
    pub aot_fallback: Option<String>,

    // ── complete-runtime-settings P1: provenance ─────────────────────────
    /// 每个旋钮的生效值 + 来源层 + 被丢弃的值。由 [`RuntimeConfig::resolve_with`]
    /// 一次产出，`--info` / `--show-config` / `__cfg_*` builtin 纯读——优先级链
    /// 只有一份实现。用 `Default::default()` 直接构造时为空。
    pub(crate) resolved: Vec<ResolvedKnob>,
}

impl Default for RuntimeConfig {
    fn default() -> Self {
        let gc = crate::gc::GcConfig::default();
        Self {
            libs_dir: None,
            probing_paths: Vec::new(),
            log_filter: None,
            crash_dir: None,
            gc_mode: gc.mode,
            gc_minor_threshold: gc.minor_threshold,
            gc_pause_window: gc.pause_window,
            gc_soft_threshold: gc.soft_threshold,
            gc_max_bytes: None,
            gc_nursery_bytes: gc.nursery_bytes,
            gc_promotion_age: gc.promotion_age,
            gc_loh_bytes: None,
            thread_stack_bytes: None,
            async_workers: None,
            blocking_max_threads: None,
            gc_adaptive_promotion: gc.adaptive_promotion,
            gc_incremental: gc.incremental,
            gc_pause_target_ms: gc.pause_target_ms,
            gc_slice_ms: gc.slice_ms,
            gc_phases: gc.phases,
            gc_trace: false,
            gc_verify_cards: gc.verify_cards,
            gc_near_limit_ratio: gc.near_limit_ratio,
            gc_pressure_ratio: gc.pressure_ratio,
            gc_throttle_ratio: 0.10,
            safepoint_throttle: 1024,
            native_search_paths: Vec::new(),
            no_native_static: false, no_native_shared: false, no_native_load: false,
            jit_profile: false,
            mode: None,
            sample_hz: None,
            sample_out: PathBuf::from("z42-samples.folded"),
            trace_out: None,
            jit_threshold: 2,
            osr_threshold: 10_000,
            jit_interp_tierup: 0,
            jit_debug_promote: false,
            no_fusion: false,
            no_typed_fusion: false,
            fusion_debug: false,
            task_dump: false,
            stackalloc: None,
            debug_symbols: None,
            aot_ar: None,
            aot_cc: None,
            aot_fallback: None,
            resolved: Vec::new(),
        }
    }
}

impl RuntimeConfig {
    /// Whether runtime `.zsym` debug sidecar discovery is enabled (`Z42_DEBUG_SYMBOLS != off`).
    #[inline]
    pub fn debug_symbols_enabled(&self) -> bool {
        self.debug_symbols.as_deref() != Some("off")
    }

    /// Stack size for a thread the VM creates: `Z42_THREAD_STACK_BYTES`, or 16 MiB —
    /// 2× the desktop main-thread default, which the test corpus runs within.
    pub fn vm_thread_stack_size(&self) -> usize {
        const DEFAULT: usize = 16 * 1024 * 1024;
        self.thread_stack_bytes.map_or(DEFAULT, |b| b as usize)
    }

    /// Target concurrency for the M:N async task work-stealing pool.
    /// `0` or `1` runs cooperatively on the caller thread without spawning worker threads.
    pub fn async_workers(&self) -> usize {
        #[cfg(target_arch = "wasm32")]
        {
            let _ = self.async_workers;
            0
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.async_workers.unwrap_or_else(|| {
                std::thread::available_parallelism()
                    .map(|n| n.get())
                    .unwrap_or(1)
                    .clamp(1, 64)
            })
        }
    }

    /// Maximum worker threads in the elastic blocking offload pool.
    pub fn blocking_max_threads(&self) -> usize {
        #[cfg(target_arch = "wasm32")]
        {
            let _ = self.blocking_max_threads;
            0
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.blocking_max_threads.unwrap_or_else(|| {
                std::thread::available_parallelism()
                    .map(|n| n.get().saturating_mul(8))
                    .unwrap_or(64)
                    .clamp(64, 512)
            })
        }
    }

    /// Build from the process environment: env vars **plus** the two config-file
    /// layers the environment names (`Z42_CONFIG` → user, `Z42_APP_CONFIG` → app
    /// sidecar). Empty strings are treated as unset.
    ///
    /// This is the lazy default when an entry point has no explicit configuration
    /// source. The CLI adds its flags. Resolver-backed startup supplies its own
    /// application config bytes before VM assembly.
    ///
    /// A malformed file layer emits a diagnostic and leaves the other layers active.
    pub fn from_env() -> Self {
        let get = |name: &str| std::env::var(name).ok();
        let user = load_layer_lenient(&get, "Z42_CONFIG");
        let app = load_layer_lenient(&get, "Z42_APP_CONFIG");
        let inputs = Inputs {
            user_config: user.as_ref(),
            app_config: app.as_ref(),
            ..Default::default()
        };
        let (cfg, resolution) = Self::resolve_with(&get, &inputs, &BuildCtx::current());
        // Warn-only: no `--strict-config` on this path (see the doc above).
        let _ = resolution.into_result(false);
        cfg
    }

    /// Build using an injectable env getter. Test-friendly form —
    /// avoids `std::env::set_var` global races when running cargo test in
    /// parallel. The getter returns `Some(string)` if "set" (any value),
    /// `None` if "unset". Equivalent to `resolve(get, None)` (env-only, no
    /// config-file layer).
    pub fn from_getter<F>(get: F) -> Self
    where
        F: Fn(&str) -> Option<String>,
    {
        Self::resolve(get, None)
    }

    /// Layered resolution — the precedence chain for every `Z42_*` knob:
    /// **CLI > env > user config file > app config sidecar > built-in default**.
    ///
    /// This two-argument form is the compatibility shape: env + one config table
    /// (the user layer), no CLI, no app sidecar. `resolve(get, None)` is exactly
    /// the env-only form and is byte-for-byte the old [`from_getter`] behaviour
    /// — the non-breaking guarantee.
    ///
    /// [`from_getter`]: RuntimeConfig::from_getter
    pub(crate) fn resolve<F>(get: F, runtime_table: Option<&toml::Table>) -> Self
    where
        F: Fn(&str) -> Option<String>,
    {
        let inputs = Inputs { user_config: runtime_table, ..Default::default() };
        Self::resolve_with(&get, &inputs, &BuildCtx::current()).0
    }

    /// Full resolution: all four input layers + provenance.
    ///
    /// Returns the typed config **and** the [`Resolution`] that produced it —
    /// the caller decides what to do with `resolution.diagnostics` (see
    /// [`Resolution::into_result`] for the CLI-fatal / else-warn split).
    pub(crate) fn resolve_with<F>(get: &F, inputs: &Inputs, ctx: &BuildCtx) -> (Self, Resolution)
    where
        F: Fn(&str) -> Option<String>,
    {
        let resolution = resolve_knobs(get, inputs, ctx);
        let cfg = Self::from_resolution(&resolution);
        (cfg, resolution)
    }

    /// Project the resolved raw strings onto the typed fields.
    ///
    /// Each `parse_*` keeps owning its own **range** policy (clamp vs fall back)
    /// — `resolve_knobs` only rejected values that could not be parsed as the
    /// declared type at all, so this stays behaviourally identical to the
    /// pre-P1 code for every value the parsers used to see.
    fn from_resolution(res: &Resolution) -> Self {
        let get = |name: &str| res.get(name).and_then(|k| k.raw.clone());
        Self {
            // ── Phase 1 startup knobs ─────────────────────────────────────
            libs_dir:    get("Z42_LIBS").map(PathBuf::from),
            probing_paths: get("Z42_PROBING_PATHS").map(|s| split_paths(&s)).unwrap_or_default(),
            log_filter:  get("Z42_LOG"),
            crash_dir:   get("Z42_CRASH_DIR").map(PathBuf::from),

            // ── Phase 2 subsystem knobs ──────────────────────────────────
            gc_mode:             parse_gc_mode(&get),
            gc_minor_threshold:  parse_gc_minor_threshold(&get),
            gc_pause_window:     parse_gc_pause_window(&get),
            gc_soft_threshold:   parse_gc_soft_threshold(&get),
            gc_max_bytes:        parse_gc_max_bytes(&get),
            gc_nursery_bytes:    parse_gc_nursery_bytes(&get),
            gc_promotion_age:    parse_gc_promotion_age(&get),
            gc_loh_bytes:        parse_gc_loh_bytes(&get),
            thread_stack_bytes:  parse_thread_stack_bytes(&get),
            async_workers:       parse_async_workers(&get),
            blocking_max_threads: parse_blocking_max_threads(&get),
            gc_near_limit_ratio: parse_gc_ratio(&get, "Z42_GC_NEAR_LIMIT_RATIO", 0.90),
            gc_pressure_ratio:   parse_gc_ratio(&get, "Z42_GC_PRESSURE_RATIO",   0.75),
            gc_throttle_ratio:   parse_gc_ratio(&get, "Z42_GC_THROTTLE_RATIO",   0.10),
            safepoint_throttle:  parse_safepoint_throttle(&get),
            native_search_paths: parse_native_search_paths(&get),
            no_native_static: parse_bool_knob(&get, "Z42_NO_NATIVE_STATIC"),
            no_native_shared: parse_bool_knob(&get, "Z42_NO_NATIVE_SHARED"),
            no_native_load: parse_bool_knob(&get, "Z42_NO_NATIVE_LOAD"),
            // 两个 bool 旋钮共用 add-gc-runtime-knobs 引入的 `parse_bool_knob`。
            // 它对"非 0/false/off/no 即真"是宽松的，但两者都声明了
            // `ValueKind::Bool`，非布尔字符串在 `resolve_knobs` 就被判 Invalid +
            // 诊断、根本到不了这里——宽松与严格在这条链上不冲突。
            gc_adaptive_promotion: get("Z42_GC_ADAPTIVE_PROMOTION")
                .map_or(true, |v| !matches!(v.trim(), "0" | "false" | "off" | "no")),
            gc_incremental: get("Z42_GC_INCREMENTAL")
                .map_or(true, |v| !matches!(v.trim(), "0" | "false" | "off" | "no")),
            gc_slice_ms:         parse_gc_slice_ms(&get),
            gc_pause_target_ms:  parse_gc_pause_target_ms(&get),
            gc_phases:           parse_bool_knob(&get, "Z42_GC_PHASES"),
            gc_trace:            parse_bool_knob(&get, "Z42_GC_TRACE"),
            gc_verify_cards:     parse_bool_knob(&get, "Z42_GC_VERIFY_CARDS"),
            jit_profile:         parse_bool_knob(&get, "Z42_JIT_PROFILE"),
            mode:                get("Z42_MODE"),
            sample_hz:           parse_sample_hz(&get),
            sample_out:          get("Z42_SAMPLE_OUT").map(PathBuf::from)
                                    .unwrap_or_else(|| PathBuf::from("z42-samples.folded")),
            trace_out:           get("Z42_TRACE_OUT").map(PathBuf::from),

            // adopt-inline-env-knobs：语义与各自原先的内联读取逐字相同
            // （两个 threshold 仍 clamp ≥1；四个开关现在是真布尔，见 knob_table）。
            jit_threshold:       parse_u32_knob(&get, "Z42_JIT_THRESHOLD", 2),
            osr_threshold:       parse_u32_knob(&get, "Z42_OSR_THRESHOLD", 10_000),
            // 允许 0（= 关），所以不用 clamp ≥1 的 parse_u32_knob。
            jit_interp_tierup:   get("Z42_JIT_INTERP_TIERUP")
                                    .and_then(|v| v.trim().parse::<u32>().ok()).unwrap_or(0),
            jit_debug_promote:   parse_bool_knob(&get, "Z42_JIT_DEBUG_PROMOTE"),
            no_fusion:           parse_bool_knob(&get, "Z42_NO_FUSION"),
            no_typed_fusion:     parse_bool_knob(&get, "Z42_NO_TYPED_FUSION"),
            fusion_debug:        parse_bool_knob(&get, "Z42_FUSION_DEBUG"),
            task_dump:           parse_bool_knob(&get, "Z42_TASK_DUMP"),
            stackalloc:          get("Z42_STACKALLOC"),
            debug_symbols:       get("Z42_DEBUG_SYMBOLS"),
            aot_ar:              get("Z42_AOT_AR"),
            aot_cc:              get("Z42_AOT_CC"),
            aot_fallback:        get("Z42_AOT_FALLBACK"),

            resolved: res.knobs.clone(),
        }
    }

}

// ── Process-global accessor ──────────────────────────────────────────────────

/// Process-wide resolved config. Populated either by [`init_runtime_config`]
/// (main.rs, with the layered `[runtime]` config-file applied) or — if never
/// initialised (tests / embedders) — lazily from the env alone on first read.
static RUNTIME_CONFIG: OnceLock<RuntimeConfig> = OnceLock::new();

/// Install the process-wide resolved config. Call **once, early in `main()`,
/// before any subsystem reads [`runtime_config()`]** (so the `[runtime]`
/// config-file layer is visible to GC / JIT / native). Returns `Err(cfg)` if a
/// read already raced the init in (leaving the env-only fallback installed) —
/// the caller may warn but must not retry.
pub fn init_runtime_config(cfg: RuntimeConfig) -> Result<(), RuntimeConfig> {
    RUNTIME_CONFIG.set(cfg)
}

/// Read the process-wide [`RuntimeConfig`]. Returns the value installed by
/// [`init_runtime_config`]; if none was installed, initialises lazily from the
/// env alone (the pre-existing behaviour — no config-file layer). Use this from
/// any subsystem that needs a `Z42_*` knob without threading it through.
#[inline]
pub fn runtime_config() -> &'static RuntimeConfig {
    RUNTIME_CONFIG.get_or_init(RuntimeConfig::from_env)
}

/// Inspect effective settings without publishing defaults ahead of the host.
pub(crate) fn runtime_config_snapshot() -> std::borrow::Cow<'static, RuntimeConfig> {
    match RUNTIME_CONFIG.get() {
        Some(config) => std::borrow::Cow::Borrowed(config),
        None => std::borrow::Cow::Owned(RuntimeConfig::from_env()),
    }
}

fn split_paths(s: &str) -> Vec<PathBuf> {
    let sep = crate::pal::fs::PATH_LIST_SEP;
    s.split(sep)
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
        .collect()
}

#[cfg(test)]
#[path = "config_tests.rs"]
mod tests;
