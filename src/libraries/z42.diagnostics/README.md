# z42.diagnostics

## 职责
`Std.Diagnostics` 命名空间——运行时可观测性 stdlib。三个面：**日志门面**（`Log`，level filter，
输出 stderr）、**堆保留诊断**（`Heap`，「某对象为什么活着 / 被谁钉住」反向图查询）、**运行时计数**
（`RuntimeStats.Counters()`，把 VM 的 counter + 堆派生快照暴露给 z42 脚本）。

**不包含**：日志 sink 路由（文件 / syslog / OTel）、JSON 日志格式化、async / batch buffering；
完整引用链（堆诊断 L3）；并发探针 / 采样 profiler。

## 功能索引
公开 API 的完整签名见 [reference 包页](../../../docs/reference/src/stdlib/diagnostics.md)（由源码 doc 注释生成）。

| 功能 | 入口 / 文件 |
|------|-----------|
| 全局日志（TRACE…ERROR + level filter + logfmt 字段） | `Log.z42` 的 `Log.Info(...)` / `Log.*(msg, LogFields)` |
| 结构化日志字段（固定单行键，值中的引号、反斜线和 CR、LF 自动转义） | `LogFields.z42` 的 `.Add(k, v)` |
| 堆直接引用者查询（L1） | `Heap.z42` 的 `Heap.DirectReferrers(obj) → Retainer[]` |
| 堆保留根查询（L2，类别级 GC 根） | `Heap.z42` 的 `Heap.RetainingRoots(obj) → RootRef[]` |
| 运行时计数快照暴露给脚本 | `RuntimeStats.z42` 的 `RuntimeStats.Counters() → RuntimeCounters` |

## 基础用法

```z42
using Std.Diagnostics;

// 日志
Log.SetMinLevel(LogLevel.DEBUG);              // 默认 INFO
Log.Info("server ready on port " + port.ToString());

// 堆保留诊断（诊断非热路径，每次查询先触发一次 full GC）
Retainer[] refs = Heap.DirectReferrers(suspect);
RootRef[]  roots = Heap.RetainingRoots(suspect);

// 运行时计数（脚本自省 alloc / GC / 异常 / JIT 开销，无需外部 scrape stderr JSON）
RuntimeCounters c = RuntimeStats.Counters();
Console.WriteLine("allocations so far: " + c.Allocations.ToString());
```

## 服务示例

[service-log](../../../examples/stdlib/cli/service-log/src/Service.z42) 在应用层组合配置与输出。默认最低等级为 `info`。程序依次读取 [TOML 文件](../../../examples/stdlib/cli/service-log/service.toml) 的 `level`、非空环境变量 `SERVICE_LOG_LEVEL` 和命令行第二个参数，后一项覆盖前一项。取值为小写 `trace`、`debug`、`info`、`warn` 或 `error`。各层都要合法，配置错误以状态码 2 退出。

在仓库根目录运行。配置文件将最低等级设为 `warn`，显式指定 `info` 可看到一条请求日志。

```sh
sample=examples/stdlib/cli/service-log
z42 run "$sample" --example service -- "$sample/service.toml" info
z42 test "$sample" --release
z42 bench "$sample" --release
```

默认输出沿用 `Log.Info` 的 stderr。自定义输出见[注入 TextWriter 的测试](../../../examples/stdlib/cli/service-log/tests/service_tests.z42)。多个线程应共享同一 `Service` 实例。调用方负责关闭写入器，写入失败和同线程重入异常直接传给调用方。

## 如何测试验证

```bash
xtask test stdlib z42.diagnostics    # 本库全部 [Test]（log / runtime counters）
```

RuntimeStats.Counters 的投影单测（Rust 侧 append-only 注册）：`cargo test --manifest-path
src/runtime/Cargo.toml --release --lib diagnostics`。

## 关联文档
- 日志 API 参考：`docs/reference/src/stdlib/diagnostics.md`
- 运行时计数暴露机制：`docs/internals/src/runtime/diagnostics-design.md` §5
- 计数来源（VM 侧）：`src/runtime/src/diagnostics/counters.rs`（`RuntimeCounters`/`ProfileSnapshot`）、
  `src/runtime/src/corelib/core/diagnostics.rs`（`__diag_counters` builtin）

## 核心文件
| 文件 | 职责 |
|------|------|
| `src/LogLevel.z42` | `LogLevel` static — TRACE/DEBUG/INFO/WARN/ERROR 常量 + `Name(int)` |
| `src/Log.z42` | `Log` static — `Trace/Debug/Info/Warn/Error/SetMinLevel/GetMinLevel/IsEnabled` + 每 level 一个 `(msg, LogFields)` 重载 |
| `src/LogFields.z42` | `LogFields` builder — chainable `.Add(key, value)` → logfmt 后缀（自动 escape）|
| `src/Heap.z42` | `Heap` static — `DirectReferrers`（L1）/ `RetainingRoots`（L2）堆反向图查询 |
| `src/Retainer.z42` / `src/RootRef.z42` / `src/RootKind.z42` | 堆诊断结果对象（VM-written）|
| `src/RuntimeStats.z42` | `RuntimeStats` static — `Counters()` 运行时计数快照入口（`[Native("__diag_counters")]`）|
| `src/RuntimeCounters.z42` | `Counters()` 返回类型 — 11 只读 auto-property（7 counter + allocations + 3 分代 GC）|

## 依赖关系
`z42.core`（基础类型 + `Std.Time` 的 ISO8601 时间戳）+ `z42.io`（`Ansi` 颜色）；输出走 core 的 `ConsoleError`。
