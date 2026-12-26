# z42.io — IO 库

## 职责

流式 I/O（Stream / 内存背压管道 / 文本读写 / 二进制读写）、子进程、OS 优雅中断信号与 ANSI 着色。
不含 `Console` / `File` / `Directory` / `Path` / `Environment`——这些基础 IO 门面（含惰性按行流式读取 `File.ReadLines`）位于
`z42.core/src/IO/`（prelude，无需声明依赖）；本包在其上提供流抽象、子进程与信号子系统。

## 功能索引

公开 API 的完整签名见 [reference 包页](https://z42-lang.github.io/z42/reference/stdlib/io.html)（由源码 doc 注释生成）。

流 / 管道 / 文本 / 二进制 / 子进程 / 信号 / ANSI 的入口分别是 `Stream` 家族、`Pipe`（`PipeReader` / `PipeWriter`）、
`TextReader`/`TextWriter` 体系、`Std.IO.Binary.BinaryReader`/`BinaryWriter`、`Process`/`ProcessHandle`/`Stdio`、
`Signals`/`SignalKind`、`Ansi`。通用缓冲区复用由 [`z42.collections`](../z42.collections/README.md) 的 `Std.Collections.ArrayPool<T>` 提供。

`Stream.ReadAllBytes(maxBytes)` 从当前位置读到 EOF，每次最多请求 4 KiB。超过上限时多消费一个字节并抛
`IOException`。`MemoryStream` 按剩余内容和上限中的较小值预分配，实际长度仍由 `Read` 决定。
其他流无需提供长度或位置。未知长度流读满首块后复用至多 4 KiB 的缓冲区，遇到短读继续填充，
确认 EOF 后按实际尾块长度扩容。返回的数组独立于内存流的底层数据。

## 核心文件

| 文件 | 类型 | 职责 |
|------|------|------|
| `Stream.z42` | `Stream` | 流基类（能力查询 + Read/Write/Flush/ReadAllBytes/WriteAllBytes/ReadExactly/CopyTo + Seek） |
| `MemoryStream.z42` | `MemoryStream` | 默认或指定初始容量的可增长写入流、已有数组的只读视图及 `ToArray()` 快照 |
| `FileStream.z42` | `FileStream` | OS 文件 Stream（读写为停放执行的原生调用，任务内由调度器补偿载体） |
| `Pipe.z42` | `Pipe` / `PipeReader` / `PipeWriter` | 内存有界背压异步字节管道（`Reader`/`Writer` 均继承 `Stream`，满/空自适应挂起） |
| `StreamBufferWriter.z42` | `StreamBufferWriter` | 向固定缓冲区直接填充字节，分段写入目标流 |
| `BufferedStream.z42` | `BufferedStream` | 单缓冲流包装，合并小读写（默认 4 KB） |
| `FileMode.z42` / `SeekOrigin.z42` | 常量类 | `FileStream` 构造模式（Read / Write / Append / ReadWrite）/ `Seek` origin（Begin / Current / End） |
| `TextReader.z42` / `TextWriter.z42` | `TextReader` / `TextWriter` | 字符读写基类（`IDisposable`） |
| `StringReader.z42` / `StringWriter.z42` | `StringReader` / `StringWriter` | 内存字符串同步读 / 累积写 |
| `StreamReader.z42` / `StreamWriter.z42` | `StreamReader` / `StreamWriter` | UTF-8、UTF-16、UTF-32 字符流，支持可选 BOM 探测与写入自动刷新 |
| `Csv/` | `Std.IO.Csv.CsvReader` / `CsvWriter` | 逐条读写 CSV / TSV，支持引号、字段内换行、记录长度上限和 `ReadRows()` 惰性查询 |
| `Binary/BinaryReader.z42` / `Binary/BinaryWriter.z42` | `BinaryReader` / `BinaryWriter`（namespace `Std.IO.Binary`） | 按大小端读写 16、32、64 位有符号和无符号整数、浮点数，支持变长整数和 UTF-8 字符串 |
| `Binary/BinaryException.z42` | `BinaryException`（namespace `Std.IO.Binary`） | 二进制越界 / 非法参数 |
| `Process.z42` | `Process` | 子进程 builder + 启动（并发排空三路管道避免 >64 KB 死锁，任务内支持异步取消树杀） |
| `ProcessHandle.z42` / `ProcessResult.z42` | 进程句柄 / 结果 | 非阻塞等待 / 优雅 `Kill()`（`SIGTERM`）/ 强制 `KillForce()`（`SIGKILL`）/ stdio 读写 |
| `Stdio.z42` | `Stdio` | 子进程 stdio 配置（Null / Inherit / Pipe / File） |
| `ProcessStdinStream.z42` / `ProcessOutputStream.z42` | Stream 子类 | 子进程 stdin 管道只写流 / stdout·stderr 只读流 |
| `Signals.z42` | `Signals` / `SignalKind` | 跨平台进程优雅中断信号（`SIGINT` / `SIGTERM`）异步等待、回调订阅与取消源联动 |
| `Ansi.z42` | `Ansi` | ANSI SGR 包裹 |
| `Exceptions/` | 异常 | `EndOfStreamException` / `Process{Exit,HandleInvalid,Start,Timeout}Exception` |

## 如何测试验证

```bash
xtask test stdlib z42.io     # 本库全部 [Test]（含 core/IO 门面、管道、信号与子进程回归）
xtask bench stdlib z42.io    # 本库全部 [Benchmark]
```

## 关联文档

- 用法与规则（参考手册）：[文件与控制台（z42.core）](https://z42-lang.github.io/z42/reference/stdlib/core.File.html) · [流式 I/O 与子进程（z42.io）](https://z42-lang.github.io/z42/reference/stdlib/io.html)
- 设计 / 机制（实现内幕）：[标准库三层架构](../../../docs/internals/src/stdlib/architecture.md) · [包划分与 interop 归属](../../../docs/internals/src/stdlib/organization.md) · [API 准则](../../../docs/internals/src/stdlib/api-guidelines.md)

## 依赖关系

`z42.core` + `z42.collections`（`ArrayPool<byte>` 缓冲复用）+ `z42.encoding` + `z42.text`。
