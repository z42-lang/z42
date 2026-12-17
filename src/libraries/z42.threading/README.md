# z42.threading — 定时与高阶并发工具库

## 职责

在 `z42.core` 核心并发原语（`Task` / `TaskScope` / `Cancellation` / `Channel<T>` / `Mutex<T>` / `RwLock<T>` / `Semaphore` / `Atomic*` / `Selector` / `Thread`）之上，提供 `Std.Threading` 命名空间的高阶并发封装：

- `Timer`：基于运行时任务调度器与单调定时器的一次性 / 周期性后台回调定时器（固定延时、不重叠，取消立即唤醒）。
- `Once`：并发安全的一次性初始化原语（`Do(Action)` / `IsCompleted`）。
- `CountdownEvent`：倒计数同步事件（`Add` / `Signal` / `Wait` / `Wait(timeoutMs)`）。
- `Barrier`：分阶段全员会合屏障（支持可选阶段收尾回调 `postPhaseAction`）。
- `Parallel`：数据并行循环（`Parallel.For` / `Parallel.ForEach<T>`，基于 `Task.Scope()` 与 `Semaphore` 限流）。

定时器的失败日志由 `z42.core` 写入 stderr，并遵循 `Std.Diagnostics.Log` 设置的进程级阈值。核心并发原语与调度机制见
[docs/internals/src/runtime/sync-primitives.md](../../../docs/internals/src/runtime/sync-primitives.md) 与 [docs/internals/src/runtime/concurrency.md](../../../docs/internals/src/runtime/concurrency.md)。

## 功能索引

公开 API 完整签名见 [reference 包页](../../../docs/reference/src/stdlib/threading.md)（由源码 `///` 生成）；核心入口为 `Std.Threading.{Timer,Once,CountdownEvent,Barrier,Parallel}`。

## 核心文件

| 文件 | 类型 | 说明 |
|------|------|------|
| `Timer.z42` | `Std.Threading.Timer` | 基于 `Task.Detach` + `Task.Delay` 的一次性与周期性后台定时器；固定延时、不重叠，取消即时唤醒 |
| `Once.z42` | `Std.Threading.Once` | 并发安全的一次性初始化原语；完成后零争用直过，异常时不标记完成 |
| `CountdownEvent.z42` | `Std.Threading.CountdownEvent` | 倒计数同步事件；计数归零广播唤醒所有等待者，支持超时与任务取消 |
| `Barrier.z42` | `Std.Threading.Barrier` | 分阶段同步屏障；全员到达后执行可选阶段回调并推进阶段号 |
| `Parallel.z42` | `Std.Threading.Parallel` | 数据并行循环 `For` / `ForEach<T>`；内置 `maxConcurrency` 限流与结构化错误传播 |

## 入口点

公开 API 的完整签名见 [reference 包页](../../../docs/reference/src/stdlib/threading.md)（由源码 doc 注释生成）。

```z42
using Std.Threading;

void RunBatch(int[] items) {
    var init = new Once();
    Parallel.For(0, items.Length, (int i) => {
        init.Do(() => { /* 一次性初始化 */ });
        items[i] = items[i] * 2;
    }, 4);
}
```

## 依赖关系

仅依赖 `z42.core`。

## 如何测试验证

```bash
xtask test stdlib z42.threading    # 本库全部 [Test]
```

## 关联文档

- 用法与规则（参考手册）：[z42.threading](../../../docs/reference/src/stdlib/threading.md)
- 设计 / 机制（实现内幕）：[标准库三层架构](../../../docs/internals/src/stdlib/architecture.md) · [包划分与 interop 归属](../../../docs/internals/src/stdlib/organization.md) · [同步原语](../../../docs/internals/src/runtime/sync-primitives.md)
