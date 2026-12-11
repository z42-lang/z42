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

异步方法、Lambda 和委托的写法以及常见诊断，见[异步函数与调用](https://z42-lang.github.io/z42/reference/language/async.html)。
