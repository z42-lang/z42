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
| 5 | 变量与基本类型 | `basics/variables` | `var`、整数/浮点/`bool`/`char`/`string`、字面量、类型转换（比 C# 严）、`const`/`readonly`、`?` 与空值检查 | 🟢 |
| 6 | 运算符与表达式 | `basics/operators` | 算术 / 比较 / 逻辑 / 位运算、判空要写出来（z42 **没有** `?.` / `??`，写了报 E0480） | 🟢 |
| 7 | 控制流 | `basics/control-flow` | `if` / `switch` / `while` / `do` / `for` / `foreach` / 整数范围 / `break` / `continue` | 🟢 |
| 8 | 函数 | `basics/functions` | 自由函数与方法、默认值、命名实参、`params`、`ref`（**单一修饰符，无 `out`/`in`**）、具名元组返回值、局部函数、递归 | 🟢 |
| 9 | 字符串 | `basics/strings` | 三种字面量、转义与 E0102、插值格式与对齐、原始串四条限制、常用成员、Split 分隔符、Length vs ByteLength、逐字符遍历 | 🟢 |
| 10 | 数组与集合 | `basics/collections` | 数组（定长 / 越界抛 `IndexOutOfRangeException`）、`[v;n]` 与 spread、jagged、`List` / `Dictionary` 花括号字面量、数组与字符串切片、倒数下标、字典遍历解构 | 🟢 |
| 11 | 元组 | `basics/tuples` | 写法与 `ItemN`、元素名称与位置访问、上限 8、多返回值、解构（不加 `var`）、嵌套、switch/is 模式、什么时候该改用类 | 🟢 |

## 第三部分 · 类型与抽象（types）

| # | 章节 | 路径 | 要点 | 状态 |
|---|------|------|------|------|
| 12 | 类与对象 | `types/classes` | 类定义、**引用语义**、字段与可见性、构造器与 `: this()`、自动/计算属性与索引器、对象初始化器与 `new()`、静态成员、const 与 readonly、重写 ToString | 🟢 |
| 13 | 继承与多态 | `types/inheritance` | `virtual`/`override`、多态按运行时派发、构造顺序与 `base`、`abstract`（**不能 new**）、`sealed`、无 `new` 方法隐藏 | 🟢 |
| 14 | 接口 | `types/interfaces` | 声明与实现（E0412）、多接口、`is`/`as`、接口属性（get/set 两份契约）、接口继承与向上转换、接口 vs 抽象类 | 🟢 |
| 15 | 值类型与记录 | `types/structs-records` | `struct` 值语义与不参与继承（**字段数无关**）、`[Record]` 四样合成、`with`（仅 record class）、🔴 表达式体构造器里的元组赋值不动字段（报 E0482）、打印 struct 走 `ToString` | 🟢 |
| 15a | 运算符重载 | `types/operator-overloading` | 计数器的静态 `+`、实例 `+=`、返回值与写回 | 🟢 |
| 16 | 枚举、具名联合与模式匹配 | `types/patterns` | `enum`、具名 `union` 与载荷、`switch` 的覆盖检查、位置与属性解构、守卫、组合子、普通解构 | 🟢 |
| 17 | 泛型基础 | `types/generics` | 类型参数与类型实参、泛型类与泛型方法、类型推断、`typeof(T)` | 🟢 |
| 18 | 异常处理 | `types/exceptions` | 抛出与捕获，`finally` 与调用栈，自定义异常，`using` 与 `IDisposable` | 🟢 |
| 19 | Lambda、闭包与委托 | `types/lambdas` | 函数类型与捕获，`Action` / `Func` / `Predicate`，方法组与委托身份 | 🟢 |
| 20 | 回调与多播订阅 | `types/subscriptions` | 单播回调、多播、退订凭据、异常处理与订阅策略 | 🟢 |
| 21 | 组织代码 | `types/organization` | 文件级和全局导入、命名空间、别名、访问控制、`partial` | 🟢 |

## 第四部分 · 语言进阶

| # | 章节 | 路径 | 要点 | 状态 |
|---|------|------|------|------|
| 21a | 自定义转换与拆箱 | `types/conversions` | 把温度读数存进 `object`，再取出并加宽到 `long`。这里要分清两步，先把温度转为整数，再把整数装箱。 | 🟢 |
| 21b | 让自己的集合支持 foreach | `types/iteration` | 让一个数列按需产生 10、20、30。只取前两项就退出，观察谁负责清理游标。再给同一个数列加下标，比较两次循环的输出。 | 🟢 |
| 21c | 相等性、哈希与字典键 | `types/equality` | 售票处用排号和座号登记姓名。查询时重新创建一个座位对象，怎样才能查到原来的订单？ | 🟢 |
| 21d | 观察包、类型与对象的初始化 | `advanced/initialization` | 售票库第一次被使用时登记一次，创建每张票时分别编号。用两个工程观察这三种初始化分别在何时发生。 | 🟢 |
| 22 | 泛型约束与接口 | `types/generic-constraints` | `where`、接口成员与构造器约束、`Self`、关联类型、数值运算 | 🟢 |
| 23 | 反射入门 | `types/attributes-reflection` | `typeof` / `GetType`、成员查询、`methodof`、`fieldof`、`propertyof`、反射读写与调用 | 🟢 |
| 24 | 自定义特性 | `types/attributes` | 应用、定义、查询特性，生成命令表 | 🟢 |
| 25 | 并发与挂起 | `advanced/async` | `async`、`await`、`[NoSuspend]`、`Task.Scope`、`Task.WhenAll`、异步 `Channel` `foreach`、`Task.Timeout` 与 `FileStream` | 🟢 |

## 第五部分 · 标准库实战（stdlib）

| # | 章节 | 路径 | 要点 | 状态 |
|---|------|------|------|------|
| 26 | 文件与目录 | `stdlib/files` | 整读整写、路径、目录与 Glob，按异常类型处理失败 | 🟢 |
| 27 | 流式 I/O | `stdlib/streams` | 指定文本编码，逐行处理文件、按需筛选并转换 CSV / TSV，用 `using` 释放资源 | 🟢 |
| 28 | 数据格式 | `stdlib/data-formats` | JSON 值树及序列化，读取 TOML / YAML，用 YAML 规则逐条筛选 JSON 数组，解析错误与格式差异 | 🟢 |
| 29 | 文本处理 | `stdlib/text` | 用 `StringBuilder` 生成多行文本，用正则校验并提取命名字段 | 🟢 |
| 30 | 命令行程序 | `stdlib/cli` | 参数解析、逐行读取、输出 JSON、退出码，串联测试与发布 | 🟢 |
| 31 | 线程与并发 | `stdlib/concurrency` | `Thread`、`Channel`、同步原语 | ⏸ 等异步能力完善后再启动 |
| 32 | 网络 | `stdlib/networking` | HTTP 客户端与本地服务端重放 | ⏸ 等异步能力完善后再启动 |

## 第六部分 · 工程实践（practice）

| # | 章节 | 路径 | 要点 | 状态 |
|---|------|------|------|------|
| 33 | 编辑、调试与 REPL | `practice/dev-tools` | VS Code 扩展、断点与单步、`z42 repl` | 🟢 |
| 34 | 文档注释与 `z42 doc` | `practice/doc-comments` | 文档注释、符号查询、命名空间摘要 | 🟢 |
| 35 | 写测试 | `practice/testing` | `[Test]`、`Assert`、测试发现与筛选、`[Setup]` / `[Teardown]` | 🟢 |
| 36 | 依赖与工作区 | `practice/workspaces` | 库工程、路径依赖、`z42.workspace.toml`、多成员构建 | 🟢 |
| 36a | 发布和使用类库 | `practice/packages` | 源码依赖、发布 .zbin、打包 .zpkg、按摘要离线恢复 | 🟢 |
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
| 从 C# 迁移 | `appendix/from-csharp` | 🟢 将一个接受可空文本、尝试读取整数的函数迁移到 z42。先保留原来的控制流，再调整判空和传参方式。 |
| 从 Rust 迁移 | `appendix/from-rust` | 🟢 把一个点复制两份，只移动其中一份。再把同样的操作用于类对象，观察两次赋值的差别。 |
| 读懂常见编译错误 | `appendix/errors` | 🟢 从诊断里的文件名、行列和错误码定位三处问题。先读 `bad.z42`，再对照修正后的 `main.z42`。 |

## 写作批次

| 批次 | 内容 | 状态 |
|------|------|------|
| 1 | 手册骨架 + 示例门禁 + 第 1、2 章 | 🟢 |
| 2 | 第 3、4 章（第 3 章的单文件运行依赖 `z42 run hello.z42`） | 🟢 |
| 3 | 第二部分 | 🟢 |
| 4 | 类型与抽象、语言进阶 | 🟢 |
| 5 | 标准库实战、工程实践 | ⏸ 线程、并发与网络等异步完善后再启动 |
| 6 | 跨平台与嵌入、附录 | 🟡 CLI 速查待补 |
