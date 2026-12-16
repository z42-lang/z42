# 异步函数

用 `async` 声明可以挂起的函数。在异步函数里，用 `await` 等待另一个异步调用并取得结果。在普通函数里，用 `sync` 同步等到结果可用。

## 从普通入口调用异步函数

把下面的代码保存为 `answer.z42`。普通入口 `Main` 调用 `Answer`，后者等待 `Double` 返回结果，再加上 2。

```z42
{{#include ../../../../examples/advanced/async/answer/answer.z42}}
```

在文件所在目录运行。

```console
{{#include ../../../../examples/advanced/async/answer/run.console}}
```

`Double` 和 `Answer` 都声明为 `async int`。`int` 是完成后的结果类型，所以 `await Double(20)` 可以直接参与加法，`sync Answer()` 也可以直接赋给 `int` 变量。

如果异步调用需要暂停，`await` 后面的代码会在结果就绪后继续。本例的 `Double` 立即返回，整个程序按调用顺序输出。调用异步函数本身不会另起线程或启动独立任务。

## 让两个异步调用同时进行

在同一个函数里，先写 `await A()`，下一行再写 `await B()`，要等 A 完成才会调用 B。要让多个异步调用并发推进，用 `using var scope = Task.Scope()` 创建**结构化任务作用域**，在作用域内调用 `scope.Spawn(...)` 派生子任务，再通过 `Task.WhenAll` 收集结果。

把下面的代码保存为 `workers.z42` 并运行。

```z42
{{#include ../../../../examples/advanced/async/workers/workers.z42}}
```

在文件所在目录运行。

```console
{{#include ../../../../examples/advanced/async/workers/run.console}}
```

两次调用通过 `scope.Spawn(ReportCount(...))` 排入调度器并立刻返回 `Task<int>` 句柄，无需手动创建 OS 线程。两者在进入 `ReportCount` 后经 `Channel<int>` 发出信号，再挂起等待放行；输出第三行时，A、B 都已进入异步函数且尚未返回。

`await Task.WhenAll(taskA, taskB)` 同时等待两个任务完成并按参数顺序返回元组结果。离开 `using` 作用域时，`Task.Scope()` 会自动确保所有子任务已收尾；若任一子任务抛出未捕获异常，其余兄弟任务会自动取消。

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

生产者任务写完数据后调用 `ch.Close()`，消费者端的 `foreach` 读尽缓冲元素后自然退出循环。`Task.Timeout(30)` 在 30 毫秒到期后中断 `await Task.Delay(500)` 并抛出 `TimeoutException`，退出作用域时自动恢复外层截止时间。

## 异步读写文件

在支持线程和文件系统的宿主中，`FileStream` 将文件读写卸载到阻塞线程池，等待中的异步函数会让出当前工作线程。

```z42
{{#include ../../../../examples/advanced/async/file/file.z42}}
```

```console
{{#include ../../../../examples/advanced/async/file/run.console}}
```

提交前已收到取消请求时，操作不会开始。取消等待无法撤销已经提交的写入。

异步方法、Lambda 和委托的写法以及常见诊断，见[异步函数与调用](https://z42-lang.github.io/z42/reference/language/async.html)；任务组合子、通道、信号量与异步网络 API 见 [z42.threading](https://z42-lang.github.io/z42/reference/stdlib/threading.html) 与 [z42.net](https://z42-lang.github.io/z42/reference/stdlib/net.html)。

[完整示例](https://github.com/z42-lang/z42/tree/main/examples/advanced/async)
