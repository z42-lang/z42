# src/libraries — z42 标准库源码

## 职责

z42 标准库的 `.z42` 源码 workspace（清单 `z42.workspace.toml`）。每个目录是独立包，通过 `xtask build stdlib` 编译为 `.zbin` 供用户程序引用。Script-First 与 native 分层约束（执行基座 native 归 `z42.core`，可选独立库持专属 native，其余纯脚本零 extern）统一见[包划分与 interop 归属](../../docs/internals/src/stdlib/organization.md)。

## 功能索引

| 目录 | 职责与核心内容 |
|---|---|
| [`z42.core/`](z42.core/README.md) | 核心类型 + 隐式 prelude（Object / String / primitive / 集合三件套 / 核心并发原语 `Std.Threading` / 异常 / 委托 / 反射 / 时间 / GC / `Assert` 及 io·net·threading native 语义层） |
| [`z42.collections/`](z42.collections/README.md) | 惰性序列 `Sequence<T>`、次级集合、并发容器与对象池，含 `Queue` / `Stack` / `LinkedList` / `SortedSet` / `PriorityQueue` / `ArrayPool` / `Std.Collections.Concurrent` |
| [`z42.io/`](z42.io/README.md) | IO 应用层：`Stream` 家族 / `Pipe` / `TextReader`·`TextWriter` / `Std.IO.Csv` / `Process` / `Signals` / `Ansi` / `Std.IO.Binary` |
| [`z42.text/`](z42.text/README.md) | `StringBuilder` / `Levenshtein` / `Strings` / `Unicode` 分类、大小写映射与折叠、规范化和字素簇遍历 |
| [`z42.encoding/`](z42.encoding/README.md) | `Hex` / `Base64` / `Base64Url` / `Base32*` / `Utf8` / `Utf16` / `Utf32` |
| [`z42.harness/`](z42.harness/README.md) | 测试与基准运行时：`TestIO` / `Bencher` / `TestRunner` / `Runner` / `TestReport` |
| [`z42.toml/`](z42.toml/README.md) · [`z42.json/`](z42.json/README.md) · [`z42.yaml/`](z42.yaml/README.md) | TOML / JSON（含对象 serde）/ YAML 子集 reader·writer |
| [`z42.uri/`](z42.uri/README.md) · [`z42.regex/`](z42.regex/README.md) | URI 解析与编解码 / 回溯式正则 |
| [`z42.cli/`](z42.cli/README.md) · [`z42.random/`](z42.random/README.md) · [`z42.numerics/`](z42.numerics/README.md) | 声明式 CLI 与 argv 解析 / PCG PRNG / `BigInt`·`Complex`·`Decimal` |
| [`z42.crypto/`](z42.crypto/README.md) · [`z42.compression/`](z42.compression/README.md) | 密码学算法与 `SecureRandom` / 压缩（Gzip·Zlib·Zstd·Brotli·LZ4）与 Tar·Zip 归档 |
| [`z42.net/`](z42.net/README.md) · [`z42.threading/`](z42.threading/README.md) · [`z42.diagnostics/`](z42.diagnostics/README.md) | TCP·UDP·DNS·TLS·HTTP·multipart 流式收发·SSE·WebSocket / 周期节拍器与高阶并发工具（`PeriodicTimer`·`Broadcast`·`Watch`·`AsyncLazy`·`StateMachine`·`Once`·`CountdownEvent`·`Barrier`·`Parallel`） / 结构化日志、请求上下文与堆诊断 |

## 基础用法

```bash
xtask build stdlib              # 编译全部 lib + 扁平视图（release）
```

## 如何测试验证

```bash
xtask test stdlib               # 跑全部标准库的 [Test]
xtask test stdlib <pkg>         # 单跑某个包（如 z42.json）
xtask check doc-lints           # 检查标准库公开 API 的 /// 文档注释（硬门）
```

## 关联文档

- 用法与规则（参考手册）：[标准库概览](../../docs/reference/src/stdlib/README.md)（各包页由源码 `///` 经 `xtask build docs` 生成）
- 设计 / 机制（实现内幕）：[标准库三层架构](../../docs/internals/src/stdlib/architecture.md) · [包划分与 interop 归属](../../docs/internals/src/stdlib/organization.md) · [API 准则](../../docs/internals/src/stdlib/api-guidelines.md)
- `[Native("__x")]` ↔ VM `BUILTINS` 对账：`src/runtime/src/corelib/native_decl_tests.rs`

## 核心文件

| 路径 | 职责 |
|---|---|
| `z42.workspace.toml` | 标准库 workspace 清单与产物输出模板 |
| `<pkg>/README.md` | 各包的职责、功能索引、验证命令与依赖关系 |
