# 并发与挂起

在 z42 中，函数和方法签名不需要任何异步修饰符（零函数签名染色）。在调用点用 `await` 等待异步操作完成并直接取得结果，需要让多段逻辑并发推进时，在调用点用 `async` 分叉 `Task` / `Task<T>` 并发任务并配合 `Task.Scope()` 进行结构化收尾。

## 零签名染色的顺序调用

把下面的代码保存为 `answer.z42`。`Main` 直接调用纯同步函数 `Answer`，后者调用 `Double` 并加上 2。

```z42
{{#include ../../../../examples/advanced/async/answer/answer.z42}}
```

在文件所在目录运行。

```console
{{#include ../../../../examples/advanced/async/answer/run.console}}
```

纯同步函数按零开销同步快路径直接执行；当被调函数内部包含 `Task.Sleep`、通道读写或网络/文件 I/O 等可挂起操作时，编译器自动推导其可挂起属性，调用方只需在调用点写 `await` 等待结果，无需把外层函数返回类型包成 `Task<T>`。

## 让两个任务同时进行

顺序写 `await A(); await B();` 会先等 A 完成再执行 B。要让多个调用并发推进，用 `using var _ = Task.Scope()` 打开**结构化任务作用域**，在调用点用 `async expr` 或 `async { ... }` 派生子任务并取得 `Task<T>` 句柄，再通过 `await Task.WhenAll(...)` 或 `await task` 收集结果。

把下面的代码保存为 `workers.z42` 并运行。

```z42
{{#include ../../../../examples/advanced/async/workers/workers.z42}}
```

在文件所在目录运行。

```console
{{#include ../../../../examples/advanced/async/workers/run.console}}
```

两次 `async ReportCount(...)` 将任务排入调度器并立刻返回 `Task<int>` 句柄，无需手动创建 OS 线程。两者进入后通过 `Channel<int>` 发出信号再挂起等待放行；输出第三行时，A、B 都在并发运行中。

`await Task.WhenAll(taskA, taskB)` 等待两个任务全部完成并按参数顺序返回元组结果。离开 `using var _ = Task.Scope()` 作用域时，自动等待全部子任务收尾；若任一子任务抛出未捕获异常，其余兄弟任务会自动取消。

## 用通道传递数据与设置超时

任务间流式传递数据可以直接对 `Channel<T>` 使用 `foreach`；需要限时等待时，用 `using var _ = Task.Timeout(ms)` 给当前作用域附加截止时间，无需逐层传递取消令牌。

把下面的代码保存为 `channel.z42` 并运行。

```z42
{{#include ../../../../examples/advanced/async/channel/channel.z42}}
```

在文件所在目录运行。

```console
{{#include ../../../../examples/advanced/async/channel/run.console}}
```

生产者任务写完数据后调用 `ch.Close()`，消费者端的 `foreach` 读尽缓冲元素后自然退出循环。`Task.Timeout(30)` 在 30 毫秒到期后中断 `Task.Sleep(500)` 并抛出 `TimeoutException`，退出 `using` 作用域时自动恢复外层截止时间。

## 非阻塞读写文件

在支持线程和文件系统的宿主中，`File` 的整文件读写与 `FileStream` 读写在并发任务内自动卸载到阻塞线程池，等待中的任务会让出当前工作线程。

```z42
{{#include ../../../../examples/advanced/async/file/file.z42}}
```

```console
{{#include ../../../../examples/advanced/async/file/run.console}}
```

提交前已收到取消请求时，操作不会开始。取消等待无法撤销已经提交的写入。

结构化并发语义、二级 `Task` 状态机与边界规则见[异步与结构化并发](https://z42-lang.github.io/z42/reference/language/async.html)；高阶并发工具与网络 API 见 [z42.threading](https://z42-lang.github.io/z42/reference/stdlib/threading.html) 与 [z42.net](https://z42-lang.github.io/z42/reference/stdlib/net.html)。

[完整示例](https://github.com/z42-lang/z42/tree/main/examples/advanced/async)
