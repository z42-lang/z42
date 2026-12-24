# z42c.plugin

## 职责

编译期插件契约与执行引擎包，统一承载 Analyzer（`Z42.Analyzers`）与 Generator（`Z42.Generators`）两个命名空间。插件工程依赖本包（及 `z42c.syntax`）实现诊断规则或代码生成，编译器由 `z42c.pipeline` 驱动加载与执行；不承载语法解析器本身或常规语义绑定。

## 功能索引

[插件契约](src/Contracts/) 由调用者和宿主共享。[AnalyzerDriver](src/AnalyzerDriver.z42) 和 [GeneratorDriver](src/GeneratorDriver.z42) 负责执行，[分析器](src/Analysis/) 和 [生成器](src/Generation/) 子目录分别维护加载与上下文。


| 功能 | 入口 / 文件 |
|---|---|
| Analyzer 契约与驱动 | `Z42.Analyzers.Analyzer` / `AnalyzerDriver`（`src/Contracts/AnalyzerContracts.z42`、`src/AnalyzerDriver.z42`） |
| Analyzer 加载与 `[lints]` 配置 | `AnalyzerLoader` / `LintConfig`（`src/Analysis/AnalyzerLoader.z42`、`src/Analysis/LintConfig.z42`） |
| Generator 契约与多轮引擎 | `Z42.Generators.Generator` / `GeneratorDriver`（`src/Contracts/GeneratorContracts.z42`、`src/GeneratorDriver.z42`） |
| Generator 加载与拓扑排序 | `GeneratorLoader` / `GenContext` / `GenTopo`（`src/Generation/GeneratorLoader.z42`、`src/Generation/GenContextImpl.z42`、`src/Generation/GeneratorOrdering.z42`） |
| 内建 `[Forward]` 成员转发生成器 | `ForwardGenerator`（`src/Generation/ForwardGenerator.z42`） |

## 如何测试验证

```bash
./xtask build compiler              # 编译编译器域全部成员（含 z42c.plugin）
./xtask test compiler               # 编译器自举与单元 / CLI 夹具回归（含插件夹具）
./xtask test stdlib z42c.plugin     # 若含扁平 tests/*.z42 单元
```

## 关联文档

- 用法与规则（参考手册）：[插件（Analyzer / Generator / Hook）](../../../docs/reference/src/toolchain/compile-time-extensions.md) · [`[Forward]` 成员转发](../../../docs/reference/src/language/member-forwarding.md)
- 设计 / 机制（实现内幕）：[编译器架构总览](../../../docs/internals/src/compiler/architecture.md) · [Attribute 编译期管线](../../../docs/internals/src/compiler/attribute-pipeline.md)

## 核心文件

| 文件 | 职责 |
|---|---|
| `src/Contracts/AnalyzerContracts.z42` / `src/AnalyzerDriver.z42` / `src/Analysis/AnalyzerLoader.z42` | Analyzer 公开契约、运行驱动与插件加载 |
| `src/Analysis/LintConfig.z42` | `[lints]` 诊断级别配置解析与匹配 |
| `src/Contracts/GeneratorContracts.z42` / `src/GeneratorDriver.z42` / `src/Generation/GeneratorLoader.z42` | Generator / ModuleGenerator 契约、多轮生成驱动与加载 |
| `src/Generation/GenContextImpl.z42` / `src/Generation/GeneratorOrdering.z42` | 生成上下文与多生成器拓扑顺序 |
| `src/Generation/ForwardGenerator.z42` | 内建 `[Forward]` 成员转发代码生成 |

## 依赖关系

依赖 `z42.core`、`z42c.core`、`z42c.syntax`、`z42.project`；被 `z42c.pipeline` 及用户插件工程消费。
