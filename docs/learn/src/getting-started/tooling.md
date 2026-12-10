# 开发环境

到这里为止一直在用「任何编辑器 + 终端」。这一章把手边的工具配齐：让编辑器认识 z42 代码，
学会用 REPL 随手试一段代码，以及——最重要的——**读懂编译器报的错**。

## 编辑器

装好 SDK 和 VS Code 后，在联网的终端里下载安装扩展。

```sh
z42d install vscode
```

这条命令会下载与当前 SDK 发行版对应的插件。**重启 VS Code**，打开一个 `.z42` 文件，确认关键字有高亮，再试试成对括号和注释快捷键（`Cmd`/`Ctrl` + `/`）。升级 SDK 后，重新运行这条命令即可更新插件。

使用其他编辑器时，可以照常从终端运行 `z42 build` 和 `z42 run`。安装选项见[工具链命令参考](https://z42-lang.github.io/z42/reference/toolchain/cli-z42c-z42b.html#z42d-install-target)。

在可信工作区中，扩展会启动 SDK 的 `z42d lsp`。试着删掉类末尾的右花括号，未保存时就能在「问题」面板看到错误。补上右花括号，提示随之消失。在工程内静态或实例方法的调用处按 F12，可跳到所选重载的定义。按 Shift+F12 可列出引用。

终端和模型工具可直接运行 `z42d query diagnostics src/Main.z42` 获取相同的 JSON 语法诊断。要检查一段尚未写入文件的代码，可以把文本传给 `z42d query diagnostics --stdin`。同一套导航也支持终端，例如 `z42d query references src/Main.z42 --line 4 --character 12` 查询第 5 行、零基 UTF-16 列 12 的方法名。

## REPL：随手试一段代码

不想为了试一行代码建个文件，就开 REPL：

```sh
z42 repl
```

进去之后输入什么就求值什么，回车看结果。输入的代码会**实时着色**。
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
{{#include ../../../../examples/getting-started/tooling/repl/run.console:eval}}
```

> `-c` 只收 z42 代码，**不认元指令**——`z42 repl -c ".help"` 会把 `.help` 当表达式去解析然后报错。
> 元指令只在交互界面里有效。

## 读懂编译错误

这是这一章最该花时间的部分。z42 的报错格式是固定的，认准它就能快速定位。

拿一个有两处错误的文件 `bad.z42`：

```z42
{{#include ../../../../examples/getting-started/tooling/errors/bad.z42}}
```

运行它：

```console
{{#include ../../../../examples/getting-started/tooling/errors/run.console:errors}}
```

逐段拆开看：

```
  bad.z42(4,13): E0402: cannot assign string to Int32 (var-decl)
  ~~~~~~~~ ~ ~~  ~~~~~  ~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~
  文件     行 列  错误码  说明
```

- **行、列都从 1 开始**，列指向出问题的那个位置——`(4,13)` 就是第 4 行第 13 个字符，
  也就是 `"abc"` 的开头。
- **`E` 开头的是错误**，编译不会产出任何东西；退出码是 `1`。
- **一次报全部**，不是遇到第一个就停——上面一次列出了两个。先改第一个，因为后面的错误
  有时是它引起的连锁反应。
- 开头那行 `z42c build: 2 error(s) in bad.z42` 是**汇总**，告诉你一共几个、在哪个文件。

这两个错误分别是：

| 码 | 意思 | 这里为什么 |
|----|------|-----------|
| `E0402` | 类型对不上 | `int n` 要的是整数，给的却是字符串 `"abc"` |
| `E0401` | 名字找不到 | `Consle` 拼错了，应该是 `Console` |

**`E0401` 是最常见的错误**，来源通常是三种：拼错了名字、忘了写 `using`、或者那个名字确实不存在。

> **想查某个错误码的完整含义**，见语言参考的
> [错误码全量表](https://z42-lang.github.io/z42/reference/appendix/error-codes.html)。

## 小结

- `z42d install vscode` 联网下载安装扩展。重启编辑器后可使用高亮、实时语法诊断和方法导航。终端使用 `z42d query diagnostics`。
- `z42 repl` 开交互会话随手试代码，`.` 开头是元指令；`z42 repl -c '<表达式>'` 只算一个表达式。
- 编译错误的格式是 `文件(行,列): E错误码: 说明`，一次报全部，先改第一个。
- 错误码的完整清单在语言参考里，遇到不认识的码就去查。

你已经能装好 z42、写程序、建工程、配好手边的工具。接下来进入语言本身——
动身前先花两分钟看一下[阅读说明](how-to-read.md)，后面各章的代码是怎么呈现的都在那页。

本章的全部代码在 [`examples/getting-started/tooling/`](https://github.com/z42-lang/z42/tree/main/examples/getting-started/tooling)。
