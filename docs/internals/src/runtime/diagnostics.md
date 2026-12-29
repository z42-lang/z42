# 诊断与性能分析（Diagnostics & Profiling）

> 本页讲 z42 VM 运行时**观测面**的实现机制：计数器面、并发探针、以及 safepoint **采样 profiler**
> （z42 函数火焰图 + perfetto 采样 trace）。目标是让接手者不必读大量源码即可理解「为什么这样设计」。
> 完整设计蓝图（含尚未实施的 span/事件流）见 [`docs/internals/src/runtime/diagnostics-design.md`](diagnostics-design.md)。

脚本性能分析由下列层次构成，全部**格式中立**（无 zbc/zpkg bump）：

| 层 | 内容 | 落点 |
|------|------|------|
| P0 | `xtask profile` CLI + `z42vm --print-stats-on-exit --stats-format=json` | `scripts/src/profile/profile.z42`、`diagnostics/counters.rs` |
| P1a | `ProfileSnapshot`：counter 快照 + 堆派生 allocations + GC 分代 | `diagnostics/counters.rs`、`gc/types.rs` |
| P1b | 并发探针：safepoint park 直方图（常开）+ 用户锁争用（feature-gated）| `threads/safepoint.rs`、`corelib/core/monitor.rs` |
| P1c | `Std.Diagnostics.RuntimeStats.Counters()` 暴露给 z42 脚本 | `corelib/core/diagnostics.rs`、`z42.diagnostics` |
| **P2** | **safepoint 采样 profiler：z42 火焰图 + perfetto 采样 trace** | **`crates/z42-profiler/src/cpu.rs`** |

---

## 1. 观测面总览（两层成本模型）

z42 的观测遵循**两层成本**原则（design §6）：

1. **常开、原子成本**：计数器（`RuntimeCounters`：builtin/native calls、JIT 编译、异常流量）、
   GC 堆统计（`HeapStats`：allocations、分代 minor/major、reclaimed bytes）、park 直方图。
   每个计数点是一次 `Relaxed` atomic add。计数器每个 `VmContext`（即每个线程）一份，各线程只写自己的
   缓存行、互不争用，快照时汇总（已销毁的 context 的计数并入 `VmCore.diagnostics.counters`）。代价不是零：
   `builtin_calls` 在**每次** builtin 调用上加一次（`exec::call::builtins::exec_builtin*`，这是热路径）；其余计数点在
   native 调用、异常、JIT 编译、GC 暂停这类本来就慢的路径上。`emit_runtime_event` 在没有观察者时只执行一次 relaxed load。
   解释器和 JIT 通过闭包提供事件内容，因此无需为无人订阅的事件构造字符串。
   VM 装配向加载器提供发布模块事件的入口。加载器在释放加载锁后调用，观察者回调在注册表锁外执行。
2. **opt-in、按需 gate**：用户锁争用（编译期 `profile-contention` feature，默认编译掉）、
   **采样 profiler**（运行时 `Z42_SAMPLE_HZ` flag，默认无线程无开销）。

退出时 `diagnostics/exit_report.rs` 把计数器、堆统计和并发探针合成一条 `ProfileSnapshot`。
`--stats=json` 将单行 JSON 写到 stderr，供 `xtask profile` 读取。
其中 `used_bytes` 是堆的存活量估计，`committed_bytes` 是已计入的堆内存。
`pooled_bytes` 表示其中可复用的空 chunk，`occupied_bytes` 表示池外已提交字节。比较进程 RSS 时，使用操作系统采样与这些堆指标对照。
报告配置和发出状态归 VM。一次性入口结束或托管 `Environment.Exit` 先报告当前 VM，同一 VM 的 worker 共用一次报告。
独立或嵌套运行各自管理报告。采样输出路径来自进程配置，使用同一路径的写入串行完成，后完成的报告覆盖之前的文件。

### 退出时的联合内存报告

启用 `--stats=json` 后，退出路径在原有单行对象末尾追加下列观测值，保留 `z42vm_counters` 标识。
文本报告使用相同的键。没有开启统计时，不读取这些额外的表和队列，也不分配报告字符串。
这些扩展只出现在退出报告中，Rust 的 `ProfileSnapshot` 和托管的 `RuntimeStats.Counters()` 保持原样。

| 来源 | 字段与单位 | 取值与生命周期 |
|---|---|---|
| `HeapStats` | `used_bytes`、`committed_bytes`、`pooled_bytes`、`occupied_bytes`（字节），`roots_pinned`（个） | 当前堆估算值与固定根数。池内和池外字节合计等于已提交字节，存活量不能再加入合计。 |
| `Heap::worklist_usage` | `gc_remembered_entries`、`gc_mark_entries`、`gc_satb_entries`（项）与对应的 `gc_remembered_capacity_bytes`、`gc_mark_capacity_bytes`、`gc_satb_capacity_bytes`（字节） | 采样时各向量的长度、容量乘元素大小。清空后容量可能保留。收集器临时移走的缓冲区、元素引用的对象及分配器开销不计入。 |
| `TaskRuntime` | `task_records`、`task_scopes`、`cancel_nodes`、`wait_slots`（条） | 未编入 `interp` 时四项均不可用。表中当前记录数，含尚未清理的终态记录。导出令牌可在所有者释放后保留取消节点。这里没有统计散列表的字节容量。 |
| `ThreadMetadataState` | `type_lookup`、`fn_lookup`、`subclass`、`inst_isa`、`array_elem`、`type_param_elem`、`elem_mode` 七个前缀各带 `_entries` 和 `_capacity` | 仅统计发出报告的执行上下文。每张表独立尝试加锁，一次读取条目数与无需再分配即可容纳的总条目数。遇忙时该表两项同时缺失。容量单位为条，不包含固定槽缓存，不能换算为实际字节或跨线程相加估算 VM 总量。 |
| `TypeTable` | `registered_type_ids`（个） | 该 VM 已注册的不同类型 ID 数。仅在可卸载上下文中持有的模块不在此表中，卸载效果需单独验证。 |
| `RuntimeCounters` | `jit_methods_compiled`（次）、`jit_compile_us_total`（微秒） | 随 VM 累计。普通入口、异步恢复入口与 OSR 编译成功均计入次数与锁内编译耗时。锁等待需专门测量。 |
| 暂无测量来源 | `metadata_bytes`、`jit_code_page_bytes`、`process_rss_bytes`（字节） | 固定为 JSON `null`，文本为 `unavailable`。进程 RSS 可在外部采样，减去堆统计无法精确得到原生分配量，共享页也不能按 VM 重复累加。 |

读数不会重置状态。新 VM 独立计数。各队列、各表分片依次尝试加锁，遇忙时整个对应指标缺失，
用与上表相同的缺失标记，零表示成功测得空值。报告没有冻结其他线程，跨分片甚至同一行内各字段都可能有时间差。
比较压力前后时，保持 VM 配置和退出时点一致，分开看累计量、当前项数和保留容量。


---

可选 z42-profiler 提供分析算法。VM 装配在发布前调用 diagnostics 准备已开启的采样。堆快照、直接引用及保活根查询通过 diagnostics 按需准备同一个后端。组件层负责绑定和校验。堆引用查询由 diagnostics 暂停 mutator 并执行，托管内建将结果转换为返回对象和异常。

V8 堆快照在暂停窗口内生成自有图数据，恢复 VM 后序列化并写入文件。文件写入期间，调用线程处于 native 等待。

Rust 宿主通过 diagnostics 的功能入口查询或准备 profiler、写堆快照。宿主根直接导出这些函数。写快照的内部入口区分后端不可用和文件写入错误，托管内建据此映射异常。

### 崩溃报告

CLI 在配置解析后请求安装崩溃报告。`composition` 通过 `diagnostics::install_panic_report` 将生效的 `crash-dir` 传给 Rust panic hook，再安装致命信号报告。hook 先调用先前安装的处理器，再将 panic 位置、消息和 Rust 回溯写入 stderr，并按配置保存同一份报告。安装进程级 hook 的时机由 CLI 决定。

POSIX 致命信号由 diagnostics 的信号处理器通过 PAL 报告。native shim 捕获的 panic 则经 `interop` 转发到调用线程的 Tier 1 错误槽，C 调用方用 `z42_type_last_error()` 读取。崩溃报告的输出示例见[调试与运行时诊断](../devinfra/debugging.md)。

## 调试符号与离线符号化

默认（`Z42_DEBUG_SYMBOLS=auto`）按路径加载独立 zbc 或 packed zpkg 时，加载器探测同名 `.zsym`。设置 `Z42_DEBUG_SYMBOLS=off` 可跳过探测。本地文件只记录路径，无法提供本地路径的 VFS 则预读字节。

`LazySidecar` 按需分别解析并缓存行表和局部变量表。独立 zbc 校验构建标识和函数数目。packed 包只解码查询命中的模块的对应表，并校验构建标识、模块命名空间和函数数目。缺少符号或校验失败不影响执行。indexed 包从各独立的 zbc 读取调试记录。

有行表时，堆栈带源码位置。没有行表而帧带字节码位置时，堆栈用 `+0x<offset>` 标识位置，编码为 `(block << 16) | instr`。工具可用独立保存的 `.zsym` 按帧键和偏移恢复位置。[命令参考](https://z42-lang.github.io/z42/reference/toolchain/cli-z42c-z42b.html#z42d-symbolicate)

配对和调试段的编码见 [zpkg 包格式](../formats/zpkg.md#mdbg--调试信息仅-sidecar)。加载器在 `loader/package/decode.rs` 关联符号，`z42-zpkg` 的 `reader/sidecar.rs` 负责解析与配对。

## 2. Safepoint 采样 profiler（P2）—— 核心

### 2.1 动机

`xtask profile --cpu` 的 **samply**（native）层给的是 **Rust / JIT machine** 栈。对「哪个 **z42
函数**吃 CPU」很不直观——JIT code 是 mangled machine frame、interp 全在 dispatch loop 里。采样 profiler 补上按
**z42 源函数**聚合的采样火焰图：`Main;foo;bar` 这样的 z42 调用栈 + 采样计数。

### 2.2 机制：复用协作式 safepoint（零信号 / 零 ptrace）

z42 的 GC 是**协作式 safepoint**：每个 mutator 在 backward-branch / call 处调 `check_safepoint`，
经 throttle（默认 ~1/1024）后偶尔进 `check_safepoint_slow` 检查 GC 相位。采样**复用**这个已有轮询——
不引信号处理器（async-signal-safe 限制多）、不 ptrace（跨平台 + 权限麻烦）：

```mermaid
flowchart TD
    T["后台定时线程<br/>(Z42_SAMPLE_HZ 设才 spawn)"] -->|"sleep(1000/hz ms)<br/>只置 flag"| F["sample_pending = true"]
    M["mutator 热执行"] -->|"每 backedge/call"| CS["check_safepoint<br/>(throttle ~1/1024)"]
    CS -->|"偶尔慢路径"| CSS["check_safepoint_slow<br/>(Idle 末)"]
    CSS -->|"sampler.enabled()?<br/>一次 atomic load"| G{"enabled?"}
    G -->|否 (默认)| X["返回，零额外成本"]
    G -->|是| SW{"sample_pending.swap(false)?"}
    SW -->|false| X
    SW -->|true| SN["组件桥返回当前线程帧名<br/>→ folded 'Main;foo;bar'"]
    SN --> ACC["accum.folded[folded] += 1<br/>(+ trace: intern 帧树 + push (ts,leaf))"]
    EX["退出 (app.rs)"] --> FL["flush_folded → .folded (火焰图)<br/>flush_trace → chrome JSON (perfetto)"]
```

**关键决策**：

- **后台定时线程给时间比例采样**（D2）：`sleep(1000/hz)` 置 flag → 样本按墙钟均匀 → **时间比例**火焰图
  （标准语义）。备选「每 K 次 safepoint 采一次」是执行密度采样，语义不如时间比例直观。
- **默认关 = 运行时 flag gate，非 cargo feature**（D3）：采样检查落在**已 throttle** 的 slow path，
  只多一次 `sampler.enabled()` atomic load；`Z42_SAMPLE_HZ` 未设时无后台线程、flag 永不置 → **零成本**。
  （区别于 P1b 锁争用探针在**每次 lock acquire**、故需编译期 feature gate。）
- **累加器 = `Mutex<HashMap<folded, u64>>`**（D4）：采样点持栈快照拼 folded 字符串自增；争用极低
  （~kHz 采样、每次 µs 级）。v1 **全局一张图**（多线程栈混在一起）；per-thread 分轨 Deferred。
- **采样偏差**（D1，记 Deferred）：只在 safepoint 采 → JIT 内联段 / 无 safepoint 的紧循环采不到。

### 2.3 两路输出，一次采样

采样点除累加 folded 计数外，若 `Z42_TRACE_OUT` 设，再用**同一次栈快照**记一条 `(ts_us, leaf_frame_id)`：

- **folded → 火焰图**：`flush_folded` 按 count 降序写 `frame1;frame2 <count>` 每行（inferno /
  flamegraph.pl 标准输入）。`inferno-flamegraph` 渲成 SVG。
- **(ts, 栈) → perfetto/chrome trace**：`flush_trace` 写 chrome legacy JSON。

### 2.4 perfetto trace 是**采样型**（非 span 埋点）

chrome/perfetto trace 常见于「每帧 enter/exit 精确计时」的 **span 埋点**——那需要给每次调用插桩、
违反默认零成本、且依赖 design §4.2 尚未实施的 span 基建。z42 的 perfetto 输出**绕开**它：chrome trace
格式**原生支持采样** profiling（`ph:"P"` sample 事件 + `stackFrames` 帧树），故用同一次采样的栈快照
即可，零额外热路径成本。

```json
{ "traceEvents": [ {"ph":"P","name":"bar","pid":1,"tid":1,"ts":100,"sf":"2"}, … ],
  "stackFrames": { "0":{"name":"Main"}, "1":{"name":"foo","parent":"0"},
                   "2":{"name":"bar","parent":"1"} } }
```

`stackFrames` 是**增量 intern** 的帧树：每层用 `(parent_id, name)` 去重，共享前缀（如 `Main;foo`）只存一份；
`ph:"P"` 样本引用叶帧 id。perfetto UI（<https://ui.perfetto.dev>）直接 import 渲成**采样火焰图 over time**。
时间线继承 2.2 的采样偏差，不额外引入开销。内存有 `MAX_TRACE_SAMPLES`（10M）兜底，超出停止记 trace
样本（folded 仍完整）并一次性 stderr 警告。

### 2.5 env knobs

| knob | 作用 | 默认 |
|------|------|------|
| `Z42_SAMPLE_HZ` | 采样频率（Hz，≥1 开启）；`0`/非法 → 关 + 警告 | unset = 关（零成本）|
| `Z42_SAMPLE_OUT` | folded 输出路径 | `z42-samples.folded`（仅采样开时写）|
| `Z42_TRACE_OUT` | chrome/perfetto trace 路径；设了才记时间线 | unset = 不写 trace |

`xtask profile --cpu <script>` 两层都跑：samply（native）+ 用 `Z42_SAMPLE_HZ=4000`(+`Z42_TRACE_OUT`)
跑一遍 → `inferno-flamegraph` 渲 SVG（缺则留 `.folded` + 安装提示）+ perfetto trace 产物（镜像 `--heap`
的 dhat 产物模式；缺工具永不让 profile 失败）。

---

## 3. 并发探针（P1b）与计数暴露（P1c）速览

- **park 直方图**（常开）：`VmCore.diagnostics.park_histogram` 在 `threads::safepoint::park_until_idle` 计时——只 GC 暂停
  slow path 跑，热 `check_safepoint` 零成本。surface `park_count`/`park_us_total`/`park_max_us`。
- **用户锁争用**（`profile-contention` feature）：`Std.Threading.Mutex`/`RwLock` 都建在 `Monitor` 上
  （`corelib/core/monitor.rs`），`enter` 确认被别的线程持有后由私有的 `ContentionProbe` 计一次争用并计时
  「自旋 + park 等待」整段 → `lock_contentions`/`lock_wait_us`；默认构建下探针是零大小类型，两个调用内联成空。
- **`Std.Diagnostics.RuntimeStats.Counters()`**：11 只读属性（7 counter + allocations + 3 分代）暴露给 z42
  脚本；backing `__diag_counters` builtin 按名投影。**注意命名**：新 stdlib 简名须先 grep `src/libraries/`
  确认不撞 prelude（尤 `z42.core`）——冲突可能不报编译错，而在 inline 语境**静默误绑 Null**（P1c 大坑）。

---

## 4. 交叉引用

- 设计蓝图（含 span/事件流/统一总线的未实施部分）：[`docs/internals/src/runtime/diagnostics-design.md`](diagnostics-design.md)
- 堆保留诊断（whyRetained）：[heap-diagnostics.md](heap-diagnostics.md)
- safepoint 与 GC 暂停机制见 [GC](gc.md)。
- interp/JIT 语义单一真相源：[interp-jit-semantics.md](interp-jit-semantics.md)
