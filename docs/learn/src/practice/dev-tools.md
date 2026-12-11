# 编辑、调试与 REPL

已经能从终端构建工程后，可以用 VS Code 在断点停下来，也可以用 REPL 快速试一个表达式。

## 编辑器

装好 SDK 和 VS Code 后，在联网的终端里下载安装扩展。

```sh
z42d install vscode
```

这条命令会下载与当前 SDK 发行版对应的插件。**重启 VS Code**，打开一个 `.z42` 文件，确认关键字有高亮，再试试成对括号和注释快捷键（`Cmd`/`Ctrl` + `/`）。升级 SDK 后，重新运行这条命令即可更新插件。

使用其他编辑器时，可以照常从终端运行 `z42 build` 和 `z42 run`。安装选项见[工具链命令参考](https://z42-lang.github.io/z42/reference/toolchain/cli-z42c-z42b.html#z42d-install-target)。

用 VS Code 打开下节的 `examples/practice/dev-tools/debugging/` 文件夹，信任这个工作区。试着删掉 `src/Main.z42` 末尾的右花括号，未保存时就能在「问题」面板看到错误。补上右花括号，提示随之消失。在自己的工程里，选中工程内声明的静态或实例方法的调用，按 F12 跳到定义，按 Shift+F12 列出引用。

在工程根目录的终端运行 `z42d query diagnostics src/Main.z42`，可以查看 JSON 语法诊断。要检查一段尚未写入文件的代码，可以把文本传给 `z42d query diagnostics --stdin`。

## 在断点停下来

使用带调试组件的桌面 SDK 和上节安装的 VS Code 扩展。工作区根目录应同时包含 `z42.toml`、`src/` 和 `.vscode/`。

```toml
{{#include ../../../../examples/practice/dev-tools/debugging/z42.toml}}
```

工程名 `debug-demo` 决定构建产物的文件名。把下面的入口放在 `src/Main.z42`。

```z42
// examples/practice/dev-tools/debugging/src/Main.z42
{{#include ../../../../examples/practice/dev-tools/debugging/src/Main.z42}}
```

从工作区根目录做一次默认构建并运行，确认程序会打印 `5`。

```console
{{#include ../../../../examples/practice/dev-tools/debugging/run.console}}
```

示例的 `.vscode/launch.json` 指向构建产物 `dist/debug-demo.zpkg`，源码根目录是当前工作区。

```json
{{#include ../../../../examples/practice/dev-tools/debugging/.vscode/launch.json}}
```

1. 打开 `src/Main.z42`，在 `count += 3;` 所在行的左边距设置断点。
2. 在「运行和调试」选择 **Debug z42** 并启动。程序会停在这里，可在调用栈中看到 `Main()`。
3. 选择「单步跳过」，执行加法后停在下一处源码位置。选择「继续」，在「调试控制台」查看输出 `5`。

修改源码后重新运行 `z42 build`。可以在「变量」面板检查当前帧的只读寄存器值。配置项和调试范围见 [z42d 调试参考](https://z42-lang.github.io/z42/reference/toolchain/cli-z42c-z42b.html#z42d-dbg---dap)。

## REPL：随手试一段代码

不想为了试一行代码建个文件，就开 REPL：

```sh
z42 repl
```

输入表达式后按回车，看求值结果。
要退出敲 `.exit`，或者按 `Ctrl-D`。

REPL 里以 `.` 开头的是**元指令**（不是 z42 代码）：

| 元指令 | 作用 |
|--------|------|
| `.help` | 列出全部元指令 |
| `.vars` | 看当前绑定了哪些变量 |
| `.types` | 看这个会话里声明过哪些类型 |
| `.usings` / `.using <ns>` | 看 / 加 `using` |
| `.reset` | 清空会话状态，从头再来 |
| `.clear` | 清屏 |
| `.exit` / `.quit` | 退出 |

会话是**有记忆**的：前面声明的变量、函数、类型，后面可以接着用。

只想算一个表达式、不想进交互界面，用 `-c`：

```console
{{#include ../../../../examples/practice/dev-tools/repl/run.console:eval}}
```

> `-c` 只收 z42 代码，**不认元指令**——`z42 repl -c ".help"` 会把 `.help` 当表达式去解析然后报错。
> 元指令只在交互界面里有效。

本章的示例在 [`examples/practice/dev-tools/`](https://github.com/z42-lang/z42/tree/main/examples/practice/dev-tools)。
