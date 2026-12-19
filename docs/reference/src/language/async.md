# 异步与结构化并发

z42 采用**零函数签名染色 + 调用点 `async` / `await`** 并发模型：函数、方法与 Lambda 的声明签名一律直接书写结果类型 `T`（不写 `async` 修饰符，也不用 `Task<T>` 包装返回值）；在调用点使用 `await` 直接挂起等待结果，或使用 `async` 派生并发子任务句柄 `Task` / `Task<T>`。

## 调用目标三态分类

编译器对全程序与跨包元数据的调用图做不动点推导，将每个调用目标归入三类之一：

| 目标分类 | 判定依据 | 调用点规则与执行行为 |
|---|---|---|
| **静态同步**（`MaySuspend = false`） | 函数体及全部传递被调方均不含挂起原语，或显式标注 `[NoSuspend]` | 直接调用 `Foo(x)` 按零挂起开销同步执行；写 `await Foo(x)` 仍保持同步执行并产生冗余等待告警 `W0702`；写 `async Foo(x)` 将其派生为并发 `Task`（重型同步阻塞计算推荐 `await Task.Blocking(() => Heavy(x))`）。 |
| **静态可挂起**（`MaySuspend = true`） | 函数体内直接或传递调用了可挂起原语（如 `Task.Sleep`、`Task.Yield`、`Channel<T>.Recv`、非阻塞 I/O） | `await Foo(x)` 在同一执行链上直接调用（快路径零 `Task` 堆分配，仅在真正阻塞时按需捕获续体）；`async Foo(x)` 派生并发 `Task<T>` / `Task` 并立即返回句柄。 |
| **动态不确定**（`Dynamic`） | 未标注 `[NoSuspend]` 的 `interface` 方法、未封口 `virtual` 方法、委托 `Func` / `Action`、`MethodInfo.Invoke` | 共享统一物理返回协议，`await target(...)`（不报 `W0702`）与直接调用均可按实际运行时目标自动完成或传播挂起。 |

## 调用点 `async` 与结构化作用域

```z42
using Std.Threading;

int Fetch(int x) {
    await Task.Sleep(10);
    return x * 2;
}

int Main() {
    using var scope = Task.Scope();
    Task<int> a = async Fetch(10);
    Task<int> b = async {
        await Task.Yield();
        return await Fetch(11);
    };
    (va, vb) = await Task.WhenAll(a, b);
    return (va + vb) == 42 ? 0 : 1;
}
```

| 调用点形式 | 语义 | 返回类型 |
|---|---|---|
| `await expr` | 等待可挂起调用或 `Task` / `Task<T>` 句柄进入终态并解包结果（失败或取消则重抛原始异常） | `T` 或 `void` |
| `async Fn(args)` | 将调用封装为并发子任务投入调度队列并立即返回句柄 | `Task<T>` 或 `Task` |
| `async { ... }` | 将语句块作为并发子任务投入调度队列并立即返回句柄 | `Task<T>` 或 `Task` |

**作用域归属规则**：

1. 若外层存在显式 `using var s = Task.Scope(supervise)`，调用点 `async` 自动登记到最近的内层 `TaskScope`。
2. 若外层函数不返回 `Task` / `Task<T>` 且未显式打开 `TaskScope`，编译器自动合成函数级隐式 `TaskScope`，确保函数返回前所有派生的子任务均已收敛。
3. 若外层函数返回类型为 `Task` 或 `Task<T>` 且无显式 `TaskScope`，调用点 `async` 派生继承当前取消树与 `TaskLocal<T>` 但不绑定局部围栏的子任务，使句柄可安全作为返回值逃逸；需要彻底脱离调用方取消树的守护任务使用 `Task.Detach(...)`。

## 二级 `Task` 状态机与核心 API

`Task` 暴露对标 .NET 的两层无冗余生命周期状态：

| 顶层 `TaskState` | 细粒度 `TaskStatus` | 便捷属性 | 含义 |
|---|---|---|---|
| `Created` (`0`) | `Created` (`0`) | `IsCreated` | 已构造句柄，尚未排入调度队列 |
| `Running` (`1`) | `Queued` (`1`) · `Executing` (`2`) · `Suspended` (`3`) | `IsRunning` · `IsSuspended` | 已入队待执行、正在载体线程执行、或在等待点挂起 |
| `Completed` (`2`) | `Succeeded` (`4`) · `Canceled` (`5`) · `Faulted` (`6`) | `IsCompleted` · `IsCompletedSuccessfully` · `IsCanceled` · `IsFaulted` | 已进入不可变终态；`Exception` 读取失败异常并标记已接管 |

核心操作与组合子：

- **预结算零开销工厂**：`Task.CompletedTask`、`Task.FromResult<T>(value)` / `Task<T>.FromResult(value)`、`Task.FromCanceled()` / `Task<T>.FromCanceled()`、`Task.FromException(ex)` / `Task<T>.FromException(ex)` 直接构造终态句柄，不进入调度表。
- **延时、让出与阻塞卸载**：`await Task.Sleep(ms)` 直接零分配挂起当前执行链；`Task.Delay(ms)` 返回可参与组合子竞速的定时器 `Task`（`ms == 0` 返回 `CompletedTask`）；`Task.Yield()` / `Task.YieldIfNeeded()` 提供协作式让出；`await Task.Blocking(fn)` 将同步阻塞工作卸载至弹性阻塞线程池。
- **限时等待与作用域超时**：`await task.WaitAsync(timeoutMs)` 在等待超时后抛 `TimeoutException` 但**不取消**原任务；`using var _ = Task.Timeout(ms)` 为当前 `using` 作用域压入零分配相对截止时间，到期取消作用域内挂起等待。
- **作用域与组合子**：`Task.Scope(bool supervise = false)`（默认 `false` 一败即停并取消兄弟任务；`true` 监督模式互不取消并在退出时将未接管异常聚合为 `AggregateException`）；`Task.WhenAll`（支持 `2..8` 异构元组与同构数组，一败即抛首错）；`Task.WhenAllSettled`（等待全部进入终态不抛子任务异常）；`Task.WhenAny(..., bool cancelOthers = false)`（返回首个进入终态的胜出 `Task` / `Task<T>` 句柄，可选自动取消其余分支）；`Task.WhenEach`（按完成先后流式产出已完成 `Task` / `Task<T>` 句柄，单个任务失败不中断循环）；`TaskPromise` / `TaskPromise<T>`（手动完成桥接，支持 `TrySet*` 与 `Set*`）；`Selector.Task(t)`（将 `Task` / `Task<T>` 与 `Channel<T>` 及定时器统一多路复用）。

## 禁挂起边界契约（`[NoSuspend]`）

以下上下文物理禁止异步挂起（编译期静态调用可挂起目标报 `E0515` / `E0517`，运行期通过动态委托或反射触发挂起由运行时护栏拦截并撤销挂起链、抛出 `InvalidOperationException` 或 `TypeInitializationException`）：

- 实例构造器、`Activator.CreateInstance`、`ConstructorInfo.Invoke`、`new T()` 与静态构造器 `.cctor`
- 隐式对象协议方法（`ToString`、`Equals`、`GetHashCode`）
- `Task.Blocking` 工作线程体内与原生 C FFI 同步回调体内
- 显式标注 `[NoSuspend]` 的函数、方法或接口契约成员（实现或覆写 `[NoSuspend]` 成员的方法本身不得挂起）

反射 `MethodInfo.MaySuspend` 可在运行期无副作用查询任意方法是否可能挂起。

## 诊断码

| 诊断 | 条件 |
|---|---|
| `E0514` | 未通过 `await` 或 `async` 消费的显式异步调用。 |
| `E0515` | 在构造器、`[NoSuspend]` 函数或隐式对象协议方法内执行挂起操作 / 分叉局部作用域任务，或对非调用且非 `Task` 的普通值写 `await`。 |
| `E0517` | 违反 `[NoSuspend]` 覆写/接口契约、非法签名修饰符，或同一调用中已取址的 `ref` 实参跨越后续实参的挂起点。 |
| `W0702` | 对静态已知绝不挂起（`MaySuspend = false` 或 `[NoSuspend]`）的目标写了冗余 `await`。 |

核心并发原语位于隐式加载的 `z42.core`（命名空间 `Std.Threading`）；高阶定时器、有限状态机与并行工具（`Timer`、`PeriodicTimer`、`StateMachine<TState, TEvent>`、`Once`、`CountdownEvent`、`Barrier`、`Parallel`）见 [z42.threading](https://z42-lang.github.io/z42/reference/stdlib/threading.html)。
