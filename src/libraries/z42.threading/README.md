# z42.threading — 线程与结构化并发库

## 职责

提供 OS 线程原语（`Thread.Start(Action) / Join() / Join(timeoutMs) / ProcessorCount() / CurrentThreadId()`）、同步内存锁（`Mutex<T>` / `RwLock<T>`）、基于 Task-aware `MonitorNative` 的异步协作原语（`Channel<T>` / `Semaphore`）、无锁原子原语（`AtomicInt` / `AtomicLong` / `AtomicBool` / `Interlocked`），以及 `AsyncRuntime2` 结构化并发任务体系（`Task` / `Task<T>` / `TaskScope` / `ScopeGuard` / `TaskLocal<T>` / `TaskPromise<T>` / 四象限组合子 / `Cancellation` & `CancellationSource` / `Selector`）。

`Mutex<T>`、`RwLock<T>`、`Channel<T>`、`Semaphore`、任务结果及 `TaskLocal<T>` 快照通过托管对象字段供 GC 追踪。原生层维护 `ExecOwner`、任务及作用域状态、`WaitSlot` 仲裁和运行中对象的 GC 根句柄。机制见
[docs/internals/src/runtime/sync-primitives.md](../../../docs/internals/src/runtime/sync-primitives.md) 与 [docs/internals/src/runtime/concurrency.md](../../../docs/internals/src/runtime/concurrency.md)。

定时器的失败日志由 `z42.core` 写入 stderr，并遵循 `Std.Diagnostics.Log` 设置的进程级阈值。

独立取消源及其令牌副本共享生命周期。即使原始源已经离开作用域，仍可查询和绑定保存的令牌。最后一个引用消失后，节点在 GC 和现有绑定清理后回收。有当前节点时，每次读取 `Cancellation.CurrentToken` 都创建一个句柄，值副本共享该句柄。最后一个副本被回收后，节点可在任务和绑定都结束时释放。只需检查是否已取消或超时时可使用 `Cancellation.IsRequested`。

## 功能索引

公开 API 完整签名见 [reference 包页](../../../docs/reference/src/stdlib/threading.md)（由源码 `///` 生成）；核心入口为 `Std.Threading.{Task,Task<T>,TaskScope,ScopeGuard,TaskStatus,TaskLocal<T>,TaskPromise<T>,TaskEachSequence<T>,Cancellation,CancellationSource,CancellationToken,Selector,Thread,Mutex<T>,RwLock<T>,Channel<T>,ChannelEnumerator<T>,Semaphore,SemaphorePermit,AtomicInt,AtomicLong,AtomicBool,Interlocked,Timer}` 与 `Std.{ThreadException,ChannelDisconnectedException}`。

## 核心文件

| 文件 | 类型 | 说明 |
|------|------|------|
| `Task.z42` / `TaskEach.z42` | `Std.Threading.Task` / `Task<T>` / `TaskEachSequence<T>` | 任务句柄、状态查询、`ResultOr`、`Scope`/`Supervise`/`Timeout`/`Delay`/`Yield`/`RunBlocking`/`BlockOn`/`Detach` 及四象限 `WhenAll*`/`WhenAny*`/`WhenEach` 组合子 |
| `TaskScope.z42` / `ScopeGuard.z42` / `TaskStatus.z42` | `TaskScope` / `ScopeGuard` / `TaskStatus` | `[MustDispose]` 结构化并发作用域围栏与通用同步作用域守卫 |
| `TaskLocal.z42` | `Std.Threading.TaskLocal<T>` | 随任务迁移、子任务写时复制继承的局部上下文槽位（未用时零开销） |
| `TaskPromise.z42` | `Std.Threading.TaskPromise<T>` | 外部回调驱动 `Task<T>` 完成的手动承诺桥接器 |
| `Cancellation.z42` | `Cancellation` / `CancellationSource` / `CancellationToken` | 分层取消查询、外部令牌动态绑定、`Shield()` 清理屏蔽与 `Register(Action)` 回调 |
| `Selector.z42` | `Selector` / `SelectRecv<T>` / `SelectSend<T>` / `SelectTimer` | 循环内零闭包、零分配的多 `Channel` 收发与超时公平多路复用；支持 `TryWait()` 与 `Disable`/`Disarm`/`Stop` |
| `Thread.z42` | `Std.Threading.Thread` | OS 线程句柄；`Start(Action)`、`Join()`、`Join(timeoutMs)`、`Sleep(millis)`、`ProcessorCount()`、`CurrentThreadId()` |
| `ThreadException.z42` | `Std.ThreadException` | 跨线程异常封装（worker `throw` 或 Rust panic 经由 Join 透传） |
| `Mutex.z42` | `Std.Threading.Mutex<T>` | 同步排他互斥；`Lock/Read/Update/TryLock`；保护短内存临界区，不可重入 |
| `RwLock.z42` | `Std.Threading.RwLock<T>` | 同步多读单写锁；`Read/Write/Update/TryRead/TryWrite`；写者优先 |
| `Channel.z42` | `Std.Threading.Channel<T>` / `ChannelEnumerator<T>` | 异步 MPMC FIFO：无界、有界与会合；`async Send/Recv`、零分配 `TryRecv(ref T)`、`TrySend`、`Count/IsClosed/Capacity` 与异步 `foreach` |
| `Semaphore.z42` | `Std.Threading.Semaphore` / `SemaphorePermit` | 异步计数信号量；`async Wait()`/`Wait(timeoutMs)`/`Acquire()`（`[MustDispose]` 守卫）、`TryWait()`、`Release()`、`CurrentCount()` |
| `Atomic.z42` | `AtomicInt` / `AtomicLong` / `AtomicBool` / `Interlocked` | 顺序一致无锁原子原语（Load/Store/Exchange/CompareExchange/FetchAdd） |
| `Timer.z42` | `Std.Threading.Timer` | 定时器：共享最小堆等待与按需增长的回调工作线程；固定延时、不重叠，取消可唤醒 |
| `TimerScheduler.z42` / `TimerScheduler.Heap.z42` | 内部调度器 | 托管截止时间堆、通知等待、工作线程分派和回收 |
| `TimerWorker.z42` | 内部回调工作线程 | 并发回调、闲置退出与每 Timer 完成协议 |
| `ChannelDisconnectedException.z42` | `Std.ChannelDisconnectedException` | 所有 sender 关闭且队列空时 `Recv()` 抛出 |

## 入口点
公开 API 的完整签名见 [reference 包页](../../../docs/reference/src/stdlib/threading.md)（由源码 doc 注释生成）。

```z42
using Std.Threading;

// 同步 Mutex + 异步 Channel / Semaphore 与结构化并发
async void RunPipeline() {
    var counter = new Mutex<long>(0);
    counter.Lock((long v) => v + 1);
    long previous = counter.Update<long>((long v) => (v + 1, v));
    long current = counter.Read<long>((long v) => v);

    var gate = new Semaphore(1, 1);
    using var _ = await gate.Acquire();
    var ch = new Channel<long>(8);
    using var scope = Task.Scope();
    scope.Spawn(async () => {
        await ch.Send(42);
        ch.Close();
    });
    foreach (var v in ch) {
        Console.WriteLine(v);
    }
}
```

## 依赖关系

依赖 `z42.core`（异常基类 + delegate `Action` / `Func`）+ `z42.diagnostics`（`Timer` 回调异常经 `Log.Error` 记录）。

## 如何测试验证

```bash
xtask test stdlib z42.threading    # 本库全部 [Test]
```

## 关联文档

- 用法与规则（参考手册）：[z42.threading](../../../docs/reference/src/stdlib/threading.md)
- 设计 / 机制（实现内幕）：[标准库三层架构](../../../docs/internals/src/stdlib/architecture.md) · [包划分与 interop 归属](../../../docs/internals/src/stdlib/organization.md) · [同步原语](../../../docs/internals/src/runtime/sync-primitives.md)
