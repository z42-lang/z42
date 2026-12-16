//! Safepoint sampling profiler —— z42 调用栈采样火焰图 + perfetto 采样 trace。
//!
//! 按 z42 源函数聚合采样，产两路输出（源自同一次 safepoint 栈快照）：
//! - **folded → 火焰图**：`Main;foo;bar <count>` 每行（inferno / flamegraph.pl 标准输入）。
//! - **(ts_us, 栈) 样本序列 → perfetto/chrome trace**（采样型时间线，仅 `Z42_TRACE_OUT` 设时记录）。

use std::collections::HashMap;
use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::Instant;

/// 每个采样 = 后台线程置 flag、mutator 在下一个 safepoint 经 C ABI 上报一次栈帧名序列。
///
/// `enabled=false`（默认）时：无后台线程、`data` 空、热路径零分配。
pub struct Sampler {
    enabled: bool,
    trace_enabled: bool,
    sample_pending: Arc<AtomicBool>,
    stop: Arc<(Mutex<bool>, Condvar)>,
    /// 采样时间戳基准 t0；`disabled()` 为 `None`（wasm32 上 `Instant::now()` 会 trap）。
    start: Option<Instant>,
    data: Mutex<SamplerData>,
    thread: Option<std::thread::JoinHandle<()>>,
}

#[derive(Default)]
struct SamplerData {
    folded: HashMap<String, u64>,
    frames: Vec<FrameNode>,
    frame_ids: HashMap<(u32, Arc<str>), u32>,
    samples: Vec<(u64, u32)>,
}

struct FrameNode {
    name: Arc<str>,
    parent: u32,
}

const NO_PARENT: u32 = u32::MAX;
const MAX_TRACE_SAMPLES: usize = 10_000_000;

impl Sampler {
    fn lock_data(&self) -> MutexGuard<'_, SamplerData> {
        self.data.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// 启动采样：spawn 后台定时线程（`hz` 次/秒置 flag）。`hz` 会被夹到 `>= 1`。
    pub fn start(hz: u32, trace_enabled: bool) -> Self {
        let hz = hz.max(1);
        let sample_pending = Arc::new(AtomicBool::new(false));
        let stop = Arc::new((Mutex::new(false), Condvar::new()));
        let interval = std::time::Duration::from_micros(1_000_000 / hz as u64);
        let thread = {
            let pending = Arc::clone(&sample_pending);
            let stop = Arc::clone(&stop);
            std::thread::Builder::new()
                .name("z42-sampler".into())
                .spawn(move || {
                    let (lock, cv) = &*stop;
                    let mut stopped = lock.lock().unwrap_or_else(|e| e.into_inner());
                    while !*stopped {
                        let (guard, _) = cv
                            .wait_timeout(stopped, interval)
                            .unwrap_or_else(|e| e.into_inner());
                        stopped = guard;
                        if !*stopped {
                            pending.store(true, Ordering::Release);
                        }
                    }
                })
                .ok()
        };
        Self {
            enabled: true,
            trace_enabled,
            sample_pending,
            stop,
            start: Some(Instant::now()),
            data: Mutex::new(SamplerData::default()),
            thread,
        }
    }

    #[cfg(test)]
    pub(crate) fn for_test(trace_enabled: bool) -> Self {
        Self {
            enabled: true,
            trace_enabled,
            sample_pending: Arc::new(AtomicBool::new(false)),
            stop: Arc::new((Mutex::new(false), Condvar::new())),
            start: Some(Instant::now()),
            data: Mutex::new(SamplerData::default()),
            thread: None,
        }
    }

    /// 采样关（默认）：无后台线程、`enabled=false`、不取时钟。
    pub fn disabled() -> Self {
        Self {
            enabled: false,
            trace_enabled: false,
            sample_pending: Arc::new(AtomicBool::new(false)),
            stop: Arc::new((Mutex::new(false), Condvar::new())),
            start: None,
            data: Mutex::new(SamplerData::default()),
            thread: None,
        }
    }

    #[inline]
    pub fn enabled(&self) -> bool {
        self.enabled
    }

    /// 原子消费一次采样触发标志；返回 `true` 时调用方应立即采集栈帧名并调用 `record_strs`。
    #[inline]
    pub fn take_pending(&self) -> bool {
        self.enabled && self.sample_pending.swap(false, Ordering::Relaxed)
    }

    /// 记录一次由 Core 侧采集的栈帧名序列（栈底在左）。
    pub fn record_strs(&self, names: &[&str]) {
        if names.is_empty() {
            return;
        }
        let ts_us = self.start.map_or(0, |t0| t0.elapsed().as_micros() as u64);
        self.record_at(names, ts_us);
    }

    fn record_at(&self, names: &[&str], ts_us: u64) {
        if names.is_empty() {
            return;
        }
        let mut d = self.lock_data();
        let folded = names.join(";");
        *d.folded.entry(folded).or_insert(0) += 1;
        if self.trace_enabled && d.samples.len() < MAX_TRACE_SAMPLES {
            let leaf = intern_stack(&mut d, names);
            d.samples.push((ts_us, leaf));
        } else if self.trace_enabled && d.samples.len() == MAX_TRACE_SAMPLES {
            eprintln!(
                "z42: sampler trace samples hit cap ({MAX_TRACE_SAMPLES}); \
                 timeline truncated (folded flamegraph still complete)"
            );
            d.samples.push((ts_us, NO_PARENT));
        }
    }

    /// 写 folded stacks 到 `path`，按 count 降序（同 count 按 folded 字典序）。
    pub fn flush_folded(&self, path: &str) -> std::io::Result<()> {
        let d = self.lock_data();
        let mut rows: Vec<(&String, &u64)> = d.folded.iter().collect();
        rows.sort_by(|a, b| b.1.cmp(a.1).then_with(|| a.0.cmp(b.0)));
        let mut f = std::io::BufWriter::new(std::fs::File::create(path)?);
        for (folded, count) in rows {
            writeln!(f, "{folded} {count}")?;
        }
        f.flush()
    }

    /// 写 chrome legacy JSON trace（perfetto 直接 import）到 `path`。
    pub fn flush_trace(&self, path: &str) -> std::io::Result<()> {
        let d = self.lock_data();
        let mut f = std::io::BufWriter::new(std::fs::File::create(path)?);
        write!(f, "{{\"traceEvents\":[")?;
        let mut first = true;
        for &(ts, leaf) in d.samples.iter() {
            if leaf == NO_PARENT {
                continue;
            }
            let name = d
                .frames
                .get(leaf as usize)
                .map(|n| n.name.as_ref())
                .unwrap_or("?");
            if !first {
                write!(f, ",")?;
            }
            first = false;
            write!(
                f,
                "{{\"ph\":\"P\",\"name\":\"{}\",\"pid\":1,\"tid\":1,\"ts\":{},\"sf\":\"{}\"}}",
                json_escape(name),
                ts,
                leaf
            )?;
        }
        write!(f, "],\"stackFrames\":{{")?;
        for (id, node) in d.frames.iter().enumerate() {
            if id != 0 {
                write!(f, ",")?;
            }
            write!(f, "\"{}\":{{\"name\":\"{}\"", id, json_escape(&node.name))?;
            if node.parent != NO_PARENT {
                write!(f, ",\"parent\":\"{}\"", node.parent)?;
            }
            write!(f, "}}")?;
        }
        write!(f, "}}}}")?;
        f.flush()
    }

    #[cfg(test)]
    pub fn sample_count(&self) -> u64 {
        self.lock_data().folded.values().sum()
    }

    #[cfg(test)]
    pub fn force_pending(&self) {
        self.sample_pending.store(true, Ordering::Relaxed);
    }
}

impl Drop for Sampler {
    fn drop(&mut self) {
        {
            let (lock, cv) = &*self.stop;
            let mut stopped = lock.lock().unwrap_or_else(|e| e.into_inner());
            *stopped = true;
            cv.notify_all();
        }
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

impl std::fmt::Debug for Sampler {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Sampler")
            .field("enabled", &self.enabled)
            .field("trace_enabled", &self.trace_enabled)
            .finish_non_exhaustive()
    }
}

fn intern_stack(d: &mut SamplerData, names: &[&str]) -> u32 {
    let mut parent = NO_PARENT;
    for &name in names {
        let name_arc: Arc<str> = Arc::from(name);
        let key = (parent, Arc::clone(&name_arc));
        parent = match d.frame_ids.get(&key) {
            Some(&id) => id,
            None => {
                let id = d.frames.len() as u32;
                d.frames.push(FrameNode {
                    name: name_arc,
                    parent,
                });
                d.frame_ids.insert(key, id);
                id
            }
        };
    }
    parent
}

fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
#[path = "cpu_tests.rs"]
mod cpu_tests;
