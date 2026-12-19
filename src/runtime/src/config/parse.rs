//! 单个旋钮的解析函数（`parse_*`、toml 键映射与标量转换）。
//! refactor-split-config：自 config.rs 逐行搬出（私有 fn 改 `pub(super)` 供 `RuntimeConfig::from_env` 用）。

#![allow(unused_imports)]
use super::*;
use crate::gc::GcMode;
use std::path::PathBuf;
use std::sync::OnceLock;

/// Parse `Z42_SAMPLE_HZ` → `Some(hz)` (hz ≥ 1) enables sampling; missing / empty
/// / invalid / `0` → `None` (off). A `0` or garbage value warns then disables.
pub(super) fn parse_sample_hz<F>(get: &F) -> Option<u32>
where F: Fn(&str) -> Option<String> {
    let raw = get("Z42_SAMPLE_HZ").filter(|s| !s.trim().is_empty())?;
    match raw.trim().parse::<u32>() {
        Ok(hz) if hz >= 1 => Some(hz),
        _ => {
            eprintln!("z42: invalid Z42_SAMPLE_HZ={raw:?} (want integer ≥ 1); sampling disabled");
            None
        }
    }
}

/// Render a scalar TOML value the way the env-string parsers expect. Non-scalar
/// values (array / table / datetime) are not valid knob values → `None`.
pub(super) fn toml_scalar_to_string(v: &toml::Value) -> Option<String> {
    match v {
        toml::Value::String(s)  => Some(s.clone()),
        toml::Value::Integer(i) => Some(i.to_string()),
        toml::Value::Float(f)   => Some(f.to_string()),
        toml::Value::Boolean(b) => Some(b.to_string()),
        _ => None,
    }
}

/// 同上，但 **`PathList` 旋钮额外接受 TOML 数组**（`probing-paths = ["../a", "../b"]`）。
///
/// # 为什么数组必须在**这一层**摊平
///
/// 路径列表的分隔符是**平台相关**的（unix `:` / windows `;`），所以「在清单里写多条」这件事
/// 一旦落成一个字符串，就绑死了一个平台 —— 跨平台清单必然在某个平台上错。#842 就是这么红的
/// （`probing-paths = "../a:../b"` 在 `package-host(windows-x64)` 整串被当成一条不存在的路径）。
///
/// 而**本函数跑在要运行这个应用的那台机器上**，它知道自己的分隔符 ⇒ 在这里拼是唯一没有平台假设
/// 的地方。清单侧因此可以写成一个无歧义的数组，一路原样带到侧车，由这里摊平。
///
/// 数组只对 `PathList` 合法；其余类型的数组仍是 `None`（= 非法旋钮值，走既有诊断）。
pub(super) fn toml_value_to_string(v: &toml::Value, kind: ValueKind) -> Option<String> {
    if let toml::Value::Array(items) = v {
        if kind != ValueKind::PathList {
            return None;
        }
        let sep = crate::pal::fs::PATH_LIST_SEP;
        let parts: Vec<String> = items
            .iter()
            .filter_map(toml_scalar_to_string)
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        // 空数组 / 全是空串 → 当作没配（与 `probing-paths = ""` 一致），而不是配了一条空路径。
        if parts.is_empty() {
            return None;
        }
        return Some(parts.join(&sep.to_string()));
    }
    toml_scalar_to_string(v)
}

// ── Phase 2 parsers (one per subsystem knob) ─────────────────────────────────
//
// Centralised so `from_getter` reads as a flat list of field assignments;
// each parser owns its own default + invalid-value `eprintln`.

pub(super) fn parse_gc_mode<F>(get: &F) -> GcMode
where F: Fn(&str) -> Option<String> {
    let Some(s) = get("Z42_GC_MODE").filter(|s| !s.trim().is_empty()) else {
        return GcMode::default();
    };
    match s.as_str() {
        "generational" | "generational-mark-sweep" => GcMode::GenerationalMarkSweep,
        "stw" | "stw-mark-sweep"                   => GcMode::StwMarkSweep,
        other => {
            // flip-gc-default-to-generational: fall back to *the* default, not to a
            // hard-coded mode — otherwise a typo silently selects something the build no
            // longer defaults to.
            let d = GcMode::default();
            eprintln!("z42: Z42_GC_MODE={other:?} not recognized; falling back to {d:?}");
            d
        }
    }
}

pub(super) fn parse_gc_minor_threshold<F>(get: &F) -> f32
where F: Fn(&str) -> Option<String> {
    let Some(raw) = get("Z42_GC_MINOR_THRESHOLD").filter(|s| !s.trim().is_empty()) else {
        return 0.75;
    };
    match raw.parse::<f32>() {
        Ok(v) if v > 0.0 && v <= 1.0 => v,
        _ => {
            eprintln!("z42: invalid Z42_GC_MINOR_THRESHOLD={raw:?}; using default 0.75");
            0.75
        }
    }
}

/// Hard ceiling — 65536 × 8 bytes per slot = 512 KB per heap pause-window
/// deque. Generous but prevents a hostile env from allocating GB.
pub(super) const GC_PAUSE_WINDOW_MAX: usize = 65536;
pub(super) const GC_PAUSE_WINDOW_DEFAULT: usize = 1024;

pub(super) fn parse_gc_pause_window<F>(get: &F) -> usize
where F: Fn(&str) -> Option<String> {
    let Some(raw) = get("Z42_GC_PAUSE_WINDOW").filter(|s| !s.trim().is_empty()) else {
        return GC_PAUSE_WINDOW_DEFAULT;
    };
    match raw.parse::<i64>() {
        Ok(n) if n >= 1 => (n as usize).min(GC_PAUSE_WINDOW_MAX),
        _               => GC_PAUSE_WINDOW_DEFAULT,
    }
}

/// `Z42_GC_PROMOTION_AGE` — minor GCs an entry must survive before promotion
/// (add-promotion-age-knob). `None` = the compile-time default (2).
///
/// Range checking + clamping lives at the use site (`gc::GcConfig::promotion_age`), which
/// is where the ceiling (`MAX_GEN_AGE`, the two spare bits in `GcBlockHeader::type_tag`) is
/// known. Here an unparseable value simply reads as unset.
pub(super) fn parse_gc_promotion_age<F>(get: &F) -> Option<u8>
where F: Fn(&str) -> Option<String> {
    let raw = get("Z42_GC_PROMOTION_AGE").filter(|s| !s.trim().is_empty())?;
    match raw.trim().parse::<u8>() {
        Ok(n) => Some(n),
        Err(_) => {
            eprintln!("z42: invalid Z42_GC_PROMOTION_AGE={raw:?} (expected a small integer); ignoring");
            None
        }
    }
}

/// `Z42_GC_SLICE_MS` (add-incremental-major-gc M2b): missing / unparseable → 2.0 ms; clamped to
/// `[0.01, 1000]` so a typo cannot turn the budget into zero (an endless run of empty slices) or
/// into a one-shot major.
pub(super) fn parse_gc_slice_ms<F>(get: &F) -> f64
where F: Fn(&str) -> Option<String> {
    let Some(raw) = get("Z42_GC_SLICE_MS").filter(|s| !s.trim().is_empty()) else {
        return 2.0;
    };
    raw.trim().parse::<f64>().ok().filter(|v| v.is_finite()).map_or(2.0, |v| v.clamp(0.01, 1000.0))
}

/// `Z42_GC_PAUSE_TARGET_MS` (add-pause-budget-nursery): missing / unparseable → 10 ms; `0` means
/// "do not adapt"; otherwise clamped to `[0.5, 1000]` — below half a millisecond the fixed part of
/// a minor (card scan, chunk reclaim) dominates and no nursery size can meet the target.
pub(super) fn parse_gc_pause_target_ms<F>(get: &F) -> f64
where F: Fn(&str) -> Option<String> {
    let Some(raw) = get("Z42_GC_PAUSE_TARGET_MS").filter(|s| !s.trim().is_empty()) else {
        return 10.0;
    };
    match raw.trim().parse::<f64>() {
        Ok(v) if v == 0.0 => 0.0,
        Ok(v) if v.is_finite() => v.clamp(0.5, 1000.0),
        _ => 10.0,
    }
}

pub(super) fn parse_gc_soft_threshold<F>(get: &F) -> f64
where F: Fn(&str) -> Option<String> {
    let Some(raw) = get("Z42_GC_SOFT_THRESHOLD").filter(|s| !s.trim().is_empty()) else {
        return 0.80;
    };
    raw.parse::<f64>()
        .map(|v| v.clamp(0.0, 1.0))
        .unwrap_or(0.80)
}

/// Shared parser for the GC auto-collect ratio knobs (`Z42_GC_NEAR_LIMIT_RATIO`
/// / `Z42_GC_PRESSURE_RATIO` / `Z42_GC_THROTTLE_RATIO`). Missing / empty →
/// `default`; a parseable value is clamped to `[0.0, 1.0]`; unparseable → warns
/// then falls back to `default`. Cross-knob ordering (pressure < near) is *not*
/// enforced here — an inverted pair simply makes the pressure-event branch dead,
/// harmless; keeping each knob independent avoids surprising silent rewrites.
pub(super) fn parse_gc_ratio<F>(get: &F, name: &str, default: f64) -> f64
where F: Fn(&str) -> Option<String> {
    let Some(raw) = get(name).filter(|s| !s.trim().is_empty()) else {
        return default;
    };
    match raw.parse::<f64>() {
        Ok(v) => v.clamp(0.0, 1.0),
        Err(_) => {
            eprintln!("z42: invalid {name}={raw:?}; using default {default}");
            default
        }
    }
}

pub(super) fn parse_safepoint_throttle<F>(get: &F) -> u32
where F: Fn(&str) -> Option<String> {
    let Some(raw) = get("Z42_SAFEPOINT_THROTTLE").filter(|s| !s.trim().is_empty()) else {
        return 1024;
    };
    match raw.parse::<u32>() {
        Ok(n) if n >= 1 => n,
        _ => {
            eprintln!("z42: invalid Z42_SAFEPOINT_THROTTLE={raw:?}; using default 1024");
            1024
        }
    }
}

pub(super) fn parse_native_search_paths<F>(get: &F) -> Vec<PathBuf>
where F: Fn(&str) -> Option<String> {
    get("Z42_NATIVE_PATH")
        .filter(|s| !s.trim().is_empty())
        .map(|s| split_paths(&s))
        .unwrap_or_default()
}

// ── Config-file (`[runtime]`) loading ────────────────────────────────────────

/// `Z42_GC_MAX_BYTES` — soft heap-size budget that **arms auto-collect**
/// (add-gc-runtime-knobs).
///
/// This is the knob the rest of the GC family hangs off: `maybe_auto_collect`
/// returns immediately while `max_bytes` is `None`, and
/// `Z42_GC_NEAR_LIMIT_RATIO` / `Z42_GC_PRESSURE_RATIO` / `Z42_GC_THROTTLE_RATIO`
/// are all *fractions of it*. With no budget set there is no automatic
/// collection at all and those three ratios are inert — the historical default,
/// kept for compatibility (`None` = unlimited, collect only on explicit
/// `Std.GC.Collect()`).
///
/// Accepts a plain byte count or a `K`/`KB`/`M`/`MB`/`G`/`GB` suffix (binary
/// units, case-insensitive, optional space): `536870912`, `512MB`, `2 g`.
/// `0` / `unlimited` / `none` → `None`. Invalid input warns and falls back to
/// `None` rather than guessing a budget.
pub(super) fn parse_gc_max_bytes<F>(get: &F) -> Option<u64>
where F: Fn(&str) -> Option<String> {
    parse_byte_size(get, "Z42_GC_MAX_BYTES")
}

/// `Z42_GC_NURSERY_BYTES` — how much a generational heap may allocate before a **minor**
/// collection is tripped (add-bounded-nursery).
///
/// This is the knob that buys a pause bound: minor work is proportional to the *surviving*
/// young set, and the nursery caps how much young there can be. `None` (the default) means
/// **`Z42_GC_MAX_BYTES / 4`** — a ratio rather than an absolute so the same setting means the
/// same thing at any budget (a fixed 32 MB would be half the heap at a 64 MB budget and an
/// eighth of it at 256 MB). Inert outside `GcMode::GenerationalMarkSweep`, and — like every
/// other knob in this family — inert without a budget.
///
/// Same syntax as `Z42_GC_MAX_BYTES` (byte count or K/KB/M/MB/G/GB suffix).
pub(super) fn parse_gc_nursery_bytes<F>(get: &F) -> Option<u64>
where F: Fn(&str) -> Option<String> {
    parse_byte_size(get, "Z42_GC_NURSERY_BYTES")
}

/// `Z42_THREAD_STACK_BYTES` — native stack size of VM-created threads (runtime-audit
/// P0-4). Same syntax as `Z42_GC_MAX_BYTES`; `None` = the 16 MiB default.
pub(super) fn parse_thread_stack_bytes<F>(get: &F) -> Option<u64>
where F: Fn(&str) -> Option<String> {
    parse_byte_size(get, "Z42_THREAD_STACK_BYTES")
}

/// `Z42_ASYNC_WORKERS` — target concurrency for the M:N async work-stealing pool.
/// `None` = auto (`available_parallelism`); `0` / `1` = single-threaded cooperative mode.
pub(super) fn parse_async_workers<F>(get: &F) -> Option<usize>
where F: Fn(&str) -> Option<String> {
    let raw = get("Z42_ASYNC_WORKERS").filter(|s| !s.trim().is_empty())?;
    match raw.trim().parse::<i64>() {
        Ok(v) => Some(v.clamp(0, 256) as usize),
        Err(_) => {
            eprintln!("z42: invalid Z42_ASYNC_WORKERS={raw:?}, falling back to default");
            None
        }
    }
}

/// `Z42_BLOCKING_MAX_THREADS` — maximum threads in the elastic blocking pool.
/// `None` = auto (`clamp(available_parallelism * 8, 64, 512)`).
pub(super) fn parse_blocking_max_threads<F>(get: &F) -> Option<usize>
where F: Fn(&str) -> Option<String> {
    let raw = get("Z42_BLOCKING_MAX_THREADS").filter(|s| !s.trim().is_empty())?;
    match raw.trim().parse::<i64>() {
        Ok(v) => Some(v.clamp(1, 4096) as usize),
        Err(_) => {
            eprintln!("z42: invalid Z42_BLOCKING_MAX_THREADS={raw:?}, falling back to default");
            None
        }
    }
}

/// `Z42_GC_LOH_BYTES` — block-footprint threshold for the dedicated-chunk (large object) path
/// (add-loh-bytes-knob). `None` = the bump-chunk size, which is also the ceiling.
/// Same syntax as `Z42_GC_MAX_BYTES`.
pub(super) fn parse_gc_loh_bytes<F>(get: &F) -> Option<u64>
where F: Fn(&str) -> Option<String> {
    parse_byte_size(get, "Z42_GC_LOH_BYTES")
}

/// Shared byte-size parser for the `Z42_GC_*_BYTES` family. Accepts a plain byte count or a
/// `K`/`KB`/`M`/`MB`/`G`/`GB` suffix (binary units, case-insensitive, optional space).
/// `0` / `unlimited` / `none` → `None`; invalid input warns and yields `None` rather than
/// guessing a number.
fn parse_byte_size<F>(get: &F, name: &str) -> Option<u64>
where F: Fn(&str) -> Option<String> {
    let raw = get(name).filter(|s| !s.trim().is_empty())?;
    let t = raw.trim().to_ascii_lowercase();
    if t == "0" || t == "unlimited" || t == "none" {
        return None;
    }
    let (digits, mult) = match t.strip_suffix("gb").or_else(|| t.strip_suffix('g')) {
        Some(d) => (d, 1024u64 * 1024 * 1024),
        None => match t.strip_suffix("mb").or_else(|| t.strip_suffix('m')) {
            Some(d) => (d, 1024u64 * 1024),
            None => match t.strip_suffix("kb").or_else(|| t.strip_suffix('k')) {
                Some(d) => (d, 1024u64),
                None => (t.as_str(), 1u64),
            },
        },
    };
    match digits.trim().parse::<u64>() {
        Ok(n) => match n.checked_mul(mult) {
            Some(v) if v > 0 => Some(v),
            // 0 was handled above; only an overflowing product lands here.
            _ => {
                eprintln!("z42: {name}={raw:?} overflows u64; treating as unset");
                None
            }
        },
        Err(_) => {
            eprintln!(
                "z42: invalid {name}={raw:?} \
                 (expected a byte count, optionally suffixed K/KB/M/MB/G/GB); \
                 treating as unset"
            );
            None
        }
    }
}

/// Shared parser for on/off knobs (add-gc-runtime-knobs).
///
/// Truthy: any non-empty value other than the falsey set. Falsey:
/// `0` / `false` / `off` / `no` (case-insensitive). Unset / empty → `false`.
/// Spelling `=false` and getting "on" is the kind of thing that costs an hour
/// of debugging, so the falsey set is honoured rather than "non-empty = on".
pub(super) fn parse_bool_knob<F>(get: &F, name: &str) -> bool
where F: Fn(&str) -> Option<String> {
    match get(name) {
        Some(raw) => {
            let t = raw.trim().to_ascii_lowercase();
            !(t.is_empty() || t == "0" || t == "false" || t == "off" || t == "no")
        }
        None => false,
    }
}

/// `u32` 阈值旋钮（`Z42_JIT_THRESHOLD` / `Z42_OSR_THRESHOLD`）。
///
/// 语义与它们收编前的内联读取逐字相同：解析失败落 `default`，任何值 clamp 到 ≥ 1
/// （`0` 意味着"每次都编译"，那是 `1`）。解析失败此前是**静默**的；现在解析层的
/// `ValueKind::Int` 校验会先给出一条诊断，这里只剩兜底。
/// adopt-inline-env-knobs。
pub(super) fn parse_u32_knob<F>(get: &F, name: &str, default: u32) -> u32
where F: Fn(&str) -> Option<String> {
    get(name)
        .and_then(|s| s.trim().parse::<u32>().ok())
        .unwrap_or(default)
        .max(1)
}
