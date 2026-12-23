# z42c.semantics

## 职责
接收 [z42c.symbols](../z42c.symbols/README.md) 收集的符号表，在绑定时检查类型、决议重载并生成带类型的 Bound 树，再分析控制流与依赖。单文件前端由 `FrontEnd` 统一调度，也可单独提取导出签名。

**不做**：代码生成与编译编排（Bound → IR、`IrDump` / `CuCompile`、`CompiledModule`）——在 [`z42c.emission`](../z42c.emission/README.md)；IR 优化在 [`z42c.optimization`](../z42c.optimization/README.md)。

## 功能索引

[TypeChecker](src/TypeChecking/TypeChecker.z42) 保存绑定上下文并组织推断。类型引用、装箱、转换和操作数规则分别见同名前缀的分部文件。[StmtBinder](src/Binding/StmtBinder.z42) 负责语句派发，资源释放、控制流、解构、局部变量与函数绑定分别实现。

[FlowAnalyzer](src/FlowAnalysis/) 按语句、表达式、空值检查与事实集合组织。[重载解析](src/OverloadResolution/) 分离默认值、实参映射和签名检查。

命名空间 `Z42.Semantics`。

| 功能 | 入口 |
|------|------|
| 符号收集（z42c.symbols） | `new SymbolCollector().Collect(cu)` → `SymbolTable` |
| 绑定 + 类型检查（Pass 1） | `new TypeChecker(diags).Infer(cu, symbols)` → `SemanticModel` |
| Bound dump | `SemanticDump.DumpBody(src, key)` / `ErrorCount(src)` |
| 单文件前端 | `FrontEnd.Check(src, file, imported)` / `Collect(src, file)` → `FrontEndResult` |
| 源 → TSIG 导出面 | `FrontEnd.ExtractExports(src, file, ns)` → `ExportedModule`（只看声明，不经代码生成）|

## 目录结构

源码按功能分子目录。命名空间不随目录变，全部是 `Z42.Semantics`。
同一个 partial 类的各碎片必须在**同一个目录**：碎片按路径序合并，主碎片（路径最小者）决定合并后的字段 / 成员顺序。

| 目录 | 内容 |
|------|------|
| `src/BoundTree/` | Bound 树节点（表达式 / 语句 / 模式）、visitor 接口（`IBound*Visitor<R, D>`、`Unit`）、`SemanticModel` |
| `src/Binding/` | 声明、语句和模式绑定，成员查找与迭代协议 |
| `src/TypeChecking/` | `TypeChecker` 调度表达式类型检查、类型实参推断与异步语义 |
| `src/OverloadResolution/` | 收集重载候选、映射实参与形参、选择签名并替换返回类型 |
| `src/Constraints/` | 检查可访问性、泛型候选适用性、方法类型参数使用与 ref 实参 |
| `src/FlowAnalysis/` | 可达性、明确赋值、模式穷尽性与联合类型覆盖 |
| `src/Validation/` | 声明位类型引用、可空值类型校验、跨包依赖收集与多余 using 告警 |
| `src/Exports/` | 导出签名（TSIG）提取 |
| `src/` | 单文件前端 `FrontEnd`、`SemanticDump` 门面 |

**分层**：本包**不得引用** `z42c.emission`（`Z42.Emission`）——依赖只能是 `z42c.emission` → 本包单向。代码生成用到的
声明事实由 `z42c.symbols` 的 `DeclFacts` 提供，常量编码由本包的 `ConstBlob` 提供。

## 如何测试验证
```bash
./xtask test compiler        # tests/<unit>/ 全部 [Test] 单元 + 自举不动点；全部 PASS 即通过
```
`tests/` 按子系统分单元目录（typecheck / collect / overload / pattern / directives / conversion 等；analyzer / generator 单元在 [`z42c.plugin/tests/`](../z42c.plugin/tests)），每个单元自带 `*.z42.toml`。codegen / zbc / zbcreader 单元在 [`z42c.emission/tests/`](../z42c.emission/tests)。

## 关联文档
- 设计 / 机制：[architecture.md](../../../docs/internals/src/compiler/architecture.md)、[binder-hierarchy.md](../../../docs/internals/src/compiler/binder-hierarchy.md)、[generics.md](../../../docs/internals/src/compiler/generics.md)、[access-control.md](../../../docs/internals/src/compiler/access-control.md)、[self-hosting.md](../../../docs/internals/src/compiler/self-hosting.md)

## 核心文件
| 文件 | 职责 |
|------|------|
| `src/OverloadResolution/CallParams.z42` | **按名字找形参的唯一出处**：`CanName` / `Count` / `IndexOf`——本地看 `MethodDecl`、导入看 `Z42FuncType.ParamNames`。`OverloadResolver.Map`（重载决议）与 `OverloadBinder._adaptArgs`（实参归位）共用。机制见 [book 命名实参](../../../docs/reference/src/language/named-arguments.md) |
| `src/BoundTree/BoundExpr.z42` | 表达式基类 `BoundExpr` 定义 `Type()`、`Accept`、`Dump` 和保守判断局部变量是否保持不变的 `PreservesLocals`。同文件包括字面量、插值、标识符、函数引用、成员与索引访问、静态读取、捕获、默认值和错误节点 |
| `src/BoundTree/BoundCall.z42` | 直接、虚方法、基类构造器、union 和静态见证调用的构造入口，集中保存接收者、目标签名与结果类型 |
| `src/BoundTree/BoundExprOp.z42` | 运算、方法组、间接调用、类型转换、构造和 lambda 等表达式节点 |
| `src/BoundTree/BoundStmt.z42` | Bound 树**语句节点**：base `BoundStmt` + decl / return / expr-stmt / local-fn / block / if / try·catch·finally / throw / while·do-while / switch / for / foreach / break / continue；BoundSwitchCase/BoundSwitchArm 持 BoundPattern + Guard |
| `src/BoundTree/BoundPattern.z42` | Bound 树**模式节点**：base `BoundPattern` + Wildcard/Constant/Type/Binding/Positional(record 解构)/Property；携 resolved 类型 + 字段名/类型 + 绑定名 |
| `src/Binding/PatternBinder.z42` | **模式绑定**：syntax Pattern → BoundPattern。裸名两级歧义消解（类型 vs 常量 vs 绑定）+ record 位置模式 `IsRecord`/arity 校验 + 字段类型递归 + 绑定注册 TypeEnv。switch/is 共用。机制见 [book 模式匹配](../../../docs/reference/src/language/pattern-matching.md) |
| `src/TypeChecking/TypeChecker.z42` | Pass 1：集中 if-is 调度 `_bindExpr`/`_bindStmt`，绑定方法体 + 类型检查 |
| `src/Binding/ForeachProtocol.z42` | **`foreach` 可迭代协议判定**：静态类型 → 走哪条发射路径（数组 / 整数索引面 / `GetEnumerator()`）。判定只看**成员面**（`MethodsOf`/`FieldsOf` 两张表），不看类型走哪条继承线——类与接口在 z42 里是两条独立继承线。计数成员两档（`Count`→`Length`，`CountOf`）也收在这里：路径选择与发射参数共用这一份。用户面见 [book 迭代](../../../docs/reference/src/language/iteration.md) |
| `src/Constraints/AccessChecker.z42` | 访问权限强制：`CheckAccess` 对 private/protected/internal 成员访问 emit E0404；机制见 [book](../../../docs/internals/src/compiler/access-control.md)。类型引用与暴露检查见 `z42c.symbols` 的 `TypeRefAccess`。 |
| `src/BoundTree/BoundVisitor.z42` | Bound 树 visitor 接口 `IBoundExprVisitor<R, D>` / `IBoundStmtVisitor<R, D>` / `IBoundPatternVisitor<R, D>`（每个节点类一个 Visit 方法，节点经抽象 `Accept<R, D>(v, d)` 分派）+ 占位类型 `Unit` |
| `src/BoundTree/SemanticModel.z42` | 类型检查产物：符号表 + 各方法/函数体 Bound 树（key="Class.Method"/func 名） |
| `src/FrontEnd.z42` | 单文件前端的唯一口径：parse → `RunAst` → `CollectAll` → 诊断按相位合并 → `Infer`。`--emit-zbc` / `--dump-ir`（`IrDump.BuildModuleDOpt`）、IR dump 单测、`SemanticDump`、`ExtractExports`（源 → TSIG，`Collect` 后调 `ExportedTypeExtractor.Extract`）共用 |
| `src/SemanticDump.z42` | 纯函数工具：源 → bound s-expr / 诊断计数（[Test] + driver `--dump-bound`） |
| `src/Validation/DeclTypeUses.z42` | 声明位类型引用的补录：`Infer` 末尾把本文件全部声明里的 TypeExpr 在挂了记录器的视图上再解析一遍（成员签名 / 基类列表 / 接口 / delegate / 约束 / impl），只记录、不发诊断 |
| `src/Validation/NullableValueTypes.z42` | E0476 的语义半边：类型写法里 `X?` 的 X 解析成 struct / enum ⇒ 报错（基元关键字由解析器报）；挂在 `ChkAmbiguousBareNameT`（方法体类型位）与 `DeclTypeUses`（声明位） |
| `src/Validation/DepUseCollector.z42` | 绑定树上的跨包依赖收集（bound visitor，完备性由编译器保证）：补「接收者类型没写出来」的导入实例调用；与绑定期 `NoteDepUse` 合并成文件依赖集（`CuCompile.DepRefsOf`，DEPS / E0436 / W0607 的判据），不经代码生成 |
| `src/Validation/UsingLint.z42` | 多余 `using` 告警：W0607 不必要（没用到 / prelude / 外围）、W0608 重复（同文件 / 已有 global using）；判据与 E0436 同一份用法集合。由 `z42c.pipeline` 的 `UsingLintGate` 在包编译后调用并传入级别（清单 `[lints]` 可按码调级） |
| `src/TypeChecking/ExprTyper.z42` / `AssignTyper.z42` / `CollectionTyper.z42` / `ConstructTyper.z42` / `TypeOpTyper.z42` | 各类表达式的绑定与类型推断。赋值和自增自减共用写入检查，复合赋值按二元运算结果检查写回转换，普通写入与 setter 查找复用已绑定的接收者 |
| `src/TypeChecking/UpdateTarget.z42` | 复合赋值、自增自减共用的定位逻辑，按序保存接收者和下标，保留内联结构体存储路径 |
| `src/TypeChecking/ExprTyper.Index.z42` | 数组下标与索引器读写。类和接口共用参数绑定，继承的接口访问器按声明接口选择派发槽 |
| `src/Binding/MemberResolver.z42`（+ `.Bare` / `.Func` / `.Generic` / `.Nested` / `.Prim` / `.Static` / `.Subst` / `.TypeParam` 碎片） | 成员解析：实例 / 静态 / 基元 / 型参 / 函数类型成员，含泛型代换；`.Generic` = 泛型方法调用的类型实参解析 / 推断与返回类型代换（收尾在 `GenericCallRet.z42`） |
| `src/OverloadResolution/OverloadResolver.z42` / `OverloadBinder.z42`（含 `.Candidates` 和 `.Resolve`） | 决议重载并按形参顺序绑定实参。签名键由 `z42c.symbols` 的 `DispatchKeys` 提供。 |
| `src/Binding/DeclBinder.z42` / `StmtBinder.z42` / `StmtBinder.Foreach.z42` | 声明（类 / 方法体 / 属性）与语句绑定 |
| `src/TypeChecking/AsyncSemantics.z42`（+ `.Task` / `.Fork` 碎片） | 异步与结构化并发前端语义：调用点 `await` / `async` 绑定与 `Task` 解包、隐式/显式 `TaskScope` 与 `__SpawnUnscoped` 降级、三态目标分类与冗余 `await` 告警（W0702）、`[NoSuspend]` 边界校验（E0515/E0517）、`ref` 跨 `await` 检查与 `using` 取消屏蔽 |
| `src/Constraints/GenericCandidateFilter.z42` | 泛型重载候选预筛。按原顺序保留原始方法与代换签名，供重载决议使用，最终绑定时才提交诊断。 |
| `src/FlowAnalysis/ExhaustCheck.z42` / `UnionCoverage.z42` | 检查 switch 穷尽性与联合类型分支覆盖 |
| `src/FlowAnalysis/FlowAnalyzer.z42` 与 `.Reachability` | 可达性与明确赋值分析 |
| `src/Binding/ConstBlob.z42` | 编码参数默认值。跨包解码见 `z42c.symbols` 的 `ConstBlobReader`。 |

### 导出面提取（ExportedTypeExtractor）
TSIG 导出面提取：用户类/函数按 **CU 声明序**（hashed StrMap 不可迭代）+ 编译器级固定内建面静态表
（Object 四方法前置 / 11 接口 / GCHandleType / Action·Func·Predicate 委托——prelude 注入）。

**结构**（静态类 hub+spoke，同 `DepScan` 变体）：

| 文件 | 职责 |
|------|------|
| `src/Exports/ExportedTypeExtractor.z42` | **hub**：提取编排入口 Extract*/ExtractFuncs + `_extractCore`（遍历 CU 声明序调各簇）+ 共享叶子 `_unwrap`/`_requiredCount`/`_im`（被 ≥2 簇用 → 留 hub） |
| `src/Exports/ClassExtractor.z42` | 类/结构/接口提取：`_extractClass`（base 链字段·方法合并、override 保留祖先位）/ `_extractInterface` / `_fromSymbol`·`_fromImportedMethod`（method→ExportedMethod）/ `_indexOf` |
| `src/Exports/FuncImplExtractor.z42` | 自由函数 + trait impl 提取：`_extractFunc` / `_extractImpls` + `_fqOf`/`_typeShortName`/`_visFromMods` |

**设计模型**：静态类变体——spoke 与 hub 均 `static class`，用限定静态调（`ClassExtractor._extractClass` / `ExportedTypeExtractor._unwrap`）单向委回，无实例 `_ref` 字段。唯一 spoke→spoke 边 = ClassExtractor / FuncImplExtractor → `TypeNameResolver`（单向进纯叶子工具，干净分层）；其余全经 hub。跨类方法 `private→internal`。

## 依赖关系
`z42c.core`（诊断与位置）、`z42c.syntax`（AST）、`z42c.symbols`（声明、符号表、类型模型与导入）、`z42.package`（导出签名与依赖索引）。
被依赖：`z42c.emission`（代码生成）、`z42c.pipeline`、`z42c.driver`。
