# z42c — z42 自举编译器

## 职责
用 z42 编写的自举编译器：源码全 z42，端到端 `build` 跑通、自编译为 zpkg。z42c 是唯一编译器。编译器域的全部包都在 `src/compiler/` 这一个 workspace 里（`z42.workspace.toml` 为准，`default_members` 为十三个包，`z42.doc` 参与全 workspace 构建）。不放用户 stdlib（`Std.*`，在 `src/libraries/`）。

物理位置即「这是编译器域」的声明：普通工程的解析域只有 shipped `libs/`，看不到本 workspace 的包；要用得在 `[dependencies]` 里按名声明。

## 功能索引

从各包 `src/` 下的入口开始阅读。主文件保留对外调用和编排，按职责拆出的实现放在子目录，分部类可按类型名前缀查找。

| 子包 → zpkg | kind | 源码入口 | 命名空间 |
|------|:----:|------|------|
| `z42c.core` | lib | [Diagnostic](z42c.core/src/Diagnostic.z42)、[LineMap](z42c.core/src/Source/LineMap.z42)、[PrimitiveTypes](z42c.core/src/Names/PrimitiveTypes.z42) | `Z42.Core`（源文本与区间 / 诊断与渲染 / 退出码 / 语言特性 / 共享命名与基元表）|
| `z42c.syntax` | lib | [Lexer](z42c.syntax/src/Lexer.z42)、[Parser](z42c.syntax/src/Parser.z42) | `Z42.Syntax`（Lexer + Parser + AST + 诊断局部抑制 `SuppressionSet`）|
| `z42c.plugin` | lib | [AnalyzerDriver](z42c.plugin/src/AnalyzerDriver.z42)、[GeneratorDriver](z42c.plugin/src/GeneratorDriver.z42) | `Z42.Analyzers` + `Z42.Generators`（编译期插件契约包合一：analyzer 契约/加载/驱动/`[lints]` + generator 契约/加载/多轮引擎/内建 `[Forward]`）|
| `z42.package` | lib | [ZpkgReader](z42.package/src/ZpkgReader.z42)、[ZpkgWriter](z42.package/src/ZpkgWriter.z42) | `Z42.IR` / `Z42.Zbc` / `Z42.Package`（IR 模型 + zbc/zpkg/zsym 读写）|
| `z42.project` | lib | [ManifestLoader](z42.project/src/ManifestLoader.z42) | `Z42.Project`（`z42.toml` 清单模型）|
| `z42.build` | lib | [BuildPipeline](z42.build/src/BuildPipeline.z42) | `Z42.Build`（构建管线框架与进程调度）|
| `z42c.optimization` | lib | [IrOptPipeline](z42c.optimization/src/IrOptPipeline.z42) | `Z42.Optimization`（IR → IR 优化管线 + `Opt` 开关）|
| `z42c.symbols` | lib | [SymbolTable](z42c.symbols/src/SymbolTable.z42) | `Z42.Symbols`（符号收集 + 符号表 + 跨包导入装载 + 类型模型 `Z42Type` + struct 布局；不含绑定）|
| `z42c.semantics` | lib | [FrontEnd](z42c.semantics/src/FrontEnd.z42)、[SemanticDump](z42c.semantics/src/SemanticDump.z42) | `Z42.Semantics`（绑定 + 类型检查 + 校验，不含代码生成）|
| `z42c.emission` | lib | [CuCompile](z42c.emission/src/CuCompile.z42)、[PackageCompilation](z42c.emission/src/PackageCompilation.z42) | `Z42.Emission`（代码生成 Bound → IR + 单文件 / 包编译编排 `IrDump`）|
| `z42c.pipeline` | lib | [Z42cCompiler](z42c.pipeline/src/Z42cCompiler.z42)、[Z42cReplCompiler](z42c.pipeline/src/Z42cReplCompiler.z42) | `Z42.Pipeline`（编排 / 依赖扫描 / workspace / 增量）|
| `z42c.driver` | **exe** | [Main](z42c.driver/src/Main.z42) | `Z42.Driver`（CLI = `z42c` 入口）|
| `z42.scripting` | lib | [Script](z42.scripting/src/Script.z42) | `Z42.Scripting`（REPL / 脚本 eval 内核）|
| `z42.doc` | lib | [DocQuery](z42.doc/src/DocQuery.z42)、[DocLint](z42.doc/src/DocLint.z42) | `Z42.Doc`（`z42 doc` 引擎：语法级符号索引 + 名字解析 + 输出）|

包间依赖由 `[workspace.build.graph]` 声明，`z42c build --workspace` 只解析当前成员的前置闭包和外部依赖。冷启动由 `_ensureBootstrapSelfDepLibs` 破 z42c ⇄ z42.package 环预建，见 [self-hosting.md](../../docs/internals/src/compiler/self-hosting.md) 轴 ④。

`z42c` 通过 `z42c.driver/src/Main.z42` 路由 `build` 等命令。CLI 与 HostTarget 共享
`z42c.pipeline/src/Incremental/IncrementalCompilation.z42` 的文件增量引擎，各自保留入口策略。

## 基础用法
```bash
./xtask build compiler     # 编整个编译器域 → artifacts/build/compiler/<pkg>/<profile>/{dist,cache}/
```

## 如何测试验证
```bash
./xtask test compiler      # z42c 自举不动点 + smoke；跑 tests/<unit>/*.z42.toml 目录单元（semantics / emission / pipeline）
./xtask test stdlib <pkg>  # 扁平 tests/*.z42 的包：z42c.core / z42c.syntax / z42.package / z42.project / z42.build / z42.scripting
```
`<member>/tests/<unit>/*.z42.toml` 是独立 lib 项目，由 `xtask test compiler` 单独构建并运行，不是 workspace member；
`z42c build --workspace` 对其报 WS007（orphan manifest）——非致命、纯提示，可忽略。

## 关联文档
- 架构 / 受限写法 / 对账策略：[self-hosting.md](../../docs/internals/src/compiler/self-hosting.md)
- 编译器总览：[architecture.md](../../docs/internals/src/compiler/architecture.md)

## 核心文件
| 路径 | 职责 |
|------|------|
| `z42.workspace.toml` | workspace 清单：members / default_members / `[workspace.build]` 产物布局和依赖图 |
| `<pkg>/README.md` | 各子包自己的职责、功能索引与核心文件 |

## 依赖关系
依赖 stdlib（`src/libraries/`，自动可用）。
