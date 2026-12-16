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

在同一个函数里，先写 `await A()`，下一行再写 `await B()`，要等 A 完成才会调用 B。要让两次调用同时进行，当前 SDK 可以用 `Thread.Start` 启动两个工作线程，每个线程各自用 `sync` 等待一次调用。

本例用两次 `ReportCount` 分别统计两段文本。把代码保存为 `workers.z42`，用桌面 SDK 运行。

```z42
{{#include ../../../../examples/advanced/async/workers/workers.z42}}
```

在文件所在目录运行。

```console
{{#include ../../../../examples/advanced/async/workers/run.console}}
```

两次调用都在进入 `ReportCount` 后，通过 `Channel` 发送信号，再阻塞等待主线程放行。输出第三行时，A、B 都已进入异步函数，也都还没返回。收到放行信号后，两边各自用 `await` 取得字符数并发回结果。

主线程固定按 A、B 的顺序打印结果，最后用 `Join` 等两个线程退出。计算的实际完成顺序由线程调度决定。

## 异步读写文件

在支持线程和文件系统的宿主中，`FileStream` 用工作线程异步读写文件，等待中的异步函数可以让出执行线程。

```z42
{{#include ../../../../examples/advanced/async/file/file.z42}}
```

```console
{{#include ../../../../examples/advanced/async/file/run.console}}
```

提交前已收到取消请求时，操作不会开始。取消等待无法撤销已经提交的写入。

异步方法、Lambda 和委托的写法以及常见诊断，见[异步函数与调用](https://z42-lang.github.io/z42/reference/language/async.html)。

[完整示例](https://github.com/z42-lang/z42/tree/main/examples/advanced/async)
