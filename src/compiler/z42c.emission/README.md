# z42c.emission

## 职责
代码生成 + 编译编排：把 [`z42c.semantics`](../z42c.semantics/README.md) 产出的 `Bound` 树降成 IR（`IrGen` /
各 `*Emitter` / IR 级合成），出 IR 后交 [`z42c.optimization`](../z42c.optimization/README.md) 的 IR 优化管线；
并把「前端 + 代码生成」串成单文件 / 包编译的门面（`IrDump`、`PackageCompilation`、`CuCompile`），产出 `.zbc` 字节与 `CompiledModule` 束。
**只处理通过检查的程序**：本 CU 或包的收集期有错误就不进代码生成（`CuCompile.GenerateIfClean`）。

**不做**：符号收集与声明校验（`z42c.symbols`）、绑定、类型检查和 TSIG 导出面提取（`z42c.semantics`）；IR → IR 优化
（`z42c.optimization`）；清单解析、依赖扫描、workspace 与增量（`z42c.pipeline` / `z42c.driver`）。

## 功能索引

[CallEmitter](src/IRBuilder/Calls/CallEmitter.z42) 组织调用发射，参数及返回槽、派发、泛型特化、值类型调用分别实现。[ClassDescBuilder](src/IRBuilder/Metadata/ClassDescBuilder.z42) 组织类描述符构建，类型名、约束、接口方法与布局可按分部文件查找。

[IrGen](src/IRBuilder/Generation/) 分离生成上下文、模块生成与泛型特化。[ExprEmitter](src/IRBuilder/Expressions/) 按表达式种类和存储操作组织。

命名空间 `Z42.Emission`。

| 功能 | 入口 |
|------|------|
| 源 → IR 文本 dump | `IrDump.DumpFunc` / `DumpModule` / `DumpFuncOpt` / `DumpModuleOpt` |
| 源 → zbc | `IrDump.ZbcBytes*` / `DumpZbcHex*` / `BuildModuleD*`（driver `--emit-zbc` / `--dump-ir`）|
| 包编译 | `PackageCompilation` 收集声明，`Emit` 返回 `CompiledModule[]`。一次性入口为 `IrDump.BuildPackage` 和 `BuildPackageCus` |
| 有错不生成 | `CuCompile.GenerateIfClean(gen, cu, model, optSet)` |
| Bound → IR 模块 | `new IrGen().Generate(cu, model, optSet)`（末尾调 `IrOptPipeline.Run`）|
| 闭包捕获与写回 | `IRBuilder/Expressions/ExprEmitter.Captures.z42` 的 `_emitCapturesInto` 和 `_capturePlace` 处理 lambda 与局部函数的快照和可写存储 |
| 操作数取值 | `IRBuilder/Expressions/ExprEmitter.Operands.z42` 统一处理实参与 setter 的按值复制，以及二元运算、数组和赋值中会被后续求值覆盖的局部槽 |
| 整数提升与写回 | `EmitContext.ArithmeticTag` 选择运算宽度，`OperatorEmitter._finishArithmetic` 将复合赋值、自增自减的提升结果转回目标类型 |
| 单态化不收敛诊断 | `SpecializationGuard`（E0503）|
| 包级 `global using` 告警 | `GlobalUsingLint.Check`（W0607；级别由调用方传入）|

## 目录结构

源码按功能分子目录。命名空间不随目录变，全部是 `Z42.Emission`。
同一个 partial 类的各碎片必须在**同一个目录**：碎片按路径序合并，主碎片（路径最小者）决定合并后的字段 / 成员顺序。

| 目录 | 内容 |
|------|------|
| `src/IRBuilder/` | Bound → IR：`IrGen*`、`EmitContext`、各 `*Emitter`、`ClassDescBuilder`、`SpecializationGuard` |
| `src/IRBuilder/Calls/` | 实例调用目标、物理参数布局与构造。见 `CallPlan`。 |
| `src/IRBuilder/Context/` | 每函数状态、调试快照与派发目标解析。见 `EmitContext.Dispatch.z42`。 |
| `src/IRBuilder/Generation/` | 模块、函数和语句生成。各成员生成器通过 `IIrGenSink` 追加函数与类型描述符。 |
| `src/IRBuilder/Expressions/` | 访问、表达式、运算、模式匹配和类型操作。 |
| `src/IRBuilder/Metadata/` | 类描述符、签名和特性。 |
| `src/IRBuilder/Types/` | 泛型特化和联合类型布局。 |
| `src/Lowering/` | IR 级合成：record / 模块初始化 / 接口桥合成 |
| `src/Compilation/` | 编译预处理、`IrDump`、编译产物与包级 `global using` 告警 |

**分层**：本包单向依赖 `z42c.semantics`；语义层零引用本包。代码生成用到的声明 / 常量判定放在语义层
和符号层（分别见 `ConstBlob` 与 `DeclFacts`）。

## 如何测试验证
```bash
./xtask test compiler        # tests/<unit>/ 全部 [Test] 单元 + 自举不动点；全部 PASS 即通过
```
`tests/` 按子系统分单元目录，每个单元自带 `*.z42.toml`（单元名 `z42c.emission.test.<unit>`）：

| 单元 | 覆盖 |
|------|------|
| `tests/codegen/` | 源 → IR 断言（含按 `Opt.*` 逐位开关对拍、泛型特化、prim 模型标签）|
| `tests/zbc/` | 源 → zbc 字节 |
| `tests/zbcreader/` | zbc 回读（含约束 bundle）|

## 关联文档
- 设计 / 机制：[architecture.md](../../../docs/internals/src/compiler/architecture.md)、[source-compile.md](../../../docs/internals/src/compiler/source-compile.md)、[generics.md](../../../docs/internals/src/compiler/generics.md)、[self-hosting.md](../../../docs/internals/src/compiler/self-hosting.md)
- 优化管线：[optimization-pipeline.md](../../../docs/internals/src/runtime/optimization-pipeline.md)

## 核心文件
| 文件 | 职责 |
|------|------|
| `src/IRBuilder/Expressions/PatternEmitter.z42` | **模式 lowering**：`IBoundPatternVisitor<Unit, PatCtx>` 双分派（D = subj/matchL/failL 三址下传），BoundPattern 递归下降 → 既有 IR（IsInstance/Eq/FieldGet/BrCond），`EmitMatch(subj,pat,matchL,failL)` 短路。**常量模式 byte-identical 旧 Eq 链（自举不动点）；位置/属性字段 field_get 直读禁 as_cast（jit 硬约束）**。switch(_emitSwitch/_emitSwitchExpr) 与 is(_emitIsPattern) 共用 |
| `src/IRBuilder/Context/LocalClassSet.z42` | **本包自有声明类集**（FQN 键，与 `Z42ClassType.Fqn()` 同形）：G18 反劫持守卫 / local-wins / 去虚化可限定性 / 泛型特化闸门共用的「是不是本包类」判定 |
| `src/IRBuilder/Context/EmitContext.z42` | **codegen 共享状态 + 低层助手**：寄存器分配 Alloc / Emit / 基本块 StartBlock·EndBlock / Fresh 标签 / 循环标签栈 PushLoop·PopLoop / Z42Type→IrType 映射（`z42.package` 的 IR 层不引用 Z42Type，映射在此）。FunctionEmitter 与 ExprEmitter 共用一个 ctx |
| `src/IRBuilder/Context/DebugSnapshot.z42` | 普通函数、合成的相等比较与 lambda 共用的行表和局部变量快照。行号去重和路径缓存仍由 `EmitContext.TrackLine` 负责。 |
| `src/IRBuilder/Expressions/ExprEmitter.z42` | **表达式 lowering**：`IBoundExprVisitor<TypedReg, Unit>` 双分派（`Emit(BoundExpr)` 记行 + Accept；完备性由接口保证）。字面量 / ident·字段 / 二元（算术·比较·位·拼接）/ 一元（!·-·~）/ 赋值 / 成员 / 调用 / new / 数组索引 / is·as / **块化：短路 &&·‖、三目 ?:、??**（中途分块 + 结果寄存器 copy 汇合）。**sealed 去虚化**（`_emitCall` instance 分支，receiver 静态类型是**本地或 imported** 类（`DevirtReceiverClass`，含泛型——解包 `Z42InstantiatedType.Def`、短名走 `_classShortName` 的 `$N` 条件 arity-mangle）+ `EmitContext.ResolveSealedTarget(…, classSealed)` 在 declClass 处门控 `classSealed ‖ ms.IsSealed`（整类 sealed **或** sealed override 方法）解出目标 → `VCall` 降级直接 `Call`，`Opt.Devirt` 门控 → 解锁 `IrInline`。imported 定义类经 `Deps.Statics` 校验 FQ 真实发射，排除 TSIG 展平的继承方法）|
| `src/IRBuilder/Generation/FunctionEmitter.z42` | `EmitFunction` 建立上下文，绑定接收者、形参和返回槽，交给 `StmtEmitter` 发射函数体，最后组装签名和调试信息 |
| `src/IRBuilder/Expressions/AccessEmitter.z42` 和 `.Store`、`.Static`、`.Union` | 通过成员符号区分字段与属性。赋值和自增、递减共用 `_emitStoreTo`，按存储位置处理写入 |
| `src/IRBuilder/Expressions/AccessEmitter.Path.z42` | 一次解析结构体字段的根句柄、布局和序号路径。深度基准见 `benches/field_resolution_bench.z42` |
| `src/IRBuilder/Generation/IrGen.z42` | codegen 模块级驱动：Layouts / 接口表 / 静态初始化 → `IrGenTypeEmitter` / `IrGenAuxEmitter` 按固定顺序往 `IrGenSink` 追加 → lifted → IrModule + IrOptPipeline |
| `src/IRBuilder/Generation/IrGenSink.z42` | 模块级累加器（Funcs / Classes + AddFunc / AddClass）；发射顺序 = byte-identical 的唯一约束点 |
| `src/IRBuilder/Generation/IrGenTypeEmitter.z42` | 类 / struct：**partial 主碎片（min-path）发 1 条合并 TYPE record**，成员循环（→ MemberEmitter），合成隐式 ctor、struct blob-equals、**`[Record]` 值语义**（`RecordSynth`）；impl 块方法 |
| `src/IRBuilder/Generation/IrGenMemberEmitter.z42` | 成员 → IR 函数：方法（体 / extern 桩 / abstract 桩）、属性（计算 getter / extern getter / auto-prop 桩）、索引器 get_Item / set_Item |
| `src/IRBuilder/Generation/IrGenAuxEmitter.z42` | 接口最小 TYPE 条目、enum 类型、delegate 类型 + Invoke 桩、自由函数 |
| `src/IRBuilder/Types/SpecializationGuard.z42` | **单态化不收敛 → E0503**：值类型实例化工作表的两道判据（类型实参嵌套深度超 `DepthCap` / 工作表总量超 `SpecializationGuard.SpecializationCap`），诊断报在泛型声明处；本包唯一报用户诊断的地方——这个事实只在展开时才存在 |
| `src/Lowering/RecordSynth.z42` | **`[Record]` 值语义合成**：`RecordSynthEmitter` 为 record 类型直接搭 EmitContext 发 IR（无 SemanticModel body）。class → member-wise `Equals`（**裸名** + type-exact `GetType().FullName` 门 + 逐字段短路，字段直读 other 不经 as_cast）/ `GetHashCode`（h·31+field.hash）/ 记录式 `ToString`；struct → 只 `ToString`（相等/哈希用既有 blob/native）。裸名 + 无-as_cast 是 **jit 派发/编码正确性**硬约束（见 [book record-attribute 实现原理](../../../docs/reference/src/language/record-attribute.md)）。record-class `==`/`!=` 由 `OperatorEmitter` 拦截脱糖 |
| `src/Compilation/IrDump.z42` | IR 文本、字节码与单文件编译入口，保留一次性包编译接口 |
| `src/PackageCompilation.z42` | 全包收集、约束和字段推导、union 检查、准备共享布局与泛型体，逐文件并行发射并汇总诊断 |
| `src/CuCompile.z42` | 单个编译单元的绑定、发射和 partial 碎片合并。单文件入口也负责检查 union |
| `src/Compilation/CuPreprocess.z42` | **CU 预处理 + 命名空间遮蔽/作用域解析辅助**：global using 注入（`_injectGlobalUsings`）、file-scoped using 强制（`_enforceFileScope`→E0436）、活跃 ns 集（`_activeNamespaces`，static call using-scoped 消歧）、local-wins 遮蔽剔除（`_filterShadowedFuncs`）、文件 stem（`_stem`） |
| `src/Compilation/CompiledModule.z42` | 带依赖编译的产物束：`Module`/`Exported`/按条保留的诊断（`DiagAt` 取条，`DiagMsgs()` 按需渲染成行）/`Namespace`/`Usings`/`UsedDepNs`/`ErrorCount`。独立数据文件，跨包消费透明 |
| `src/IRBuilder/Metadata/SigTypeNames.z42` | 已解析类型 → SIGS 签名拼写（类 / 接口 / enum 写 FQN，构造泛型与实例化接口带实参）；方法签名与 extern / abstract 桩共用 |
| `src/IRBuilder/Calls/CallEmitter.z42`（+ `.New`）/ `StmtEmitter.z42`（+ `.Switch`） / `OperatorEmitter.z42` / `TypeOpEmitter.z42` / `StubEmitter.z42` | 调用 / 语句 / 运算符（含 record `==` 拦截脱糖）/ is·as·cast / 桩函数 的 IR 发射 |
| `src/IRBuilder/Metadata/ClassDescBuilder.z42`（+ `.GenericInst` / `.AttrRefs`）/ `ExprEmitter.GenericInst.z42` / `GenericBodySrc.z42` / `IrGenFacts.z42` | 类描述构建 / 泛型实例化发射 / 泛型体源 / 发射期 IR 助手（类型标签、方法标志、形参元数据）|
| `src/Lowering/IfaceBridgeSynth.z42` / `ModuleInitSynth.z42` / `RecordSynth.z42` | 接口桥合成 / 模块初始化合成 / record 值语义合成 |
| `src/Compilation/GlobalUsingLint.z42` | 包级告警：全包没有文件用到的 `global using X;` ⇒ W0607（作用于编译产物，与 `CuPreprocess._enforceFileScope` 同层）。由 `z42c.pipeline` 的 `UsingLintGate` 调用并传入级别，本包不判 `[lints]` |

## 依赖关系
`z42c.core`（Diagnostic/Span/DiagnosticCodes）、`z42c.syntax`（AST）、`z42.package`（IR 模型 + zbc/zpkg 写出）、
`z42c.optimization`（`IrGen.Generate` 末尾调 `IrOptPipeline.Run`；`Opt` 开关供 devirt 门控与 dump 路径）、
`z42c.symbols`（符号表与类型模型）、`z42c.semantics`（`Bound` 树 / `FrontEnd` / TSIG 导出面提取）。stdlib 自动可用。
层次（自下而上）：`z42.package` → `z42c.optimization` → `z42c.semantics` → **`z42c.emission`** → `z42c.pipeline` → `z42c.driver`；`z42c.semantics` 不依赖 `z42c.optimization`，二者都被本包依赖。
被依赖：`z42c.pipeline`（`PackageCompile` 调 `PackageCompilation`）、`z42c.driver`（`--emit-zbc` / `--dump-ir`）。
