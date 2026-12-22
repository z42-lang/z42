# 源代码编译流程（z42c）

> **页型**: 机制页 ｜ **代码**: `src/compiler/z42c.syntax/` · `src/compiler/z42c.symbols/` · `src/compiler/z42c.semantics/` · `src/compiler/z42c.emission/` · `src/compiler/z42.package/`
> **相关**: [架构总览](architecture.md) · [工程模型、依赖解析与工作区编译](project-model.md) · [zbc 字节码格式](../formats/zbc.md) · [zpkg 包格式](../formats/zpkg.md) · [CLI 与诊断工具](https://z42-lang.github.io/z42/reference/toolchain/cli-z42c-z42b.html)

## 概述

单个源文件（或单个包内的源文件）从 `.z42` 编译到 `.zbc` / `.zpkg`，经过五个阶段：**词法 → 语法 → 类型检查 → IR 生成 → 写出**。前四步在内存中逐层抬升表示——从字符流到 Token、到语法树、到带类型的 Bound 树、到 IR，最后序列化成二进制。

```mermaid
graph LR
    S[source.z42] --> L[词法] --> T[Token 流]
    T --> P[语法] --> A[AST·CompilationUnit]
    A --> C[类型检查] --> B[Bound 树 + SemanticModel]
    B --> G[IR 生成] --> M[IrModule]
    M --> E[写出] --> O[.zbc / .zpkg]
```

## 多包构建顺序

进入单包流水线前，驱动先规划本次构建需要的源码包。普通工程的本地 `path` 依赖按清单路径去重，
先构建前置包。显式工作区图允许同时调度互不依赖且已经就绪的包。两种方式都使用已完成的前置产物，
同一次构建中共享依赖只构建一次。

包级调度负责决定**什么包可以开始构建**。单包进入下面的流水线后，文件级增量缓存决定**哪些文件需要重编**。
标准库按显式图在同一进程内逐包构建，以复用跨包依赖扫描缓存，单包内部仍可并行。
依赖可见性、调度和缓存失效的细节见[工程模型](project-model.md#包依赖的规划与调度)。

## 包级编译流程（逐步）

上图是**单文件**的抽象链。真实的包编译（`z42c build` / z42b 的 `Compile` 阶段 / REPL 每一轮）都走
`PackageCompile.Compile`（`z42c.pipeline`），它在「前端 → 代码生成」之外还夹着依赖解析、两类编译期扩展
（generator / analyzer）和收尾组装。先看**时间线**——每一步由哪个包提供、哪些步骤条件门控：

```mermaid
flowchart TD
  subgraph S0["① 解析 + 内建 AST 脱糖（调用方逐文件做；z42c.syntax / z42c.symbols）"]
    P0[Lexer → Parser → CompilationUnit] --> RA["HandlerRegistry.RunAst（z42c.symbols）<br/>AttributeSynth"]
  end
  RA --> DEP["② 依赖解析（z42c.pipeline）<br/>DepScan → DepScanResult → ImportedSymbols<br/>REPL：复用缓存的 CachedScan"]
  DEP --> GATE{"③ 有 generator？<br/>[plugins] zpkg 里的 : Generator / : ModuleGenerator<br/>或源里用了 [Forward]"}
  GATE -->|否| AGATE
  GATE -->|是| GEN["GeneratorDriver.RunRounds（z42c.plugin）<br/>provisional 绑定 → 产出 union CU<br/>"]
  GEN --> AGATE
  AGATE{"④ 有 analyzer？<br/>[plugins] 非空"}
  AGATE -->|否| BIND
  AGATE -->|是| AN["_runAnalyzers：AnalyzerLoader 加载 → AnalyzerDriver 遍历（z42c.plugin）<br/>**union CU 的 AST（含生成代码）**，诊断先按 CU 暂存<br/>"]
  AN --> BIND
  BIND["⑤ 包级编译 PackageCompilation<br/>收集 → 类型检查 → IR 生成 → IR 优化<br/>（见下「⑤ 展开」）"]
  BIND --> POST["⑥ 回填缓存元数据 → E0436 文件级 using → exe 入口检查<br/>→ 并入 ④ 暂存的 analyzer 诊断"]
  POST --> TAIL["⑦ 未知 using 检查 → 错误门：任一 CU 有错误则不产出"]
  TAIL --> ASM["⑧ 组装：CtorKnownFixup → ZbcFileZ → ZpkgBuilder → 内存 ZpkgFileZ"]
```

**前置线与主编译线**（③④ 的实现集中在 `z42c.pipeline` 的 `FrontLine`，`PackageCompile.Compile` 只剩顺序骨架）：①–④ 是「源码层」——解析、脱糖、generator 改写源码、analyzer 检查源码，都只操作 AST；⑤ 起才是「编译层」，
对**最终的 union CU 只跑一遍**。generator 与 analyzer 都不碰 IR，也不参与优化。（对标 Roslyn：generator 产出的语法树并入最终
`Compilation`，analyzer 在其上运行。）

### ⑤ 展开：收集、类型检查、代码生成、优化

`PackageCompilation` 在构造时完成包级收集，调用方在推导结束后确定可复用的 IR。`Emit` 准备共享布局与泛型体，再通过 `Std.Threading.Parallel.ForThreads` 并行处理各文件。每份 IR 生成后立即优化。

```mermaid
flowchart TD
  subgraph SER["包级串行（所有 CU 一起）"]
    A1["global using 注入"] --> A2["SymbolCollector.CollectAll（Pass 0）<br/>Stub → Member → Inheritance → DeclEnforcer 各 pass<br/>D8 后缀 · Native · ModuleInit；TestAttrEnforcer E0911–17"]
    A2 --> A3["约束与静态字段推导 · union 布局检查 · IR 复用判定<br/>有 CU 需重编时准备 partial 合并、布局表与泛型体"]
  end
  A3 --> PAR
  subgraph PAR["逐 CU 并行 CuCompile._compileCu（无共享可变状态）"]
    direction TB
    C1["TypeChecker.Infer → Bound 树 + SemanticModel<br/>（方法体绑定后跑 FlowAnalyzer）"] --> C2{"本 CU 有类型错误？包级收集有错误？<br/>前置线（③④）有错误？"}
    C2 -->|是| C3["跳过代码生成，返回空 IrModule + 诊断"]
    C2 -->|否| G["IrGen.Generate"]
    subgraph GEN2["IrGen.Generate（z42c.emission）"]
      direction TB
      G1["静态初始化 → 类 / impl / 接口 / 枚举 / 委托 / 自由函数<br/>→ ModuleInitSynth"] --> G2["泛型单调化工作表（特化体 + 实例布局，不动点迭代）"]
      G2 --> G3["lambda / 局部函数 lift 入函数表"]
      G3 --> G5["new IrModule（常量池 + 类 + 函数）"]
      G5 --> O["**IrOptPipeline.Run(irm, optSet)**（z42c.optimization）<br/>Inline（模块级）→ 逐函数 ConstFold · DeadBranch · LICM · CSE · CopyProp · DCE<br/>→ 逃逸分析 StackAlloc → LoopAllocReuse"]
    end
    G --> G1
    O --> C4["CompiledModuleZ + 文件诊断"]
  end
  PAR --> RESTORE["恢复缓存的命名空间用法和诊断 → 文件快照 → using 校验与包诊断"]
```

- **声明索引与 IR 复用**：`LocalClassSet` 在每次包编译中按文件序和声明序保存各全限定名的首个类或结构体声明。发射器用它判断本包归属，导出器用它查找跨文件基类。即使所有 CU 都复用 IR，当前声明的收集、诊断和导出仍照常执行。此时跳过仅供发射的 partial 合并、布局表和泛型体准备。只要有一个 CU 需要重编，这些准备就要考虑全包声明，包括已命中缓存的文件。
- **优化的位置与粒度**：`IrOptPipeline` 由 `IrGen.Generate` 末尾调用，**每个 CU 的 `IrModule` 单独优化**，所以 Inline 只能内联同一 CU 内的 callee；
  跨 CU / 跨包的调用点不内联。开关由 `optSet` 决定：release 默认 `Opt.All`，debug 默认 `Opt.None`（`CompileInputs.OptSet` 可显式覆盖）。
- **优化之后还有一步包级处理**：⑧ 里的 `CtorKnownFixup` 需要「本包全部已发射函数 ∪ 依赖索引」才能判定某个 `new` 的构造器是否存在，把结果写进 `ObjNew.CtorKnown`；单个 CU 看不到同包其它文件，所以只能在整包装配后做。
- **错误处理**　`PackageCompilation` 对全包符号表执行一次 union 检查。收集阶段或前置线有错误时，所有文件仍会完成类型检查，跳过代码生成。单文件入口在 `CuCompile.GenerateIfClean` 中独立校验 union。

编译期扩展的加载、生成轮次和诊断时机见 [内建扩展、生成器与分析器](compiler-extensions.md)。

## 各阶段与实现入口

| 阶段 | 实现 | 活动 |
|---|---|---|
| 词法 | `z42c.syntax/src/Lexer/Lexer.z42` | 字符流转换为 token，项目文档注释作为旁表保存 |
| 语法 | `z42c.syntax/src/Parser/Parser.z42` 及子解析器 | Pratt 表解析表达式，递归下降解析语句与声明 |
| 类型检查 | `SymbolCollector.CollectAll`、`TypeChecker.Infer` | 建包级符号表，再逐文件绑定与检查 |
| IR 生成 | `z42c.emission/src/IRBuilder/Generation/IrGen.z42` | Bound 树转换为带函数、类型和常量池的 `IrModule`，并执行模块内优化 |
| 写出 | `z42.package/src/BinaryFormat/Encoding/ZbcWriter.z42`、`z42.package/src/Package/Writing/ZpkgBuilder.z42` | 写出 `.zbc`，由包级路径组装 `.zpkg` |

用 `z42c --dump-tokens`、`--dump-ast`、`--dump-bound`、`--dump-ir` 观测单文件的中间产物；`--dump-doc` 输出文档注释。包级插件、工作区调度与文件级缓存通过相应的构建入口观察。[命令参考](https://z42-lang.github.io/z42/reference/toolchain/cli-z42c-z42b.html)

### 解析与错误恢复

**doc 注释挂靠**：解析器在三个声明入口（顶层声明循环、`MemberParser._parseMember`、枚举成员循环）记下「前置
attribute 之前」与「attribute 之后、修饰符之前」两个 token 下标，按 `NextTok` 二分认领对应的 `///` 块，挂到
`Decl.Doc`（`AttributedDecl` 的挂在 `Inner` 上）或 `EnumMember.Doc`。认领按位置幂等，回溯重解析不受影响。
收尾时文件开头（`NextTok == 0`）的 `//!` 块合成 `CompilationUnit.Doc`，全部块挂在 `CompilationUnit.DocBlocks`，
未认领的即孤立块，留给文档检查报告。观察：`--dump-doc`。

**AST 节点**（class 继承层次，**非** record；每个节点带 `Span Span` 用于错误报告，带 `virtual Dump()` 产 s-expr 供 golden 对账）：

| 基类 | 文件 | 子类举例 |
|------|------|---------|
| `Expr` | `Ast.z42` | `IntLitExpr` / `IdentExpr` / `UnaryExpr` / `BinaryExpr` / `MemberExpr` / `CallExpr` / `IndexExpr` / `AssignExpr` / `TernaryExpr` / `ObjNewExpr` / `IsExpr` / `AsExpr` / `CastExpr` / `TypeofExpr` / `LambdaExpr` … |
| `Stmt` | `Stmt.z42` | `ExprStmt` / `BlockStmt` / `IfStmt` / `WhileStmt` / `ForStmt` / `ForeachStmt` / `SwitchStmt` / `TryStmt` / `ReturnStmt` / `VarDeclStmt` … |
| `Decl` | `Decl.z42` | `CompilationUnit` / `UsingDecl` / `ClassDecl`（`Kind` 区分 class/struct/interface）/ `FieldDecl` / `MethodDecl` / `ConstructorDecl` / `EnumDecl` / `Param` / `AttributedDecl` … |
| `TypeExpr` | `TypeExpr.z42` | `NamedType`（`Name` + 泛型 `Args`）/ `ArrayType` / `NullableType` / `FuncTypeExpr`；`TypeParamList` / `WhereClause` |

**三处「唯一真相」**（各自只许一份实现，手抄副本会漂移出静默误解析）：

- **名字位只收名字 token**：类型名 / 限定名的每一段必须是标识符、`_` 或词形关键字（`Parser._isNameToken`）。
  否则报 E0202，且**不消费结构闭合符**（`}` `)` `]` `;` `,` EOF）——若吞掉它，`public }` 会把类的 `}` 当类型名，
  类边界随之丢失；其余垃圾 token 照旧消费，保证解析前进。
- **「是不是关键字」查词法器的关键字表**（`Lexer.IsKeywordKind`），不按 TokenKind 数值区间判——新关键字
  追加在表尾（149+），区间判定会漏。
- **转义解码只有 `LexerEscapes.DecodeOne` 一张表**，普通串与插值串共用。插值洞的子 parser 诊断并入主诊断袋，
  位置取整个 `$"…"` token（子 parser 的 Span 是合成文件 `<interp>` 的洞内坐标）。

**错误恢复：一处真错误只报一条**。解析器遇错后继续往下解析（为了多报几处互不相关的错），
但恢复路径本身会制造余波：恢复可能吞掉、也可能没吞到语句终止符，于是后面的每个 `_expect` 都会再报一次。四条规则：

| 规则 | 实现 | 挡住的余波 |
|---|---|---|
| 语句级 panic | `ParseStatement` 记下进入时的错误数（`_stmtErrBase`，嵌套语句存取恢复；成员 / 声明层为 -1 = 不生效）。本语句已报过错 ⇒ `_expect` / `_expectSemi` 失败时**静默返回、不吞 token** | `y = y +* 3;` 报完 `*` 又在 `3` 报「缺 ;」 |
| 同行残渣 | `_expectSemi` 报「缺 ;」时，若当前 token 与上一个 token **同一行**（且不是 `}`）⇒ 跳到 `;`；在新的一行 ⇒ 不跳 | `foo bar baz;` 的 `baz` 被当成下一条语句（`undefined: baz`）|
| 同位置去重 | 收尾（`_dropCascadeErrors`，与 lexer 诊断合并同一时机）：同一 `Span.Start` 只留第一条错误 | `F(int a,)` 的 `)` 同时收到「缺类型名」「缺参数名」|
| 未闭合字符串 | 有 E0101 时丢掉所有「意外的输入结束」（E0203）| 串吞掉后文后 EOF 处缺 `;` / `}` |

⚠️ panic **不吞 token** 是刻意的：`int a = (1 + ;` 里表达式恢复已经吃掉了 `;`，此时再「跳到 `;`」会把下一条好语句
整个吞掉。「同行才跳」也是同一顾虑：换行处缺 `;` 多半只是行尾忘了分号，下一行是一条好语句。

**占位与语义层的约定**：解析器报错后留下的占位不是用户写的名字，语义层不得再对它报「未定义」——表达式位的坏
token → `IdentExpr("<error>")`（`ExprTyper` 不报 E0401），名字位的坏 token → 类型名 `"?"`（`Parser._badName`；
`AccessChecker` 不报 E0443）。新增占位时两端要一起改。

## 实现专题

- [名称绑定、作用域与符号冲突](name-binding.md) · [Binder 层次](binder-hierarchy.md)
- [调用绑定、重载与派发键](call-binding.md)
- [从绑定树到 IR 的降级规则](ir-lowering.md) · [泛型体特化与实例布局](generic-specialization.md)
- [工程模型与增量](project-model.md) · [跨包符号导入](imported-symbols.md)
- [zbc 字节码格式](../formats/zbc.md) · [zpkg 包格式](../formats/zpkg.md)

## 源快照读取

CLI 与 BuildSession 共用 pipeline 的 `SourceReader.Read`，返回按输入路径顺序对齐的文本与哈希。
插件指纹非空时，哈希输入为源码加 `\n#z42c-handler-fp:` 与指纹；空指纹不追加任何内容。
同一快照供后续解析、增量探测与产物来源信息使用，避免重复读取或重复哈希。
并行度由调用方决定：CLI 使用 `ParallelConfig.Jobs`，HostTarget 保持串行，避免与外层批量构建超订。


## 宿主编译请求的生命周期

每次调用 `BuildSession.Run()` 都会清空上一次的 `Report`，并在清单校验通过后创建本次的
`CompileInputs`。工程源码和 SDK 搜索范围先确定，随后解析插件、核对声明依赖，再准备编译单元。
插件的编译路径和需从运行时依赖中排除的包名分别记录，只有构建钩子的包也会影响后者。

通过路径引用的插件工程使用独立的 `AnalyzerChild` 会话，与父请求共用诊断接收器。
子工程失败时，父请求在进入包编译前返回，保留上次主包，报告为空。修正配置后可再次调用同一会话。
包编译返回后，宿主先转交诊断并检查入口，再发布产物和保存增量缓存。

编译输入、插件解析结果和增量计划只用于本次请求。会话保留构建选项和最近一次请求的报告。
进程级依赖缓存 `DepScanCache` 可被其他会话复用，结束单次请求时不清空。

## HostTarget 文件级复用

CLI 与进程内 `BuildSession` 使用 pipeline 的 `IncrementalCompilation`、`SurfaceHash`、
`IncrementalMetadata` 和 `IncrementalCacheWriter` 共享缓存算法，入口只保留策略和布局。
HostTarget 的启用条件、独立目录及语义输入见 [工程模型](project-model.md#hosttarget-的增量边界)。

普通函数及非泛型类型上属性、索引器的 `get` 和 `set` 块体内部不进入声明指纹。只改块体时可以复用调用方。增删访问器或改变可见性仍会改变指纹。泛型类型的访问器可能被特化进调用方，因此保留其方法体。表达式体没有可配对的块起点，也保守地保留在指纹里。

全包符号收集完成后，`PackageReuse` 按文件和声明顺序记录方法注册键、挂起与透传标记，将摘要与生成指纹一起写入每份缓存元数据。任何命中项与本轮上下文不一致，整包重新绑定并发射。普通函数体修改没有改变这些标记时，仍按名字失效闭包复用文件。

CLI 的 `preserved` 还需要 `PackageReplay` 确认源码、依赖、lint 配置和产物一致，且文件快照之后没有新增诊断。indexed 包还要逐一检查 FILE 目录中的外部载荷是否存在。未通过这些检查时仍可复用有效的文件 IR，重新执行包级检查并写出产物。

缓存复用当前 CU 的 IR。当前源文件仍参与解析和包级符号收集。如果有待发射的文件，
跨文件泛型特化仍可读取命中缓存的声明文件的绑定体。泛型声明文件在该次构建共享一份绑定结果，
包含语义模型、诊断及依赖使用记录。
缓存的 UsedNs/UsedDepNs/per-CU 警告必须在文件级 using 校验之前恢复，后续包检查与 lint 每次重跑。
全局 using 变动改变所有 CU 的解析环境，按整包失效处理；局部 IR 不能携带旧全局环境穿过这道边界。
IR 校验失败的降级由入口决定是否呈现，HostTarget 保持诊断通过 reporter 返回。

### 内建 Forward 生成代码

HostTarget 每次都运行生成器。只有内建 `[Forward]` 产生了有源码的附加 CU、没有外部处理器且前置线无错时，
才尝试复用原始文件的 IR。原始文件要全部命中，且每份缓存的生成指纹都必须与本轮相同。
指纹按 CU 顺序记录路径、用户源码哈希和实际生成文本的哈希。发射阶段的空占位文本不参与比较。
生成 CU 每次都重新绑定和发射，诊断和包级检查仍执行。

生成指纹不一致或生成结果消失时，已命中的原始文件也会重新编译并在成功后更新缓存。
`CompileStageReport.CachedInputs` 统计前置线之前的命中数，`ReusedIr` 只统计实际复用数。
CLI 和直接注入生成器的调用仍在生成后重编整个包。

### 按阶段定位宿主编译耗时

将 `BuildOptions.MeasureCompilation` 设为 `true`，读取本次 `BuildSession.Run()` 的 `Report`。默认关闭。若请求在进入包编译前失败，报告为空。各字段记录单调时钟的墙时，单位为纳秒。并行阶段只记录经过时间，不累计工作线程的 CPU 时间。

`DependenciesNs` 已包含下表四项。分析总耗时时只计一次。复用调用方提供的扫描结果时，扫描项只包含选择结果的开销。没有扫描结果时，后两项为零。

| 字段 | 范围 |
|---|---|
| `WorkspaceMembersNs` | 包编译开始至确定工作区成员可见性 |
| `DependencyScanNs` | 选择已有扫描结果或扫描依赖目录 |
| `ImportPlanNs` | 汇总命名空间、构造依赖契约 |
| `SymbolImportNs` | 导入符号和挂载依赖声明 |

`AssemblyNs` 截止于内存中的包组装。宿主随后分别记录序列化打包 `PackNs`、写主包与处理符号旁文件 `ProductWriteNs`、增量缓存保存调用 `CacheSaveNs`。只有 `ProductWritten` 为真时才有成功发布的产物。`CacheSaveStarted` 表示调用过保存逻辑，不能据此推断发生了磁盘写入。直接调用 `PackageCompile.Compile` 不会发布产物。源码发现、诊断上报等操作不全部包含在这些字段中，端到端墙时请单独测量。

运行 host-session 基准程序并传入 `stages`，可在与 `lifetime` 相同的编辑序列上查看分段 CSV。先按 `run_ns` 找出慢轮次，再比较相同编辑操作的各段耗时。每五轮一个周期，涵盖恢复初始状态、添加并编辑、切换依赖、删除临时文件和原样重建。每轮强制 GC 与结果校验都在计时区间外。
