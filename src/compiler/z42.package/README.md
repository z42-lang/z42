# z42.package

## 职责
编译栈**基础库**：IR 内存模型 + zbc 单模块字节码格式 + zpkg 包格式后端 + 类型导出/依赖索引。
z42c / z42b / REPL·分析工具经本库**共享**「emit IR → zbc/zpkg 读写」实现。无编译器逻辑（IrGen 在 `z42c.emission`）。

包名 `z42.package`、命名空间 `Z42.Package`：它装的是「整个 package 文件的读写」——IR 内存模型是包文件的
**内容模型**，zbc 是它的编码，zpkg 是容器。工程清单模型在 `z42.project`（命名空间 `Z42.Project`）。

## 功能索引

[IR 模型](src/IR/Model/) 与 [指令](src/IR/Instructions/) 由 [编码器](src/Zbc/Encoding/) 写入字节码。[ZpkgReader](src/ZpkgReader.z42) 和 [ZpkgWriter](src/ZpkgWriter.z42) 负责包读写，[容器实现](src/Zpkg/Writing/) 负责组装各段。[包读取](src/Zpkg/Reading/) 按索引文件、类型、签名和接口实现分组。读取端复用 [段解码](src/Wire/Sections/) 和 [签名重建](src/Reconciliation/)。

命名空间：`Z42.IR`（IR 模型）/ `Z42.IR.BinaryFormat`（zbc 编解码）/ `Z42.Package`（zpkg 后端）。
IR 由 `z42c.emission` 的 IrGen 构建；本库只提供模型 + 序列化。

## 如何测试验证
`tests/` 下为 flat 单文件单元（`tests/<name>.z42`；stdlib 的 dir 单元发现要求目录里有 `source.z42`，
否则会被静默跳过，报「all 0 file(s) passed」），均不依赖 IrGen。完整 IR→zbc 往返（需 IrGen）在
`z42c.emission/tests/zbcreader`。

```bash
./xtask test stdlib z42.package          # 本库全部单元
./xtask test stdlib z42.package -k zpkg  # 只跑一个
./xtask test runtime                     # VM 读 tests/fixtures/ 的字节基线（zbc_compat、format_fixture_versions）
```

`tests/fixtures/{zbc-format,zpkg-format}/` 是两个 writer 的**签入字节基线**（不是 `[Test]` 单元）：
`.zbc` 一组由 `xtask build test` 就地重生，`git diff` 非空即格式漂移；`.zpkg` 一组按
[zpkg-format/README.md](tests/fixtures/zpkg-format/README.md) 的配方重生。格式 bump 的完整步骤见
[格式 bump 清单](../../../docs/internals/src/devinfra/format-bump.md)。

## 关联文档
- 格式 bump 流程：[格式 bump 清单](../../../docs/internals/src/devinfra/format-bump.md)
- 设计 / 机制：[self-hosting.md](../../../docs/internals/src/compiler/self-hosting.md)

## 核心文件

目录按文件格式划分。为兼容现有调用，字节码相关类型仍使用 `Z42.IR.BinaryFormat` 命名空间。

| 分组 | 文件 | 职责 |
|------|------|------|
| IR 模型 | `IR/Model`、`IR/Metadata`、`IR/Instructions` | 模块、函数、基本块、元数据及指令的操作数接口 |
| 字面量 | `Literals/NumericLiteral.z42`、`Literals/NumericCompat.z42` | 语义分析、常量折叠和编码共享整数解析与浮点文本规范化。旧种子调用由 NumericCompat 兼容 |
| 共享读写 | [Wire](src/Wire/) | 三种格式共用字节写入器、读取游标和段解码器 |
| zbc 格式 | `Zbc/ZbcFormat.z42`、`Zbc/Encoding`、`Zbc/Decoding` | 版本、操作码、确定性写入和解码 |
| zpkg 后端 | `Zpkg/Model`、`Zpkg/Writing` | `ZpkgSections` 生成共享段，`IPackagePayload` 选择 SIGS/MODS 或 FILE |
| .zsym 调试符号 | [ZsymReader](src/Zsym/ZsymReader.z42)、[ZsymWriter](src/Zsym/ZsymWriter.z42) | 读写帧名和源码行表，以 BLID 关联主包 |
| 插件 | `Zpkg/Model/PluginCapabilities.z42` | 插件能力与包类型标志 |
| 签名重建 | `Reconciliation` | `TsigReconcile` 通过 `IClassResolver` 查找基类和声明位置 |
| 元数据 | `Exports` | 导出类型与跨包依赖调用索引 |
| 包头探测 | `ZpkgHeader.Parse` / `Read` | 校验基本长度和魔数后读取版本、标志位，允许识别旧版本。完整读取使用 `ZpkgReader.Open` |
| 模块编码 | `ZpkgModuleEncoder` / `IZpkgModuleScheduler` | 默认串行。调用方可指定各模块的编码顺序，所有模块完成后仍按原序拼装 |
| Collections | `StrMap` / `StrIndex` | `StrMap`：string→object 开放寻址 map（编译器全程用）；`TryAdd` 单次探测并保持 first-wins，重复键不扩容；`StrIndex`：string→int 反查索引（无装箱、无删除），给插入序数组配 O(1) 查下标，`ZbcStringPool` / `IrGen` 字面量池用。内容哈希（BLID build_id、源文件变更检测）用 core 的 `Std.Hashing.Murmur3` |

`benches/strmap_tryadd_bench.z42` 覆盖增长、预留容量、混合重复键与纯重复键四条路径；
`benches/codec_bench.z42` 覆盖 `ZbcWriter.BuildStrs`、`StrsCodec.Decode` 与 `ByteWriter` UTF-8/varint/i64 热路径；
同一文件还覆盖跨模块命名空间签名读取、调试符号解码与重复帧查找。
运行 `./xtask bench stdlib z42.package`。槽号稳定期与扩容约束见
[自举编译器 · 共享查找表](../../../docs/internals/src/compiler/self-hosting.md#共享查找表)。

## 依赖关系
`z42.core`（prelude）+ `z42.encoding`（Utf8）+ `z42.io`（zpkg 文件）+ `z42.crypto`（`ZpkgBuilder` 的 Sha256Hex 入口）。**无** `z42c.*` 反依赖（叶子）。
