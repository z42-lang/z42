# 流式 I/O

上一章用 `File.ReadAllText` 一次读入整个文件。处理日志这样的输入时，可以读一行、处理一行，只保存统计结果。
本章用 `FileStream` 打开文件，再用 `StreamReader` 读取 UTF-8 文本。

## 逐行统计

新建 `events.txt`，放入几行事件，其中包含一个空行：

```text
{{#include ../../../../examples/stdlib/streams/count/events.txt}}
```

下面的程序只统计以 `ERROR ` 开头的行。把代码保存为 `count.z42`：

```z42
// examples/stdlib/streams/count/count.z42
{{#include ../../../../examples/stdlib/streams/count/count.z42}}
```

在这两个文件所在的目录运行：

```console
{{#include ../../../../examples/stdlib/streams/count/run.console}}
```

`ReadLine()` 去掉行末的换行符。空行返回空字符串，读到文件末尾才返回 `null`。
循环在检测到 `null` 后结束，空行仍会参与处理。即使文件越写越大，程序也只保存当前行和计数。

## 关闭读取器和文件

`FileStream` 提供字节，`StreamReader` 把字节解码成文本。读取器用自己的缓冲区预读，整个读取过程
都从它取数据。释放读取器会清理它的缓冲区，底层文件由 `FileStream` 单独关闭。

读取器实现了 `IDisposable`，用 [`using var`](../types/exceptions.md#离开作用域时释放资源)
释放。文件流提供的是 `Close()`，所以在外层的 `finally` 里关闭文件。退出时先释放读取器，
再关闭文件，读取中途抛出异常时也按这个顺序收尾。

## 小结

- `FileStream` 负责字节读写，`StreamReader` 在流之上读取文本。
- `ReadLine()` 返回去掉换行符的一行，返回 `null` 时结束循环。
- 用 `using var` 释放读取器，在 `finally` 里调用底层文件流的 `Close()`。需要看更多读写器和流类型时，查[流式 I/O API](https://z42-lang.github.io/z42/reference/stdlib/io.html)。

下一章学习[数据格式](data-formats.md)，把数据读成程序可以查询的对象。
