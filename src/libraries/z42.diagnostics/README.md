# z42.diagnostics

## 职责
`Std.Diagnostics` 提供**日志门面**（`Log`，等级过滤、任务局部字段、文本或逐行 JSON 输出）、**堆保留诊断**（`Heap`，「某对象为什么活着 / 被谁钉住」反向图查询）、**运行时计数**
（`RuntimeStats.Counters()`，把 VM 的 counter + 堆派生快照暴露给 z42 脚本）。

**不包含**后台批量写入、日志轮转、远程导出、并发探针或采样 profiler。

## 功能索引
公开 API 的完整签名见 [reference 包页](https://z42-lang.github.io/z42/reference/stdlib/diagnostics.html)（由源码 doc 注释生成）。

| 功能 | 入口 / 文件 |
|------|-----------|
| 日志（全局等级过滤，默认写 stderr） | `Log.z42` 的 `Log.Info(...)` / `Log.*(msg, LogFields)` |
| 请求编号与作用域字段 | `Log.WithRequestId`、`Log.RequestId`、`Log.WithFields`、`LogFields.Add` |
| 注入文本或 JSON 输出 | `Log.WithSink`、`LogSink.Text`、`LogSink.Json` |
| 堆直接引用者查询（L1） | `Heap.z42` 的 `Heap.DirectReferrers(obj) → Retainer[]` |
| 堆保留根查询（L2，类别级 GC 根） | `Heap.z42` 的 `Heap.RetainingRoots(obj) → RootRef[]` |
| 从根到对象或数组的强引用链 | `Heap.GetRetentionReport(weak) → RetentionReport` |
| 可卸载上下文状态与强引用链报告 | `Heap.GetUnloadDiagnostics(id)` / `Heap.GetUnloadReport(id)` |
| 运行时计数快照暴露给脚本 | `RuntimeStats.z42` 的 `RuntimeStats.Counters() → RuntimeCounters` |

## 基础用法

```z42
using Std.Diagnostics;

// 日志
Log.SetMinLevel(LogLevel.Debug);              // 默认 INFO
Log.Info("server ready on port " + port.ToString());

// 堆保留诊断（诊断非热路径，每次查询先触发一次 full GC）
Retainer[] refs = Heap.DirectReferrers(suspect);
RootRef[]  roots = Heap.RetainingRoots(suspect);

// 运行时计数（脚本自省 alloc / GC / 异常 / JIT 开销，无需外部 scrape stderr JSON）
RuntimeCounters c = RuntimeStats.Counters();
Console.WriteLine("allocations so far: " + c.Allocations.ToString());
```

## 定位对象为什么还活着

在创建目标时用 `WeakHandle.MakeWeak(target)` 记录弱句柄。让创建函数返回后再查询，
避免局部变量本身成为栈根。下面的 `weak` 是保存下来的句柄。

```z42
var report = Heap.GetRetentionReport(weak);
foreach (var path in report.Paths) {
    foreach (var step in path.Steps) {
        Console.WriteLine(step.Kind + " " + step.Name);
    }
}
```

查询暂停 VM，从 GC 根沿强引用搜索，不强制 GC，也不需要 profiler。
每个来源保留一条最短路径，默认最多 16 条、100000 个节点。两个预算都必须为正。
`IsTruncated` 表示预算不足，不能据此断定已无强引用。目标已回收和目标不可达都会返回空路径。
报告只保存快照，`FieldName` 和 `ArrayIndex` 可以直接定位字段和元素。
查询不会替调用者清理引用，保留报告本身也不会阻止回收。

## 服务示例

文本和 JSON 输出按插入顺序遍历字段，重复键使用最后给出的值并保留首次出现的位置。文本输出只对含特殊字符的消息和字段值执行替换。每条记录连同行尾只调用一次目标写入器。

使用 `using var` 绑定日志上下文时，需导入 `Std.Diagnostics` 和 `Std.Threading`。请求编号由应用生成或验证，子任务继承创建时的字段和输出设置。

[service-log](../../../examples/stdlib/cli/service-log/src/Service.z42) 在应用层组合配置与输出。默认最低等级为 `info`。程序依次读取 [TOML 文件](../../../examples/stdlib/cli/service-log/service.toml) 的 `level`、非空环境变量 `SERVICE_LOG_LEVEL` 和命令行第二个参数，后一项覆盖前一项。取值为小写 `trace`、`debug`、`info`、`warn` 或 `error`。各层都要合法，配置错误以状态码 2 退出。

在仓库根目录运行。配置文件将最低等级设为 `warn`，显式指定 `info` 可看到一条请求日志。

```sh
sample=examples/stdlib/cli/service-log
z42 run "$sample" --example service -- "$sample/service.toml" info
z42 test "$sample" --release
z42 bench "$sample" --release
```

示例通过 `Log.WithRequestId` 绑定 `request_id`，默认写 stderr。自定义输出见[注入 TextWriter 的测试](../../../examples/stdlib/cli/service-log/tests/service_tests.z42)。多个线程应共享同一 `LogSink` 实例，示例将它保存在 `Service` 内。调用方负责关闭写入器，写入失败和同线程重入异常直接传给调用方。

## 如何测试验证

```bash
xtask test stdlib z42.diagnostics    # 本库全部 [Test]（log / runtime counters）
xtask bench stdlib z42.diagnostics   # 等级过滤、文本和 JSON 日志
```

RuntimeStats.Counters 的投影单测（Rust 侧 append-only 注册）：`cargo test --manifest-path
src/runtime/Cargo.toml --release --lib diagnostics`。

## 关联文档
- 日志 API 参考：[diagnostics](https://z42-lang.github.io/z42/reference/stdlib/diagnostics.html)
- 运行时计数暴露机制：`docs/internals/src/runtime/diagnostics-design.md` §5
- 计数来源（VM 侧）：`src/runtime/src/diagnostics/counters.rs`（`RuntimeCounters`/`ProfileSnapshot`）、
  `src/runtime/src/corelib/core/diagnostics.rs`（`__diag_counters` builtin）

## 核心文件
| 文件 | 职责 |
|------|------|
| `src/LogLevel.z42` | `LogLevel` static — TRACE/DEBUG/INFO/WARN/ERROR 常量 + `Name(int)` |
| `src/Log.z42` | `Log` static — `Trace/Debug/Info/Warn/Error/SetMinLevel/GetMinLevel/IsEnabled` + 每 level 一个 `(msg, LogFields)` 重载 |
| `src/LogFields.z42` | `LogFields` 构建器、字段快照和文本转义 |
| `src/LogSink.z42` | 共用一个 `TextWriter`，串行写入文本或逐行 JSON |
| `src/Heap.z42` | `Heap` static — `DirectReferrers`（L1）/ `RetainingRoots`（L2）堆反向图查询及 `GetRetentionReport` 强引用链查询 |
| `src/Retainer.z42` / `src/RootRef.z42` / `src/RootKind.z42` | 堆诊断结果对象（VM-written）|
| `src/RuntimeStats.z42` | `RuntimeStats` static — `Counters()` 运行时计数快照入口（`[Native("__diag_counters")]`）|
| `src/RuntimeCounters.z42` | `Counters()` 返回类型 — 11 只读 auto-property（7 counter + allocations + 3 分代 GC）|

## 依赖关系
`z42.core` 提供时间、任务上下文和同步原语，`z42.io` 提供 `TextWriter` 和终端颜色，`z42.json` 负责 JSON 序列化。
