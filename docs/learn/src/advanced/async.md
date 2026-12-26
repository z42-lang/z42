# 并发与挂起

在 z42 中，函数和方法签名不需要任何异步修饰符（零函数签名染色），顺序调用可挂起函数也与普通函数完全一致。需要让多段逻辑并发推进时，在调用点用 `async` 派生 `Task` / `Task<T>` 并发任务，并用 `await` 或 `Task.WhenAll` 收集结果。

## 零签名染色的顺序调用

把下面的代码保存为 `answer.z42`。`Main` 直接调用函数 `Answer`，后者调用 `Double` 并加上 2。

```z42
{{#include ../../../../examples/advanced/async/answer/answer.z42}}
```

在文件所在目录运行。

```console
{{#include ../../../../examples/advanced/async/answer/run.console}}
```

纯同步函数按零开销同步快路径直接执行；当被调函数内部包含 `Task.Sleep`、通道读写或网络 I/O 等可挂起操作时，编译器自动推导其可挂起属性，顺序调用写法保持不变，异常也直接用常规 `try / catch` 捕获。

## 让两个任务同时进行

顺序写 `A(); B();` 会先等 A 完成再执行 B。要让多个操作并发推进，在调用点用 `async expr` 或 `async { ... }` 派生子任务取得 `Task<T>` 句柄，配合 `using` 绑定词法生命周期，再通过 `Task.WhenAll(...)` 或 `await task` 收集结果。

把下面的代码保存为 `workers.z42` 并运行。

```z42
{{#include ../../../../examples/advanced/async/workers/workers.z42}}
```

在文件所在目录运行。

```console
{{#include ../../../../examples/advanced/async/workers/run.console}}
```

两次 `async ReportCount(...)` 将任务排入调度器并立刻返回 `Task<int>` 句柄，无需手动创建 OS 线程。两者进入后通过 `Channel<int>` 发出信号再挂起等待放行；输出第三行时，A、B 都在并发运行中。

`Task.WhenAll(taskA, taskB)` 等待两个任务全部完成并按参数顺序返回元组结果。`using Task<int> taskA = ...` 保证若当前函数提前返回或中途抛出异常，尚未完成的子任务会自动收到取消信号并完成清理收尾。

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

在支持线程和文件系统的宿主中，`File` 的整文件读写与 `FileStream` 读写在并发任务内自动让出工作线程而不阻塞其他就绪任务。

```z42
{{#include ../../../../examples/advanced/async/file/file.z42}}
```

```console
{{#include ../../../../examples/advanced/async/file/run.console}}
```

提交前已收到取消请求时，操作不会开始。取消等待无法撤销已经提交的写入。

并发分叉语义、二级 `Task` 状态机与 `[NoSuspend]` 边界规则见[异步与结构化并发](https://z42-lang.github.io/z42/reference/language/async.html)；高阶并发工具与网络 API 见 [z42.threading](https://z42-lang.github.io/z42/reference/stdlib/threading.html) 与 [z42.net](https://z42-lang.github.io/z42/reference/stdlib/net.html)。

[完整示例](https://github.com/z42-lang/z42/tree/main/examples/advanced/async)
