# 标准库

这里收录 z42 标准库的公开 API，包括类型、方法签名和用法。`z42.core` 按类型分页面，其余包各有一页。

包名（`z42.<domain>`）是**分发单元**，命名空间（`Std.<X>`）是**引用名**，两者不一一对应——
`z42.core` 一个包就横跨 `Std` / `Std.Collections` / `Std.IO` / `Std.Time` 等多个命名空间。
每页页头都写明了该页对应的包路径与命名空间。

使用 SDK 自带的标准库包时，无需在 `[dependencies]` 中逐个声明。例如，使用 `z42.random` 的 `Random` 类型，
在源码中写 `using Std.Random;` 即可。指定包路径或部署方式时，见[工程依赖与部署](../toolchain/project-dependencies.md)。

`z42.core` 是隐式加载的基础包。`Std` 和 `Std.Runtime` 默认可见，其他命名空间的短名仍遵循
[名称导入规则](../language/namespaces.md)。例如，`Console` 虽然由 `z42.core` 提供，
在其他命名空间中仍需导入 `Std.IO` 才能直接写 `Console`，也可以写全限定名 `Std.IO.Console`。

## 按包索引

<!-- z42-doc:stdlib-overview-begin -->
<!-- z42-doc:stdlib-overview-end -->

## 不在本部分

- **测试框架**（`z42.harness` 的 `[Test]` 写法、`z42 test` 用法）——归工具链部分
- **语法面**：集合字面量 `[1,2,3]` / `{}`、`foreach`、字符串字面量与插值等属语言规则，
  见[语言部分](../language/index.md)；本部分只写**方法面**
- **编译器与工具自身的库**（`Z42.*` 命名空间的 `z42.package` / `z42.project` / `z42.build` /
  `z42c.core` / `z42c.syntax`）——它们不是用户 API
