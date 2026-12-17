# 并发与任务作用域

z42 采用无染色并发模型：任何普通函数、方法、Lambda、接口调用或标准库 I/O 都可以直接挂起并恢复，无需在签名上标记特殊修饰符，也无需在调用点切换语法。

## 透明挂起与恢复

直接调用可能挂起的函数（如 `Task.Delay`、`Channel<T>.Recv`、`Stream.Read`、`File.ReadAllText`）时，若操作未就绪则自动挂起当前执行链并在就绪后恢复到原调用点；若操作立即可用则零分配同步直过。

## 结构化并发：`scope` 与 `spawn`

使用上下文语法 `scope { ... }` 开启一个结构化并发作用域，在其中使用 `spawn` 派生并发子任务：

```z42
using Std.Threading;

int Fetch(int x) {
    Task.Delay(10);
    return x * 2;
}

int Main() {
    int total = 0;
    scope {
        Task<int> a = spawn Fetch(10);
        Task<int> b = spawn {
            Task.Yield();
            return Fetch(11);
        };
        (va, vb) = Task.WhenAll(a, b);
        total = va + vb;
    }
    return total == 42 ? 0 : 1;
}
```

### 语法与语义

| 形式 | 等价语义 | 返回类型 |
|---|---|---|
| `scope { ... }` | `using var __scope = Std.Threading.Task.Scope(); { ... }`（带故障级联取消与取消屏蔽收尾） | 语句 |
| `spawn expr` | 将 `expr` 封装为无参委托并排入当前 `scope` 的调度队列 | `Task`（`void` 表达式）或 `Task<T>` |
| `spawn { ... }` | 将语句块作为子任务排入当前 `scope` 的调度队列 | `Task` 或 `Task<T>` |

- **作用域围栏**：离开 `scope { ... }`（或 `using var s = Task.Scope()` / `Task.Supervise()`）时，保证所有已派生的子任务收敛至终态；在 Fail-Fast 作用域（`scope { ... }` / `Task.Scope()`）中，作用域主体或任一子任务抛出未捕获异常会自动取消其余兄弟任务。
- **句柄等待**：`Task.Wait()` 等待无返回值或忽略返回值的任务并传播原始异常；`Task<T>.Result()` 等待任务并返回结果 `T`；`Task<T>.ResultOr(fallback)` 在任务失败或被单独取消时返回回退值并标记异常已接管。
- **组合子**：`Task.WhenAll`、`Task.WhenAllSettled`、`Task.WhenAny`、`Task.WhenAnySettled` 与 `Task.WhenEach` 均接收 `Task` / `Task<T>` 句柄。
- **取消与超时**：`using var _ = Task.Timeout(ms)` 为当前作用域设置相对截止时间；`CancellationSource` / `CancellationToken` / `Cancellation.Bind` / `Cancellation.Shield()` / `Cancellation.Register` 提供分层协作式取消。

## 长循环的协作调度

在长计算循环中，可以定期调用 `Task.YieldIfNeeded()`。运行时按预算检查是否有其他就绪任务，有竞争时才让出。需要立即让出时调用 `Task.Yield()`。两者都应放在允许挂起的位置。需要响应取消时，另行调用 `Cancellation.ThrowIfRequested()`。

`Task.WhenEach` 按完成先后返回结果。重复传入同一任务时，每个输入位置各产生一次结果。同一序列可以创建独立枚举器，每个枚举器由一个消费者顺序推进。

## 诊断与限制

| 诊断 | 条件 |
|---|---|
| E0517 | 在 `scope { ... }` 之外使用 `spawn`，或同一调用中已取址的 `ref` 实参跨越后续实参的挂起点。 |

核心并发原语位于隐式加载的 `z42.core`（命名空间 `Std.Threading`）；高阶定时器与并行工具（`Timer`、`Once`、`CountdownEvent`、`Barrier`、`Parallel`）见 [z42.threading](https://z42-lang.github.io/z42/reference/stdlib/threading.html)。
