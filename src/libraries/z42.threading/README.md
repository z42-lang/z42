# z42.threading — 定时、状态机与高阶并发工具库

## 职责

在 `z42.core` 核心并发原语（`Task` / `TaskScope` / `Cancellation` / `Channel<T>` / `Mutex<T>` / `RwLock<T>` / `Semaphore` / `Atomic*` / `Selector` / `Thread`）之上，提供 `Std.Threading` 命名空间的高阶并发封装：

- `Timer`：实现 `IDisposable`，基于运行时任务调度器与单调定时器的一次性 / 周期性后台回调定时器（固定延时、不重叠，支持 `Stop` / `StopAndJoin` / `Dispose` 立即唤醒停止）。
- `PeriodicTimer`：实现 `IDisposable` 的无回调单消费者无漂移异步周期节拍器（`WaitForNextTick()`），支持 `int` 毫秒与 `TimeSpan` 构造，超时积压自动合并节拍，`Dispose()` 立即唤醒挂起等待并返回 `false`。
- `AsyncLazy<T>`：并发安全且支持协作挂起的惰性初始化器（`Value` / `IsValueCreated`），支持重试失败工厂与零争用快路径。
- `Watch<T>`：单值最新版本广播通道（`Send` / `Value` / `Changed` / `Close`），支持多订阅者协作挂起等待新版本通知。
- `StateMachine<TState, TEvent>`：轻量声明式有限状态机（`On` / `OnGuard` / `OnEnter` / `OnExit` / `OnAnyTransition` / `CanFire` / `TryFire` / `Fire` / `Reset`）。
- `Once`：并发安全的一次性初始化原语（`Do(Action)` / `IsCompleted`）。
- `CountdownEvent`：基于 `AtomicInt` + `AtomicReference<TaskPromise>` 的无锁倒计数同步事件（`InitialCount` / `CurrentCount` / `IsSet` / `TryAddCount` / `Add` / `Signal` / `Reset` / `Wait`）。
- `Barrier`：实现 `IDisposable` 的分阶段全员会合屏障（支持 `Action` 或 `Action<Barrier>` 阶段回调、`ParticipantsRemaining`、超时/取消安全回退与 `Dispose` 唤醒）。
- `Parallel`：`For` 与 `ForEach<T>`（数组/`List<T>` 索引快路径 + 流式 `IEnumerable<T>` 有界工作池拉取）、保序并发映射 `Map<T, TResult>` 与 OS 线程并行循环 `ForThreads`。

定时器的失败日志由 `z42.core` 写入 stderr，并遵循 `Std.Diagnostics.Log` 设置的进程级阈值。核心并发原语与调度机制见
[docs/internals/src/runtime/sync-primitives.md](../../../docs/internals/src/runtime/sync-primitives.md) 与 [docs/internals/src/runtime/concurrency.md](../../../docs/internals/src/runtime/concurrency.md)。

## 功能索引

公开 API 完整签名见 [reference 包页](https://z42-lang.github.io/z42/reference/stdlib/threading.html)（由源码 `///` 生成）；核心入口为 `Std.Threading.{Timer,PeriodicTimer,AsyncLazy,Watch,StateMachine,Once,CountdownEvent,Barrier,Parallel}`。

## 核心文件

| 文件 | 类型 | 说明 |
|------|------|------|
| `Timer.z42` | `Std.Threading.Timer` | 基于 `Task.Detach` + `Task.Sleep` 的一次性与周期性后台定时器；实现 `IDisposable` 与 `StopAndJoin` |
| `PeriodicTimer.z42` | `Std.Threading.PeriodicTimer` | 单消费者无回调异步周期节拍器；基于单调时钟消除漂移并合并积压节拍 |
| `AsyncLazy.z42` | `Std.Threading.AsyncLazy<T>` | 支持协作挂起的并发安全惰性初始化器；单次计算、结果缓存、异常可重试 |
| `Watch.z42` | `Std.Threading.Watch<T>` | 单值最新版本广播通道；支持多订阅者版本号跟踪、挂起等待与关闭通知 |
| `StateMachine.z42` | `Std.Threading.StateMachine<TState, TEvent>` | 声明式有限状态机：支持转移规则、守卫条件、状态进出钩子与全局转移监听 |
| `Once.z42` | `Std.Threading.Once` | 并发安全的一次性初始化原语；完成后零争用直过，异常时不标记完成 |
| `CountdownEvent.z42` | `Std.Threading.CountdownEvent` | 无锁 CAS 倒计数同步事件；支持 `TryAddCount`、`Reset`、超时等待与任务取消 |
| `Barrier.z42` | `Std.Threading.Barrier` | 分阶段同步屏障；支持 `Action<Barrier>` 回调、超时/取消到达回退与 `Dispose` 唤醒 |
| `Parallel.z42` | `Std.Threading.Parallel` | 有界任务工作池循环 `For` / `ForEach<T>`、并发保序映射 `Map<T, TResult>` 与 OS 线程循环 `ForThreads` |

## 入口点

公开 API 的完整签名见 [reference 包页](https://z42-lang.github.io/z42/reference/stdlib/threading.html)（由源码 doc 注释生成）。

```z42
using Std.Threading;

int[] DoubleBatch(int[] items) {
    var init = new Once();
    return Parallel.Map<int, int>(items, (int x) => {
        init.Do(() => { /* 一次性初始化 */ });
        return x * 2;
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

- 用法与规则（参考手册）：[z42.threading](https://z42-lang.github.io/z42/reference/stdlib/threading.html)
- 设计 / 机制（实现内幕）：[标准库三层架构](../../../docs/internals/src/stdlib/architecture.md) · [包划分与 interop 归属](../../../docs/internals/src/stdlib/organization.md) · [同步原语](../../../docs/internals/src/runtime/sync-primitives.md)
