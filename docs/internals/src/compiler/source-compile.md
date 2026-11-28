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
  GATE -->|是| GEN["GeneratorDriver.RunRounds（z42c.plugin）<br/>provisional 绑定 → 产出 union CU<br/>（见下「generator 怎么参与」）"]
  GEN --> AGATE
  AGATE{"④ 有 analyzer？<br/>[plugins] 非空"}
  AGATE -->|否| BIND
  AGATE -->|是| AN["_runAnalyzers：AnalyzerLoader 加载 → AnalyzerDriver 遍历（z42c.plugin）<br/>**union CU 的 AST（含生成代码）**，诊断先按 CU 暂存<br/>（见下「analyzer 怎么参与」）"]
  AN --> BIND
  BIND["⑤ 包级编译 IrDump.BuildPackageCus<br/>收集 → 类型检查 → IR 生成 → IR 优化<br/>（见下「⑤ 展开」）"]
  BIND --> POST["⑥ 回填缓存元数据 → E0436 文件级 using → exe 入口检查<br/>→ 并入 ④ 暂存的 analyzer 诊断"]
  POST --> TAIL["⑦ 未知 using 检查 → 错误门：任一 CU 有错误则不产出"]
  TAIL --> ASM["⑧ 组装：CtorKnownFixup → ZbcFileZ → ZpkgBuilder → 内存 ZpkgFileZ"]
```

**前置线与主编译线**（③④ 的实现集中在 `z42c.pipeline` 的 `FrontLine`，`PackageCompile.Compile` 只剩顺序骨架）：①–④ 是「源码层」——解析、脱糖、generator 改写源码、analyzer 检查源码，都只操作 AST；⑤ 起才是「编译层」，
对**最终的 union CU 只跑一遍**。generator 与 analyzer 都不碰 IR，也不参与优化。（对标 Roslyn：generator 产出的语法树并入最终
`Compilation`，analyzer 在其上运行。）

### ⑤ 展开：收集、类型检查、代码生成、优化

`IrDump.BuildPackageCus` 内部是「包级串行 → 逐 CU 并行」两段（`ParallelFor`）。**代码生成与优化都在逐 CU 并行段里，
优化是 IR 生成的最后一步，不是独立的包级阶段**：

```mermaid
flowchart TD
  subgraph SER["包级串行（所有 CU 一起）"]
    A1["global using 注入"] --> A2["SymbolCollector.CollectAll（Pass 0）<br/>Stub → Member → Inheritance → DeclEnforcer 各 pass<br/>D8 后缀 · Native · ModuleInit；TestAttrEnforcer E0911–17"]
    A2 --> A3["VarFieldInfer · partial 合并 · StructLayout 布局表<br/>泛型体扫描（pkgGenerics）"]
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
    O --> C4["UsingLint W0607/8 · 汇总诊断 → CompiledModuleZ"]
  end
```

- **优化的位置与粒度**：`IrOptPipeline` 由 `IrGen.Generate` 末尾调用，**每个 CU 的 `IrModule` 单独优化**，所以 Inline 只能内联同一 CU 内的 callee；
  跨 CU / 跨包的调用点不内联。开关由 `optSet` 决定：release 默认 `Opt.All`，debug 默认 `Opt.None`（`CompileInputs.OptSet` 可显式覆盖）。
- **优化之后还有一步包级处理**：⑧ 里的 `CtorKnownFixup` 需要「本包全部已发射函数 ∪ 依赖索引」才能判定某个 `new` 的构造器是否存在，把结果写进 `ObjNew.CtorKnown`；单个 CU 看不到同包其它文件，所以只能在整包装配后做。
- **有错误即不生成**：`GenerateIfClean` 在有任何类型错误、包级收集期错误，或前置线（generator 护栏 E0448 / analyzer）报了 error 时不进 `Generate`（`IrDump.BuildPackageCusGated` 的 `upstreamErrors`）。所以代码生成与优化**只对无错误的程序运行**；类型检查照做，诊断一次报全。

### generator 怎么参与（③，在绑定之前）

generator 要**改写源码结构**，所以必须赶在「真绑定」之前；但它又需要解析符号，于是走**双次绑定**：

```mermaid
flowchart LR
  I["解析后的 CU[]<br/>+ ImportedSymbols"] --> L0["第 0 层：provisional CollectAll<br/>（仅建符号表，不类型检查）"]
  L0 --> R["applied generator：按 AppliedName() 找 [X]@类型 → Generate<br/>module generator：GenContext 强类型查询全编译 → AddSource"]
  R --> S["三个 sink 落地<br/>Augment=合成 partial · Replace=按 DeclId 换 AST · AddSource=新 CU"]
  S --> N{"还有依赖本层产出的下一层？<br/>（consumes / produces 拓扑，Kahn；成环 E0449）"}
  N -->|是| L1["对 union CU 再 provisional CollectAll，跑下一层"] --> R
  N -->|否| U["union CU（原始 + 生成）"]
  U --> RB["⑤ 对 union **全量重编**（缓存失效）<br/>= 真绑定：生成的代码和手写代码走同一条 收集 → 类型检查 → 生成 → 优化"]
```

- 生成物最终是**普通 CU**，所以它们**照常经过代码生成与优化**；generator 自己不碰 IR。
- 护栏（E0448：applied 只许改触发它的声明，module 只许 `AddSource`）的诊断并入首个 CU，拦住编译。
- 产出的文件名 / 文本经 `CompileArtifacts.GenFiles/GenTexts` 带给调用方（driver 按 `[build] generated_dir` 落盘，便于调试）。

### analyzer 怎么参与（④，在 generator 之后、包级编译之前）

analyzer **只读、只产诊断**，不参与编译主线：

- 遍历的是 **union CU 的 AST**（原始 CU + generator 产出的 CU）——**生成代码同样被检查**；不是 Bound 树，不依赖类型检查结果，所以放在前置线，不必等代码生成。
- 此时 `CompiledModuleZ` 还不存在，诊断**按 CU 暂存**（`DiagnosticBag[]`），到 ⑥ 与 E0436 / exe 入口检查同一位置并入对应 CU，再由 ⑦ 的错误门统一判定；analyzer 报了 error 时 ⑤ 照常类型检查、但跳过代码生成与优化（并入点没变，所以缓存快照仍在 analyzer 诊断之前取，缓存命中的文件每次构建重跑 analyzer 也不会重复打印）。
- `AnalyzerDriver.Run` 对每个 CU 遍历 AST，只对命中 `ObservedKinds` 的节点回调 `OnSyntaxNode`；诊断经 `DiagSinkImpl` 过 `LintConfig`（`[lints]`：默认启用门 → 精确 Id / `pkg.*` 通配覆盖 → `"none"` 抑制 → `warnings_as_errors` 升级）和 `SuppressionSet`（`#suppress` 区间 + `[Suppress]` 活跃栈）。
- `--fix` 只作用于**原始 CU**：generator 产出的 CU 没有对应的真实源文件，不重写。
- analyzer 的加载失败（E0493）落到与 generator 同一个诊断袋，并入首个 CU。

### 其余约定

- **诊断是分相位并入的**：parse → 收集 → 类型检查 → generator 护栏 → E0436 → analyzer（并入点）→ using 检查；缓存命中的文件从 meta 回填前三者（快照点在 E0436 / analyzer 并入之前）。
- **没有 generator / analyzer 的包（含 z42c 自建、REPL）不进 ③ 与 ④**，输出与不存在这套机制时逐字节相同。
- 单文件入口（`--dump-bound` / `--emit-zbc` / `ExtractExports`）走 `FrontEnd.Check/Collect`，是 ①⑤ 的单 CU 缩影，不含 ②③④⑥⑦⑧。
  `FrontEnd.Check` 在解析声明约束后、绑定文件前调用 `VarFieldInfer`，供同文件的静态 `var` 访问读取完整的推断类型。

### 编译期与构建期的四类「扩展」

名字相近、机制与时机完全不同，不要混为一谈：

| 机制 | 何时跑 | 看到什么 | 产出 | 加载方式 |
|---|---|---|---|---|
| **内建 handler**（`AttributeSynth` / test 与 `[ModuleInit]` 校验） | ①⑤ | AST / 符号表 | 合成工厂；诊断 | 编译器内建，永远开启 |
| **Generator**（`: Generator` / `: ModuleGenerator`，内建 `[Forward]`） | ③ | AST + 已解析符号（provisional 绑定） | 新源码 / 替换声明 / 增补 partial | `[plugins]` zpkg，`GeneratorLoader` 反射加载 |
| **Analyzer**（`: Analyzer`） | ④（generator 之后、包级编译之前） | union CU 的 AST（含生成代码；不含 Bound） | 诊断（可带 `--fix` 重写源） | 同上，`AnalyzerLoader` |
| **BuildHooks**（`class ProjectHooks : BuildHooks`） | **z42b** 构建阶段（不在 z42c 里） | 构建上下文 | 构建副作用 | `[build] hooks` 目录由 z42b 编成 zpkg，`ModuleLoader` 加载 |

前三类属于编译器，后一类属于构建编排（见 [z42b](../toolchain/z42b.md)）。generator / analyzer（与 hook）共用一段 `[plugins]` 清单，同一批 zpkg 由各宿主按接口 / 能力位过滤。

## 机制

各阶段单向推进，前一阶段的产物是后一阶段的唯一输入。每个阶段都有对应的 `--dump-*` 命令可单独观察其产物（见 [CLI 与诊断工具](https://z42-lang.github.io/z42/reference/toolchain/cli-z42c-z42b.html)）。

### 词法（Lexer）

字符流 → Token 流。手写扫描器逐字符读取，将空白、换行、注释作为 trivia 跳过，识别标识符与关键字、数字/字符串/字符/原始串/插值串字面量、以及按最长匹配切分的运算符与符号，末尾补 EOF。

跳过 trivia 使后续语法阶段只面对干净的 Token 序列，无需再关心排版与注释。观察：`--dump-tokens`。

**实现要点**（改词法器时）：

- 主循环 `_lexOne()` 按首字符分派到 `_lexIdent` / `_lexNumber` / `_lexString` / `_lexRawString` / `_lexInterpolated` / `_lexChar` / `_lexSymbol`；trivia（空白 / `//` / `/* */`）单独跳过。
- doc 注释：跳过行注释时，行首的 `///` / `//!`（`////` 及写在代码后的除外）另收进 `DocBlock` 旁挂表——去前缀的原文、
  `Span`、块后第一个 token 的下标 `NextTok`。连续同种行合成一块，空行或普通注释行断块。**token 流不变**，
  后续阶段照旧只看到干净的 Token 序列。
- 关键字：`_initKeywords()` 注册到并行数组 `_kwNames` / `_kwKinds`（注册序供 DumpTool / vscode-syntax 生成），`_kwLookup()` 走首字符分桶链 `_kwHead` / `_kwNext`；标识符 lex 后查表，命中即关键字。
- 符号：`_lexSymbol()` 做**最长匹配**（`==` 胜 `=`，`>>>` 胜 `>>` 胜 `>`）。
- Token 类型在 `TokenKind.z42`：`static class` + `int` 常量（无 enum），值仅需互异、顺序沿用既有排列；`Token`（`Token.z42`）= `Kind` + `Text` + `Span`。

### 语法（Parser）

Token 流 → AST（`CompilationUnit`）。表达式用 Pratt 优先级爬升解析，运算符的结合与优先级由绑定力表驱动，便于增删运算符；语句与声明用递归下降。类型统一经 `_parseType` 产出 `TypeExpr`。

解析器按关注点拆成若干子解析器（表达式、声明、成员、语句、类型），各司其职。AST 节点不可变，为后续并行分析与安全遍历提供基础。观察：`--dump-ast`。

三个公开入口：`ParseExpression()` → `Expr`、`ParseStatement()` → `Stmt`、`ParseCompilationUnit()` → `CompilationUnit`（顶层）。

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

### 类型检查（TypeCheck）

AST → Bound 树 + `SemanticModel`。分两步：先由 `SymbolCollector` 遍历整个编译单元建立符号表，再逐节点定型。先建表使同一单元内的前向引用与互相引用不受书写顺序约束。

定型过程解析每个表达式与语句的类型、校验可赋值性与定义性，并由 `OverloadResolver` 完成方法重载决议、`ConstraintChecker` 校验泛型约束。产物是 Bound 树（每个节点携带解析后的类型）与 `SemanticModel`（供代码生成消费）。观察：`--dump-bound`。

#### 同短名跨命名空间的类型解析（FQN keying）

`SymbolTable.Classes` 以**裸类名**为键（`Foo`），同短名不同命名空间的类（`namespace A { class Foo }` 与
`namespace B { class Foo }`）会在该表里 first/last-wins 只留一份。仅靠裸名表，限定引用 `new A.Foo` 会被剥成
`Foo` 再查裸名表 → 撞见碰巧赢的那份（B.Foo），致对象身份、`is`/`as`、`GetType().FullName` 全错
（与静态调用侧同源）。

解法是**并存的 FQN 视图**：

- 每个 `Z42ClassType` 带 `Namespace` 字段（本地类由 `StubCollector` 从 `cu.Namespace` 回填，导入类由
  `ImportedSymbolLoader` 从模块 ns 回填），并提供 `Fqn()`（`ns.IrName()`；全局类退回裸名）。
- `SymbolTable.ClassesByFqn`（FQN 键 → 类型）**保留每一份**同短名类；按短名键的 `Classes` / `Interfaces` 已于
  fqn-tables 5（2026-10）删除，非限定引用走作用域解析（外围 ns → FQN → using → prelude）。
- `ResolveTypeP` 的限定名路径按 FQN 命中 `ClassesByFqn`（`A.Foo` → 声明 ns==A 的那份），不剥短名撞赢家。
- 发射端限定类名一律取**类型对象**的声明 ns（`EmitContext.QualifyType` / `QualifyLayout` / `QualifySource`）；
  曾经的「短名 → ns」图（`ImportedClassNs` / `ImportedSymbols.ClassNamespaces`）已删——发射端拿到的短名多来自已解析类型，
  按短名查图（或按引用方作用域重解析）都会撞同短名的别的类。

> **③ 第三条路：基表（`class C : X` 的那个 `X`）。**
>
> 上面两条讲的都是**引用位**（`new A.Foo` / 类型标注）。**基表是独立的第三条路**，而且它不走
> `ResolveTypeP`：Pass A 只能存名字（被引用的类型可能在后面的 CU 里还没注册），判定是就地查
> `Interfaces` 决定「这个名字是接口还是基类」。若那次查用**源码原样串**，而表键是裸短名
> ⇒ 限定名一律查不中，落进「按基类处理」的分支。四个症状同一个根：
>
> | 写法 | 若按原样串查 |
> |---|---|
> | `class A : Std.IDisposable` | 接口关系丢失（`IDisposable a = new A();` 报 E0402）|
> | `class C : Demo.ILocal` | 同样 —— **同包**限定名一样中招，这是**拼写**问题、不是跨包问题 |
> | `class E : Std.IDisposable, Base` | 🔴 接口先占了 `hasBase`、循环随即提前结束 ⇒ **真基类被静默吞掉** |
> | `class G : Demo.Base` | 🔴 `BaseName` 存成查不到的串 ⇒ 整条基类关系丢失 |
>
> 🔴 **这个判定不能有两份**：符号层 `StubCollector._passClassStubs` 与发射层
> `ClassDescBuilder._classDesc` 各写一遍。两份同错时症状还只是「接口关系丢了」；
> **只修一份反而升级成运行期崩** —— 实测只修符号层后，`class E : Std.IDisposable, Base`
> 编译通过而运行期 `VCall: Demo.E.Tag not found`。所以收敛到 **`SymbolTable.InterfaceKeyOf`
> 这一个出口**，两处共用（同 `_constraintDescs` 抬头那条「writer 与 checker 从此共用同一个判定」）。
>
> 判定三步回落：① **原样**（短名写法走这步）→ ② 限定名查 `InterfacesByFqn`
> （本地 `_passInterfaces` 与导入 `_mergeImportedInterfaces` **都在 `_passClassStubs` 之前**完成，
> 故这一步可靠）→ ③ 退回裸短名。`Z42InterfaceType.BaseNames`（接口的父接口链）同样剥 ns ——
> 它也是 `Interfaces` 的查找键。
>
> ⚠️ 第 ③ 步在「跨 ns 同短名」时仍可能认错 —— 与全仓短名键同病、不更坏；根治要等符号表键本身 FQN 化。

> **第四条路：跨包导入边界上的接口名。**
>
> 上面三条讲的都是**本包内**怎么把一个名字解析对。第四条路是**名字怎么穿过 zpkg** ——
> 它不能是**有损**的：`TsigReconcile._rebuildClass` 从 TYPE 接口块读出的是 FQ 名
> （`Demo.IfCollide.IThing`），若剥成裸名再交给消费方，后果是：**消费方只能拿短名去自己的包级 first-wins 表里猜回来**
> （`Implements` 入口归一走 `IfaceFqnOf`，不依赖裸名）。
>
> 猜错不会报错，会**静默给出错的答案**：
>
> ```z42
> // 包 A：namespace Demo.IfCollide;
> public interface IThing { int Id(); }
> public class Widget : IThing { public int Id() { return 42; } }
>
> // 主包：namespace Demo.IfCollideApp;  using Demo.IfCollide;
> public interface IThing { int Other(); }        // 同短名、成员完全不同
> IThing t = new Widget();                        // 若剥名：零诊断通过（!）
> ```
>
> 若剥名，`Widget.InterfaceNames` 到达消费方时是裸名 `["IThing"]`，归一时猜中了**本地**那个
> `Demo.IfCollideApp.IThing`（本包声明优先）⇒ 赋值静默放行，直到运行期才炸：
> `VCall: function Demo.IfCollide.Widget.Other not found`。
>
> **做法不是加诊断，是别扔** —— `ExportedClassZ.Interfaces` 的形态契约是 **FQ**，
> `_rebuildClass` 原样搬运。「猜」这个步骤连同它的错误答案一起从源头消失，E0402 自然响。
> 消费侧无需配合：`IfaceFqnOf` 对已 FQ 的名字幂等（`GetInterface` 走 FQN 双键）。
>
> **这条路有两半，剥名点方向相反 —— 两半都要保真，只保一半照样静默放行：**
>
> | | 搬运者 | 剥名点 | `Implements` 里走哪一段 |
> |---|---|---|---|
> | 类的直接接口 `ExportedClassZ.Interfaces` | `TsigReconcile._rebuildClass` | **生产侧** | BFS 种子（第一层比较） |
> | 接口的父接口 `ExportedInterfaceZ.BaseNames` | `ImportedSymbolLoader`（接口循环） | **消费侧** | `_anyInterfaceDerivesFrom` 沿父链展开 |
>
> 姊妹缺陷压不到彼此：导入类的 `InterfaceNames` 是生产端展开的**传递闭包**且已是 FQ ⇒
> 第一层**必然比不中**本地那个同短名接口，于是一路落到父链那半。所以
> `interface IChild : IParent` + `class Impl : IChild` 这种两层继承，若只保真类轴
> **仍然**零诊断放行，运行期才炸 `VCall: Demo.IfBase.Impl.Q not found`。
>
> 消费侧不能简单地「不剥」：`_bareShortName` 同时兼着**截泛型实参**
> （`Std.IComparable<Std.String>`，且必须先截 `<` 再动 ns —— 顺序反了「最后一个点」会落进
> 实参里，剥出 `String>`），正确形态是「**截 `<`、保留 ns**」，即 `_fqTrimTypeArgs`。
>
> 回归门（两条各一个负例，都断言 E0402）：
> `src/compiler/z42c.pipeline/tests/fixtures/cross-zpkg/iface_shortname_collision_crosspkg/`（类的直接接口）·
> `src/compiler/z42c.pipeline/tests/fixtures/cross-zpkg/iface_base_shortname_collision_crosspkg/`（接口父链）。

> **② 非限定同短名歧义**：（`using A; using B;`
> 后裸写 `Foo`）不静默选一，报 **E0456**（对标 C# CS0104）。判据：候选 ns 取自新表
> `SymbolTable.ClassNsAll`（本地 `StubCollector` 与跨包 `ImportedSymbolLoader` 都在各自的
> **first-wins 守卫之外**累积——守卫之内只有赢家能进，那正是信息被塌掉的地方）→ 只算本 CU
> 可见的 ns（using 集 ∪ 本 ns ∪ 全局 ns）→ **当前 ns 的那份直接胜出**（C# 的近者优先）→
> 剩余 ≥ 2 才报。限定写法（`A.Foo`）永不歧义。
>
> **待办**：导入跨包同短名类型的 **FQN keying** 仍只对本地类做（`ClassesByFqn` 不登记 imported）——
> 歧义会报，但「限定名精确解析到 imported 的那一份」还没接通。
>
> **③ 同命名空间重复声明**：同一命名空间内重复声明同一个类型
> （同 ns、同名、同 arity，且并非全部 `partial`）报 **E0458**（对齐 C# CS0101）；否则会**静默 last-wins**——后声明的赢，前一个
> 连同成员一起消失，**单文件与跨 CU 两种形态都零诊断**。判据是 **(ns, 名字, arity)** 三者都相同，见下。
>
> **④ 多个文件级 namespace**：一个文件里写多个 `namespace X;` 报 **E0457**；否则会**静默 last-wins** —— 全部声明被登记进 **最后**那个 ns，连限定名都随之解析错
> （实测 `A.Helper.Who()` 打印 `"B"`）。见下「文件级 `namespace` 的位置约束」。

#### arity-mangle 的判据必须是包级的

同短名不同 arity（`class Foo` / `class Foo<T>`）是**两个不同的类型**：泛型那个的注册键带
`$N` 后缀（`Foo$1`），非泛型的用裸名。是否加后缀由「同短名是否出现了多个 arity」决定 ——
这个判据**必须与符号表同尺度**：`SymbolTable.Classes` 是 per-package 的。

判据若在两处各算一份、且都只扫**当前 CU**（`StubCollector._passClassStubs` 与
`ExportedTypeExtractor._extractCore` 的开头预扫），就会这样：「a.z42 声明 `Foo<T>`、b.z42 声明 `Foo`」
时，泛型那个注册时判据还是空的 ⇒ 拿裸键 `Foo` ⇒ 随后被非泛型覆盖。

**同源对照**（同一份程序，只差这两个类是否写在同一个文件里）：

| | 同一文件 | 拆两文件（判据只扫当前 CU） |
|---|---|---|
| `g.GetType().Name`（`g` 是 `Foo<int>`） | `Foo$1` | `Foo` |
| `g is Foo`（非泛型） | `false` | **`true`** |
| `p.N = 7`（`p` 是非泛型 `Foo`） | `7` | **运行期崩** `VCall: expected object, got Null` |

即**同一份源码，拆不拆文件决定它对不对**。

所以由 `SymbolCollector` 在**任何 stub 注册之前**对全部 CU 跑一遍 `SymbolTable.NoteArities`，
两个生产点都读同一份 `SymbolTable.MultiArityNames`。两处必须同口径 —— 否则生产端（TSIG 键）
与消费端（符号表键）会对同一个类算出不同的名字。

> ⚠️ 判据累积在**表级**，所以「非泛型在前、泛型在后」这一种顺序即使判据是逐 CU 现攒的
> 也会碰巧正确 —— 复现与建门都必须覆盖**两种声明顺序**。
>
> 全仓「同包跨文件同名不同 arity」实测 **0 组**。

#### 同一命名空间内的重复类型声明（E0458）

`StubCollector._passClassStubs` 注册类 stub 时，碰撞分两种：任一侧是 `partial` → 合并碎片；
**均非 partial → 不能直接 last-wins 覆盖**。
否则同 ns 两个 `class Dup` 会静默留下后一个 —— 跨 CU 形态在真实工程里更危险：两个文件各写一个
`class Config`，谁也不会注意到其中一个从来没生效过。

🔴 **判据必须是 `(ns, 名字, arity)` 三者都相同**，三个维度各有一个不能踩的坑：

| 维度 | 为什么不能只看它 |
|---|---|
| ns | `SymbolTable.Classes` 是**裸名**键，同短名跨 ns（`A.Foo` / `B.Foo`，同一个包里）也会撞 —— 那是**使用点**的歧义（[E0456](#文件级-namespace-的位置约束e0457)，见上节旁）而非重复声明。故按 `ClassesByFqn` 判。 |
| arity | 同短名不同 arity（`Foo` / `Foo<T>`）是**两个不同的类型**，键分别是 `Foo` / `Foo$1`，不构成重复声明。（mangle 判据必须是包级的，见上节。） |
| partial | `partial` 的重复是**合并**，由上面那条分支处理，不进重复判定。 |

#### 跨包的同全限定名（E0601 / E0606）

E0458 管的是**一个包内**的重复；跨包这半边要另行检查，否则两个互不依赖的包各声明
`Demo.Ns.Widget` 时（**同 FQN**，不是同短名跨 ns），编译**零诊断、rc=0**，字母序靠前的包赢，
输的那一份连同全部成员从未存在过。

🔴 **与 E0456 的分工是本节的要点**：

| | E0456 | E0601 |
|---|---|---|
| 撞的是什么 | 同**短名**、不同 ns（`A.Foo` / `B.Foo`）| **FQN 本身**（两个包都是 `A.Foo`）|
| 限定写法能消歧吗 | ✅ 写 `A.Foo` 即可 | ❌ 写全了也一样——两者 FQN 逐字相同 |
| 判据的输入 | **源码写法**（`TypeExpr`，因为要区分裸名/限定名）| **解析结果**（`Z42Type` 的 `Fqn()`）|
| 输家还能指到吗 | 能（限定写法）| **不能**，z42 没有 C# `extern alias` 那样的机制 |

因为限定写法不能消歧，这条检查挂在两个既有的 choke point 上（都已经拿着**解析后的类型**，
不需要新的调用链、不改任何既有诊断的 span）：

| 位置 | choke point | 覆盖 |
|---|---|---|
| 表达式位 | `TypeChecker._chkTypeRef` | `new` / `default(T)` / 类型实参 / 模式 / catch / 局部变量声明 |
| 声明位 | `SymbolCollector._chkTypeRefT` | 字段 / 属性 / 形参 / 返回 / 基类 / 约束 |

**E0601 的触发时机是使用位**（对标 C# CS0433）：两个依赖包撞了、而本包一行都没引用它 → 不报。
否则下游用户会被两个第三方依赖的冲突挡死，而他既没用到、也无权修。

**本包遮蔽导入包**（本地也声明了同一 FQN）报 **E0606**，同样是错误。

> 🔴 这条不能像 C# CS0436 那样只做 warning（理由「本地恒赢是既定规则、不是猜」站不住）：
> **规则明确 ≠ 结果可接受**。被遮蔽的那一份**根本指不了**（FQN 逐字相同，限定名也分不开；
> C# 有 `extern alias` 作逃生口，z42 没有），于是失败形态与 E0601 一模一样——去调依赖包那份
> 才有的成员，得到「no method X on Widget」这种答非所问的诊断。
>
> 与 E0601「未引用则不报」的分工也不同：那条是**两个第三方依赖打架**，下游既没用到也无权修；
> 本条冲突的两份里**有一份是本包自己写的**，改名随时可以 ⇒ 报错是可行动的。唯一代价是
> 「故意声明同 FQN 以覆盖库类型」这条野路子，而它本就无法控制、无法回退（指不到被覆盖那份）。
> 实测全仓 0 处。

数据在哪：`pkgNames[]` 与 `exported[]` 在 `ImportedSymbolLoader.Load` 里本就是平行数组——
**来源包名在手边**，在 first-wins 守卫**之外**累积成
`ImportedSymbols.ClassPkgAll`（FQN → 包名列表），与 E0456 的 `ClassNsAll` 同一手法同一理由：
守卫之内只有赢家能进，而「有几个包声明了它」恰恰是守卫塌掉的那个信息。判据与消息收敛在
`SymbolTable.CrossPkgDuplicateMsg` / `ShadowedImportMsg`，两个消费端都不重写。

> **运行期那半不哑**：`lazy_loader/registry.rs` 的
> `duplicate type/function ... keeping first-loaded` 默认就打 stderr（无需 `RUST_LOG`）。
> 全哑的只有编译期。运行期是否该从 warn 升成 error 是另一个判断（可能有合法重复场景），
> 未在此改。

> **warning 也要打印**：诊断打印点不能被 `ErrorCount > 0` 罩着，否则
> **从不单独打印任何 warning**（W0700 / W0603 / W0604 / deprecated 全哑，"从不打印的门 = 没有门"）。
> 无错但有 warning 时也打印（stderr，不改退出码）。

#### 自由函数的跨包同名（E0601 / E0606 / E0456）

上一节管的是**类型**。自由函数是同一个病、但**更重**的形态：

| | 类型 | 自由函数 |
|---|---|---|
| 符号表的键 | 裸名 `Classes` + **`ClassesByFqn` 兜底** | `FunctionsByFqn`（`ns.name`，见下节）|
| 同短名跨 ns | 各占一条 FQN 记录 | 各占一条 FQN 记录（不撞同一个键）|
| 输家还能指到吗 | 限定写法有时可以 | **永远不能**——z42 的自由函数只有裸名一种调用形态 |
| 运行期兜底 | `duplicate type … keeping first-loaded`（打 stderr）| 常常**连 warn 都没有**：输的那个包因惰性加载压根不会被载入 |

所以自由函数这侧**编译期是唯一防线**。三种形状各归其码（不新开码，语义正好对上）：

| 形状 | 码 | 理由 |
|---|---|---|
| 同 ns、两个**依赖包**各一份 | `E0601` | 同 FQN，谁也选不了 |
| 同 ns、其一是**本包**声明的 | `E0606` | 本地恒赢，被遮那份指不了 |
| **不同** ns、都可见 | `E0456` | 裸名歧义；调整 `using` 可消歧 |

判据全在 `SymbolTable`（`DuplicateFuncPkgMsg` / `ShadowedImportFuncMsg` / `AmbiguousFuncNameMsg`），
数据来自 `FuncOriginAll`：**函数名 → 全部来源 `ns#pkg`**（`pkg` 为空串 = 本包）。为什么必须把
ns 与 pkg 一起存：三种形状恰好由「ns 同不同」×「pkg 同不同」区分，只存其一都判不出来。

发码顺序 **E0601 → E0606 → E0456** 有意义：前两者写限定名也没救，后者还能靠调整 `using` 消歧，
两者同现时前者才是根因。

> **覆盖点**：E0601/E0606 挂在 `TypeChecker._chkTypeRef` 上，而**静态调用不走它**
> ——`Util.go()` 里的 `Util` 只经 `GetClass` 取类。于是同 FQN 的静态类若不补，在这条路径上**零诊断**
> （实测）。所以 `MemberResolver` 的静态调用分支也调一次 `_chkTypeRefPkg`，与它旁边的
> `ChkAmbiguousBareName`（E0456）并列。

> **可见性过滤是必须的**：依赖包全体都参与名字查找，但歧义判定只算**本文件可见**的命名空间。同名但没
> `using` 进来的那份不参与判定——否则「同名但我根本没用到」会变成假红，而那在真实工程里极常见。

#### 本包自由函数按命名空间解析

上一节的三个码管「同名来自哪些包」；这一节管更基础的一件事——**本包内**的自由函数怎么登记、裸名调用
解析到哪一份、发射端发什么名字。三处口径必须一致；若 `SymbolTable.Functions` 以**裸名**为键且后写覆盖，
类型检查查它，而发射端一律按**调用方当前 ns** 限定（导入的除外），实测有三种坏形态：

| 形态 | 口径不一致时 | 按 ns 解析 |
|---|---|---|
| 同 ns、两个文件各声明 `f` | 零诊断，静默合成一份 | **E0408**，报在后收集的那份、消息点出另一处位置 |
| `Alpha` 有 `int f(int)`、`Beta` 有 `string f()`，Alpha 里调 `f(41)` | 绑到后注册那份：`a.z42`/`b.z42` 假报 E0402，改个文件名就过——**成败看文件名** | 绑 Alpha 的 `f`，与文件序无关 |
| Alpha 里 `using Beta; g(1)`（`g` 只在 Beta） | 编译通过，发 `call @Alpha.g` → 运行期 `undefined function` | 发 `call @Beta.g` |

**数据**：`SymbolTable.FunctionsByFqn`（`ns.name` → 符号，本包与导入共用；同 FQN 本包覆盖导入 = local-wins）+
`FuncNsAll`（短名 → 声明过它的全部 ns）。本包由 `MemberCollector` 按 `cu.Namespace` 登记，导入由
`ImportedSymbolLoader` 按模块 ns 登记、`SymbolCollector._mergeImports` 并入。

**解析**（`SymbolTable.ResolveFuncNs`，与类型裸名同口径，**判据只此一份**——E0456 的 `AmbiguousFuncNameMsg`
走同一个候选集 `_funcCandidates`）：

```
candidates(name):
  nss = FuncNsAll[name]
  if ScopeNs ∈ nss:            return [ScopeNs]          // ① 外围 ns 优先，不算歧义
  vis = [ns ∈ nss | ns == "" || ns ∈ usings]              // ② 本 CU 可见集（全局 ns 恒可见）
  return vis 非空 ? vis : nss                              // ③ 可见集里没有 → 全部声明（唯一即它）
resolve = candidates[0]；|candidates| ≥ 2 ⇒ E0456（调用点另报）
```

③ 与类型一致：不写 `using` 也能指到**唯一**的那份；多份且都不可见同样报 E0456。
（① 是**外围链**由内到外逐层、全局 ns 收尾；③ 仍然解析到那一份，但它的 ns 不可见 ⇒
文件级门报 E0436，见下一节。保留解析是为了让报错点名「缺 `using X`」，而不是笼统的 undefined。）

#### 命名空间可见性与文件级 `using` 门

`using` 按 C# 规则。两个机制：

**① 外围链（`NsScope`）**。文件 `namespace A.B` 的外围链 = `[A.B, A]`（由内到外，按段），全局 ns 是最外层。
所有「是否可见 / 谁胜出」的判断都走它：解析器第一步（`_resolveClass` / `ResolveTypeP` 的接口与类两段，链缓存在
视图的 `ScopeChain`）、E0456 歧义判据、自由函数候选、E0436、`_activeNamespaces`（static call 消歧）、导入建表的
第 0 档（`IrDump.ActivationNsOf` = using ∪ 外围链，决定 first-wins 顺序与 impl 合并，见[项目模型](project-model.md)）。

**② 每文件「用到的 ns」**（`NsUseRecorder`）。`TypeChecker.Infer` 为每个文件新建一份记录器，挂在本文件的
符号表视图上（`SymbolTable.UseRecorder`，视图链继承），`Infer` 结束即停用。三类记录点：

| 位置 | 记录方式 |
|---|---|
| 类型位（局部 / cast / `new` / 泛型实参 / 数组元素……） | `ResolveTypeP` 外壳按解析结果记声明 ns；核心递归走回外壳，嵌套引用一并记到 |
| 表达式位 | 显式 `NoteUse`：静态成员读、静态调用、enum 常量、自由函数调用、函数引用 |
| 声明位 | `DeclTypeUses` 在 `Infer` 末尾把本文件全部声明的 TypeExpr 在挂了记录器的视图上再解析一遍 |

为什么记录器**不能**常挂在视图上、门也**不能**挂在解析器里：很多 pass 在带作用域的视图上遍历整张类表、按名字
查（实测在解析器里判「落到裸名回落且 ns 不可见」，会在 stdlib 全量构建里报几千条，几乎全是这类内部查找）。

**不计入**：写成全限定名的引用（`_noteNamedUse` / `_chkStaticOwnerQualified`：只记依赖 `NoteDepUse`，不记 ns——全限定名不需要 `using`）；编译器合成的类型（`NamedType.Synth`：集合字面量的 `List<T>`、元组、`_typeToTypeExpr`、Bencher、
`typeof` / methodof 的结果类型、AttributeSynth 的返回类型、ConstBlob）。`using Id = …;` 别名的目标在别名被用到时照常记录：
全限定写法不记，短名写法记（它确实靠本文件的 using 解析）。新加合成 TypeExpr 的地方**必须**用 `NamedType.Synth`，否则用户会被要求 `using` 一个他没写过的 ns。

**判定**：`CuPreprocess._enforceFileScope`（经 `IrDump.EnforceFileScopeAll`，在 cached 元数据回填之后）对
`UsedNs` 逐个判：prelude / 外围链（含全局 ns）/ 本文件 using（含注入的 global using）之外 ⇒ E0436。`W0607`
（`UsingLint` / `GlobalUsingLint`）用同一份集合。cached 文件的 `UsedNs` 存在 cache meta（`usedns` 行）里回填。
依赖引用 `UsedDepNs`（绑定期记录 ∪ 绑定树 visitor `DepUseCollector`，含编译器推导出的接收者 / 返回类型，见
[zpkg 格式 DEPS 段](../formats/zpkg.md)）只喂 DEPS 段，**不**参与 E0436 / W0607——那些名字源码里没写。

**发射**：解析出的 ns 随 `BoundCall.FreeNs` / `BoundFuncRef.FuncNs` 带到发射端，`CallEmitter` / `ExprEmitter`
直接发 `QualOf(ns, name)`——发射端**不按名字猜**（导入函数的依赖由绑定期记录）。对原本就正确的代码，产物字节不受影响；
只有上表三种形态（及「本包另一文件声明的函数遮蔽导入同名函数」）发码不同。

#### 自由函数按签名重载

自由函数与类方法一样**按参数类型序列重载**，复用类方法**已有**的那套决议（`OverloadResolver`）与
**primary-bare 派发键规则**——不新造机制、不改 wire 格式、不触发格式 bump。

- **派发键**（`MemberCollector._passMembers`）：某 `(ns, 基名)` 的**本地**声明序**首个** = primary →
  `RegKey = 裸名`（= 唯一函数今天的键）；后续同名兄弟 → 全签名 `MangleKey(name, 形参类型…)`
  （`name$arity$T…`）。唯一函数恒为 primary ⇒ 键就是裸名 ⇒ **存量 zbc/zpkg 零漂移**，
  加第二个重载才多出一个签名键、不碰 primary（纯增量）。primary 判定用**包级** tracker
  `SymbolCollector._freeFnLocalSeen`（跨文件同 ns 只能一个 primary，故不能 per-CU；只统计本地——导入
  函数各自带包内定好的 RegKey）。
- **候选集**（`SymbolTable`）：`FunctionsByFqn` 键改为 **RegKey-限定 FQN**（`QualOf(ns, RegKey)`：primary =
  `ns.name`、非-primary = `ns.name$arity$T`），`GetFuncIn(ns, name)` 仍命中 primary（单符号消费点不受影响）；
  伴生 `FuncOverloadsByFqn`（**基名** FQN → `MethodSymList`）按基名分组供决议枚举，`GetFuncCandidates` 取之。
- **调用点**（`MemberResolver` 两处自由调用漏斗）：`GetFuncCandidates` → `OverloadBinder._resolveFreeOverload`
  （与类方法共用抽出的 `_resolveOverloadCands` 核心：arity 过滤 / params / 默认值 / 命名实参 / type-based
  最具体 / 歧义 E0425）；选中符号的 `RegKey` 写进 `BoundCall.MethodName`，发射端照旧 `QualOf(FreeNs, RegKey)`。
  no-match 报「no overload … matches」，歧义报 E0425。
- **判重**（`MemberCollector`，包级全签名 tracker `_freeFnSigSeen`）：只有**签名完全相同**才 E0408
  （形参名/返回类型不算区别），且**不注册重复份**（否则它进候选集 → 调用点级联 E0425，一处笔误报两条）。
  不能按裸名去重——primary/非-primary 之后裸名去重会误判合法重载。
- **跨包**：`FuncImplExtractor._extractFunc` 按 RegKey 精确取本份并**按 RegKey 导出**（primary 裸 →
  字节稳定）；导入侧基名 = RegKey 剥首个 `$`（标识符不含 `$` ⇒ 无需新增 TSIG 字段），符号的 `RegKey` 存完整键。
- **运行期零改动**：VM 把函数名当不透明字符串（`func_index: String→usize`，全程不 parse `$`），静态方法调用
  今天走的就是这条同表同键路径，mangle 串天然可用。入口 `Main` 天然 primary → 裸键 `Main`，`host/program.rs` 精确匹配不受影响。
- **分阶段**（bootstrap-seed）：stdlib / z42c / 工具链源码暂不写重载；待办：晚一个 nightly 才在种子消费代码里 use。

#### 覆盖面：哪些「引用形态」会被判（E0601 / E0606 / E0456）

诊断只在**引用点**报，所以「覆盖面」= 有多少种引用形态经过了判定。逐形态实测的结果：

| 形态 | 挂在哪 |
|---|---|
| `new` / 局部变量声明 / 类型实参 / 模式 / `catch` / `default(T)` | `TypeChecker._chkTypeRef` |
| 字段 / 属性 / 形参 / 返回 / 基类 / 约束 | `SymbolCollector._chkTypeRefT` |
| 裸类名静态调用 `Util.go()` | `MemberResolver` 静态调用分支 |
| **ns 限定静态调用** `A.B.Util.go()` | 同上的 qualified 分支（`_dottedPath`，**独立一条**） |
| **静态成员读** `Cfg.N` | `BoundStaticGet` 分支（**不是「调用」**） |
| 自由函数调用（裸名 / `ns.f()`） | `MemberResolver` 两处自由调用漏斗 |
| **enum 常量读** `Color.Green` | `ChkEnumOrigins`（绑成 `BoundLitInt`，**不经任何类型引用检查**） |

> 🔴 **enum 是这一族里唯一「静默错**值**」的形态**：同名 enum 在两个包里成员顺序可以不同，而
> `EnumConsts` 是**裸键**（`Enum.Member`）⇒ first-wins ⇒ `Color.Green` 静默折出**另一个整数**
> （实测 `{Red,Green}` vs `{Green,Red}` ⇒ 1 vs 0）。其余形态错的是「绑到哪一份」。
>
> enum 的**类型注解位**则是另一个根因：`_mergeImportedEnums` 从不并 `EnumTypeNs` ⇒ 导入 enum 的
> `Z42ClassType.Enum(name)` 恒 `Namespace=""`、`Fqn()` 退化成裸名 ⇒ 与 `ClassPkgAll` 的 `ns.Name`
> 对不上。把那张表补上，既有检查**自然点亮，零新检查**。
>
> ⚠️ **量这张表要抓「任何诊断码」**：只 grep 自己关心的那几个，会把「这写法本就不受支持」的
> `E0401` 显示成「零诊断」，让人去修一个不存在的洞（`A.B.Cfg.N` 就是这样一次假警报）。

#### 文件级 `namespace` 的位置约束（E0457）

z42 的编译单元只有**一个**命名空间：`CompilationUnit.Namespace` 是单值，`StubCollector` 登记类时
用的就是它（`cu.HasNamespace ? cu.Namespace : ""`）。而 parser 的 `namespace` 分支位于**顶层声明
循环内**，每命中一次就把 `ns` 整个覆盖 —— 于是两种写法会静默错配：

| 写法 | 不检查时 | 实际 |
|---|---|---|
| `namespace A; class X {} namespace B; …` | 静默 last-wins：`X` 进了 `B`，模块名也是 `B` | **E0457** |
| `class X {} namespace N;` | 静默回溯生效：`X` 进了 `N` | **E0457** |
| `namespace X { … }`（块形式） | 不支持（`_expectSemi` 报 parse 错） | parse 错 |

对齐 C# 的 CS8907 / CS8955。恢复策略保留**第一个** ns（读者对文件顶部那一行的直觉）。
🔴 全仓实测**两种写法各 0 例**，所以这条诊断在真实代码上永远不响 —— 它唯一的门是
`src/compiler/z42c.syntax/tests/stmt.z42` 的 5 条用例（含「保留第一个」的恢复策略断言）。

#### `break` / `continue` 的合法上下文（binder ↔ emitter 对称）

`StmtBinder` 用两个计数器判定 `break` / `continue` 是否合法，二者**不等价**：

| 语句 | 合法条件 | 计数器 |
|------|---------|--------|
| `break` | 在**循环或 `switch` 臂**内 | `_loopDepth > 0 \|\| _switchDepth > 0` |
| `continue` | 只在**循环**内（`switch` 不是循环） | `_loopDepth > 0` |

`_switchDepth` 由 `_bindSwitchStmt` 只包住**臂体**（subject / guard / 模式里不可能出现 `break`）。
这条判据必须与发射端对称：`StmtEmitter._emitSwitch` 本就 `PushLoop(outerCont, endL, …)` 把 switch
登记为 break 目标（`continue` 转发外层循环），**binder 若只看 `_loopDepth`** → `switch` 内的
`break` 会被误报 `E0410`。凡改一侧必须同步另一侧。

**两个计数器都不跨函数边界**：lambda 体发射成独立函数、有自己的 `EmitContext`，其 `InLoop()` 恒 false，
而 `StmtEmitter` 对 `!InLoop()` 的 `break` / `continue` **什么也不发**。故 `_bindLambda` 在绑定体之前把
两个计数器**归零**、绑完恢复——否则外层循环 / switch 的上下文会泄漏进 lambda，让 lambda 内的
`break` 通过类型检查后**静默编译成 no-op**。

回归守卫：`src/compiler/z42c.semantics/tests/typecheck/break_context_tests.z42`（9 例，覆盖 switch/循环/
裸语句/lambda 四类上下文的正负例）。

#### switch **表达式**的落空块（`result` 为什么不会被未初始化读）

`OperatorEmitter._emitSwitchExpr` 一开头就 `Alloc` 一个 `result` 寄存器，**每个被采纳的臂各自写它**，
汇合在 `endL`。于是有一个天然的洞：**没有任何臂被采纳时谁写 `result`？**

throw-on-switch-expr-no-match 之前的答案是「没人写」—— 循环走完仍未 `Ended`（= 没有兜底臂）时
直接 `Br(endL)`，`return result` 交出一个**从没写过的槽位**。现象不是崩溃、不是类型默认值，而是
垃圾值：`int a = n switch { 1 => 10 }` 在 n=5 时 `a` 打成 `null`、`a + 1` 打出 17179869186。

现在那一支发 `ConstStr` + `ToStr(subject)` + `StrConcat` + `ObjNew Std.SwitchExpressionException`
+ **`ThrowTerm`**。机制的关键不是「抛了个异常」，而是：

> **`ThrowTerm` 让这个块 `Ended` ⇒ 落空路径根本到不了 `endL` ⇒ `endL` 的每条入边都写过 `result`。**

不变式因此从「靠调用方不读」变成「按构造成立」。三条连带事实，改这段时都要记着：

- **有兜底臂时这一支不可达**（那一支 `ai = sw.ArmCount` 提前结束、块已 `Ended`）⇒ 产物
  **byte-identical**，一条指令都不多发。这也是唯一能分辨「改动是否误伤正常路径」的阴性判据。
- **ctor 键从符号表现查**（`_swxCtorFq`），不硬编码。键规则不平凡：primary ctor 注册为**裸类名**、
  非-primary 才是全签名 mangle（`OverloadBinder._ctorKey`）。
  写成 `SwitchExpressionException$1` 会在运行期变 `MissingSymbolException`（实测）。
- **消息里不放源码位置**：`Throw` 运行期已做 `resolve_line` + `populate_stack_trace`，位置免费；
  而 `Span.File` 是构建机路径，嵌进去会把它烤进 zbc 字符串池、破坏字节不动点与可复现构建。

`switch` **语句**没有这个洞（不产值），发射不变。

> ⚡ 副作用（用户可见，已记入 reference）：`IrInline._termInlinable` 白名单只有
> `Ret`/`Br`/`BrCond`、`IrPureFunctionTable._isFuncPure` 遇 `ThrowTerm` 判非纯 ⇒
> **含不穷尽 switch 表达式的函数不可内联、且非纯**。产品代码里这种站点 0 个，故 z42c / stdlib
> 自身发码不变；用户热路径上应加 `_ =>` 兜底臂。

#### lambda / 局部函数体内：「本函数局部」vs「捕获」

绑定 lambda 体时，读一个名字要先判它是**体内声明的局部**还是**外层变量的捕获**（后者发
`BoundCapturedIdent`、进 `_lambdaCaps`，发射端从闭包 env 取）。判据是「名字在不在本 lambda 的局部表
`_lambdaLocals` 里」。

这张表的**唯一写入口是 `TypeEnv.Define`**：lambda / 局部函数的作用域带
`TypeEnv.FnLocals`（指向本函数的 `_lambdaLocals`），`PushScope` 继承，`Define` 顺手登记。于是体内
**任何**声明形式——`var`、foreach 变量、模式变量（`is T x` / `case C c` / 属性·位置模式）、catch 变量、
`out var`、解构——都自动算本函数局部。形参在建作用域时先把 `FnLocals` 置空，免得登记进**外层** lambda 的表。

> 若由各声明点各自 `_lambdaLocals.Put`，容易漏掉 foreach 与模式变量
> ⇒ 被当成捕获 ⇒ 外层根本没有这个变量 ⇒ 发射端往捕获槽塞 `ConstNull` ⇒
> `() => { foreach (int x in xs) { s = s + x; } }` 运行期 `type mismatch in arithmetic: I64(0) vs Null`。
> 新增声明形式只要走 `env.Define`，就不会漏。

#### 属性的「源名 ↔ 后备字段名」落差（binder ↔ emitter 对称）

属性在符号表里以**源名** `X` 登记一个 `FieldSymbol`（`MemberCollector` 处理 `PropertyDecl` 时
`ct.Fields.Put(pd.Name, …)`）——这样类型检查可以像字段一样查它的类型。但**存储不叫 `X`**：
`MemberCollector` 另外合成一个后备字段 `__prop_X`（`ct.AddOwnField("__prop_" + pd.Name, …)`），
`get_X` / `set_X` 访问器读写的都是它。计算属性（`X { get {..} }`，`HasGetBody`）**没有存储**，
getter 是真实函数体。

于是有一条**不变量**：凡是属性，发射端要么走访问器（`vcall get_X` / `vcall set_X`），要么落到
`__prop_X`——**永远不能按源名 `X` 发 `field_get` / `field_set`**，那是一个不存在的字段。

这条不变量有四个潜在漏口，全部表现为**编译干净、运行期读回 `null` 或写入丢失**：

| 路径 | 违反时的行为 | 根因 |
|------|--------|------|
| `this.X = v`，`X` 无 setter | 按源名 `field_set` | setter 派发只在 `ct.Methods` 有 `set_X` 时触发 |
| 类内裸写 `X = v` | 当成「首次赋值一个新局部」，属性根本没被写 | 裸 ident 路径只认 `_ctx.Fields`，未命中就落局部分配 |
| 类内裸读 `X` | `field_get %0.X` → 恒 `Null` | 同上，`_ctx.Fields` 由 `owner.Fields.Keys()`（**源名**）填 |
| 经子类引用读/写基类属性 | `field_get obj.X` → 恒 `Null` | `ct.Methods` **不含继承来的**访问器（只有 `_passInheritFields` 把基类 `FieldSymbol` 并进子类 `Fields`） |

做法是把这条落差**显式带给下游**，而不是在每个发射点各自猜：

- `FieldSymbol` 带三个标志：`IsProp`（这其实是属性）/ `IsPropNoSetter`（没有 setter）/
  `PropBackingName`（`__prop_X`；计算属性为 `""`）。**继承自动带过来**——`_passInheritFields`
  把基类的 `FieldSymbol` **对象本身**放进子类 `Fields`，所以子类那份带着同样的标志。
- 成员路径（`obj.X`）的 getter / setter 判据，从「`ct.Methods` 有 `get_X`/`set_X`」放宽为
  「有 `get_X`/`set_X` **或** 该成员是属性」——继承来的访问器编译期不在 `ct.Methods`，但运行期经
  vtable 找得到。无 setter 的属性落 `field_set obj.__prop_X`。
- 裸 ident 路径（`X`）：`EmitContext` 带 `InstProps` / `InstPropHasSet`（`FunctionEmitter` 从
  `owner.Fields` 填），判定**先于** `_ctx.Fields`，让裸 `X` 与 `this.X` 同义。局部遮蔽不受影响——
  `Locals` 的查找本来就在更前面。**struct 属主（`OwnerStructName != ""`）保守不启用**，其 blob
  布局另有一套 `StructFieldGet/SetPrim` 翻转路径。

配套的**合法性**判据在 binder 侧（`AssignTyper`，新码 **E0452**）：get-only auto-property 只能在
构造函数内经 `this` 写（对标 C# CS0200 的只读自动属性），计算属性任何位置都不可赋值。没有它，
上面「无 setter 就落 `__prop_X`」会把 `{ get; }` 变成一个**处处可写**的字段。
两者必须同时成立。

回归守卫：`src/tests/classes/auto_property_access.z42`（e2e，四条路径 + 继承）+
`src/compiler/z42c.semantics/tests/typecheck/property_access_tests.z42`（E0452 边界 9 例，含
「普通字段 / `readonly` 字段不受影响」的不回归断言）。

#### prim 接收者实例方法的 type-based 重载决议

基元接收者（`string` / `int` / `char` …）的实例方法调用，绑定走 `MemberResolver._bindInstanceMemberCall` 的 **prim-wrapper 分支**（MemberResolver.z42（`BoundCall`））：把关键字名映射到 stdlib 包装类（`"string"→"String"`，`TypeFactsTc._primWrapper`），在包装类上解析方法、取真实返回类型，产出 `BoundCall(OwnerClass=PrimModel.Keyword(...), MethodName=派发键)`。

**问题**：若该分支只用 `_overloadKey`（`name$arity`）+ `_findMethod` 查方法键——**不做类型决议**。当包装类有**同 arity 不同类型**的重载（如 `String.Split(string)` / `Split(char[])`）时，`MemberCollector` 已把它们 mangle 成 `Split$1$string` / `Split$1$char[]`（`OverloadResolver.MangleKey`），`_overloadKey` 试 `Split$1` 查不到 → 回退裸 `Split`：

- **本地编译**（z42.core 编自己）：`MemberCollector` 对 mangle 方法**只注册 mangle 键、无裸键** → `_findMethod` 落空（`wms==null`）→ 裸名 loose-bind Unknown → codegen 的 DepIndex 实例捷径被下游同短名方法（`Std.Regex.Regex.Split`）劫持 → `TrackDepNamespace("Std.Regex")` → **E0436**（`namespace Std.Regex is used but not imported`）。
- **跨包调用**（用户代码 import z42.core 调 `s.Split(...)`）：`ImportedSymbolLoader` 为每个 mangle 方法**额外注册一个裸-first-wins 别名键**（ImportedSymbolLoader.z42（`Load`））→ `_findMethod(裸 "Split")` **命中首个重载**（`wms!=null`）→ emit **裸名** VCall → 运行期 VM 查 `Std.String.Split`（非注册函数，实际键是 `Split$1$string`）→ `VCall: expected object`。

**做法（同 arity 多重载才做完整决议）**：MemberResolver.z42（`BoundCall`） 的门，先算 `OverloadBinder._sameArityOverloadCount(...)`（复用 `_collectOverloads` 的 RegKey 去重 + 走基链，同 `_resolveOverload` 的 byArity 过滤）：

- **同 arity 候选 < 2**（单方法 / 纯 arity 重载——今天所有 prim 实例方法）：走原 `_overloadKey`/`_findMethod` 快路径，`wms!=null` 即用其键。**字节中性**。
- **同 arity 候选 ≥ 2**：**跳过快路径**，直接 `_resolveOverload`（与 class 接收者路径 MemberResolver.z42（`_bindMember`） 同款类型决议）取命中符号的 `RegKey`（mangle 键）产 `BoundCall`。这样跨包也无视裸别名、按实参类型命中正确重载。
- 对称守卫：CallEmitter.z42（`_emitCall`） 的实例 DepIndex 捷径加 `ownerIsLocalInst`（`EmitContext.IsLocalReceiver(c.Receiver.Type())`：基元接收者按 prelude 根 ns 的包装类 FQN 查本包类集），本地 prim 类即便 `owns` 因故为 false 也不进捷径、不被下游同名劫持（对称静态路径 MemberResolver.z42（`BoundCall`） 的 `ownerIsLocal`）。

**VM 侧无需改动**：基元接收者 VCall 的运行期派发（exec_vcall.rs（`finish`））按 `<class>.<method名>` 拼函数名直查——即它**本就以完整 mangle RegKey 为派发键**。只要绑定 emit 出正确的 `Split$1$string`，VM 就命中 `Std.String.Split$1$string`，跨包一样生效。

> 阶段纪律（见[编译器自举](self-hosting.md)）：z42c / stdlib 源自身**不使用** prim 类同 arity 重载；待办：往 `Std.String` 加 `Split(char[])` 等实际重载，晚一个 nightly。

#### 重载决议：默认值形参、命名实参、params 两种形态

> 语言规则见 [命名实参](https://z42-lang.github.io/z42/reference/language/named-arguments.html)。

`OverloadResolver.Resolve` 只认「形参个数 == 实参个数」。在它之上，`OverloadResolver.Map` / `ResolveMapped` 按 C#
的规则把实参**映射**到形参再判适用：

```text
Map(候选 m, 实参形态 a):
  位置实参 i 依次占形参 i；params 尾位上：实参个数 == 形参个数且实参是数组 ⇒ 正常形态，否则逐个按元素类型（展开形态）
  命名实参按名占位；名字不存在 / 已被占 ⇒ 不适用（导入方法没有真实形参名 ⇒ 不适用）
  被占形参：实参类型可赋值；实参无类型（target-typed new() / lambda 的延迟位）⇒ 通配
  未占形参：params 尾位 ⇒ 展开形态（零个）；有默认值（Default / $Default / caller 宏）⇒ NeedsDefaults；否则不适用
ResolveMapped: 适用集里找唯一「支配所有其它」的候选
  X 支配 Y ⟺ 逐实参所映射的形参 X 不差于 Y 且至少一处更具体（_betterAtPos）；
            逐实参全平手时，X 不需默认值而 Y 需要；或二者相同而 X 非展开、Y 展开
  无唯一支配者 ⇒ E0425 歧义
```

**接入点只在既有路径失败或会选错的地方**（今天能解析的调用不经过它，字节不变）：

| 路径 | 何时走映射决议 |
|---|---|
| 方法 `OverloadBinder._resolveOverload` | ① 有命名实参且候选 ≥ 2；② 没有形参个数恰好相等的非 params 候选、且存在「少给实参靠默认值」的候选——与既有 params 决议的结果一起比较 |
| 构造器 `ConstructTyper._bindCtorArgs` | 候选 ≥ 2，且有命名实参、或精确 arity 的按类型决议没选出来 |

实参形态由 `OverloadBinder._argShape` 建：命名实参判据与 `_bindCall` 的延迟判据同一份（`ExprTyper.IsNamedArg`）；
构造器路径在决议前就地绑定非延迟实参取类型（有命名实参时不把 `a: "b"` 当成对变量 `a` 的赋值绑定）。

不做映射时的形态：`M.F("a")` 对 `F()` + `F(string a, int n = 2)` 报找不到方法；`new C("a")` 同形**编译通过、运行期选中无参构造器**；
`Q("a")` 对 `Q(string a, int n = 2)` + `Q(params object[])` **静默选中 params**；命名实参在多重载时报 E0437 + `undefined`。

#### 构造器重载：选重载时的试绑是**试探性**的

`ConstructTyper` 在多个实例 ctor 之间选重载时，先**不带目标类型**地试绑一遍实参拿类型，选定后再按
形参类型 `BindWithTarget` 重绑一遍——实参因此总是被绑两次。第一遍是试探：它产生的诊断在决议结束后
整体 `TruncateTo` 丢弃（同 Parser 回溯），延迟位（target-typed `new` / lambda / 重载函数引用）不在试探段
绑定，交给按实参映射（arity / 形参名）的 `ResolveMapped`。这两件事缺一不可：
否则 `new C(undefinedThing)` 报两条 E0401；`new C(new())` 对 `C(P)` + `C(int,int)` 报假的 E0437。
决议本身报的「歧义」诊断在截断**之后**发，不会被吞。

#### prim 类型的静态字段读（`int.MaxValue`）

裸类型名的静态字段读（`Type.FIELD`）绑定走 `MemberResolver._bindMember`（MemberResolver.z42（`_bindMember`））：`target` 是类名（非变量）且该类有同名 `static` 字段 → 产 `BoundStaticGet`，emit `StaticGetInstr @<FQN>.<field>`，运行期由 VM 启动的 `<ns>.__static_init__` pass 初始化（`src/runtime/crates/z42-interp/src/interp/run/mod.rs` `init_static_fields`，机制同 `Std.Math.Pi`）。

**问题**：标量基元（`int` / `double` / …）在符号表里**只以包装名 keying**（`Int32` / `Double`，`SymbolTable.Classes`），关键字别名 `int` 的 `HasClass("int")` 为 false → 该分支跳过 → `int.MaxValue` 落到实例 `FieldGet`（受者为裸类型名求值出的 Null）→ 运行期 `FieldGet: not an object or known value type, got Null`。

**做法**：MemberResolver.z42（`_bindMember`） 在 `HasClass` 前有一步——`!HasClass(name) && PrimModel.IsBuiltin(name)` 时把 `name` 归一到 `PrimModel.Wrapper(name)`（`"int"→"Int32"`），并用归一后的包装名产 `BoundStaticGet`（其 `QualifyClass` 得 `Std.Int32`、匹配 `Std.Int32.__static_init__` 写入的键）。于是 `int.MaxValue` 与 `Int32.MaxValue` 绑定到同一静态字段。跨包 `Int32.MaxValue` 本就走 `HasClass("Int32")` 命中的原分支（static 字段随 zbc 类型段导入），无需改动。const 字段不适用（跨包不序列化值、`IsStatic` 亦为 false）——故 `Int32.MaxValue` 等采用 `static` 字段（值单一真相源在 `Primitives/*.z42`，经 `__static_init__` 落地；`Double.NaN`/`±Infinity` 借 `BitConverter` 在 init 期构造，const 折叠做不到）。

#### 调用实参的类型检查（与赋值同一条门）

调用实参的可转检查与**赋值 / `return` / 变量初始化走同一条门**——`Conversion.Classify(from, to).ImplicitOk()`，
经 `TypeChecker.CheckImplicitConvert`，因此**没有实参专用的诊断码**：无转换报 `E0402`，
存在显式转换但缺 cast 报 `E0439`（并自动继承「常量在范围内例外」，`TakeByte(48)` 与 `byte b = 48;` 同待遇）。

**汇聚点**：`OverloadBinder.BindArgsToSignature`（`z42c.semantics/src/Binding/OverloadBinder.z42`）。
全仓 20+ 处调用它，覆盖 free / local-fn / static / instance / interface / instantiated /
prim-wrapper / indirect 全部调用形态；每处都在构造 `BoundCall` **之前**、默认值填充与 params 打包
**之前**——即实参仍是「原始位置形状」的时刻。

关键不变量：**`sig != null` ⟺ 签名已知 ⟺ 可检查**。传 `sig = null` 的调用点（错误路径、懒加载
stub 接收者 loose-bind、`Z42ErrorType`/`Z42UnknownType` 接收者、泛型形参接收者查无 Object 方法）
签名确实不可知。因此无需逐站点接线，也不会漏站点。

```
CallExpr ─► MemberResolver._bindCall / _bindMemberCall
                      │
                      ▼
     OverloadBinder.BindArgsToSignature(args, rawArgs, n, sig, env)
         ① 回填延迟位（target-typed `new` / lambda 实参）
         ② CheckArgTypes：定长段逐位；params 尾位按元素类型
                      │
                      ▼   CheckImplicitConvert(arg, paramType, …, "argument")
              Conversion.Classify(...).ImplicitOk()
```

两条**不经**该汇聚点、需单独接线的路径：**构造器位置实参**（`ConstructTyper` 自绑实参，复用
`CheckArgTypes` 以统一处理 params 尾位）与 **`_adaptArgs` 的命名实参 / 可选参**（就地 `CheckArg`）。
构造器另有 arity 检查（`E0426`）。

诊断的 span 指向**实参本身**而非调用点；同一调用里多个不符实参**逐条**报，不在第一条短路。

> **类型保真度是这条检查的前提**：**`ImportedSymbolLoader`** 跨包读回时不能把结构化类型降级成「名字对但种类错」的 `Z42ClassType`，否则传参检查会误报：
>
> | 降级形态 | 后果 |
> |---|---|
> | 方法级型参 `T` → 名叫 `"T"` 的普通类 | 擦除放行不触发（型参名在 SIGS 的 tp 块里，须由 `ZpkgReader` 读出保留） |
> | 委托 `Action` / `Func<…>` → 同名普通类 | lambda 实参拿不到 `Z42FuncType` 目标；`Func<int>` 与 `Func<Int32>` 判不相等 |
> | 限定名 `Std.Type` → 名叫 `"unknown"` 的类 | `"unknown"` 本是**哨兵**，被物化成类后 `Conversion` 的 Absorb 守卫失效 |
>
> 它们只在**传参**处暴露，因为赋值上下文很少跨包构造出这些形状。
>
> 另：`--emit-zbc` 路径必须输出编译诊断，否则「binder 报的错没人看见」。

**残留洞**（有意，代码内均有注释指向去处，不静默）：

| 洞 | 原因 |
|---|---|
| 懒加载 stub 接收者 loose-bind | 签名不可知，运行期经 DepIndex 解析 |
| `Z42ErrorType` 接收者 | 级联抑制（上游已报过错） |
| `Z42UnknownType` 接收者 | 签名不可知。**方法调用**报 `E0506`（`MemberResolver.ReportUnknownReceiver`）：裸名只认得重载集的 primary，按名派发会静默选错重载；字段 / 属性读与下标仍松绑定（按名取无歧义，`ref var b` 之后读 `b` 的字段等合法写法依赖它） |
| **enum 位** | z42 现行 enum-as-int 模型自身不自洽（成员是 `long`、类型名是孤立类，转换格里无边相连）——在调用点补 cast 只会掩盖它；待办：独立的 enum 区分类型改造 |

> **泛型自由函数**：跨包调用泛型自由函数（`T IdOf<T>(T a)` 在包 A，包 B 调 `IdOf(7)`）要求型参 `T` 不退化成普通类
> （否则连**擦除放行**都不触发，报 `E0402: cannot assign int to T`，显式类型实参也不救）。承载位是 zbc SIGS 的 tp 块与
> `IrFunction.TypeParams`，经 `ExportedFuncZ` 的槽 + `TsigReconcile` 的搬运 + `ImportedSymbolLoader` 的型参上下文还原
> ——与「方法级型参 `T`」那一行同款。零格式 bump。

#### 实例派发键稳定化（primary 裸键 / 非-primary 全签名键）

方法的**派发键**（= IR 函数名 = TSIG 导出名 = `Call`/`VCall` 目标 = DepIndex 注册键）若随**兄弟集**三档漂移：唯一方法 → 裸名 `IndexOf`；同 arity 重载 → `IndexOf$1`；同 arity 不同类型 → 全 mangle `IndexOf$1$string`。**问题**：给一个原本唯一的方法**新增一个重载**，会让**既有那个方法**从裸 `IndexOf` rekey 成 `IndexOf$1$string`——而上一个 nightly 种子里烘焙的调用点仍发裸 `IndexOf` → 运行期 `VCall/Call` 落空。这是 E0436/E0433/first-wins 别名一整类「键随兄弟集漂移」补丁的共同根因，也卡住 stdlib 加重载（如 String 补齐）。

**根因洞察**：一个字符串键在扛两件互斥的活——① overload 决议标识（编译期，要区分同名重载、且**稳定于兄弟增删**）；② 多态派发槽（运行期虚/接口/协议/foreach，要 base·派生·实例化三方**替换不变**的裸槽）。rekey 破坏**只发生在 unique→overloaded 的跃迁**。

**方案（`MemberCollector._fillClass`）**：每个 `(owner, name)` 重载集里——

```
primary（声明序第一个同名成员） → key = 裸名          （= 唯一方法今天的键：多态/协议规范槽 + seed 锚点）
非-primary（后续同名兄弟）        → key = MangleKey(全签名)（如 IndexOf$1$char；加/删只动自己、不碰 primary）
```

`emittedInst`（`StrMap`）跟踪每名是否已出 primary：首个同名裸键，后续取 `OverloadResolver.MangleKey`。**关键性质 additive——所有唯一方法逐字节不变**：接口/泛型虚/协议 `op_*`·`CompareTo`/foreach 的 `GetEnumerator`·`MoveNext`·`Current`/委托目标几乎都是唯一方法，全保裸键，而非「先全 rekey 再逐个救」。只有真正的同名多重载（少见，多为非多态如 `Substring` 系 arity 重载）的非-primary 成员取全键，此后永久 additive。

primary = **声明序第一个**同名成员（跨 partial 碎片按碎片加载序，确定）。纪律：**新增重载一律追加在既有之后**，否则 primary 易主 → 既有 primary rekey（写入 spec 场景 + 由「不改 z42c 源既有重载声明序」保证）。

调用点 emit（`MemberResolver`）：静态可决议的具体重载 → 发 `ms.RegKey`（primary 裸 / 非-primary 全键）；多态派发（虚/接口/泛型参数接收者）→ 发裸规范槽。**prim-wrapper 接收者不再有 arity 快路径**——统一走 `_resolveOverload` 取 `RegKey`（不能用 `_sameArity<2` 时的 `Name$arity` 分支，那会对非-primary 重载发错 arity 键致段错误）。

**四个必须镜像的落点**（辐射面收敛到「非-primary 重载的可达性」，有界可枚举）：

| 落点 | 处理 |
|------|------|
| **ctor 键**（`OverloadBinder._ctorKey`） | `Box$argCount` 查不到非-primary 全键（如 `Box$2$i32$i32`）→ 按 `argCount` 在本类 ctor 里找匹配者返其 `RegKey`（否则 `new Box(3,4)` 发裸 `Box` → ObjNew 命中 primary arity-1 ctor → 错 ctor） |
| **协议豁免名重载**（`ToString`/`Equals`/…） | 协议豁免名**也走 primary/非-primary**：规范签名（声明序首个）= primary 裸（VM vtable/DepIndex 硬查锚点保住）；其重载（`ToString(string)`）= 非-primary 全键（否则全裸 last-wins 撞车——`guid.ToString("D")` 派发到无参 `ToString` 丢 format） |
| **VM vtable 槽**（`type_desc.rs derive_simple_method_name`） | 返回**完整键、不再剥 `$` 后缀**——否则同名多个虚重载塌进一槽（H4：`o.F(int)` 与 `o.F(int,int)` 撞）。`merge_with_base` 的 override 匹配 + JIT `vtable_index` 同用此键 |
| **碰撞守卫**（`MemberCollector` `sigSeen`） | primary=裸、非-primary=全键，`G(string)`/`G(string?)` 的 `RegKey` 不相同 → `DeclBinder` 按 `RegKey` 判重会漏判 → 故在此按**全签名 MangleKey**（含 nullable/alias 归一）自查：同全签名 ≥2 报 E0408。协议豁免名 + 转换运算符跳过（各有专属冲突检测） |

**格式**：加/删重载永久 additive、不再 bump。

#### 注册键的单一 owner（写侧唯一入口 + 读侧不变量）

上一节那套键规则**不能被手抄**（手抄会长成「先试 `md.RegKey`，空则试 `Name$arity`，再空则退回裸名」这种多份兜底，改键规则时漏同步其中一份就会拿错 symbol）。

收敛成两个口子，各自只有一个实现：

| 方向 | 唯一实现 | 职责 |
|------|---------|------|
| **写** | `SymbolCollector.RegisterMethod(ct, md, sym, key)` | `sym.RegKey = key` + `md.RegKey = key` + `ct.Methods.Put(key, sym)` 三件事绑成一个动作 → 结构上不可能「注册了却没填键」（若只 `Put` 不写，impl-block 方法的 `RegKey` 会恒空、逼出一圈兜底） |
| **读** | `OverloadResolver.MethodKeyOf(md)` | 直接返回 `md.RegKey`；**为空即抛**，不再按名字猜 |

**为什么读侧宁可抛也不回落**：猜出来的裸名在 primary/非-primary 规则下可能恰好命中**另一个同名重载**（primary 才是裸键）——编译成功、跑起来才派发错人。派发缺陷的典型失败模式就是这种「静默派发到错误目标」，编译期炸出调用栈远好过运行期查半天。

**不变量**：凡进入语义层的 class/struct/impl 方法，`RegKey` 必非空。两类容易误判为反例的：

- **impl-block 方法**：不参与 primary/非-primary，恒用裸名（并入需 rekey + 格式 bump，是独立的语义扩展）；由 `_passImpls` 走写侧入口补齐。
- **被擦除的 decl-only partial**：它自己不注册符号，但 `MemberCollector` 的擦除分支**照样写键**——消费方（TSIG 导出 / 暴露检查）要问的是「该解析到哪个键」，答案正是实现碎片注册的那个。两侧键一致：静态走全签名 mangle（只依赖签名）；实例恒裸名（decl-only 不进 primary tracker）。**同名重载分处两碎片时不成立**，但那是 partial v1 的既有限制（重载须同碎片）。

回归守卫：`src/compiler/z42c.pipeline/tests/fixtures/cross-zpkg/partial_crosscu_export/`（跨-CU partial 的导出面）+ `src/tests/partial-types/partial_static_method.z42`（`static partial`）。

#### 名字与「拿名字当键」的三条纪律

符号表里大量字段存的是**名字字符串**，消费方拿它当 `Classes` / `Delegates` 的键回查。凡是「名字里
可能带修饰（泛型实参 / 命名空间前缀 / 嵌套路径）」的地方，存进去的必须是**能当键用的那一种**，
否则回查恒 miss ——而 miss 的表现往往不是报错，是**静默截断**。三条都真出过 bug：

**① 基类名裸名化**。`Z42ClassType.BaseName` 存**裸名**，不能存 `c.Bases[b].Dump()` 那种**带泛型实参的
源文本**（`"Bag<T>"` / `"Bag<int>"`）；因为 `Classes` 的键是裸短名（或同短名多 arity 时的 `Name$N`）。
于是 `class Sub<T> : Bag<T>` 的 base 链在第一跳就断：

| 消费方 | 断链后果 |
|---|---|
| `SymbolTable.IsSubclassOf` | 恒 false ⇒ `Bag<int> b = new Sub<int>();` 报 E0402 |
| `InheritanceResolver` / `DeclBinder` / `ClassExtractor` | 继承成员找不到（非泛型派生方报 `E0401: no method`；**泛型**派生方连诊断都没有——实例化类型的成员查找是宽松的） |
| `ClassDescBuilder`（发射侧，**同一行错法**） | CLASS base 写成 `"Ns.Bag<T>"` ⇒ VM 建 vtable 时按该名找不到任何类 ⇒ 继承来的方法**运行期** `VCall: function Ns.Sub.Tag not found` |

两侧都**已算出裸名**（为了先查「这个基表项是不是接口」），应继续用它而不是带实参的那个。z42 泛型是类型擦除的，基类实参在这两处本无用途。

> 遗留限制：同短名多 arity 的泛型基类（`Classes` 键带 `$N`）仍对不上——与接口侧（同样存裸名）
> 一致；以及基类**实参**没地方存，故 `class Sub<T> : Bag<string>` 与 `GBase<int> b = new CSub();`
> 仍不通（见 [type-conversion.md 步 6c](https://z42-lang.github.io/z42/reference/language/conversions.html)）。

**② delegate 注册的两个要点**。`Delegates` 是 `name → Z42FuncType` 一张表，键恒裸名：

- **泛型 delegate** 不能被 `TypeParams.Count == 0` 守卫整条跳过，否则类型位 `Mapper<int,string>` 报
  `E0443: undefined type: Mapper`。签名用 `ResolveTypeP` 带上 delegate 自己的型参（`T`/`R` →
  `Z42GenericParamType` 而非 Unknown）；键仍裸名，实参在类型位擦除，与运行期一致。
- **嵌套 delegate 声明**需要 `MemberParser._parseMemberBody` 的 `delegate` 分支，否则
  `delegate` 落到 `_parseType()` 被当成一个名叫 `delegate` 的类型，整条声明报废、该类型**整体消失**。
  沿用嵌套类型的展平机制：`NestedFlatten` 把它改名 `Outer+Inner` 提升为顶层，
  `ResolveTypeP` 的 dots→`+` 兜底再补一条查 `Delegates`。引用形式因此与嵌套 class/enum 完全一致
  ——**dotted-path `Outer.Inner`，裸名不解析**（裸名限制是展平方案的通例，不是 delegate 特有）。

> 这两条都是「binder 不认 / emitter 照发」的同族：`IrGenAuxEmitter.EmitDelegates` 一直在为泛型
> delegate 发 TYPE 元数据 + `Invoke(...) -> R`（未解析的型参名），只有 binder 那半边缺席。

**③ ns 限定静态调用**。`MemberResolver._bindMemberCall` 的三条静态分支都要求
`mem.Target is IdentExpr`（**裸**类名）。写 `Std.IO.Console.WriteLine("hi")` 时 target 是嵌套
`MemberExpr` ⇒ 三条全落空、直冲实例路径 → 递归到最里层把 `Std` 当变量查 →
`E0401: undefined: Std`。判别补法：把点串拍平成 `<prefix>.<Short>`，`prefix` 须是**本 CU 可见的
命名空间**（`using` 集 ∪ 本 ns，由 `TypeChecker._collectUsings` 逐 CU 采集），且链根标识符不是局部
变量（否则真实例链 `a.b.M()` 会被劫持）。命中后按短名走与裸名**同一条**决议路径。

> 因此它**不做歧义消解**：同短名跨 ns 时仍是 `Classes` 的 first-wins 赢家，与今天写裸名等价。
> 要靠限定名消歧，得先让 imported 类带上 `Namespace`（`ImportedSymbolLoader` 目前**没有**设它，
> 尽管 `Z42Type.z42` 的字段注释声称设了），那会改变 `Fqn()` 对所有 imported 类的返回值 → 全仓
> 发射面变动，属独立变更。

回归守卫：`src/compiler/z42c.semantics/tests/typecheck/binder_emitter_gaps/`（编译期那一半——
含 E0402 / E0401 / E0443 三个码各一条**负控**，钉住「断言 0 条」不是空门）+
`src/tests/generics/generic_base_inheritance.z42`（运行期那一半：泛型基类继承一旦回归就 VCall 崩）
+ `src/tests/delegates/generic_delegate.z42` + `src/tests/classes/ns_qualified_static_call.z42`。

> ⚠️ **为什么编译期的门必须建在语义单测里**：golden 断言的是**输出**，「期望编译报错」的用例放进去只会变成
> 一个编译失败的测试，表达不了「必须报这一条码」——负例门仍然只能走语义单测。上面几条的 emitter 半边碰巧还能跑（delegate 类型擦除 /
> 元组 blob），所以 e2e 断言照样绿——只靠 e2e 会是**假绿**。

#### 嵌套类型的展平（NestedFlatten）

嵌套类型（`class Outer { class Inner { … } }`）**不是**在符号收集 / IR 发射的各 pass 里各自
特判的，而是被一个**语义前置 pass** 一次性抹平：

1. **parser**：类成员位置遇 `class` / `struct` / `interface` / `enum` / `record` 关键字 → 按类型声明
   解析（其成员体递归解析成员 ⇒ 深层嵌套天然支持）。
2. **展平（`NestedFlatten`）**：把嵌套类型**提升为顶层声明**、名改 `Outer+Inner`（任意深度
   `A+B+C`）。此后符号收集 / 名解析 / TYPE·SIGS·FUNC 发射全部把它们当**普通顶层类型**处理——
   零新机制。pass 幂等（每个编译单元只展平一次）。它同时在 AST 上把嵌套类型的 base / 接口引用
   限定到 `+` 全名，于是 `class Inner : Outer.Other` 这类兄弟嵌套继承不必在下游再解释一次。
3. **名解析**：类型位置的点串 `Outer.Inner` → 转 `+` 键（`Outer+Inner`）查表；namespace 限定名
   （`Std.Console` → `Std+Console` 未注册）自然跳过，无需先判断点号是哪种含义。
4. **runtime 反射**：`GetNestedTypes` 扫已加载类型取 `<this>+<simple>`（直接子）；
   `GetDeclaringType` / `IsNested` 从 `+` 派生；`Type.Name` 的简单名同时按 `.` 和 `+` 取末段。

**格式代价为零**：嵌套关系纯从名字派生（找 `+`），类型元数据不加字段 ⇒ 无 zbc / zpkg bump
（与数组 `[]` 后缀、构造泛型 `<>` 串同一设计路数）。

> 自举纪律：z42c / stdlib 源码**不使用**嵌套类型，`NestedFlatten` 对它们零改动 ⇒
> 自举字节不动点零扰动。

面向用户的规则见 [嵌套类型](https://z42-lang.github.io/z42/reference/language/nested-types.html)。

#### 继承链的不变量：无环、无层数上限（E0502）

编译器里沿继承链走的循环有二十来处（子类判定 / 成员查找 / 重载适用性 / 虚派发判定 / devirt 目标 /
导出字段合并 / 父接口闭包 …）。它们共同依赖一条**收集期建立的不变量**：

1. **无环**：`SymbolCollector._passRejectBaseCycles` 跑在 `BindTypeRefs` 之后（基类句柄已绑）、任何沿
   继承链走的 pass 之前，挂在唯一的收集序列 `CollectAll` 上（`Collect` / `CollectWithImports` 只是它的单 CU 包装）。类沿
   `BaseOf` 走、接口沿父接口图做可达性，走回起点即报 E0502，并**清掉起点的基类型**断环。每个环只报一次。
   同一个 pass 先判 **struct 不参与继承**（`_rejectStructBase`，E0504）：struct 有基类、或类的基类是 struct，
   同样报错并清掉基类。不拦的后果是布局错位——struct 的字段布局不含基类字段（写基类字段时 emitter 崩），
   类按引用布局读 struct 基类的字段会**静默读错偏移**。
2. **无层数上限**：环断开后链必然有限，所以走查循环**不设层数上限**，只经 `SymbolTable.NextBaseHop`
   计跳——超过 10 万跳只可能是不变量被破坏（某条环没断 / 名字回落绕回自身），此时**抛内部错误**。

不要回到「`hops < 32` 到上限就当链到头」：那会让深于上限的类层次**静默**丢继承成员（`IRoot r = deep;`
误报 E0402、父接口方法 E0401），而且没设上限的那一半循环在真有环时直接死循环。

另一条纪律：**每跳走句柄（`BaseOf`），不按 `BaseName` 短名重查**。跨 ns 同短名（`A.Foo : B.Foo`）按短名
查会查回自己 —— 那是一条假环，过去被层数上限掩盖。导入侧的 `TsigReconcile._rebuildClass` 对 zbc 里的
基类链同理：链长不设上限，按 FQ 名判出环即视为包损坏（源码里的环编译期就报了）抛错。

#### 数组类型（`Z42ArrayType`）的检查

`T[]` 在语义层是 `Z42ArrayType { Elem }`（Z42Type.z42（`HasAssocType`），
**不变，无协变**）。TypeChecker 侧三条：`new T[n]` 校验 `n` 为 `int`；`arr[i]` 校验 `arr` 是数组
类型、`i` 是 `int`，结果类型取元素类型；`.Length` 仅允许在数组类型上访问、返回 `int`。
多维下标 `a[i, j]` 报 E0402（ExprTyper.z42（`_bindLambdaArg`），提示改用 `a[i][j]`）。

### IR 生成（IrGen）

Bound 树 + `SemanticModel` → `IrModule`。逐个类方法与顶层函数交给 `FunctionEmitter` 发射为寄存器式 IR 函数，汇总类描述与字符串池成 `IrModule`。函数以 `Class.Method`（类方法）或函数名（顶层函数）为键。

代码生成只依赖 `SemanticModel` 这一接口，与前端类型检查解耦。观察：`--dump-ir`。

#### 方法体的查找键是两端**手拼**的，落空必须大声失败

`SemanticModel` 只存「键 → 已绑定的体」，键是 `ownerKey + "." + methKey` 这样**手拼的字符串**：
写端在 `DeclBinder` 有 7 处各拼一遍（普通方法 / ctor / 属性 get·set / 索引器 get·set / 自由函数），
读端在 `IrGenMemberEmitter` / `IrGenTypeEmitter` / `IrGenAuxEmitter` 约 10 处各重拼一遍，
**没有共享的键构造器**（只有 `OverloadResolver.MethodKeyOf` 覆盖了 `methKey` 那一半）。

而发射侧同时还有**另外两套名字**：`emitKey`（会被改写成 `IrStaticCtor.MethodKey` 或
`methKey + "$struct"`）与 `irName`（FQ / 实例化名）。三套名字 + 两处特例改写。

> 🔴 **落空的后果若不处理就是「零诊断丢掉整个方法」**：`md.HasBody` 为真（AST 亲口说有体）而
> `bodyM.HasBody(key)` 为假时，若那个 `if` **没有 else** ⇒ 这个方法一个字节都不发，
> 编译成功，直到运行期才以 `undefined function …` / `MissingSymbolException` 现形 ——
> 位置离原因很远，而原因是**编译器自己的键构造 bug**，不是用户的错。
>
> 所以那里 `throw` 一条内部不变式（同 `OverloadResolver.MethodKeyOf` 的不变量），消息里同时打出两个键。

> 🔴 **有错误就不进代码生成**（`CuCompile.GenerateIfClean`）：本文件有 parse / 类型检查错误，或包里有收集期
> 错误（收集期诊断要到并行段之后才分发到各文件，故由 `CompileCuTask.PkgHasErrors` 单独带进来）⇒ 不调
> `IrGen.Generate`，回空模块（产物本就不落盘）。于是 emission 只处理通过检查的程序，内部**不为绑定器的错误
> 恢复节点设守卫**：没绑的体、没建的布局（如撞内建基元拼写的 `[Record] struct Single`，E0499 ⇒ `StructLayout`
> 判它是标量、根本不建布局）都到不了 emitter。曾经的形态是 emitter 里一族 `!HasTypeErrors` 守卫，漏一处就把
> 「一条诊断」变成「编译器崩栈、诊断一个字都没打出来」（实测：struct 上拼错字段名）。
> 代码生成在有错时也没有别的产出要交：依赖集来自绑定期 + `DepUseCollector`，using 告警在有错时本就跳过。

> 🔴 **访问器与方法同源**：属性 get/set、索引器 get/set 四处读端也必须用 `ownerKey` 拼键、体从
> `SpecBodyModel ?? model` 取、落空走同一个 throw（`_requireBody`）。
> 若读端拼 `c.Name + ".get_X"`、只查本 CU 的 `model`、查不到静默跳过，而写端（`DeclBinder`）用的是 `ctKey`
> （arity-mangle 时是 `Name$N`），那么同包里既有 `class Box` 又有 `class Box<T>` ⇒ `Box<T>` 的计算属性 / 索引器
> 一个字节都不发，运行期才 `VCall: function Box$1<int>.get_X not found`。

**改键的纪律**：动 `methKey` 的拼法必须同时看写读两端。代码里有一条注释记着实测教训 ——
「只改**发射名**，不能改 `methKey`：两者一起改会让 `model.HasBody` 落空 → 函数根本不发射」。

#### 字节布局表（StructLayout）是包级单例，不随 CU 重建

`StructLayout`（struct blob 布局 / class 合成内联布局 / 对象全字段布局）由
`StructLayout.BuildFromSymbols(symbols)` **一次性全量预计算**：先抽符号表里每个类型的
`OwnFieldNames`/`OwnFieldSpellings`，再依次填满 `_cache`（struct）、`_inlineCache`、
`_objectCache` 三张表。ClassDescBuilder（写 zbc 布局块）与 ExprEmitter/AccessEmitter/
PatternEmitter（烘焙 `struct_fget_prim` 等指令的立即数 offset）**同源查这一张表** → 写侧与
读侧偏移必然一致。

这张表的输入只有 `SymbolTable.Classes` / `SymbolTable.Interfaces`，二者是**包级**数据：

- 唯一的写入口 `Z42ClassType.AddOwnField` 只在 `SymbolCollector`（本包源码）与
  `ImportedSymbolLoader`（跨包导入符号）阶段调用，二者都在 per-file 编译循环**之前**跑完；
  `TypeChecker.Infer` / `IrGen.Generate` 全程不写。
- 每个 CU 拿到的 `model.Symbols` 是 `SymbolTable.WithAliases` 的**浅拷贝视图**——只换
  `CurrentAliases`，`Classes`/`Interfaces` 与包级表**共享同一引用**。

所以「逐 CU 各建一份」与「整包建一份」结果恒等。故布局表由 `IrDump.BuildPackageCus`
在 per-file 循环前算一次，经 `CuCompile._compileCu` 注入 `IrGen.Layouts`；`IrGen.Generate`
只在**未注入**时（单文件 `--dump-ir` / 单测路径）自行计算。

> **为什么这不是可有可无的微优化**：若每个 CU 都把**整包 + 全部导入符号**的布局重算一遍
> ——以拆出 `z42c.symbols` 之前的 `z42c.semantics`（95 个文件）为测量对象，就是重建 95 次，实测占该编译总指令数的 31.8%。
> 提出循环后指令数 165.0 G → 114.7 G（−30.5%）、峰值 RSS 2.96 GB → 1.42 GB（−52%），
> 产物逐字节不变。

**并行安全：基表只读，按需计算进各 CU 的视图**。预计算只覆盖**定义名**；泛型**实例化名**
（`Pair$1<P>`）的布局（`LayoutOf` / `InlineLayoutOf` / `ObjectLayoutOf` 的实例化分支）只能在代码生成
时按需算，那一步要写缓存与环检测在途集（`_inProgress`）。若并行 worker 直接共享基表：两个 worker 同算
一个实例化时，后到者在在途集里看见先到者的键、误判为递归自含而拿到**空布局**
（`FieldIndexOf` = -1 ⇒ `struct field path: layout lookup failed`，CI 上偶发）；`StrMap` 并发读写本身也
不安全。故 `CuCompile._compileCu` 给每个 CU 一个 `StructLayout.ForkView()`：定义表与基表的预计算缓存
只读共享，未命中时回落基表，按需算出的布局只进视图自己的缓存。基表在 `BuildFromSymbols` 之后不再被写。
新增惰性计算路径时，缓存读必须同样「先查自己、再查基表」，写只写自己。
`z42c.semantics/tests/layout` 的 `test_views_compute_same_instantiation_concurrently` 用真线程压这条
（退回共享基表时几乎每次都红）。

#### try/catch/finally 的控制流下沉（finally 非局部退出）

z42 无独立的 finally 执行机制——`StmtEmitter._emitTry`（语句 & 控制流簇，从 `FunctionEmitter` 分出）把 `finally` **desugar 成普通基本块**，接到每条离开 try 区域的边上：

| 退出边 | finally 如何接上 |
|--------|------------------|
| try 体正常 fall-through | `try_end → br finally → after` |
| 各 catch 子句 fall-through | `catch_start … → br finally` |
| 未捕获异常（无 user catch 时） | 合成 `"*"` catch-all → 内联 finally → `rethrow`（异常表回卷） |
| **`return` / `break` / `continue`（非局部退出）** | 见下 |

前三条是结构化 fall-through / 异常回卷，天然经过 finally。**非局部退出**（try 体或 catch 体里的 `return` / `break` / `continue`）会直接发射终结指令离开当前块——若不特殊处理就**跳过 finally**（例如 `Std.Json`/`Std.Toml` 递归深度守卫 `try{return}finally{_depth--}` 的 `_depth` 会只增不减而误报 nesting too deep）。

正确下沉靠 **finally handler 栈**（状态 `FunctionEmitter._finBodies`/`_finDepth` 存于 hub、内层在顶；推/弹/内联在 `StmtEmitter`）：

- `_emitTry` 在发射 try 体 + catch 体**前** `_pushFinally(t.Finally)`、发射 finally 三处副本**前** `_popFinally`（副本本身不含自己）。
- `return`：先求值返回值（**finally 运行前**捕获，`_finDepth>0` 时物化到独立寄存器，使 finally 对局部的写不污染返回值——镜像 C#/Java），再 `_emitPendingFinallys(0)` 内→外内联发射**全部**外层 finally，最后 `RetTerm`。
- `break`/`continue`：`_emitPendingFinallys(floor)`，`floor` = 目标循环入栈时记录的 finally 栈深（`EmitContext` 循环栈每层存 `BreakFinFloor`/`ContFinFloor` 两个底——`switch` 的 `continue` 转发外层循环，continue-floor 继承外层，故与 break 分开），只跑跨越目标层边界的 finally。
- 发射 `finally[i]` 时把 `_finDepth` 临时截断到 `i` → finally 内部的 `return` 只跑更外层、绝不自我重入；某层 finally 自身非局部退出（块 `Ended`）即止。嵌套 try-finally、return-in-finally 覆盖 supersede 语义。

**关键不变量（自举）**：`_finDepth==0`（无 finally 包裹）时发射路径不变 → z42c 自身零 `try/finally`，故 gen1==gen2 不动点不受影响。用例见 `src/tests/exceptions/finally_nonlocal_exit`。

#### foreach 三-path 下沉（数组 / 索引 / IEnumerable）

`foreach (T x in coll)` 按目标静态类型走**三-path 决策树**（`StmtBinder._bindForeach`，优先级从上到下、首个命中即用）：

1. **数组**（`coll` 是 `Z42ArrayType`）→ `ArrayLen` 求长 + `ConstI32` 计数器 + `ArrayGet` 取元素（`_emitForeach` 计数器循环）。
2. **索引鸭子**（类有 `get_Item` **且** `Count` 字段、方法或属性）→ 循环前读取 `Count`，再以 `get_Item(i)` 访问元素（`List` 等；比 C# 更快，省 enumerator 构造 + 每步两次 VCall）。
3. **IEnumerable 协议**（既非数组、也无 `get_Item`+`Count`，但有 `GetEnumerator()`）→ **binder 脱糖**（`_bindForeachEnumerable`）成既有 AST：
   ```
   { var __e = <coll>.GetEnumerator();
     try { while (__e.MoveNext()) { <T> x = __e.Current; <body> } }
     finally { __e.Dispose(); } }
   ```
   再交 `_bindStmt`——**复用** struct 值返回（sret）/ try-finally 栈（上节）/ break-continue-return 经 finally / 方法·属性派发**全部既有 lowering**，零新 Bound 节点、零新 emitter。`__e` 取 `GetEnumerator()` 的**具体 struct 类型**（pattern-based 无装箱），`__e.Current` 是 struct 属性 getter（经 `get_Current` 静态 Call / sret-aware）。

**关键不变量（自举）**：path 1/2 的 `_emitForeach` 完全不动、path 3 的脱糖只在 IEnumerable-only 类型上触发——z42c 源自身 foreach 均走数组/索引 path，从不进脱糖分支 → gen1==gen2 逐字节不动点不受影响。无新 IR 指令 / 无格式 bump（`GetEnumerator`/`MoveNext`/`get_Current`/`Dispose` 全是既有 `Call`/`VCall`）。`ListEnumerator<T>`/`DictionaryEnumerator<K,V>` 是 `Std.Collections` 的 `[Record] struct`（值语义、迭代零堆分配）。用例见 `src/tests/basic/foreach_ienumerable.z42`。

> **配套要求**：foreach 脱糖用的 `__e.Current` 依赖 struct **属性 getter** 读的两点：① 成员不能一律当字段发 `struct_fget_prim @-1`（见 [struct 值语义](../runtime/struct-value-semantics.md)）；② imported 泛型 struct 属性 getter 返回类型须经 `_substGeneric` 替换（否则松绑 `Unknown` → sret 失配；`MemberResolver` 的 `Z42InstantiatedType` 成员访问分支处理属性 getter + 替换）。

### 写出（Emit）

`IrModule` → `.zbc` / `.zpkg`。由 `ZbcWriter` 将 IR 序列化为二进制：单文件产出 `.zbc`，打包产出 `.zpkg`。二进制布局与各 section 见 [zbc 字节码格式](../formats/zbc.md) / [zpkg 包格式](../formats/zpkg.md)。

## 实现

| 阶段 | 关键文件 |
|------|---------|
| 词法 | `z42c.syntax/src/Lexer.z42`、`Token.z42`、`TokenKind.z42` |
| 语法 | `z42c.syntax/src/Parser.z42` + `ExprParser` / `DeclParser` / `MemberParser` / `StmtParser` / `TypeParser`；AST：`Ast.z42` / `Decl.z42` / `Stmt.z42` / `TypeExpr.z42` |
| 类型检查 | `z42c.semantics/src/Binding/TypeChecker.z42`、`OverloadResolver.z42`；符号与约束：`z42c.symbols/src/Symbols/SymbolCollector.z42`、`SymbolTable.z42`、`Types/ConstraintChecker.z42`；产物：`BoundExpr.z42`、`SemanticModel.z42` |
| IR 生成 | `z42c.emission/src/Emission/IrGen.z42`、`FunctionEmitter.z42`（函数级 hub：函数入口/静态 init/lambda 与局部函数 lift/签名装配 + 共享状态 EmitContext·ExprEmitter·finally 栈，语句发射委派 `StmtEmitter`）、`StmtEmitter.z42`（语句 & 控制流簇：`_emitStmt` 调度 + if/for/while/do-while/switch/foreach + try/catch/finally，经 hub 反向引用单向委回）、`ExprEmitter.z42`（表达式发射入口/dispatch，按职责分解为 `CallEmitter`（call/new/method-group）、`TypeOpEmitter`（is/typeof/cast/box/convert）、`OperatorEmitter`（binary/unary/条件/switch-expr/struct 相等）、`AccessEmitter`（assign/member/index/ident + struct 值语义机制）四个协作发射簇）、`EmitContext.z42`；IR 模型：`z42.package/src/IrModule.z42`、`IrInstr.z42`、`IrType.z42` |
| 写出 | `z42.package/src/BinaryFormat/ZbcWriter.z42`、`ZbcFormat.z42`、`ZbcInstr.z42` |

## 边界与限制

- **全量解析，无增量**：每次编译完整走一遍词法与语法。文件级增量探测在工作区构建层，见 [工程模型、依赖解析与工作区编译](project-model.md)。
- **单包视角**：本章只讲一个包内源码的编译。跨包符号导入（DependencyIndex、TSIG）由类型检查阶段读取，机制见 [工程模型、依赖解析与工作区编译](project-model.md)。

## Deferred

- 统一的 AST 脱糖阶段：目前少量 AST 改写分散在各处，尚未提取为独立 pass。

- **协议豁免方法无法承载「行为发散」的重载**：对象协议方法
  （`ToString` / `Equals` / `GetHashCode` / `GetType` / `get_Item` / `set_Item`，见
  `SymbolCollector.IsProtocolExempt`）恒以**裸名**注册——VM / DepIndex 按裸字面名走 vtable **单槽**多态
  派发（装箱相等、字典哈希、字符串插值、反射、索引器语法都靠它），故这些名不许 mangle。于是同名多重载
  （如 `Equals(object?)` + `Equals(string)`）的 RegKey 全部塌缩为裸键 `"Equals"`，`ct.Methods.Put` 后写覆盖
  前 → `OverloadsOf` 只剩一个 → 调用点重载解析看不到另一个。
  - **后果**：无法让协议方法的两个重载承载**不同**行为；仅当两者语义等价（如 `Std.String` 两 `Equals`
    同指 `__str_equals` native，塌缩隐形）时可用。非协议 type-based 重载不受影响（各得唯一 mangle 键）。
  - **正解（C# 模型）**：解耦「运行时规范协议槽」（一个裸名槽，如 `Equals(object?)`）与「供调用点解析的
    完整重载集」——全部重载按签名存表、标记其一为协议规范槽供 VM/DepIndex 裸名查、调用点按静态实参类型
    解析、运行时多态走规范槽。属 VM + 编译器（可能连带 vtable 布局 / DepIndex / zbc·zpkg 格式）工程，非局部改动。
  - **触发条件**：出现真实需要「行为发散的协议重载」的用例（罕见——对象协议契约本就要求
    `Equals(object)` 与 `Equals(T)` **一致**，此限制大体与契约同向）。
  - partial 的跨碎片重复成员检测按完整签名判重（按 RegKey 判重会把协议重载误报成 E0433），但底层单槽塌缩仍在。

## 泛型实例化的单调化：工作表与判据

> 语义面与不变式见
> [struct-value-semantics.md §单调化必须是闭包](../runtime/struct-value-semantics.md)；
> 本节只记**编译器侧的机制**。

### 为什么必须特化「体」，而不只是「类型」

z42 的 IR 把**字节偏移烘焙进指令**（`struct_fget_prim %0 @8`）。实例化**类型**拿到了自己
的布局，但泛型**体**若仍只编一份、按擦除布局烘焙 ⇒ 两者对同一批字节的理解不同。

### 三个咽喉点

| 关注点 | 出口 | 说明 |
|---|---|---|
| 类型代换 | `ExprEmitter._canonTypeName` / `_isConcreteTypeArg` | **所有**布局名都由它们推导，故代换只需在这两处消解（`IrGen.SpecTypeArgs`） |
| 调用点改派 | `CallEmitter._specializeGenericBody`（直接调用）/ `_specializeVCallName`（vcall） | 与发射端必须拼出逐字节相同的名字 |
| 发射 | `IrGen._emitSpecializedFreeFn` | 自由函数 / 静态方法 / 实例方法三形态共用 |

### 不动点：两类工作项必须互相喂

```
工作项 ::= 实例化类型 G<A,B>
         | 泛型体实例 f:A[:B…]
```

特化一个**体**会发现新实例化（体内 `new Loc<T,int>` 代换后成了真实例化）；特化一个**实例化**的
成员又会调用新的泛型体。**分成两个循环就会漏**，故共用 `IrGen.Generate` 尾部那一个不动点。

### 特化名为什么用 `:` 而不是 `<…>`

`RegKey` **本身就可能含尖括号** —— 类型重载 mangling 把形参拼写编了进去
（`ReadSecondS$1$Loc<T,int>`），再套一层 `<…>` 就没法无歧义解析。`:` 在标识符与类型名里都不可能
出现，故切分恒确定。

### vcall 不需要动 vtable

`vcall_resolve` 的解析链里有一条「从接收者运行期类型起、按 `<类型>.<方法名>` 走基类链查
`func_index`」的回落（4c），故改派**简单名**即可命中 `Demo.Helper.Second:P2`；命中后照常装 IC，
热路径不受影响。

⚠️ 配套约束：**特化名不沿基类链继承**。一份特化按**某一个声明**所在类型的布局烘焙了偏移，
虚派发落到基类的特化体就是**静默调错实现**，故 4c 对含 `:` 的名字只认接收者自己那一层。

### 两条防挂死

1. **有错误就不进代码生成**（`CuCompile.GenerateIfClean`，见上）。病态源码的类型实参可以无限加深，
   有错误时连特化都不会开始。`Generate` 只有两个调用点：包构建 `CuCompile._compileCu` 与单文件
   `IrDump.BuildModuleDOpt`（`--emit-zbc` / `--dump-ir` / IR dump 单测都走它），都经 `GenerateIfClean`。
2. **工作表上限** `IrGen.SpecializationCap`。每个特化要发一整个函数体，上限取 2000 而非两万 ——
   取太高等于还是挂死。**良型**代码也能撞上：值类型实例化各有一份代码，`struct Rec<T>` 的体里用到
   `Rec<Rec<T>>` 就展不完。`SpecializationGuard` 另设**嵌套深度上限** `DepthCap = 100`（工作项入表时
   `Note` 按键量深度，O(键长)）——只靠总量上限时实测要 85 秒才报：实例化名随深度线性变长，总开销近平方。
   任一触发即报 **E0503**（深度触发报那一项、总量触发报最长那一项的定义处；每个 `IrGen` 只报一次、
   随后两个不动点都 `break`），产物因 `ErrorCount > 0` 不落盘。
   诊断经 `IrGen.Diags` 出去，上面两个调用点都设了它；`Diags` 为 null 时退回抛异常（防御用）。
   ⚠️ 不能改成静态的「禁止递归泛型」规则：引用类型实例化共用代码、不进工作表，同形状的
   `class Rec<T>` 展开有界、今天能编能跑。

### 登记表的粒度陷阱

`IrGen` 由 `CuCompile._compileCu` **按编译单元**创建，而闸门用的本包类集 `LocalClassSet`（FQN 键，按类型对象判）是**包级**的。
**凡是「包级判据 + 按 CU 的数据」就是一处 bug**。故泛型体登记表由
`IrDump.BuildPackageCus` 扫全包 CU 建好后注入，与 `layouts` 同为并行段**只读**共享；
`Generate` 仅在未注入时按本 CU 自扫（单文件 dump / 测试路径），两条路共用
`IrGen.ScanGenericBodies`，判据只有一份。

登记表的键是**发射出的函数名**（自由函数 `ns.RegKey`、方法 `ns.Owner.RegKey`），调用点拿自己的目标名
（`_specializeGenericBody` 的 `func`；实例方法用接收者类型的声明 ns 拼）去查。键必须带 ns：包里两个
命名空间各有一个 `Util.Tag<T>` 时，短键 first-wins 会让另一份的调用**静默特化出前一份的体**
（cross-zpkg `generic_body_crossns_collision`）。`GenericBodySrc.BodyKey` 另存 model 里的短体键——
`SemanticModel` 按 CU 建、一个 CU 一个 ns，短键在其内唯一。

> 🔴 **待办**：`SemanticModel` 也按 CU 建（`TypeChecker.Infer(cu, …)`），所以**泛型声明与
> 实例化跨文件**时拿不到绑定后的体 —— 登记表提到包级**不足以**解决它。

## 方法约束解析

方法的 `where` 在声明文件的作用域解析。符号表按 `MethodDecl` 身份保存结果，
区分同名重载，也供实参检查、静态接口见证和签名发射读取。类级型参的方法约束也保存于该方法的声明条目，
校验时使用接收者的实际类型实参。

## 源快照读取

CLI 与 BuildSession 共用 pipeline 的 `SourceReader.Read`，返回按输入路径顺序对齐的文本与哈希。
插件指纹非空时，哈希输入为源码加 `\n#z42c-handler-fp:` 与指纹；空指纹不追加任何内容。
同一快照供后续解析、增量探测与产物来源信息使用，避免重复读取或重复哈希。
并行度由调用方决定：CLI 使用 `ParallelConfig.Jobs`，HostTarget 保持串行，避免与外层批量构建超订。


## HostTarget 文件级复用

CLI 与进程内 `BuildSession` 使用 pipeline 的 `IncrementalCompilation`、`SurfaceHash`、
`IncrementalMetadata` 和 `IncrementalCacheWriter` 共享缓存算法，入口只保留策略和布局。
HostTarget 的启用条件、独立目录及语义输入见 [工程模型](project-model.md#hosttarget-的增量边界)。

缓存复用当前 CU 的 IR。当前源文件仍参与解析和包级符号收集。如果有待发射的文件，
跨文件泛型特化仍可读取命中缓存的声明文件的绑定体。泛型声明文件在该次构建共享一份绑定结果，
包含语义模型、诊断及依赖使用记录。
缓存的 UsedNs/UsedDepNs/per-CU 警告必须在文件级 using 校验之前恢复，后续包检查与 lint 每次重跑。
全局 using 变动改变所有 CU 的解析环境，按整包失效处理；局部 IR 不能携带旧全局环境穿过这道边界。
IR 校验失败的降级由入口决定是否呈现，HostTarget 保持诊断通过 reporter 返回。
