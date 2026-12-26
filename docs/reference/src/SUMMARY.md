# Summary

[前言](README.md)

---

# 语言

- [概览](language/README.md)

# 语言 · 基础

- [源文件的顶层结构](language/syntax.md)
- [关键字与上下文用词](language/keywords.md)
- [标识符、空白与字面量](language/lexical.md)
- [核心语法索引（EBNF）](language/grammar.md)
- [doc 注释](language/doc-comments.md)
- [基本类型与字面量](language/types.md)
- [局部变量、作用域与生命周期](language/scope.md)
- [类型推断与目标类型](language/inference.md)
- [可空标记与空值检查](language/null-checks.md)
- [类型转换](language/conversions.md)
- [类型兼容性与可赋值性](language/compatibility.md)
- [运算符](language/operators.md)
    - [运算符重载](language/operator-overloading.md)
- [表达式与求值顺序](language/evaluation.md)
- [控制流](language/control-flow.md)
- [字符串](language/strings.md)
- [数组](language/arrays.md)
- [元组](language/tuples.md)
- [集合字面量](language/collection-literals.md)

# 语言 · 函数

- [函数与方法](language/functions.md)
- [重载决议](language/overload-resolution.md)
- [方法调用与分派](language/dispatch.md)
- [异步与结构化并发](language/async.md)
- [参数修饰符（`ref` / `params`）](language/parameter-modifiers.md)
- [命名实参](language/named-arguments.md)
- [委托与事件](language/delegates-events.md)
- [闭包与捕获](language/closures.md)
- [`methodof`（方法引用表达式）](language/methodof.md)
- [`fieldof` / `propertyof`（字段与属性引用表达式）](language/fieldof.md)

# 语言 · 类型定义

- [类](language/classes.md)
- [继承与多态](language/inheritance.md)
- [结构体](language/structs.md)
- [接口](language/interfaces.md)
- [enum（枚举）](language/enums.md)
- [具名联合（union）](language/unions.md)
- [`[Record]` 与主构造器](language/record-attribute.md)
- [嵌套类型](language/nested-types.md)
- [partial 类型（跨文件类型定义）](language/partial-types.md)
- [sealed 修饰符](language/sealed.md)
- [static 类（只容纳静态成员）](language/static-classes.md)

# 语言 · 成员

- [属性与索引器](language/properties-indexers.md)
- [readonly 字段](language/readonly-fields.md)
- [const 编译期常量](language/const.md)
- [实例构造器与初始化子句](language/constructors.md)
- [静态构造函数](language/static-constructors.md)
- [包级初始化（`[ModuleInit]`）](language/module-initializers.md)
- [静态成员与实例成员](language/static-members.md)
- [初始化顺序与默认值](language/initialization.md)
- [`[Forward]`（成员转发）](language/member-forwarding.md)
- [对象初始化器](language/object-initializers.md)
- [target-typed new（省略构造类名）](language/target-typed-new.md)

# 语言 · 泛型

- [泛型类型与静态字段](language/generic-types.md)
- [泛型接口的方差](language/variance.md)
- [泛型约束（`where` 子句）](language/generic-constraints.md)
- [泛型方法（方法级类型参数）](language/generic-methods.md)

# 语言 · 语义

- [所有权与内存模型](language/memory-model.md)
- [相等性与对象身份](language/equality.md)
- [迭代（foreach）](language/iteration.md)
- [`using` 语句](language/using-statement.md)
- [模式匹配](language/pattern-matching.md)
- [异常](language/exceptions.md)

# 语言 · 组织与可见性

- [Namespace 与 Using](language/namespaces.md)
- [访问权限控制](language/access-control.md)
- [声明修饰符速查](language/modifiers.md)

# 语言 · 元数据

- [特性（Attributes）](language/attributes.md)
- [反射与类型元数据](language/reflection.md)
- [`available!()` 符号可用性探测](language/available-macro.md)
- [常见限制与替代写法](language/limits.md)

# 标准库

- [概览](stdlib/README.md)

# 标准库 · 核心（`z42.core`，隐式加载）

<!-- z42-doc:summary:core-begin（xtask build docs 维护，勿手改） -->
<!-- z42-doc:summary:core-end -->

# 标准库 · 数据与文本

- [JSON](stdlib/json.md)
- [TOML](stdlib/toml.md)
- [YAML](stdlib/yaml.md)
- [正则](stdlib/regex.md)
- [文本处理](stdlib/text.md)
- [编解码](stdlib/encoding.md)
- [URI](stdlib/uri.md)
- [次级集合](stdlib/collections.md)

# 标准库 · 系统与 IO

- [流式 I/O 与子进程](stdlib/io.md)
- [网络](stdlib/net.md)
- [并发](stdlib/threading.md)
- [压缩](stdlib/compression.md)
- [日志与运行时自省](stdlib/diagnostics.md)

# 标准库 · 应用支撑

- [命令行参数](stdlib/cli.md)
- [随机数](stdlib/random.md)
- [密码学](stdlib/crypto.md)
- [大数与数值类型](stdlib/numerics.md)
- [测试与基准](stdlib/harness.md)

# 工具链

- [概览](toolchain/README.md)
- [`z42` 命令参考](toolchain/cli-z42.md)
- [`z42c` / `z42b` / `z42d` 命令参考](toolchain/cli-z42c-z42b.md)
- [工程清单 z42.toml](toolchain/z42-toml.md)
  - [工程依赖与部署](toolchain/project-dependencies.md)
  - [测试、基准与示例目标](toolchain/test-targets.md)
  - [插件、诊断与编译开关](toolchain/project-extensions.md)
  - [工作区清单](toolchain/workspace-manifest.md)
  - [平台配置与原生库](toolchain/platform-manifest.md)
- [插件（Analyzer / Generator / Hook）](toolchain/compile-time-extensions.md)
- [运行时设置（旋钮清单）](toolchain/runtime-settings.md)

# 嵌入

- [概览](embedding/README.md)
- [Rust VM 扩展状态](embedding/vm-extensions.md)
- [C ABI 契约](embedding/c-abi.md)
- [原生互操作（native interop）](embedding/native-interop.md)

# 测试

- [编写与运行测试](testing.md)

# 约定

- [命名约定](conventions/naming.md)

---

# 附录

- [概览](appendix/README.md)
- [错误码全量表](appendix/error-codes.md)
