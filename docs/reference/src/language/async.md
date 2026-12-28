# 异步与结构化并发

z42 采用**无染色顺序调用 + 调用点 `async` 分叉与 `await` 汇合**并发模型：函数、方法与 Lambda 的声明签名直接书写结果类型 `T`（不写 `async` 修饰符，常规顺序调用也不写 `await`）；仅在需要让逻辑并发推进时使用 `async` 派生一等 `Task` / `Task<T>` 句柄，并在需要等待该任务句柄结果时使用 `await`。

## 顺序调用与透明挂起

编译器对全程序与跨包元数据的调用图（含方法、自由函数、局部函数、计算属性、索引器、重载运算符、用户自定义类型转换、`impl Trait for Type` 与 `[Forward]`）做不动点推导，确定每个目标的 `MaySuspend` 属性：

| 目标分类 | 判定依据 | 执行行为 |
|---|---|---|
| **静态不挂起**（`MaySuspend = false`） | 函数体及全部传递被调方均不含挂起原语，或显式标注 `[NoSuspend]` | 直接调用 `Foo(x)` 按零挂起开销同步执行；可在构造器、初始化器与 `[NoSuspend]` 边界内自由调用。 |
| **静态可挂起**（`MaySuspend = true`） | 函数体内直接或传递调用了可挂起原语（如 `Task.Sleep`、`Task.Yield`、`Channel<T>.Recv`、`await task`、非阻塞网络 I/O） | 直接顺序调用 `Foo(x)` 在同一执行链上运行（就绪快路径零 `Task` 堆分配，仅在真正等待时按需捕获续体）；抛出异常时像普通异常一样直接被 `try / catch` 捕获。 |
| **动态不确定** | 未标注 `[NoSuspend]` 的 `interface` 方法、未封口 `virtual` 方法、普通委托 `Func` / `Action`、`MethodInfo.Invoke` | 共享统一返回与异常协议，直接调用即可按实际运行时目标自动完成或传播挂起。 |

## 并发分叉、词法生命周期与组合子

```z42
using Std.Threading;

int Fetch(int x) {
    Task.Sleep(10);
    return x * 2;
}

int Main() {
    using Task<int> a = async Fetch(10);
    using Task<int> b = async {
        Task.Yield();
        return Fetch(11);
    };
    (va, vb) = Task.WhenAll(a, b);
    return (va + vb) == 42 ? 0 : 1;
}
```

| 表达式 / 语句形式 | 语义 | 结果类型 |
|---|---|---|
| `async Fn(args)` | 在当前上下文先求值实参，再将调用作为独立并发子任务排入调度队列并立即返回句柄 | `Task<T>` 或 `Task` |
| `async { ... }` | 将语句块作为独立并发子任务排入调度队列并立即返回句柄 | `Task<T>` 或 `Task` |
| `await task` | 等待单一 `Task` 或 `Task<T>` 句柄进入终态并解包结果；若任务失败或被取消则原样重抛原始异常（不包 `AggregateException`） | `void` 或 `T` |
| `using var t = async ...;` | 词法生命周期绑定：离开作用域（含提前 `return` 或其他分支抛异常展开）时若 `t` 尚未完成，自动调用 `t.Cancel()` 并在取消屏蔽区内等待其落定收尾，且不在 `Dispose()` 中二次抛出 `t` 自身的异常 | `Task<T>` 或 `Task` |

`async` 分叉产出的 `Task` / `Task<T>` 是一等对象（继承当前取消树与 `TaskLocal<T>` 快照），可自由存入变量、集合或作为返回值交付给调用方；进程入口退出时，运行时自动对仍未结束的任务发送取消并做有界排空。需要彻底脱离当前取消树的后台守护任务使用 `Task.Detach(...)`；需要动态向同一结构化围栏批量投递长生命周期子任务（如服务端连接接收循环）时使用 `using var scope = Task.Scope(bool supervise = false)` 与 `scope.Spawn(...)`。

## 二级 `Task` 状态机与核心 API

`Task` 实现 `IDisposable` 并暴露两层生命周期状态：

| 顶层 `TaskState` | 细粒度 `TaskStatus` | 便捷属性 | 含义 |
|---|---|---|---|
| `Created` (`0`) | `Created` (`0`) | `IsCreated` | 已构造句柄，尚未排入调度队列 |
| `Running` (`1`) | `Queued` (`1`) · `Executing` (`2`) · `Suspended` (`3`) | `IsRunning` · `IsSuspended` | 已入队待执行、正在载体线程执行、或在等待点挂起 |
| `Completed` (`2`) | `Succeeded` (`4`) · `Canceled` (`5`) · `Faulted` (`6`) | `IsCompleted` · `IsCompletedSuccessfully` · `IsCanceled` · `IsFaulted` | 已进入不可变终态；`Exception` 读取失败异常并标记已接管 |

核心操作与组合子：

- **预结算零开销工厂**：`Task.CompletedTask`、`Task.FromResult<T>(value)` / `Task<T>.FromResult(value)`、`Task.FromCanceled()` / `Task<T>.FromCanceled()`、`Task.FromException(ex)` / `Task<T>.FromException(ex)` 直接构造终态句柄，不进入调度表。
- **延时、让出与阻塞卸载**：`Task.Sleep(ms)` / `Task.Sleep(TimeSpan)` 直接零分配挂起当前执行链；`Task.Delay(ms)` / `Task.Delay(TimeSpan)` 返回可参与组合子竞速的定时器 `Task`（`0` 返回 `CompletedTask`）；`Task.Yield()` / `Task.YieldIfNeeded()` 提供协作式让出；`Task.Blocking(fn)` 将同步阻塞工作卸载至弹性阻塞线程池并直接返回结果。
- **限时等待与作用域超时**：`task.Wait(timeout)` / `task.Result(timeout)`（均支持 `long` 毫秒与 `TimeSpan`）直接挂接等待槽限时等待；`await task.WaitAsync(timeout)` 返回限时包装任务（超时抛 `TimeoutException` 但**不取消**原任务）；`using var _ = Task.Timeout(duration)` 为当前 `using` 作用域压入零分配相对截止时间。
- **组合子、有界并发与多路复用**：`Task.WhenAll`（支持 `2..8` 异构元组与同构 `Task<T>[]` / `Task[]`，直接返回元组、`T[]` 或 `void`，任一失败立即重抛最早失败者的原始异常）；`Task.WhenAllSettled`（等待全部进入终态，不抛子任务异常）；`Task.WhenAny(..., bool cancelOthers = false)`（返回首个进入终态的胜出 `Task` / `Task<T>` 句柄，可选自动取消其余分支）；`Task.WhenEach`（按完成先后流式产出已完成 `Task` / `Task<T>` 句柄，单个任务失败不中断 `foreach`）；集合重载 `Task.WhenAllOf` / `WhenAllSettledOf` / `WhenAnyOf` / `WhenEachOf` 直接接受 `IEnumerable<Task<T>>`；`Task.Map<TIn, TOut>(items, maxConcurrency, fn)` 以有界工作池并发映射并保持输入顺序；`TaskPromise` / `TaskPromise<T>`（手动完成桥接）；`Selector`（统一多路复用 `Channel<T>`、`Task` 与超时）。

## 禁挂起边界契约（`[NoSuspend]`）

`[NoSuspend]` 可标注于函数、方法、局部函数、计算属性、索引器、`delegate` 声明以及委托类型形参（如 `void WithLock([NoSuspend] Action critical)`）。闭合不挂起的函数、方法组与 Lambda 可免标注直接满足 `[NoSuspend]` 委托形参，且 `[NoSuspend]` 委托可隐式宽化为同签名的普通委托。

以下上下文禁止异步挂起（编译期静态调用可挂起目标报 `E0515` / `E0517`，运行期通过未标注的动态委托或反射触发挂起由运行时护栏拦截并抛出 `InvalidOperationException` 或 `TypeInitializationException`）：

- 实例构造器、`: base(...)` / `: this(...)` 构造链实参、实例/静态字段与自动属性初始化器、静态构造器 `.cctor`、`Activator.CreateInstance`、`ConstructorInfo.Invoke`、`new T()`
- 隐式对象协议（`ToString()`、`Equals(object)`、`GetHashCode()`）与核心值协议接口（`IEquatable`、`IComparable`、`IComparer<T>`、`IEqualityComparer<T>`、`IFormattable`、`INumber`）
- 同步锁与回调临界区（`Mutex<T>.Lock*`/`WithLock`/`TryWithLock`/`Read*`/`Update*`、`RwLock<T>.*`、`Task.Blocking`、`Cancellation.Register`、`CancellationToken.Register`、`Barrier` 后置回调、`Array.Sort`/`BinarySearch`、`List<T>.Sort`）及原生 C FFI 同步回调体内
- 显式标注 `[NoSuspend]` 的声明或 `[NoSuspend]` 委托 Lambda 体内（实现或覆写 `[NoSuspend]` 契约成员的实现本身不得挂起）

反射 `MethodInfo.MaySuspend` 可在运行期无副作用查询任意方法或访问器是否可能挂起。

## 诊断码

| 诊断 | 条件 |
|---|---|
| `E0470` | 在 `async Fn(ref x)` / `scope.Spawn(Fn(ref x))` 中传递 `ref` 实参，或在 `async { ... }` 块中捕获 `ref` 局部变量（异步子任务禁止逃逸调用方栈引用）。 |
| `E0515` | 在构造器、初始化器、`.cctor`、`[NoSuspend]` 上下文或隐式对象协议方法内执行可挂起操作，或对非 `Task` / `Task<T>` 表达式写 `await`。 |
| `E0517` | 违反 `[NoSuspend]` 覆写/接口契约、误用 `[NoSuspend]` 标注目标、在声明或类型/Lambda 上书写已退役的 `async` 修饰符，或同一调用中已取址的 `ref` 实参跨越后续实参的挂起点。 |

核心并发原语位于隐式加载的 `z42.core`（命名空间 `Std.Threading`）；高阶定时器、惰性缓存、状态广播、有限状态机与并行工具（`Timer`、`PeriodicTimer`、`AsyncLazy<T>`、`Watch<T>`、`StateMachine<TState, TEvent>`、`Once`、`CountdownEvent`、`Barrier`、`Parallel`）见 [z42.threading](https://z42-lang.github.io/z42/reference/stdlib/threading.html)。
