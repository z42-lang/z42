# GC 验证与停顿诊断

> **代码** `src/runtime/src/gc/` · `src/runtime/crates/z42-profiler/`
>
> **相关** [GC 与 safepoint 协议](gc.md) · [GC 调参与诊断旋钮](gc-tuning.md) · [堆保留诊断](heap-diagnostics.md)

用压力测试复现回收边界问题，用停顿统计定位长尾，用堆快照对照分配和存活规模。需要追踪对象被哪条根路径保留时，见 [堆保留诊断](heap-diagnostics.md)。

## 压力测试

Random-workload stress driver on top of the C1 validator. Hand-rolled
xorshift64 PRNG（self-contained, no crate dep），每个 test 用固定 seed
+ 2000 iters 默认。每次 `force_collect` op 后 C1 invariant 自动验证。
失败的 panic message 嵌入 seed + iter index + op，便于复现。

**3 个 tests** (in `heap_tests/stress.rs`，其中 mode-switching 那条目前 `#[ignore]`):

| Test | Mode | Seed | 默认 iters |
|------|------|------|-----------|
| `stress_seeded_stw_short` | StwMarkSweep | 42 | 2000 |
| `stress_seeded_generational_short` | GenerationalMarkSweep | 0xC0DE | 2000 |
| `stress_seeded_mode_switching_short` | 全部循环 | 0xBEEF | 3000 |

**9 op 类型** + weighted distribution：alloc_object / alloc_array
(~30%)、field/array writes (~25%，60% heap-ref → 触发 barrier)、
pin/unpin (~25%)、force_collect (~5%)、set_mode (~5% in
mode-switching test only).

**Bounded pool**：state.objects capped 200 entries 防 OOM；
ForceCollect 后用 `iterate_live_objects` 重建 state.objects（pre
mark-sweep contract: Rust-local Values 不是 roots → unpinned 在
collect 后失效；重建后续 ops 不触碰 stale handles）。

**Reproducible failure replay**：

```bash
# Replay specific seed
Z42_STRESS_SEED=12345 cargo test --lib stress_seeded_stw_short

# Longer local run (10x iters)
Z42_STRESS_ITERS=20000 cargo test --lib gc::heap::heap_tests::stress
```

**Coverage gates**：每个 test 完成后 assert min op counts (≥100 allocs,
≥100 writes, ≥50 pins, ≥50 collects)，防止 op weights drift 导致
silent regression。

**价值**：stress 能抓到周期外残留的 mark 状态破坏 STW mark_phase 的 "clean slate" 假设一类缺陷
（trace_children 漏 mark 子节点 → 子节点被 swept → 下次 collect 经过 slot 触发
use-after-finalize panic）；STW 入口因此开新 epoch 并防御性清空 `mark_queue`。

**cost 实测**：stress tests 总耗时 < 1s in debug (cargo test)。
2000 iters × O(几十次 collect with O(N) validator) × O(state ops) =
几十毫秒。可接受。

## 停顿直方图

每次 collect 测量的 `pause_us` 逐事件只对挂了 `GcObserver` 的 host
可见；为提供"过去 10000 次 collect 的 p95 是多少 / generational
比 stw 是不是真的更短"这种聚合视角，`Heap` 自维护一个
**固定 8 桶对数直方图** + min / max / total / count，每次
`collect_cycles` / `collect_cycles_with_vm`（generational
arm）/ `force_collect` 末尾、`AfterCollect` event 前
调一次 `record(pause_us)`。

桶边界（半开区间 `[lower, upper)`，微秒）：

| i | 范围                       |
|---|----------------------------|
| 0 | `[0, 10) µs`               |
| 1 | `[10, 100) µs`             |
| 2 | `[100 µs, 1 ms)`           |
| 3 | `[1, 10) ms`               |
| 4 | `[10, 100) ms`             |
| 5 | `[100 ms, 1 s)`            |
| 6 | `[1, 10) s`                |
| 7 | `[10 s, ∞)` (catastrophic) |

**从 script 端读取**：

```z42
using Std;

long[] buckets = GC.PauseHistogram();      // 8 elements
long[] raw     = GC.PauseStatsRaw();       // [min, max, total, count]
long count     = raw[3];
if (count == 0) {
    // No collect recorded yet — min_us is u64::MAX sentinel; skip.
}
```

**对比不同 GcMode** —— 直方图跨 mode 切换累积（不重置）。Diff
模式间分布：

```z42
long[] before = GC.PauseHistogram();
GC.Collect();                              // warm up new mode
// ... 若干 collect ...
long[] after = GC.PauseHistogram();
// after[i] - before[i] 是新 mode 下该桶的新增 collect 计数
```

**O(1) record 成本**：bucket lookup 是 7 个比较的 unrolled loop，
加上一次 `Mutex<PauseHistogram>` lock + 4 saturating add。每次
collect 已经是 µs–ms 级别，多这 ~ns 级别 overhead 可忽略。Mutex
没替成 atomic — record 一次/collect 不在热路径，Mutex 简化保留。

**Empty sentinel**：`min_us = u64::MAX` when `count == 0`，区分
"没 collect 过" 与 "0 µs collect"（sub-µs collect round 到 0 是
valid）。Script 端 / 消费端先检 `count == 0` 再读 `min_us`。

**局限**：

- 固定 8 桶：用户读 p50/p95/p99 时只能粗略到桶（"p95 落在
  [10, 100) ms"），不是精确分位数
- 单一直方图聚合所有 mode：要 per-mode 比较只能 diff before/after
  `set_mode`
- 无 SLA hook：不能 "pause > 100ms 时 log warning"

### 滚动窗口

为补足 cumulative 直方图不滚动的局限，`PauseHistogram` 也维护一个
**rolling FIFO window**（`VecDeque<u64>`，容量默认 1024，env
`Z42_GC_PAUSE_WINDOW` 覆盖 clamp 到 `[1, 65536]`）。每次
`record(pause_us)` 在 push_back 时若 deque 已满则先 pop_front
最老样本 → 总保留最近 N 次。

**从 script 端读取**：

```z42
using Std;

long cap = GC.PauseWindowCapacity();   // e.g. 1024
long[] recent = GC.RecentPauses();      // 最近 cap 次，oldest first
long mostRecent = recent[recent.Length - 1];
// → 自己算 p50/p95/p99 over window
```

**用途**：长跑 server 监控近期 pause 趋势 —
cumulative histogram 把"过去几周 30 万次 collect"全平摊，单一 spike
看不出来；rolling window 让你看清"最近 1000 次"分布。Script 端
diff `RecentPauses()` 与上次调用结果也能算 incremental
（"过去 1 分钟新增的 pause 都长啥样"）。

## 导出堆快照

`Std.GC.WriteHeapSnapshot(path)` 把当前堆的对象引用图导出到 `path`
指定的文件，使用 V8 `.heapsnapshot` JSON 格式。Chrome DevTools
(Memory → Load)、[speedscope](https://www.speedscope.app)、
[heapviewer.com](https://heapviewer.com) 都能直接打开。

诊断层在一个 VM 暂停窗口内将堆视图交给
`crates/z42-profiler/src/profiler/heap/snapshot.rs`。采集保留增量 GC 的存活筛选，
直接从该窗口内的对象、数组和宿主 pin 根构建图。

```
pass 1: iterate_live_objects → assign V8 node ids (odd 2k+1), emit NodeRecs
pass 2: for each node, read field / array references → emit Property / Element EdgeRecs
pass 3: for_each_root（pinned roots 与强句柄的目标，与回收同一个根集）→ emit Shortcut edges from synthetic root (id=0)
```

**节点 / 边类型映射**：

| z42 来源 | V8 节点 / 边类型 | name 字段 |
|----------|------------------|-----------|
| `Value::Object(gc)` | node `object` (3) | `TypeDesc.name` |
| `Value::Array(gc)` | node `array` (1) | `"Array[{len}]"` |
| pinned roots 集合 | node `synthetic` (9) | `"(GC roots)"` |
| object slot `i` → obj | edge `property` (2) | string of `fields[i].name` |
| array elem `i` → obj | edge `element` (1) | 数字下标 `i` |
| root → obj | edge `shortcut` (5) | empty string |

**从 script 端使用**：

```z42
using Std;

long bytes = GC.WriteHeapSnapshot("/tmp/snap.heapsnapshot");
// → bytes 是写入的 JSON 字节数
// → 文件用 Chrome DevTools Memory → Load 直接打开
```

**V8 JSON 形状**：nodes 是 flat `[type, name, id, self_size, edge_count,
trace_node_id, detachedness, ...]` 每 node 7 字段；edges 是 flat
`[type, name_or_index, to_node, ...]` 每 edge 3 字段；string-table
dedup；`trace_function_infos` / `trace_tree` / `samples` / `locations`
v1 输出空数组。10 MB heap → 约 30 MB snapshot 文件（V8 char-count
overhead 内）。

**序列化实现**：

profiler 返回只持有自有节点、边和名称的写出操作。诊断层结束 GC 暂停，
将调用线程标记为 native 等待，再通过 `serialize_v8_heapsnapshot_to`
流式写入 `BufWriter<File>`。其他线程可在写出期间继续运行和回收。
`serialize_v8_heapsnapshot(&snap) -> String` 作为薄包装（`Vec<u8>`
驱动流式路径）供测试和内存场景使用，输出字节完全相同。

**局限**：

- 不输出 allocation-site stack trace（需要 IR `alloc_site_id`，依赖下面的 B4）
- WeakRef 不出现在 graph（避免与 retention 混淆）；后续可加 `EdgeType::Weak`
- 不预算 dominator tree（DevTools 自己算）；server-side 预算可加速
