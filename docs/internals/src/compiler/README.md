# 编译器

z42c —— **用 z42 自己写的编译器**，把 `.z42` 源码编成 `.zpkg`。

> 想知道**怎么用** `z42 build` / `z42.toml` 写什么 → [语言参考](https://z42-lang.github.io/z42/reference/)。
> 本部分只回答「怎么实现的、为什么这样、在哪改」。

## 代码在哪

| 包 | 位置 | 职责 |
|---|---|---|
| `z42c.core` | `src/compiler/z42c.core/` | 源文本与位置模型（`Span` / `LineMap` / `SourceText`）、诊断与渲染、语言命名与基元类型表 |
| `z42c.syntax` | `src/compiler/z42c.syntax/` | Lexer + Parser（Pratt 表达式）+ AST |
| `z42c.semantics` | `src/compiler/z42c.semantics/` | 符号收集 + 绑定 + 类型检查 + 校验（不含代码生成）|
| `z42c.emission` | `src/compiler/z42c.emission/` | 代码生成（Bound → IR）+ 单文件与包编译编排（`IrDump`、`PackageCompilation`）|
| `z42c.optimization` | `src/compiler/z42c.optimization/` | IR → IR 优化管线（只依赖 IR 模型）+ `Opt` 开关 |
| `z42c.pipeline` | `src/compiler/z42c.pipeline/` | 编译管线编排、依赖扫描、工作区构建、增量缓存 |
| `z42c.driver` | `src/compiler/z42c.driver/` | CLI 入口（= `z42c` 可执行） |

> IR 模型与 zbc/zpkg 后端在 `z42.package`，清单解析在 `z42.project`——同在 `src/compiler/`。
> 格式本身见[产物格式](../formats/index.md)。

## 从哪读起

1. [架构总览](architecture.md) —— 全景，先看这页
2. [源代码编译流程](source-compile.md) —— 主力页：Lexer → Parser → TypeCheck → IrGen → Emit
3. [工程模型、依赖解析与工作区编译](project-model.md) —— 清单如何形成构建计划
4. [跨包符号导入](imported-symbols.md) —— 依赖产物如何进入编译器的符号表
5. [自举与种子](self-hosting.md) —— z42c 如何从种子构建

## 各页

| 页 | 讲什么 |
|---|---|
| [架构总览](architecture.md) | 组件关系与数据流 |
| [源代码编译流程](source-compile.md) | 从词法和绑定到 IR 与写出的主线 |
| [名称绑定](name-binding.md) · [调用绑定](call-binding.md) | 命名空间、冲突诊断、重载与派发键 |
| [从绑定树到 IR 的降级规则](ir-lowering.md) | 控制流、访存、类型形态与发射键 |
| [泛型体特化与实例布局](generic-specialization.md) | 泛型工作表、布局与跨文件绑定体 |
| [内建扩展、生成器与分析器](compiler-extensions.md) | AST 改写、生成轮次、分析器诊断 |
| [工程模型](project-model.md) | 清单 → 源发现 → 依赖解析 → 工作区拓扑 |
| [自举与种子](self-hosting.md) | warm / cold 种子、两代自举、破环预建 |
| [Binder 层次](binder-hierarchy.md) | 多态 Binder 链 |
| [访问权限强制](access-control.md) | 可见性在哪一步被检查 |
| [构造器继承与隐式 `base()`](ctor-inheritance.md) | 构造链的生成规则 |
| [错误码体系](error-codes.md) | 诊断结构、码段分配、**怎么新增一个码** |
| [类型转换的实现](conversions.md) | 分类器的判定顺序、lowering 落点 |
| [Attribute 的编译期管线](attribute-pipeline.md) | `[X]` 怎么变成运行期可读回的实例 |
| [泛型的实现](generics.md) | 代码共享策略、约束、reified 类型 |
| [泛型类型实参推断](generic-inference.md) | 调用点怎么推出 `T` |
| [泛型约束的解析与校验](constraint-checking.md) | 声明期解析、使用点检查和跨包约束 |
| [编译器语义指纹](compiler-fingerprint.md) | 增量缓存的失效判据 |
| [语法开关与解析规则表](syntax-customization.md) | 已实现的项目开关、解析规则表，以及后续自定义语法设计 |
| [元编程 / 宏](metaprogramming.md) | 📋 设计已定 / 未实施 |
| [脚本化 charter](scripting-charter.md) | 📋 设计已定 / 未实施 |

> 错误码的**全量码表**在语言参考的附录，不在这里——这里只讲「怎么分配、怎么加」。
