# z42c.core

## 职责
编译器与语言工具链共用的零依赖地基层（命名空间 `Z42.Core`）：承载源文本与位置模型、诊断与退出码契约、语言特性开关，以及跨语法 / 符号 / 语义 / 发射 / 工具链共享的语言命名与基元类型表。无兄弟依赖，被 `z42c.*` 各子包与 `z42d` 等开发工具直接引用。

本包是 **host-platform-independent 可移植前端地基**，供 `z42c` 编译器与 scripting / devtools 共享；不属于 `Std.*` 标准库 API 面，仅随 stdlib 阶段一同构建分发。冷启动破环预建与受限写法（无 enum / 类字段无泛型）见 [self-hosting.md](../../../docs/internals/src/compiler/self-hosting.md) 轴 ④。

## 功能索引
| 功能 | 入口 |
|------|------|
| 进程退出码契约 | `ExitCode`（`Ok` / `BuildError` / `UsageError`）|
| 编译并行度配置 | `ParallelConfig`（宿主默认串行，CLI 启动时设置线程数）|
| 源码区间与行表 | `Span`、`LineMap`（标量偏移 ↔ 1 基行列 / 0 基 UTF-16 列）、`SourceText`、`SourcePath` |
| 诊断模型与收集 | `Diagnostic`、`DiagnosticSeverity`、`DiagnosticBag` |
| 诊断码目录与渲染 | `DiagnosticCodes`、`DiagnosticCategory`、`DiagnosticCatalog`、`DiagnosticRenderer` |
| 语言特性开关 | `LanguageFeatures`（`IsEnabled` / `Has` / `Phase1Profile`）|
| 语言命名与基元表 | `Prelude`、`PrimitiveTypes`、`OperatorNames`、`SyntheticNames`、`TupleFacts`、`ProtocolNames` |

## 如何测试验证
```bash
./xtask test stdlib z42c.core    # tests/{diag,features,names,parallel_config,source}.z42
```
`xtask test compiler` 只运行 `tests/<unit>/*.z42.toml` 目录单元，本包的扁平 `tests/*.z42` 通过 `xtask test stdlib z42c.core` 执行。

## 关联文档
- 自举与预建约束：[self-hosting.md](../../../docs/internals/src/compiler/self-hosting.md)
- 错误码体系：[error-codes.md](../../../docs/internals/src/compiler/error-codes.md)

## 核心文件
| 文件 | 职责 |
|------|------|
| `src/Span.z42` | 源码区间 `[Start, End)`、区间合并与位置格式化 |
| `src/ExitCode.z42` | 编译器与构建工具共用的进程退出码常量 |
| `src/ParallelConfig.z42` | 编译期文件级并行线程数配置 |
| `src/LanguageFeatures.z42` | 语言特性开关与 profile 集 |
| `src/DiagnosticSeverity.z42` | `Error` / `Warning` / `Info` 严重度常量 |
| `src/Diagnostic.z42` | 单条编译诊断结构与标准单行格式化 |
| `src/DiagnosticBag.z42` | 诊断收集器、回滚快照与 EOF 未完成标记 |
| `src/DiagnosticCodes.z42` | `E01xx`–`E11xx` / `W06xx`–`W08xx` 诊断码常量表 |
| `src/Diagnostics/DiagnosticCatalog.z42` | 诊断码阶段分类（`DiagnosticCategory`）与默认严重度查询 |
| `src/Diagnostics/DiagnosticRenderer.z42` | CLI 分组标题、缩进行及带源码上下文与 `^~~~` 指示符的片段渲染 |
| `src/Source/LineMap.z42` | 源文本行首偏移与宽字符索引（标量列 + LSP UTF-16 列双向换算）|
| `src/Source/SourceText.z42` | 带惰性 `LineMap` 的源文本容器与按行切片 |
| `src/Source/SourcePath.z42` | 诊断源文件路径的基准目录相对化呈现 |
| `src/Names/Prelude.z42` | 隐式 prelude 包名（`z42.core`）与免 `using` 命名空间集 |
| `src/Names/PrimitiveTypes.z42` | 14 个内建基元/引用类型的 canonical 关键字、包装类名、FQN 与拓宽表 |
| `src/Names/OperatorNames.z42` | 可重载二元/一元/复合赋值与用户转换运算符的 `op_*` 双向映射表 |
| `src/Names/SyntheticNames.z42` | 属性/索引器访问器、`__prop_` 后备字段、构造器与协议豁免方法命名约定 |
| `src/Names/TupleFacts.z42` | `ValueTuple2`..`ValueTuple8` 元数边界、保留字段名与类型名精确识别 |
| `src/ProtocolNames.z42` | `foreach` 等语法糖协议成员查找名 |

## 依赖关系
无（叶子包，仅依赖自动可见的 `Std.*` 标准库）。
