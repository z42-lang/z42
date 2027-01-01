# 依赖与工作区

[工程与构建](../getting-started/projects.md)把多个源文件编成一个程序。当几个应用要共用一段代码时，
可以把它提成一个**库工程**。本章把问候语放进本地库，再把库、应用和一个辅助命令放到同一工作区。

## 建一个库

`z42 new` 加 `--lib` 会创建一个库工程。生成的清单里，`kind = "lib"` 表示产物供其他工程调用：

```console
{{#include ../../../../examples/practice/workspaces/bootstrap/new.console}}
```

接下来使用完整示例 `examples/practice/workspaces/greetings/`。它的 `libs/greeting/z42.toml` 沿用上面创建的库，
工程名是 `greeting-core`。在 `libs/greeting/src/Greeting.z42` 里公开一个方法供应用调用：

```z42
// examples/practice/workspaces/greetings/libs/greeting/src/Greeting.z42
{{#include ../../../../examples/practice/workspaces/greetings/libs/greeting/src/Greeting.z42}}
```

## 从应用引用库

应用的 `apps/greet/z42.toml` 在 `[dependencies]` 中声明库名和路径：

```toml
{{#include ../../../../examples/practice/workspaces/greetings/apps/greet/z42.toml}}
```

`greeting-core` 与库清单里的工程名一致。`path` 相对**写下这条依赖的清单**，所以从
`apps/greet/` 向上两级，再走进 `libs/greeting/`。构建应用时，工具链先构建这个库。

依赖让编译器找到库。源码用库自己声明的命名空间导入成员：

```z42
// examples/practice/workspaces/greetings/apps/greet/src/Main.z42
{{#include ../../../../examples/practice/workspaces/greetings/apps/greet/src/Main.z42}}
```

## 从工作区根构建

**工作区**用一个清单组织多个工程。配套示例的根目录
`examples/practice/workspaces/greetings/` 有一份 `z42.workspace.toml`：

```toml
{{#include ../../../../examples/practice/workspaces/greetings/z42.workspace.toml}}
```

`members` 展开 `apps/` 和 `libs/` 下带工程清单的成员。这里有 `greet`、`version` 和
`greeting-core`。每个成员都有自己的工程清单、源文件和依赖。

在工作区根运行时，`z42 build` 选中 `default_members` 里的 `apps/greet`，并先构建它的依赖。
只有一个默认成员，所以 `z42 run` 也能直接定位到这个应用：

```console
{{#include ../../../../examples/practice/workspaces/greetings/run.console:default}}
```

## 构建全部成员

发布前或在 CI 上，可以用 `z42 build --workspace` 构建全部成员。辅助命令 `version` 此时也会构建。
要单独运行它，进入它自己的工程目录：

```console
{{#include ../../../../examples/practice/workspaces/greetings/run.console:all}}
```

从工作区根构建时，可以到根目录的 `artifacts/<工程名>/debug/dist/` 找产物。目录按工程名分开，
例如 `artifacts/greet/debug/dist/greet.zbin`。

本例的 `path` 仍可用于工程引用。要明确指定源码、直接引用已编译的 `.zbin`，或通过摘要使用分发包，见[发布和使用类库](packages.md)。

## 小结

- `[dependencies]` 的路径相对声明它的工程，依赖先于应用构建。
- `z42.workspace.toml` 用 `members` 收纳工程，用 `default_members` 选择日常操作的目标。
- 工作区根的 `z42 build --workspace` 选择全部成员。 [工程和工作区清单](https://z42-lang.github.io/z42/reference/toolchain/z42-toml.html)
