# 《z42 学习手册》目录规划

> 活的写作计划（`src/SUMMARY.md` 只收已写完的章）。
> 每章一行：页面路径（= `src/<路径>.md` = `examples/<路径>/`）｜要点｜状态。
> 状态：🟢 已写 ｜ ✅ 可写 ｜ 🧪 动笔前需核实特性完成度 ｜ ⏸ 暂缓（特性未落地）

## 第一部分 · 起步（getting-started）

| # | 章节 | 路径 | 要点 | 状态 |
|---|------|------|------|------|
| 1 | 安装 z42 | `getting-started/install` | 平台支持表（无 Intel Mac）、一行命令安装、PATH、`z42 --version` 验证、安装选项、更新与卸载 | 🟢 |
| 2 | Hello, World | `getting-started/hello-world` | 写 `hello.z42`（5 行，无 namespace / 无清单）→ `z42 run hello.z42` → 读懂代码 → 命令行参数 → 编译错误 | 🟢 |
| 3 | 工程与构建 | `getting-started/projects` | 什么时候需要工程 → `z42 new` → `z42.toml` 各字段 → 多源文件与 `namespace` → `z42 build` / `--release` / 产物 → `z42 clean` | 🟢 |
| 4 | 阅读说明 | `getting-started/how-to-read` | 按顺序读、代码从哪来（片段 vs 完整文件、路径标注约定）、跟着做的两种方式、终端画面怎么读、语言参考与坑标记 —— **全书通用约定只在这里说一次** | 🟢 |

## 第二部分 · 语言基础（basics）

| # | 章节 | 路径 | 要点 | 状态 |
|---|------|------|------|------|
| 5 | 变量与基本类型 | `basics/variables` | `var`、整数/浮点/`bool`/`char`/`string`、字面量、类型转换（比 C# 严）、`const`/`readonly`、`?` 只是标注 | 🟢 |
| 6 | 运算符与表达式 | `basics/operators` | 算术 / 比较 / 逻辑 / 位运算、判空要写出来（z42 **没有** `?.` / `??`，写了报 E0480） | 🟢 |
| 7 | 控制流 | `basics/control-flow` | `if` / `switch` / `while` / `do` / `for` / `foreach` / `break` / `continue` | 🟢 |
| 8 | 函数 | `basics/functions` | 自由函数与方法、默认值、命名实参、`params`、`ref`（**单一修饰符，无 `out`/`in`**）、局部函数、递归 | 🟢 |
| 9 | 字符串 | `basics/strings` | 三种字面量、转义与 E0102、插值（格式说明符报编译错误）、原始串四条限制、常用成员、Split 只收 string、Length vs ByteLength、逐字符遍历 | 🟢 |
| 10 | 数组与集合 | `basics/collections` | 数组（定长 / 越界抛 `IndexOutOfRangeException`）、`[v;n]` 与 spread、jagged、`List` / `Dictionary` 花括号字面量、三者遍历（含 Dictionary 键值对） | 🟢 |
| 11 | 元组 | `basics/tuples` | 写法与 `ItemN`、元素不可具名、上限 8、多返回值、解构（不加 `var`）、嵌套、switch/is 模式、什么时候该改用类 | 🟢 |

## 第三部分 · 类型与抽象（types）

| # | 章节 | 路径 | 要点 | 状态 |
|---|------|------|------|------|
| 12 | 类与对象 | `types/classes` | 类定义、**引用语义**、字段与可见性、构造器与 `: this()`、自动/计算属性与索引器、对象初始化器与 `new()`、静态成员、重写 ToString | 🟢 |
| 13 | 继承与多态 | `types/inheritance` | `virtual`/`override`、多态按运行时派发、构造顺序与 `base`、`abstract`（**不能 new**）、`sealed`、无 `new` 方法隐藏 | 🟢 |
| 14 | 接口 | `types/interfaces` | 声明与实现（E0412）、多接口、`is`/`as`、接口属性（get/set 两份契约）、接口继承与向上转换、接口 vs 抽象类 | 🟢 |
| 15 | 值类型与记录 | `types/structs-records` | `struct` 值语义与不参与继承（**字段数无关**）、`[Record]` 四样合成、`with`（仅 record class）、🔴 表达式体构造器里的元组赋值不动字段（报 E0482）、打印 struct 走 `ToString` | 🟢 |
| 15a | 运算符重载 | `types/operator-overloading` | 计数器的静态 `+`、实例 `+=`、返回值与写回 | 🟢 |
| 16 | 枚举、具名联合与模式匹配 | `types/patterns` | `enum`、具名 `union` 与载荷、`switch` 的覆盖检查、位置与属性解构、守卫、组合子和解构声明 | 🟢 |
| 17 | 泛型基础 | `types/generics` | 类型参数与类型实参、泛型类与泛型方法、类型推断、`typeof(T)` | 🟢 |
| 18 | 异常处理 | `types/exceptions` | 抛出与捕获，`finally` 与调用栈，自定义异常，`using` 与 `IDisposable` | 🟢 |
| 19 | Lambda、闭包与委托 | `types/lambdas` | 函数类型与捕获，`Action` / `Func` / `Predicate`，方法组与委托身份 | 🟢 |
| 20 | 回调与多播订阅 | `types/subscriptions` | 单播回调、多播、退订凭据、异常处理与订阅策略 | 🟢 |
| 21 | 组织代码 | `types/organization` | 文件级和全局导入、命名空间、别名、访问控制、`partial` | 🟢 |

## 第四部分 · 语言进阶

| # | 章节 | 路径 | 要点 | 状态 |
|---|------|------|------|------|
| 22 | 泛型约束与接口 | `types/generic-constraints` | `where`、接口成员与构造器约束、`Self`、关联类型、数值运算 | 🟢 |
| 23 | 反射入门 | `types/attributes-reflection` | `typeof` / `GetType`、成员查询、`methodof`、反射读写与调用 | 🟢 |
| 24 | 自定义特性 | `types/attributes` | 应用、定义、查询特性，生成命令表 | 🟢 |
| 25 | 异步函数 | `advanced/async` | `async`、`await` 和 `sync`，说明连续等待与两次异步调用同时进行的区别 | 🟢 |
| — | 结构化异步任务 | — | 等待任务调度与可重放的库示例 | ⏸ |

## 第五部分 · 标准库实战（stdlib）

| # | 章节 | 路径 | 要点 | 状态 |
|---|------|------|------|------|
| 26 | 文件与目录 | `stdlib/files` | 整读整写、路径、目录与 Glob，按异常类型处理失败 | 🟢 |
| 27 | 流式 I/O | `stdlib/streams` | 用 `FileStream` / `StreamReader` 逐行处理输入，用 `using` 释放资源 | 🟢 |
| 28 | 数据格式 | `stdlib/data-formats` | JSON 值树及序列化，读取 TOML / YAML，解析错误与格式差异 | 🟢 |
| 29 | 文本处理 | `stdlib/text` | 用 `StringBuilder` 生成多行文本，用正则校验并提取命名字段 | 🟢 |
| 30 | 命令行程序 | `stdlib/cli` | 参数解析、逐行读取、输出 JSON、退出码，串联测试与发布 | 🟢 |
| 31 | 线程与并发 | `stdlib/concurrency` | `Thread`、`Channel`、同步原语 | 🧪 |
| 32 | 网络 | `stdlib/networking` | HTTP 客户端 | 🧪（使用本地服务端重放） |

## 第六部分 · 工程实践（practice）

| # | 章节 | 路径 | 要点 | 状态 |
|---|------|------|------|------|
| 33 | 编辑、调试与 REPL | `practice/dev-tools` | VS Code 扩展、断点与单步、`z42 repl` | 🟢 |
| 34 | 文档注释与 `z42 doc` | `practice/doc-comments` | 文档注释、符号查询、命名空间摘要 | 🟢 |
| 35 | 写测试 | `practice/testing` | `[Test]`、`Assert`、测试发现与筛选、`[Setup]` / `[Teardown]` | 🟢 |
| 36 | 依赖与工作区 | `practice/workspaces` | 库工程、路径依赖、`z42.workspace.toml`、多成员构建 | 🟢 |
| 37 | 发布到别人的机器上 | `practice/publishing` | `z42 publish`、desktop workload、目标 RID 与平台导出 | 🟢 |
| 38 | 运行时配置 | `practice/runtime-config` | `--mode`、`--set`、配置文件、`AppProperties` | 🟢 |
| 39 | 给编译器加一条检查：插件 | `practice/plugins` | 编写 analyzer，接入工程并设置诊断等级 | 🟢 |

## 第七部分 · 跨平台与嵌入（platforms）

| # | 章节 | 路径 | 要点 | 状态 |
|---|------|------|------|------|
| 40 | WebAssembly | `platforms/wasm` | 工程清单、导出浏览器工程、用 `z42d serve` 预览 | 🟢（会话校验离线导出） |
| 41 | iOS 与 Android | `platforms/mobile` | 应用标识、workload 安装、导出并在平台开发工具中运行 | 🟢（会话校验 Android 骨架和 iOS 缺少运行时诊断） |
| 42 | 在 C / Rust 程序中嵌入 z42 | `platforms/embedding` | 应用包、SDK 运行库、C 编译与 Cargo 配置 | 🟢（会话校验应用包，宿主需要本机工具） |

## 附录（appendix）

| 章节 | 路径 | 说明 |
|------|------|------|
| CLI 速查 | `appendix/cli` | 从 `z42 --help` 输出生成的 transcript |
| 写给 C# 开发者 | `appendix/from-csharp` | 相同 / 不同之处对照 |
| 常见编译错误 | `appendix/errors` | 高频错误码 + 触发示例（transcript 带 `[exit: 1]`），深入解释链接知识库错误码页 |

## 语言教程待补主题

对照 [Reference 语言目录](https://z42-lang.github.io/z42/reference/language/) 和现有教程，优先补能让读者独立完成一项任务的示例。索引器、命名实参、资源释放已有「类与对象」「函数」「异常处理」中的示例，保留在原章。

| 顺序 | 建议落点 | 可重放的学习任务 | 对应参考页 |
|---|---|---|---|
| 1 | 新章 `types/conversions` | 给温度类型定义双向转换，比较赋值与显式转换，再演示拆箱失败 | `conversions` |
| 2 | 新章 `types/iteration` | 让自定义集合支持 `foreach`，比较下标和枚举器路径的选择顺序 | `iteration` |
| 3 | 新章 `advanced/initialization` | 打印包初始化、静态构造器和实例构造器的执行顺序，验证多次创建对象的结果 | `module-initializers`、`static-constructors` |
| 4 | 扩写 `types/attributes-reflection` | 用 `fieldof` 和 `propertyof` 取得成员，再读写同一对象 | `fieldof` |
| 5 | 扩写 `types/classes` | 用 `const` 和 `readonly` 表达共享常量和构造时确定的字段，展示非法写入诊断 | `const`、`readonly-fields` |

## 写作批次

| 批次 | 内容 | 状态 |
|------|------|------|
| 1 | 手册骨架 + 示例门禁 + 第 1、2 章 | 🟢 |
| 2 | 第 3、4 章（第 3 章的单文件运行依赖 `z42 run hello.z42`） | 🟢 |
| 3 | 第二部分 | 🟢 |
| 4 | 类型与抽象、语言进阶 | 🟢 |
| 5 | 标准库实战、工程实践（🧪 章节先核实） | |
| 6 | 跨平台与嵌入、附录 | 🟡 跨平台与嵌入已发布 |
