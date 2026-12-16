# z42.io — IO 库

## 职责

流式 I/O（Stream / 文本读写 / 二进制读写）、子进程、ANSI 着色。
不含 `Console` / `File` / `Directory` / `Path` / `Environment`——这些基础 IO 门面位于
`z42.core/src/IO/`（prelude，无需声明依赖）；本包在其上提供流抽象与进程子系统。

## 功能索引
公开 API 的完整签名见 [reference 包页](../../../docs/reference/src/stdlib/io.md)（由源码 doc 注释生成）。

流 / 文本 / 二进制 / 子进程 / ANSI 的入口分别是 `Stream` 家族、`TextReader`/`TextWriter` 体系、
`Std.IO.Binary.BinaryReader`/`BinaryWriter`、`Process`/`ProcessHandle`/`Stdio`、`Ansi`。

## 核心文件

| 文件 | 类型 | 职责 |
|------|------|------|
| `Stream.z42` | `Stream` | 异步流基类（capability + `async` Read/Write/Flush/ReadAllBytes/WriteAllBytes/ReadExactly/CopyTo + Seek） |
| `MemoryStream.z42` | `MemoryStream` | `byte[]`-backed Stream（同步覆写收窄；可写可增长 / 只读视图 + `ToArray()`） |
| `FileStream.z42` | `FileStream` | OS 文件异步 Stream（Read / Write / Append / ReadWrite，及静态异步整文件入口 `ReadAllText`/`ReadAllBytes`/`WriteAllText`/`WriteAllBytes`） |
| `StreamBufferWriter.z42` | `StreamBufferWriter` | 向固定缓冲区直接填充字节，分段写入目标流 |
| `ByteArrayPool.z42` | `ByteArrayPool` / `ByteArrayLease` | 按预算复用字节数组，独占租约归还时清零 |
| `BufferedStream.z42` | `BufferedStream` | 单缓冲异步包装，合并小读写（默认 4 KB） |
| `FileMode.z42` / `SeekOrigin.z42` | 常量类 | `FileStream` 构造模式（Read / Write / Append / ReadWrite）/ `Seek` origin（Begin / Current / End） |
| `TextReader.z42` / `TextWriter.z42` | `TextReader` / `TextWriter` | 异步字符读写基类（`IDisposable`） |
| `StringReader.z42` / `StringWriter.z42` | `StringReader` / `StringWriter` | 内存字符串同步读 / 累积写（同步覆写收窄） |
| `StreamReader.z42` / `StreamWriter.z42` | `StreamReader` / `StreamWriter` | 字节 Stream 之上经 `Encoding` 的异步字符读写（继承 `TextReader`/`TextWriter`、`IDisposable`） |
| `BinaryReader.z42` / `BinaryWriter.z42` | `BinaryReader` / `BinaryWriter`（namespace `Std.IO.Binary`） | 低层异步二进制读 / 写；`new …` 或 `OverStream(stream)` |
| `BinaryException.z42` | `BinaryException`（namespace `Std`） | 二进制越界 / 非法参数 |
| `Process.z42` | `Process` | 子进程 builder + 启动；`Which`；`ShareProcessGroup()` 让子进程留在调用方进程组（交互式 tty 透传必需；默认独立进程组以便超时树杀） |
| `ProcessHandle.z42` / `ProcessResult.z42` | 进程句柄 / 结果 | 等待 / kill / `WriteStdin(byte[])` / `WriteStdinString(string)` / 退出结果 |
| `Stdio.z42` | `Stdio` | 子进程 stdio 配置（Null / Inherit / Pipe / File） |
| `ProcessStdinStream.z42` / `ProcessOutputStream.z42` | Stream 子类 | 子进程 stdin 管道异步只写流 / stdout·stderr 异步只读流 |
| `Ansi.z42` | `Ansi` | ANSI SGR 包裹 |
| `Exceptions/` | 异常 | `EndOfStreamException` / `Process{Exit,HandleInvalid,Start,Timeout}Exception` |

## 如何测试验证

```bash
xtask test stdlib z42.io    # 本库全部 [Test]（含 core/IO 门面的 console / file / directory / path 等用例）
```

StringReader 的标量游标与批量写入边界由 `tests/string_reader.z42` 覆盖；
批量拷贝、单字符和零 count 的基准位于 `benches/string_reader_copy_bench.z42`。

`tests/stream_buffer_writer.z42` 覆盖固定窗口分段写入、提交边界、关闭和流异常。
`tests/byte_array_pool.z42` 和 `tests/byte_array_pool_threads.z42` 覆盖租约、清零、预算与并发。
`benches/byte_array_pool_bench.z42` 对比直接分配和池化成本。只在实测受益时接入，所有异步使用结束后才能归还。

StreamWriter 的行写入基准位于 `benches/stream_writer_line_bench.z42`。

StreamReader 的分块、首结果与生命周期回归位于 `tests/stream_reader_buffered.z42`，
基类互操作位于 `tests/stream_reader_text_base.z42`；吞吐与首行基准位于 `benches/stream_reader_bench.z42`。

## 关联文档

- 用法与规则（参考手册）：[文件与控制台（z42.core）](../../../docs/reference/src/stdlib/core.File.md) · [流式 I/O 与子进程（z42.io）](../../../docs/reference/src/stdlib/io.md)
- 设计 / 机制（实现内幕）：[标准库三层架构](../../../docs/internals/src/stdlib/architecture.md) · [包划分与 interop 归属](../../../docs/internals/src/stdlib/organization.md) · [API 准则](../../../docs/internals/src/stdlib/api-guidelines.md)

## 依赖关系
`z42.core` + `z42.encoding`（`StreamReader/Writer` 的 `Encoding`）+ `z42.text`（`StringWriter` 用 `StringBuilder`）+ `z42.threading`（`FileStream` / 进程管道流经 `Task.RunBlocking` 与 `Cancellation` 卸载阻塞 I/O）。
