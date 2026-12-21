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

## 选择文本编码

`StreamReader` 和 `StreamWriter` 默认用 UTF-8。已知文件是小端 UTF-16 时，导入
`Std.Encoding`，把 `Encoding.GetUtf16LE()` 传给构造器的第二个参数。
同样可以选用 `GetUtf16BE()`、`GetUtf32LE()` 或 `GetUtf32BE()`。

有些文件开头带**字节序标记**（BOM），用于识别编码。给读取器传入第三个参数 `true`，
它就会识别并跳过开头的标记。没有标记时仍按第二个参数解码。写入器默认不添加标记，
需要时在正文之前向字节流写入一次 `encoding.GetPreamble()`。

## 将 TSV 记录转成 CSV

表格字段中也可能出现换行。用 `CsvReader.ReadRow()` 每次读取一条完整记录，
就能保留引号里的换行。默认分隔符是逗号，传入制表符 `'\t'` 时使用同一套引号规则读写 TSV。

把下面的程序保存为 `convert.z42`。输入中有三条饮品记录和一个空行。
我们只想转换前两条包含两个字段的记录。

```z42
// examples/stdlib/streams/convert/convert.z42
{{#include ../../../../examples/stdlib/streams/convert/convert.z42}}
```

在文件所在目录运行，观察第一条记录中带逗号的字段。

```console
{{#include ../../../../examples/stdlib/streams/convert/run.console}}
```

写入器为包含逗号的字段补上双引号。空行只含一个空字段，`Where` 会把它过滤掉。
`ReadRows()` 返回**惰性序列**，直到 `foreach` 需要下一条记录时才读取输入。
`Take(2)` 取满两条符合条件的记录就停止，因此之后调用 `reader.ReadRow()` 仍能读到 `milk`。
只有读到末尾时 `ReadRow()` 才返回 `null`。

处理大文件时可以把示例中的 `StringReader` 和 `StringWriter` 换成
`StreamReader` 和 `StreamWriter`，由调用方负责刷新和关闭。

## 小结

- `FileStream` 负责字节读写，`StreamReader` 在流之上读取文本。
- `ReadLine()` 返回去掉换行符的一行，返回 `null` 时结束循环。
- `CsvReader` 按记录读取，带引号的字段可以跨行。用 `ReadRows()` 配合 `Where` 和 `Take` 可以按需筛选记录。
- 用 `using var` 释放读取器，在 `finally` 里调用底层文件流的 `Close()`。需要看更多读写器和流类型时，查[流式 I/O API](https://z42-lang.github.io/z42/reference/stdlib/io.html)。

下一章学习[数据格式](data-formats.md)，把数据读成程序可以查询的对象。
