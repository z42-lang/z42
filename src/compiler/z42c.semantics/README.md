# z42c.semantics

> 符号世界（Symbols/ + Types/，≈12K 行）已拆到 **z42c.symbols** 包（semantics-split；命名空间 `Z42.Symbols`，本包 `using` 它）。

## 职责
语义分析：`SymbolCollector`（Pass 0 符号收集）→ `TypeChecker`（Pass 1 绑定 + 类型检查）→ `Bound` 树（每节点携解析后 `Z42Type`）+ 声明期校验 / 流分析、内建 AST 脱糖、TSIG 导出面提取。单文件前端口径收在 `FrontEnd`。后端最大的子系统，dogfood 缺口高发段。

**不做**：代码生成与编译编排（Bound → IR、`IrDump` / `CuCompile`、`CompiledModuleZ`）——在 [`z42c.emission`](../z42c.emission/README.md)；IR 优化在 [`z42c.optimization`](../z42c.optimization/README.md)。

## 功能索引
命名空间 `Z42.Semantics`。

| 功能 | 入口 |
|------|------|
| 符号收集（Pass 0） | `new SymbolCollector().Collect(cu)` → `SymbolTable` |
| 绑定 + 类型检查（Pass 1） | `new TypeChecker(diags).Infer(cu, symbols)` → `SemanticModel` |
| Bound dump | `SemanticDump.DumpBody(src, key)` / `ErrorCount(src)` |
| 单文件前端 | `FrontEnd.Check(src, file, imported)` / `Collect(src, file)` → `FrontEndResult` |
| 源 → TSIG 导出面 | `FrontEnd.ExtractExports(src, file, ns)` → `ExportedModuleZ`（只看声明，不经代码生成）|

## 目录结构

源码按功能分子目录。命名空间不随目录变，全部是 `Z42.Semantics`。
同一个 partial 类的各碎片必须在**同一个目录**：碎片按路径序合并，主碎片（路径最小者）决定合并后的字段 / 成员顺序。

| 目录 | 内容 |
|------|------|
| `src/BoundTree/` | Bound 树节点（表达式 / 语句 / 模式）、visitor 接口（`IBound*Visitor<R, D>`、`Unit`）、`SemanticModel` |
| `src/Binding/` | 绑定 + 类型检查：`TypeChecker`、各 `*Typer`、`MemberResolver`（9 碎片）、重载决议、语句 / 声明 / 模式绑定、访问检查、穷尽检查、常量求值与常量 blob、编译期宏 |
| `src/Validation/` | 声明期约束（`DeclEnforcer`）、流分析（`FlowAnalyzer`）、声明位类型引用补录、跨包依赖收集（`DepUseCollector`）、多余 `using` 告警、`[ModuleInit]` 校验 |
| `src/Exports/` | 导出签名（TSIG）提取 |
| （符号与类型模型 / AST 相位脱糖 / 测试 attribute 校验） | 已拆到 [z42c.symbols](../z42c.symbols/README.md)：`Symbols/` + `Types/`，下表中 `../z42c.symbols/src/…` 路径的条目即其核心文件 |
| `src/Compilation/` | 单文件前端 `FrontEnd`、`SemanticDump` 门面 |

**分层**：本包**不得引用** `z42c.emission`（`Z42.Emission`）——依赖只能是 `z42c.emission` → 本包单向。代码生成用到的
声明 / 常量判定放在本包（如 `DeclFacts`、`ConstBlob`），由 `z42c.emission` 反过来引用。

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
| `../z42c.symbols/src/Types/Z42Type.z42` | 语义类型层次（Prim/Class/Func/Void/Error/Unknown）+ 数值拓宽 IsAssignableTo |
| `../z42c.symbols/src/Types/Conversion.z42` | **统一类型转换分类器**：`Classify(from,to,symbols)→ConvResult{Kind,Method}` 把转换分类为 Identity/ImplicitNumeric/ExplicitNumeric/Boxing/Unboxing/ImplicitRef/ExplicitRef/**UserImplicit·UserExplicit**/… 内建 None 时回退 `_classifyUser`（查 op_Implicit/op_Explicit，精确 (源,目标) 匹配）。隐式数值矩阵较严 + 用户自定义转换（`(T)x` 走用户转换 + ② 声明期冲突检测 E0440 + ③ 走中间类型诊断）。机制见 [book 类型转换](../../../docs/reference/src/language/conversions.md) |
| `../z42c.symbols/src/Types/BinaryTypeTable.z42` | 运算类型规则表：OperandKind/ResultKind（int tag 替代 Func 委托）+ TypeFacts 数值谓词 + BinaryRule + Lookup/LookupUnary/ResultType |
| `../z42c.symbols/src/Symbols/Symbol.z42` | 符号模型（MethodSymbol / FieldSymbol）+ Z42FuncType 签名 |
| `src/Binding/CallParams.z42` | **按名字找形参的唯一出处**：`CanName` / `Count` / `IndexOf`——本地看 `MethodDecl`、导入看 `Z42FuncType.ParamNames`。`OverloadResolver.Map`（重载决议）与 `OverloadBinder._adaptArgs`（实参归位）共用。机制见 [book 命名实参](../../../docs/reference/src/language/named-arguments.md) |
| `../z42c.symbols/src/Symbols/TypeIntern.z42` | **名义身份 intern 表**：稠密 id ↔ `Z42Type`。目的不是加速查表，是让 B3/B4 把 `InterfaceNames`/`BaseNames`/`BaseName` 从**字符串**换成句柄后，「往符号表塞一个裸名」**写不出来**。id 从 1 起、0=未登记；状态按引用共享（per-file 视图各拷计数会撞 id） |
| `../z42c.symbols/src/Symbols/SymbolTable.z42` | 类名→Z42ClassType / 顶层函数表 + `ResolveType`（TypeExpr→Z42Type 桥） |
| `../z42c.symbols/src/Symbols/SymbolCollector.z42` | Pass 0 **hub**：唯一编排序列 `CollectAll`（`Collect` / `CollectWithImports` 是它的单 CU 包装）顺序调各簇 pass + imported 种子 + 共享辅助（_unwrap/_vis/_chkTypeRef/_methodSymbol + 静态 IsProtocolExempt/_isConvOp）+ partial 状态。实际 pass 分入下列 4 簇。机制见 [book sealed](../../../docs/reference/src/language/sealed.md) |
| `../z42c.symbols/src/Symbols/StubCollector.z42` | Pass A 骨架簇：interface / enum(+常量) / class stub（arity-mangle + partial 碎片合并）/ delegate 注册——建符号表骨架使成员类型可解析兄弟类 |
| `../z42c.symbols/src/Symbols/MemberCollector.z42` | Pass B 成员填充簇：字段/方法/属性/索引器签名 + regKey mangle+ **const 收集** + **转换运算符**（op_Implicit/op_Explicit RegKey 附 `$to$<ret>` 消歧 + 声明期冲突 E0440） |
| `../z42c.symbols/src/Symbols/InheritanceResolver.z42` | 基链解析簇（成员填充后）：override regKey 对齐+ **sealed 语义强制**（继承 sealed 类 E0427 / override sealed E0428 / 无基 virtual E0429，`sealed`==`sealed override` 简写）+ 继承字段合并 + impl-block 合并 |
| `src/Validation/DeclEnforcer.z42` | 声明良构约束簇：**D8 类名后缀强制**（attribute E0444 / analyzer E0445 / generator E0447）+ **partial 类型/方法校验**（全标 partial / Kind 一致 / 嵌套 partial / method 配对，E0430–E0435） |
| `src/BoundTree/BoundExpr.z42` | Bound 树**主/取值表达式节点**：抽象 base `BoundExpr`（`Type()` / `Accept`）+ 字面量 / 插值 / ident / func-ref / 成员·索引访问 / static-get / 捕获 / default / error，virtual Dump 出含类型注解 s-expr |
| `src/BoundTree/BoundExprOp.z42` | Bound 树**运算/调用/转换/构造表达式节点**：switch-expr / seq / assign / binary·unary / conditional / call·method-group·indirect-call / new / ref-arg / cast·convert·box·is·typeof / array-new·lit / lambda |
| `src/BoundTree/BoundStmt.z42` | Bound 树**语句节点**：base `BoundStmt` + decl / return / expr-stmt / local-fn / block / if / try·catch·finally / throw / while·do-while / switch / for / foreach / break / continue；BoundSwitchCase/BoundSwitchArm 持 BoundPattern + Guard |
| `src/BoundTree/BoundPattern.z42` | Bound 树**模式节点**：base `BoundPattern` + Wildcard/Constant/Type/Binding/Positional(record 解构)/Property；携 resolved 类型 + 字段名/类型 + 绑定名 |
| `src/Binding/PatternBinder.z42` | **模式绑定**：syntax Pattern → BoundPattern。裸名两级歧义消解（类型 vs 常量 vs 绑定）+ record 位置模式 `IsRecord`/arity 校验 + 字段类型递归 + 绑定注册 TypeEnv。switch/is 共用。机制见 [book 模式匹配](../../../docs/reference/src/language/pattern-matching.md) |
| `../z42c.symbols/src/Types/TypeEnv.z42` | 词法 scope 链（Vars StrMap）+ 全局符号表引用 |
| `src/Binding/TypeChecker.z42` | Pass 1：集中 if-is 调度 `_bindExpr`/`_bindStmt`，绑定方法体 + 类型检查 |
| `src/Binding/ForeachProtocol.z42` | **`foreach` 可迭代协议判定**：静态类型 → 走哪条发射路径（数组 / 整数索引面 / `GetEnumerator()`）。判定只看**成员面**（`MethodsOf`/`FieldsOf` 两张表），不看类型走哪条继承线——类与接口在 z42 里是两条独立继承线。计数成员两档（`Count`→`Length`，`CountOf`）也收在这里：路径选择与发射参数共用这一份。用户面见 [book 迭代](../../../docs/reference/src/language/iteration.md) |
| `../z42c.symbols/src/Symbols/InterfaceClosure.z42` | **接口成员的父接口闭包查找**：`Find`（连归属接口一起给）/ `FindMethod` / `BaseAt` 沿父接口链上溯。`BaseAt` 是「父接口在**当前视角**下的形态」的唯一出口 —— 解析 `Z42InterfaceType.BaseRefs`（父接口的带实参声明形态）并把子接口的实参逐层代下去，满足性校验（`InheritanceResolver`）与成员访问（`MemberResolver`）共用它；只认 `BaseNames` 裸名的话，`interface ILeaf : IMid<int>` 上溯拿到未实例化的 `IMid`，`T` 永远换不掉（满足性校验误报、形参位漏报）。接口的 `Methods` **只装自己声明的成员**（没有「父接口方法合进子接口」那一 pass），本包与跨包都靠这份闭包找继承来的成员 —— 跨包侧的 `BaseNames` 由 TSIG 承载（`ExportedInterfaceZ.BaseNames`，存 FQ；`ImportedSymbolLoader` 恢复时截泛型实参 + 剥短名，与本包 `StubCollector._addIfaceBases` 的裸名约定对齐）。成员解析（`MemberResolver` 方法 + 属性 getter）与运算符重载（`ExprTyper._ifaceMethodClosure`）共用这一份遍历。⚠️ 只管**成员可见性**；接口之间的**赋值关系**仍不走继承链（`Z42InterfaceType.IsAssignableTo` 只比名字），见 [book 接口](../../../docs/reference/src/language/interfaces.md) |
| `src/Binding/AccessChecker.z42` | 访问权限强制：`CheckAccess` 对 private/protected/internal 成员访问 emit E0404；机制见 [book](../../../docs/internals/src/compiler/access-control.md) ；类级静态簇（CheckTypeRef/CheckExposure/MinVisibility）已移 `Symbols/TypeRefAccess.z42` |
| `../z42c.symbols/src/Symbols/TypeRefAccess.z42` | **类级访问强制（静态簇）**：引用点 `CheckTypeRef`（private 嵌套文本域 / protected 家族 / internal 跨包）+ 暴露面 `CheckExposure`（E0441）+ `MinVisibility` 封顶——收集期（SymbolCollector）与绑定期（TypeChecker/DeclBinder）共用；零实例状态，只依赖符号表层（原 AccessChecker 静态簇） |
| `../z42c.symbols/src/Types/GenericConstraint.z42` | 泛型约束模型：ConstraintBundle（单型参）+ ConstraintSet（一类全型参，按声明序对齐 TypeArgs） |
| `../z42c.symbols/src/Types/ConstraintChecker.z42` | 泛型 where 约束：Resolve（声明期 where→ConstraintSet）+ Check（call-site `new Box<int>()` 校验）。隔离自 TypeChecker |
| `src/BoundTree/BoundVisitor.z42` | Bound 树 visitor 接口 `IBoundExprVisitor<R, D>` / `IBoundStmtVisitor<R, D>` / `IBoundPatternVisitor<R, D>`（每个节点类一个 Visit 方法，节点经抽象 `Accept<R, D>(v, d)` 分派）+ 占位类型 `Unit` |
| `src/BoundTree/SemanticModel.z42` | 类型检查产物：符号表 + 各方法/函数体 Bound 树（key="Class.Method"/func 名） |
| `src/Compilation/FrontEnd.z42` | 单文件前端的唯一口径：parse → `RunAst` → `CollectAll` → 诊断按相位合并 → `Infer`。`--emit-zbc` / `--dump-ir`（`IrDump.BuildModuleDOpt`）、IR dump 单测、`SemanticDump`、`ExtractExports`（源 → TSIG，`Collect` 后调 `ExportedTypeExtractor.Extract`）共用 |
| `src/Compilation/SemanticDump.z42` | 纯函数工具：源 → bound s-expr / 诊断计数（[Test] + driver `--dump-bound`） |
| `../z42c.symbols/src/Symbols/NsScope.z42` | **外围命名空间规则的唯一 SoT**：`Chain`（`A.B.C` → 由内到外的外围链）/ `IsEnclosing`（按段判外围）。解析器 ①、E0456 歧义、自由函数候选、E0436、包激活、static call 消歧都走它 |
| `../z42c.symbols/src/Symbols/NsUseRecorder.z42` | 每文件「用到的命名空间」集合：`TypeChecker.Infer` 新建并挂在本文件视图（`SymbolTable.UseRecorder`），`ResolveTypeP` 外壳与表达式位绑定点往里记声明 ns；E0436 的判据 |
| `../z42c.symbols/src/Symbols/DepRef.z42` | 依赖引用条目编码 `ns` / `ns#pkg` / `ns#pkg#sym`：`UsedDepNs` 的每一项；带 `#pkg` = 符号实际来自的包，DEPS 只记它；`#sym` = 被引用的类型 / 自由函数全名（`SymKey` 归一），进 DEPS 符号表供运行期精确路由。编进字符串是为了让增量 meta 经 driver 原样搬运、driver 零改动 |
| `src/Validation/DeclTypeUses.z42` | 声明位类型引用的补录：`Infer` 末尾把本文件全部声明里的 TypeExpr 在挂了记录器的视图上再解析一遍（成员签名 / 基类列表 / 接口 / delegate / 约束 / impl），只记录、不发诊断 |
| `src/Validation/NullableValueTypes.z42` | E0476 的语义半边：类型写法里 `X?` 的 X 解析成 struct / enum ⇒ 报错（基元关键字由解析器报）；挂在 `ChkAmbiguousBareNameT`（方法体类型位）与 `DeclTypeUses`（声明位） |
| `src/Validation/DepUseCollector.z42` | 绑定树上的跨包依赖收集（bound visitor，完备性由编译器保证）：补「接收者类型没写出来」的导入实例调用；与绑定期 `NoteDepUse` 合并成文件依赖集（`CuCompile.DepRefsOf`，DEPS / E0436 / W0607 的判据），不经代码生成 |
| `src/Validation/UsingLint.z42` | 多余 `using` 告警：W0607 不必要（没用到 / prelude / 外围）、W0608 重复（同文件 / 已有 global using）；判据与 E0436 同一份用法集合。由 `z42c.pipeline` 的 `UsingLintGate` 在包编译后调用并传入级别（清单 `[lints]` 可按码调级） |
| `../z42c.symbols/src/Types/ConstValue.z42`（自 Binding 下沉，semantics-split 准备） | **编译期常量值**：`ConstValue{Kind, IntVal, StrVal}`，Kind 区分 `Int/Bool/Char/Float(bits)/Str/Null`——供 codegen 把 const 引用替换成对应字面量指令时选对指令 |
| `../z42c.symbols/src/Symbols/ConstEval.z42（自 Binding 下沉）` | **常量表达式求值器**：AST `Expr` + 已定义 const 环境(`StrMap`) → `ConstValue`（非常量返回 null，调用方报诊断）。覆盖字面量 + 一元/二元 算术·比较·逻辑·位·串接 + 已定义 const 引用（镜像 `IrGenFacts._foldBinary` 语义） |
| `src/Binding/ExprTyper.z42` / `AssignTyper.z42` / `CollectionTyper.z42` / `ConstructTyper.z42` / `TypeOpTyper.z42` | 各类表达式的绑定与类型推断（`TypeChecker` 的 `*Typer` 分工：一般表达式 / 赋值 / 集合与索引 / new·构造 / is·as·typeof·cast）|
| `src/Binding/MemberResolver.z42`（+ `.Bare` / `.Func` / `.Generic` / `.Nested` / `.Prim` / `.Static` / `.Subst` / `.TypeParam` 碎片） | 成员解析：实例 / 静态 / 基元 / 型参 / 函数类型成员，含泛型代换；`.Generic` = 泛型方法调用的类型实参解析 / 推断与返回类型代换（收尾在 `GenericCallRet.z42`） |
| `src/Binding/OverloadResolver.z42` / `OverloadBinder.z42`（+ `.Candidates`） | 重载决议与实参归位 ；`MangleKey`/`TypeKey` 实现已移 `Types/DispatchKeys.z42`（Binding→Types 单向） |
| `src/Binding/DeclBinder.z42` / `StmtBinder.z42` | 声明（类 / 方法体 / 属性）与语句绑定 |
| `src/Binding/AsyncSemantics.z42` | 异步前端语义集中实现：`await`/`sync` 绑定与 `Task` 解包、必消费检查（E0514）、`$PassthroughAsync` 调用点收窄与单调覆写冗余 `await` 告警（W0702）、`ref` 跨 `await` 校验（E0517）、异步 `using` 取消屏蔽与异常前序 `Cancel()` |
| `src/Binding/GenericCandidateFilter.z42` | 泛型重载候选预筛。按原顺序保留原始方法与代换签名，供重载决议使用，最终绑定时才提交诊断。 |
| `src/Binding/ExhaustCheck.z42` / `MacroRegistry.z42` / `RefArgCheck.z42` / `VarFieldInfer.z42` | switch 穷尽性检查 / 编译期宏注册 / `ref`·`out` 实参校验 / `var` 字段类型推断 |
| `../z42c.symbols/src/Types/TypeSubst.z42` / `TypeArgInference.z42` / `MethodTypeArgSubst.z42` / `MethodTypeParamUse.z42` / `TypeFactsTc.z42` / `PrimModel.z42` / `StructLayout.z42`（+ `.Query` 读端查询面分片）/ `LayoutKey.z42` | 类型代换 / 类型实参推断 / 方法级型参代换与使用分析 / 类型谓词 / 基元模型 / struct 布局（计算与缓存在主文件，IsStructType/字段下标·偏移等查询在分片）/ 布局名与实例化名的唯一拼法（全名） |
| `../z42c.symbols/src/Types/DispatchKeys.z42` | **派发键派生**：`MangleKey`（统一签名键 `名$参数数$类型键…`）与 `TypeKey`（参数类型键片段，复合类型内建叶子用 keyword 拼写）——定义点与跨包 import 两侧共用的唯一实现（原在 `Binding/OverloadResolver.z42`） |
| `../z42c.symbols/src/Symbols/SymbolTable.Functions.z42` / `.Nominal.z42` / `.Origins.z42` | `SymbolTable` 碎片：自由函数 / 名义类型 / 符号来源 |
| `../z42c.symbols/src/Symbols/ImportedSymbolLoader.z42`（+ `.Resolve`） | 把依赖 zpkg 的 TSIG 恢复成符号表条目 |
| `../z42c.symbols/src/Symbols/ImportedSymbolLoader.Fill.z42` | 导入类成员的**并行填充**（`ClassFillTask`）：Load Phase2 按类分组（partial 跨模块同组保序），组间只读骨架表、各写自己的类对象 ⇒ `ParallelFor` 并行，产物与串行逐字节一致 |
| `../z42c.symbols/src/Symbols/CtorInheritance.z42` / `NestedFlatten.z42` / `PreludeNs.z42` | 构造器继承 / 嵌套类型展平 / prelude 命名空间集 |
| `src/Validation/FlowAnalyzer.z42`（+ `.Reachability`） / `DeclEnforcer.AttrArgs.z42` | 流分析（可达性 / definite assignment）/ attribute 实参校验 |
| `src/Binding/ConstBlob.z42` | 常量 blob 编解码（`ConstBlobReader`，重载决议 / 构造器继承读默认值）|
| `../z42c.symbols/src/Symbols/AttributeSynth.z42` | parse 后、收集前的 AST 级脱糖：attribute 工厂合成 |
| `../z42c.symbols/src/Symbols/TestAttrEnforcer.z42` | 测试 attribute 的位置·签名·实参校验（E0911–E0917；`[Benchmark]` 允许零参或单个 `Bencher` 形参）|
| `../z42c.symbols/src/Symbols/HandlerRegistry.z42` | attribute handler 注册表（`AttrKind` 三路判定、`DeclId`；`RunAst` = AST 相位入口：store-meta 合成） |
| `../z42c.symbols/src/Symbols/DeclFacts.z42` | 可见性（`_visCode` / `classVis*`，入参是 `ModFlags`）/ 字面量文本助手——只看 AST 与字符串，语义层与代码生成共用 |
| `src/Validation/ModuleInitScan.z42` | `[ModuleInit]` 合法性校验（E0485 包内第二个 / E0486 标注目标非法）与站点扫描 |

### 导出面提取（ExportedTypeExtractor）
TSIG 导出面提取：用户类/函数按 **CU 声明序**（hashed StrMap 不可迭代）+ 编译器级固定内建面静态表
（Object 四方法前置 / 11 接口 / GCHandleType / Action·Func·Predicate 委托——prelude 注入）。

**结构**（静态类 hub+spoke，同 `DepScan` 变体）：

| 文件 | 职责 |
|------|------|
| `src/Exports/ExportedTypeExtractor.z42` | **hub**：提取编排入口 Extract*/ExtractFuncs + `_extractCore`（遍历 CU 声明序调各簇）+ 共享叶子 `_unwrap`/`_requiredCount`/`_im`（被 ≥2 簇用 → 留 hub） |
| `src/Exports/ClassExtractor.z42` | 类/结构/接口提取：`_extractClass`（base 链字段·方法合并、override 保留祖先位）/ `_extractInterface` / `_fromSymbol`·`_fromImportedMethod`（method→ExportedMethodZ）/ `_indexOf` |
| `src/Exports/FuncImplExtractor.z42` | 自由函数 + trait impl 提取：`_extractFunc` / `_extractImpls` + `_fqOf`/`_typeShortName`/`_visFromMods` |
| `../z42c.symbols/src/Types/TypeNameResolver.z42` | 类型名解析（纯叶子）：`TsigTypeName`（TypeExpr→TSIG）/ `SurfaceTypeName`·`_resolvedTypeName`（Z42Type→表面拼写）/ `_hybridTypeName`/`_canonName`。**公开面**供 ClassExtractor/FuncImplExtractor 及 `MemberCollector` 调用 |
| `../z42c.symbols/src/Symbols/BuiltinTypeDefs.z42` | 固定 prelude 内建面：`_builtinInterfaces`/`_builtinEnums`/`_builtinDelegates` + `_iface`/`_del`/`_ims`/`_t0`·`_t1`·`_t2` 构造快捷方式 |

**设计模型**：静态类变体——spoke 与 hub 均 `static class`，用限定静态调（`ClassExtractor._extractClass` / `ExportedTypeExtractor._unwrap`）单向委回，无实例 `_ref` 字段。唯一 spoke→spoke 边 = ClassExtractor / FuncImplExtractor → `TypeNameResolver`（单向进纯叶子工具，干净分层）；其余全经 hub。跨类方法 `private→internal`。

## 依赖关系
`z42c.core`（Diagnostic/Span/DiagnosticCodes）、`z42c.syntax`（AST：Expr/Stmt/Decl + TypeExpr）、`z42.package`（`Z42.IR` 数据模型：`StrMap` 等工具类型、TSIG 导出模型 `ExportedModuleZ`、依赖索引）、`z42.io`（`AnalyzerDriver` `--fix` 就地重写源）。并行工作池在 `z42.package`（`ParallelFor`）。stdlib 自动可用。不依赖 `z42c.optimization` 与 `z42c.emission`。
被依赖：`z42c.emission`（代码生成）、`z42c.pipeline`、`z42c.driver`。
