# z42 文档

按手头的任务选择一本书。

| 你要做什么 | 读哪本 |
|---|---|
| **跟着示例动手**，写第一个程序、给工程加测试，或者发布应用 | [学习手册](https://z42-lang.github.io/z42/learn/) |
| **查一个具体问题**，例如语法怎么写、函数接受什么参数、报错是什么意思 | [语言参考](https://z42-lang.github.io/z42/reference/) |
| **修改或排查 z42 本身**，例如定位编译器和虚拟机里的实现，或运行仓库测试 | [实现内幕](https://z42-lang.github.io/z42/internals/) |

---

## 学习手册

第一次使用 z42，可以先[安装工具链](https://z42-lang.github.io/z42/learn/getting-started/install.html)，再[运行第一个程序](https://z42-lang.github.io/z42/learn/getting-started/hello-world.html)。接下来的章节用示例介绍语言基础、文件和数据处理，以及工程构建与测试。准备交付应用时，可跟着对应章节发布桌面应用、导出移动端或浏览器工程，或把 z42 嵌入 C / Rust 宿主。

想给自己的类型定义 `+` 和 `+=`，可以[动手写一个计数器](https://z42-lang.github.io/z42/learn/types/operator-overloading.html)，也可以[查哪些运算符要写成静态方法](https://z42-lang.github.io/z42/reference/language/operator-overloading.html)。

要在多个工程间共享代码，可以跟着[发布和使用类库](https://z42-lang.github.io/z42/learn/practice/packages.html)分别尝试源码引用、直接引用 `.zbin` 和按摘要恢复 `.zpkg` 分发包。

跟着做时，可以在仓库的 `examples/` 找到示例源码和可重放的终端会话。持续集成会校验这些会话的输出。

**[打开学习手册 →](https://z42-lang.github.io/z42/learn/)**

## 语言参考

各部分按主题组织，可以直接查到所需的条目。

| 部分 | 可以查什么 |
|---|---|
| [语言](https://z42-lang.github.io/z42/reference/language/index.html) | 查泛型约束、具名联合、模式匹配、异步与结构化并发等语法与类型规则 |
| [标准库](https://z42-lang.github.io/z42/reference/stdlib/index.html) | 查类型有哪些公开成员、方法接收什么参数、调用有哪些限制 |
| [工具链](https://z42-lang.github.io/z42/reference/toolchain/index.html) | 查命令选项、`z42.toml` 与工作区清单字段，以及运行时设置 |
| [嵌入](https://z42-lang.github.io/z42/reference/embedding/index.html) | 查宿主 C ABI、句柄生命周期、Rust VM 扩展状态和原生互操作规则 |
| [测试](https://z42-lang.github.io/z42/reference/testing.html) | 查怎样写 `[Test]` 用例、筛选并运行测试 |
| [命名约定](https://z42-lang.github.io/z42/reference/conventions/naming.html) | 为包、源码文件、类型和成员选名字 |
| [错误码](https://z42-lang.github.io/z42/reference/appendix/error-codes.html) | 按诊断编号查含义、触发条件和示例 |

**[打开语言参考 →](https://z42-lang.github.io/z42/reference/)**

## 实现内幕

改动涉及多个子系统时，可以先从系统总览查看各组件怎样协作。已经知道问题在哪一层时，可直接进入对应的部分。

| 部分 | 从哪里查起 |
|---|---|
| [编译器](https://z42-lang.github.io/z42/internals/compiler/index.html) | 跟踪名称和调用怎样绑定，或泛型特化与跨包符号导入在哪一步处理 |
| [运行时](https://z42-lang.github.io/z42/internals/runtime/index.html) | 查程序包怎样加载、字节码怎样执行，以及 JIT、对象布局和 GC 怎样协作 |
| [产物格式](https://z42-lang.github.io/z42/internals/formats/index.html) | 核对 `.zbc`、`.zpkg` 的字节布局和 IR 指令定义 |
| [标准库](https://z42-lang.github.io/z42/internals/stdlib/index.html) | 确认一个 API 归哪个包，以及库的分层和原生实现如何组织 |
| [工具链](https://z42-lang.github.io/z42/internals/toolchain/index.html) | 跟踪 `z42` 怎样分派命令，以及发布、平台导出和编辑器集成怎样接入 SDK |
| [测试体系](https://z42-lang.github.io/z42/internals/testing/index.html) | 查测试怎样被发现、执行，以及不同平台和执行配置覆盖哪些场景 |
| [开发基础设施](https://z42-lang.github.io/z42/internals/devinfra/index.html) | 往仓库贡献代码时，查开发环境、构建验证、故障排查和发版步骤 |

**[打开实现内幕 →](https://z42-lang.github.io/z42/internals/)**
