# 内建扩展、生成器与分析器

> **代码** `src/compiler/z42c.pipeline/src/Plugins/FrontLine.z42` · `src/compiler/z42c.plugin/`
>
> **相关** [源代码编译流程](source-compile.md) · [Attribute 的编译期管线](attribute-pipeline.md) · [插件配置与编写](https://z42-lang.github.io/z42/reference/toolchain/compile-time-extensions.html)

生成器的输出要参加正式绑定，分析器要能检查生成后的语法树。两者都在包级类型检查与 IR 生成之前运行。

## generator 怎么参与（③，在绑定之前）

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

## analyzer 怎么参与（④，在 generator 之后、包级编译之前）

analyzer **只读、只产诊断**，不参与编译主线：

- 遍历的是 **union CU 的 AST**（原始 CU + generator 产出的 CU）——**生成代码同样被检查**；不是 Bound 树，不依赖类型检查结果，所以放在前置线，不必等代码生成。
- 此时 `CompiledModuleZ` 还不存在，诊断**按 CU 暂存**（`DiagnosticBag[]`），到 ⑥ 与 E0436 / exe 入口检查同一位置并入对应 CU，再由 ⑦ 的错误门统一判定；analyzer 报了 error 时 ⑤ 照常类型检查、但跳过代码生成与优化（并入点没变，所以缓存快照仍在 analyzer 诊断之前取，缓存命中的文件每次构建重跑 analyzer 也不会重复打印）。
- `AnalyzerDriver.Run` 对每个 CU 遍历 AST，只对命中 `ObservedKinds` 的节点回调 `OnSyntaxNode`；诊断经 `DiagSinkImpl` 过 `LintConfig`（`[lints]`：默认启用门 → 精确 Id / `pkg.*` 通配覆盖 → `"none"` 抑制 → `warnings_as_errors` 升级）和 `SuppressionSet`（`#suppress` 区间 + `[Suppress]` 活跃栈）。
- `--fix` 只作用于**原始 CU**：generator 产出的 CU 没有对应的真实源文件，不重写。
- analyzer 的加载失败（E0493）落到与 generator 同一个诊断袋，并入首个 CU。

## 其余约定

- **诊断是分相位并入的**：parse → 收集 → 类型检查 → generator 护栏 → E0436 → analyzer（并入点）→ using 检查；缓存命中的文件从 meta 回填前三者（快照点在 E0436 / analyzer 并入之前）。
- **没有 generator / analyzer 的包（含 z42c 自建、REPL）不进 ③ 与 ④**，输出与不存在这套机制时逐字节相同。
- 单文件入口（`--dump-bound` / `--emit-zbc` / `ExtractExports`）走 `FrontEnd.Check/Collect`，是 ①⑤ 的单 CU 缩影，不含 ②③④⑥⑦⑧。
  `FrontEnd.Check` 在解析声明约束后、绑定文件前调用 `VarFieldInfer`，供同文件的静态 `var` 访问读取完整的推断类型。

## 编译期与构建期的四类「扩展」


| 机制 | 何时跑 | 看到什么 | 产出 | 加载方式 |
|---|---|---|---|---|
| **内建 handler**（`AttributeSynth` / test 与 `[ModuleInit]` 校验） | ①⑤ | AST / 符号表 | 合成工厂；诊断 | 编译器内建，永远开启 |
| **Generator**（`: Generator` / `: ModuleGenerator`，内建 `[Forward]`） | ③ | AST + 已解析符号（provisional 绑定） | 新源码 / 替换声明 / 增补 partial | `[plugins]` zpkg，`GeneratorLoader` 反射加载 |
| **Analyzer**（`: Analyzer`） | ④（generator 之后、包级编译之前） | union CU 的 AST（含生成代码；不含 Bound） | 诊断（可带 `--fix` 重写源） | 同上，`AnalyzerLoader` |
| **BuildHooks**（`class ProjectHooks : BuildHooks`） | **z42b** 构建阶段（不在 z42c 里） | 构建上下文 | 构建副作用 | `[build] hooks` 目录由 z42b 编成 zpkg，`ModuleLoader` 加载 |

前三类属于编译器，后一类属于构建编排（见 [z42b](../toolchain/z42b.md)）。generator / analyzer（与 hook）共用一段 `[plugins]` 清单，同一批 zpkg 由各宿主按接口 / 能力位过滤。
