# 架构总览

> **页型**: 机制页 ｜ **代码**: `src/compiler/`（z42c）· `src/toolchain/builder/` + `src/compiler/z42.build/`（z42b）
> **相关**: [源代码编译流程](source-compile.md) · [工程模型、依赖解析与工作区编译](project-model.md) · [项目构建与发布编排](../toolchain/z42b.md)

## 两个角色

- **z42c** — 编译器本体，负责将 `.z42` 源码编译为 `.zpkg`
- **z42b** — 构建编排器，负责将项目从编译推进至发布（裁剪、原生构建、打包）；其中的编译环节经 `ICompiler` 接口在同一进程内交由 z42c 完成，不另起编译器子进程

```mermaid
graph LR
    L[launcher<br/>z42 build/publish] --> B[z42b]
    B -->|编译时·ICompiler| C[z42c]
    C --> ZP[.zpkg]
    B --> DIST[发布产物]
```

## z42c 的组成

在各包的 `src/` 下按处理阶段查找代码。目录划分不引入新的包或命名空间。

| 包 | 从输入到输出的查找路径 |
|---|---|
| `z42c.syntax` | `Lexer` 生成词元，`Parser` 解析并恢复错误，`SyntaxTree` 定义语法节点 |
| `z42c.symbols` | `Declarations` 收集声明，`Imports` 加载外部符号，`SymbolTable` 管理作用域和查询，`TypeModel` 表达类型与布局 |
| `z42c.semantics` | `Binding` 发起绑定，`TypeChecking` 和 `OverloadResolution` 决定类型与调用目标，`Constraints` 检查访问与实参限制，`FlowAnalysis` 检查控制流与覆盖性，结果由 `BoundTree` 表达 |
| `z42c.emission` | `Compilation` 编排编译，`Lowering` 降低高层结构，`IRBuilder` 生成指令，`DebugInfo` 生成行表与局部变量快照 |

z42c 按职责与依赖顺序分层；`driver` 是唯一的可执行程序，也就是 `z42c` 命令。**物理布局**：全部在 `src/compiler/` 这一个 workspace 里——可移植前端 `z42c.core` / `z42c.syntax`，符号层 `z42c.symbols`（符号收集 / 符号表 / 跨包导入装载 / 类型模型 / struct 布局；物理上独立成包，命名空间 `Z42.Symbols`），语义层 `z42c.semantics`（绑定 / 类型检查 / 校验 / 导出抽取），后端四包 `z42c.optimization` / `z42c.emission` / `z42c.pipeline` / `z42c.driver`，编译期扩展 `z42c.plugin`（一个包双命名空间：`Z42.Analyzers` analyzer 契约 + 引擎只读 AST；`Z42.Generators` generator 契约 + 多轮引擎改写源码结构），IR·后端库 `z42.package`（含 zbc/zpkg 后端），清单模型 `z42.project`。依赖单向无环，各包细节见后续各章。符号层与语义层零引用代码生成层（`emission`：Bound → IR + 编译编排），代码生成只对无错误的程序运行。同一 workspace 还住着三个不属于 z42c 本体的编译器域库：`z42.build`（z42b 构建框架，见下）、`z42.doc`（文档索引与 `z42 doc`，见[文档索引与 `z42 doc`](../toolchain/doc.md)）、`z42.scripting`（REPL / 脚本引擎，见 [REPL](../toolchain/repl.md)）。

| 包 | 职责 | 关键文件 |
|------|------|---------|
| `z42c.core` | 基础设施：`Span` / `Diagnostic` / `DiagnosticBag` / `DiagnosticCodes` / `LanguageFeatures` | `Span.z42`、`Diagnostic*.z42`、`LanguageFeatures.z42` |
| `z42c.syntax` | **语法层**：Lexer + Parser + AST | `TokenKind.z42`、`Lexer.z42`、`Parser.z42`、`Ast.z42`、`Stmt.z42`、`Decl.z42`、`TypeExpr.z42` |
| `z42c.symbols` | **符号层**：符号收集（`SymbolCollector` 及各簇 pass）、符号表、跨包导入符号装载、attribute 脱糖（`HandlerRegistry` / `AttributeSynth`）、类型模型（`Z42Type` 家族）、类型代换 / 转换分类 / 泛型约束、struct 布局、常量求值、类级访问强制；只依赖 `z42c.core` / `z42c.syntax` / `z42.package` | `SymbolCollector.z42`、`SymbolTable.z42`、`ImportedSymbolLoader.z42`、`Z42Type.z42`、`StructLayout.z42` |
| `z42c.semantics` | 语义分析（绑定 + TypeCheck + 流 / 依赖校验 + 导出抽取），不含代码生成；**不得引用** `z42c.emission` | `TypeChecker.z42`、`ExprTyper.z42`、`BoundExpr.z42`、`FrontEnd.z42` |
| `z42c.emission` | Codegen（Bound → IR，用 `z42.package` 的模型）+ 单文件 / 包编译编排；只对无错误的程序生成 | `IrGen.z42`、`ExprEmitter.z42`、`IrDump.z42`、`CuCompile.z42` |
| `z42c.optimization` | IR → IR 优化管线（只依赖 `z42.package`）+ `Opt` 开关 | `IrOptPipeline.z42`、`IrOptInfo.z42`、`OptSet.z42`、`IrInline.z42` |
| `z42c.pipeline` | 编译管线编排 + 依赖扫描 + `CacheStore`（增量缓存）；workspace 规划在 `z42.project` 的 `WorkspacePlan` | `BuildSession.z42`、`DepScan.z42`、`CacheStore.z42` |
| `z42c.driver` | CLI 入口（exe）：`Main.z42` 只做命令分派，各命令体独立成文件 | `Main.z42`、`BuildCommand.z42`（参数解析）、`BuildRun.z42`（单包构建相位）、`BuildOutputs.z42`（产物写出）、`WorkspaceBuild.z42`、`SingleFileCommand.z42` |

> IR / zpkg 后端（`IrModule` / `IrInstr` / `ZbcWriter` / `ZpkgWriter` / `ZpkgBuilder` / `TsigReconcile` /
> `DependencyIndex` 等）在 `src/compiler/z42.package/`——见其 README。清单模型 `.z42.toml` 解析在
> `src/compiler/z42.project`。

```mermaid
graph TD
    core[core·基础设施]
    ir[ir·IR+zbc/zpkg]
    syntax[syntax·Lexer/Parser/AST] --> core
    analyzers[z42c.plugin·analyzer 契约/加载/驱动] --> core & syntax
    project[project·manifest] --> ir
    optimization[optimization·IR→IR 优化] --> ir
    symbols[symbols·符号收集/符号表/类型模型/布局] --> core & syntax & ir
    semantics[semantics·绑定/TypeCheck/校验] --> core & syntax & ir & symbols
    generators[z42c.plugin·generator 契约/引擎] --> core & syntax & symbols & semantics
    emission[emission·IrGen/编译编排] --> core & syntax & ir & optimization & symbols & semantics
    pipeline[pipeline·管线编排] --> core & syntax & analyzers & symbols & semantics & generators & emission & optimization & ir & project
    driver[driver·exe·z42c 命令] --> pipeline & emission & semantics & symbols & optimization & ir & core
```

## 编译期指令选择

语义分析确定运算的类型和转换规则，IR 生成与优化阶段应尽早把可证明的结论表达为指令或元数据。
例如，有符号和无符号整数的右移可能产生不同结果。若编译器已确定左操作数的符号性，
就应让执行引擎直接取得这个信息，避免每次执行都查寄存器类型表。
无法静态确定时保留通用操作。编译器与 VM 的分工见[优化管线](../runtime/optimization-pipeline.md#优化前置与通用性)。

### 整数局部变量的寄存器类型

初始化表达式和局部变量都具有整数类型时，发射器按局部变量的声明类型分配寄存器。
例如 `ulong x = 0` 中，字面量可以是 `int`，而 `x` 后续可能接收最高位为 1 的无符号值。
右移、除法和比较依赖源寄存器的符号性。兄弟作用域中同名局部变量的整数标签不同时，
发射器分别分配槽位，保证复制传播和寄存器压缩后仍可区分这些类型。
这个选择只决定寄存器类型，不额外插入截断操作。

### 用简单的语法表达优化所需的约束

优先让编译器自动推导。若编译器难以可靠推导某项约束，而开发者能自然地表达它，
可以借鉴已有的 `readonly` 和 `const`，在确有必要时引入简单的声明语法。

- [`readonly`](https://z42-lang.github.io/z42/reference/language/readonly-fields.html) 表达字段在构造完成后不可重新赋值。编译器可据此在安全时消除重复读取。字段所引用的对象仍可能变化。
- [`const`](https://z42-lang.github.io/z42/reference/language/const.html) 表达值在编译期已确定。编译器可直接代入常量，折叠表达式并消除不可达分支。

**简单易用是引入语法的前提。** 开发者只需理解声明允许和禁止什么，无需了解优化算法或 VM 执行模式。
编译器负责检查约束，在违反约束的位置给出清晰诊断。能用已有语法表达的意图，避免再增加修饰符或要求组合多种标注。

### 用指令和跨包摘要表达优化机会

当一类操作有更高效的实现时，优先让编译器证明适用条件。现有 IR 难以直接表达这项操作时，
可以新增语义明确、可复用的指令，由编译器选择，VM 负责执行。这样，VM 无需在加载或调用时反复分析函数体。

以构造函数为例，下面是一种设计方案。新指令和摘要均为示例，尚未定义为字节码或包格式的一部分。

1. **定义方证明。** 若构造函数只把参数按顺序写入新对象的字段，编译器可以提取有序的参数与字段映射。
   证明范围要覆盖基类构造和字段初始化。若会遗漏可观察的副作用或改变异常顺序，保留普通构造调用。
2. **跨包传递。** 同包编译可以直接使用分析结果。跨包时，定义方可在 [.zpkg](../formats/zpkg.md)
   中为对应的构造函数导出可选的优化摘要，记录构造函数标识、适用条件和有序映射。
   调用方通过[跨包符号导入](imported-symbols.md)获取这些信息，无需依赖实现源码。
3. **调用方生成。** 调用方编译器核实目标和适用条件后，可生成一条“分配并按映射初始化字段”的指令。
   它与普通构造调用保持相同的参数求值顺序、对象初始化语义和异常行为，VM 仍负责分配与 GC 写屏障。
4. **依赖变化时失效。** 即使签名不变，构造函数也可能新增校验或其他副作用。使用摘要生成的代码要与
   对应的依赖实现绑定。摘要缺失、版本不兼容或无法证明绑定有效时，生成普通调用。
   若部署时允许替换依赖，则需在绑定时校验并能回退，或在替换后重新编译调用方。

## 接口类型解析

`SymbolTable.ResolveTypeP` 的接口分支先从内到外查外围作用域链，直接处理命中的定义；失败后调用 `_resolveIface`，将作用域搜索起点设为链长，继续查全限定键、文件 using，最后查 prelude。`GetInterface` 和 `HasInterface` 从起点 0 开始，仍查完整条链。跳过外围链的前提是已经查完整条链，且期间没有修改作用域或接口表。选定定义后才解析类型实参，构造实例化接口；没有接口命中时继续类等既有分支。查询不保存跨调用缓存，因此后续作用域、别名或符号表变化在下一次解析时可见。

类分支另外需要处理每层作用域内的泛型 arity 键优先级，不能按接口分支简单合并查找循环。接口解析的回归与成本控制入口见[符号包 README](https://github.com/z42-lang/z42/blob/main/src/compiler/z42c.symbols/README.md)。

## union 的分支绑定

符号收集先登记 union 的限定类型名，再按声明顺序解析分支签名。分支符号保存标签序号、载荷类型和字段名。
泛型匹配使用被匹配值的类型实参来代换分支签名，构造则使用限定分支名前的类型实参。

构造和位置模式的绑定节点保存同一分支符号。构造复用实参绑定，模式逐字段递归绑定。
穷尽检查按分支和载荷列逐步筛选无守卫的匹配臂，对布尔值分别检查两个值，对嵌套 union 递归检查每个分支。
编译器的单文件和包构建入口检查 union 的布局和使用位置，再生成可执行产物。

## union 的值布局

符号收集在分支签名绑定后计算具体 union 的布局。标签从零开始，按分支数使用 1、2 或 4 字节，位于值的开头。
所有分支共享载荷起点。载荷区承载最大的分支，字段依声明顺序做自然对齐，整个值末尾按最大对齐补齐。
只有单个 `int` 载荷字段的联合值步长为 8 字节，最大载荷变为两个 `int` 时步长为 12 字节。

聚合字段的偏移相对于其所属的聚合起点。嵌套 union 的布局保留它自己的标签和每个分支的引用字段，供运行时只扫描活动分支。
布局沿内联值字段递归计算，遇到数组或类引用即可结束该路径。无限大小的递归值组合报 `E0511`。泛型值的具体布局随特化接入。

无引用的单字 union 在寄存器中使用 64 位字。构造沿字段布局写入掩码后的位，分支模式先检查标签，再恢复各个载荷的原类型。浮点载荷以 IEEE 754 位模式存储。
更宽的无引用 union 复用帧内值存储，按布局的精确字节数分配。编译器在函数入口预留值槽，循环内构造复用同一位置，返回值复制到调用方预留的槽。
对类实例的宽 union 字段执行 `is` 分支判断时，如果模式不绑定或比较载荷（例如 `this._item is Choice.Pair(_, _)`），编译器用 `__union_field_tag` 直接读取标签。接收者只求值一次。需要载荷的模式仍读取完整快照，属性访问仍调用 getter。
对同类字段执行 `switch` 表达式或语句时，编译器先检查所有分支。若只有分支标签、通配符和默认分支，匹配只需读取一次标签。任何分支需要载荷或绑定整个值时，匹配会直接复用字段读取产生的独立快照。即使守卫改写了原字段，后续分支仍匹配进入 `switch` 时的值。
结构体载荷按叶子字段写入标签后的公共载荷区。嵌套 union 保留自身的标签和布局。匹配时重建对应的载荷值，通配字段跳过读取。
含引用的 union 使用同一个帧槽保存字节区和引用槽，引用容量取最大分支。编译器为字段及嵌套载荷分配引用槽序号，构造在一次替换中写入活动值并清除空余槽。
union 类型名保留在静态签名中。解释器和 JIT 复用现有指令，构造、赋值和按值调用无需逐值堆分配。虚方法和接口调用使用既有分派槽，将宽值的隐藏返回槽放在最后一个实参之后。
泛型、堆内联存储和跨包类型元数据随相应运行时路径接入。

## z42b 的构建阶段

z42b 位于 `src/toolchain/builder/`（`z42b.zpkg`），由 launcher 分发（`build` / `publish` / `run --rid` …），驱动一条固定的构建流水线（框架位于 `src/compiler/z42.build/`），平台相关逻辑由各 workload 以 `: WorkloadBase` 注入：

```
Resolve → Compile → Trim → Assets → Configure → GenerateProject → NativeBuild → Package
```

## 两条主数据流

**A · 源代码编译**（z42c 内部，详见[源代码编译流程](source-compile.md)）

```mermaid
graph LR
    S[source.z42] --> Lexer --> Parser/AST --> TypeCheck --> IrGen --> W[Zbc/ZpkgWriter → .zpkg]
```

**B · 项目构建编排**（z42b 的构建阶段，详见[项目构建与发布编排](../toolchain/z42b.md)）：即上文的构建流水线，其中 **Compile 阶段**经 `ICompiler` 接口调用流程 A 完成编译、产出 zpkg，随后继续裁剪与打包等阶段。z42b 把整份清单随请求传入，编译器侧由 `z42c.pipeline` 的 `BuildSession` 按清单决议全部编译旋钮——与 `z42c build` 读同一组清单段（`z42c build` 走 driver 自己的 `BuildRun.z42`，不并入 `BuildSession`；两者共用 `ManifestKnobs.Resolve` 与 `PackageCompile.Compile`）。

## 现状

- z42.build 框架：接口已落地，管线里只有 `Compile` 阶段有实现，`_selectWorkload` 仍返回 no-op 的基类（各阶段现状见 [z42b](../toolchain/z42b.md)）。
- z42b CLI：`new` / `build` / `publish` / `export` / `test` / `bench` / `clean` 均已接入（`builder_cli.z42` 注册；各动词进哪条路径见 z42b 页「定位与进入方式」）。

## 编译服务契约边界

`z42c.pipeline` 同时拥有编译/REPL 契约与实现。build 与 scripting 静态依赖 pipeline，后者不反向依赖二者。
编排框架 `z42.build` 消费契约并提供 BuildPipeline/PackageScheduler，driver 与 builder 仍依赖这些实际实现。
编译契约与增量缓存使用 `Z42.Pipeline`，构建框架使用 `Z42.Build`。契约依赖 project 的清单与 workspace 域模型。
