# z42c.symbols

> 符号世界：收集 / 符号表 / 导入装载 / 类型模型 / 布局——自 z42c.semantics 拆出（semantics-split）。
> 命名空间 `Z42.Symbols`（与物理包一致，消费方的 `using Z42.Symbols` 即声明来源）。对 Binding 的活引用 0 处（#1351/#1355 清零）。

## 职责
符号收集（SymbolCollector 及各簇 pass）、符号表（SymbolTable 4 碎片）、导入符号装载（ImportedSymbolLoader + TsigReconcile 世界）、类型模型（Z42Type 家族）、类型代换/转换分类/基元模型/泛型约束/类型实参推断、类型实例内存布局（StructLayout + Custom / Query 分片）、常量求值（ConstEval）、类级访问强制（TypeRefAccess）。

`ImportedSymbolLoader` 先按命名空间汇总命中 `using` 的包。同包模块即使不连续也一起激活。
装载时优先处理这些包和 `z42.core`，再处理其余标准库和已声明的依赖，各档内保留输入顺序。
只有第一档时，两次泛型元数查询共用一张只读表。

## 功能索引

[SymbolCollector](src/Declarations/SymbolCollector.z42) 保留收集顺序，分部文件处理导入、基类、方法和类型检查。[InheritanceResolver](src/Declarations/InheritanceResolver.z42) 组织继承解析，分别检查实现、字段、密封限制与成员契约。[MaySuspendInfer](src/Declarations/MaySuspendInfer.z42) 负责调用关系传播，[函数体访问器](src/Declarations/MaySuspendInfer.Body.z42) 发现挂起点，[契约检查](src/Declarations/MaySuspendInfer.Contracts.z42) 校验声明。

[SymbolTable](src/SymbolTable/) 将作用域和类型解析分开。[ConstraintChecker](src/TypeModel/ConstraintChecker.z42) 按声明、实参和约束满足性组织。

| 功能 | 入口 |
|------|------|
| 符号收集 | `SymbolCollector.CollectAll`（各簇 pass 见 `src/Declarations/StubCollector.z42` 等） |
| 接口方差分析 | `Z42InterfaceType.ParameterVariance`，基于已收集的声明签名 |
| 类型解析 | `SymbolTable.ResolveTypeP` / `GetClass` / `GetInterface` |
| 导入装载 | `ImportedSymbolLoader.Load`（分阶段装载见 `src/Imports/ImportedSymbolLoader.LoadPhases.z42`） |
| 实例内存布局 | `StructLayout`（+ `.Custom` 自定义布局计算 · `.Query` 读端查询面分片） |
| 派发键 | `DispatchKeys.MangleKey` / `TypeKey` |
| 常量求值 | `ConstEval.Eval` |
| 类级访问 | `TypeRefAccess.CheckTypeRef` / `CheckExposure` |
| `[MustDispose]` 校验 | `DeclEnforcer.MustDispose`（声明形态 E0512）· `MustDisposeCheck`（槽位与逃逸判定 E0513） |
| `[StructLayout]` / `[FieldOffset]` 校验 | `HandlerRegistry.StructLayout`（实参解析与 `$StructLayout` 编码）· `DeclEnforcer.StructLayout`（形态 E0921 / 语义 E0922） |
| 可挂起与透传效应推导 | `MaySuspendInfer.Run`（调用图不动点推导 `MaySuspend` 与 `[NoSuspend]` 契约）· `PassthroughAsyncInfer.Run`（推导 `$PassthroughAsync`） |

## 关联文档
- [semantics README](../z42c.semantics/README.md)（Binding / BoundTree / Validation 留在那边）
- [self-hosting](../../../docs/internals/src/compiler/self-hosting.md)
- [架构总览：类型解析](../../../docs/internals/src/compiler/architecture.md#接口类型解析)

## 如何测试验证

[`tests/interface-resolution/z42.toml`](tests/interface-resolution/z42.toml) 覆盖接口的外围作用域、限定名、using / prelude、泛型实参与别名，以及查询间符号表变化。完整门禁使用仓库根的 `./xtask test`。

独立基准清单为 `benches/z42c.symbols.bench.interface.z42.toml`；产物落在 `artifacts/build/compiler/z42c.symbols/<profile>/benches/interface/`。十个 `[Benchmark]` 入口覆盖类回落、using 接口、内外层接口命中、全局接口、基元、未解析名字和泛型接口，另含直接 `GetInterface` 的 using 与内层命中控制。可执行入口接受作用域深度与场景编号（0–9），每次迭代解析同一类型表达式 256 次，符号表与表达式的创建不计入测量。

## 核心文件
`Declarations` 从本包声明收集符号，`Imports` 从依赖模块恢复符号。两条路径共用 `SymbolTable` 中的作用域与查询规则，类型表示、代换与布局归 `TypeModel`。

| 文件 | 职责 |
|------|------|
| `src/SymbolTable.z42`（4 碎片） | 类名→Z42ClassType / 顶层函数表 + 作用域解析 / FQN 视图 / 起源表 |
| `src/Declarations/SymbolCollector.z42` | 声明收集（类/接口/枚举/函数/属性；各簇 pass） |
| `src/Declarations/GlobalPrelude.z42` | `Global.z42` 双向契约校验（E0211/E0212/W0302）与 `global using`（命名空间 + 全限定包级类型别名）前端注入 |
| `src/Imports/ImportedSymbolLoader*.z42` | 消费从 TYPE、SIGS 与 IMPL 重建的模块记录，建立[跨包符号表](../../../docs/internals/src/compiler/imported-symbols.md#符号表装载) |
| `src/TypeModel/Z42Type.z42` | 语义类型层次（Prim/Class/Interface + Array/Void/Error/Unknown） |
| `src/TypeModel/Z42FuncType.z42` | 函数签名类型（形参 / 返回 + 跨包随签名搬运的逐参标注） |
| `src/TypeModel/StructLayout*.z42` | `struct` 与 `class` 字节精确布局（`Sequential` / `CUnion` / `Explicit` / `Auto` 计算、缓存与读端查询面） |
| `src/TypeModel/DispatchKeys.z42` | 派发键派生（MangleKey/TypeKey，定义与导入两侧共用） |
| `src/Declarations/ConstEval.z42` | 常量表达式求值（AST → ConstValue） |
| `src/SymbolTable/TypeRefAccess.z42` | 类级访问强制（静态簇） |
| `src/Declarations/MaySuspendInfer.z42` | 无染色函数/方法调用图 `MaySuspend` 不动点推导与 `[NoSuspend]` 声明校验 |
| `src/Declarations/PassthroughAsyncInfer.z42` | 高阶函数的 `$PassthroughAsync` 透传效应推导 |
