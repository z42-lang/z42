# 异步函数与调用

`async` 标记可能挂起的函数、方法、Lambda 或委托。声明的返回类型就是调用完成后的值类型。例如 `async int` 产出 `int`，`async void` 完成时没有值。

## 声明与调用

```z42
async int Twice(int value) {
    return value * 2;
}

async int Answer() {
    return await Twice(21);
}

int Main() {
    int result = sync Answer();
    return result == 42 ? 0 : 1;
}
```

| 调用位置 | 写法 | 行为 |
|---|---|---|
| 异步函数、方法或 Lambda 内 | `await F()` | 调用完成后继续，取得声明的返回值。需要挂起时恢复到原调用点。 |
| 同步代码内 | `sync F()` | 同步等待异步调用完成，取得声明的返回值。 |

在同步代码中也可用 `sync(F())`。若当前作用域里存在叫 `sync` 的变量、方法或函数，这种括号写法按普通调用解析。REPL 支持顶层 `await`。

## 委托与 Lambda

使用 `async (int) -> int` 表示异步函数类型，或用 `async delegate int Transform(int value);` 声明有名字的委托。异步 Lambda 在参数前写 `async`，例如 `async value => await Twice(value)`。调用异步委托时同样写 `await` 或 `sync`。

## 诊断与限制

| 诊断 | 条件 |
|---|---|
| E0514 | 异步调用缺少 `await` 或 `sync`，包括返回 `void` 的异步调用。 |
| E0515 | 在同步代码中写 `await`，或对普通同步值写 `await`。 |
| E0516 | 在异步代码中写 `sync`，或将普通同步值传给桥接运算符。 |
| E0517 | 异步签名或调用组合非法，例如异步构造器、异步函数的 `ref` 形参，或同一调用中已取址的 `ref` 实参跨越后续实参的挂起点。 |
| W0702 | 调用点静态确定为同步的部分情形仍写了 `await`。 |

直接调用异步函数不会启动独立任务。当前 SDK 的语言支持覆盖直接调用及其挂起、恢复；结构化任务调度与非阻塞 Reactor 属于后续能力。
