# 命令行程序

把[流式 I/O](streams.md)里的计数程序做成一个可交付的工具。这个工具接收日志路径和级别，
逐行统计匹配的记录，并输出一行 JSON，供人或脚本读取。

## 准备工程和输入

进入配套工程 `examples/stdlib/cli/log-summary/`。清单把程序声明为可执行工程，并从 `counter/` 引用计数库。该目录也有自己的 `z42.toml`，工程名是 `log-summary-counter`。

```toml
{{#include ../../../../examples/stdlib/cli/log-summary/z42.toml}}
```

程序读取工程根目录的 `events.txt`。自己建示例时，将以下内容保存到这个文件。

```text
{{#include ../../../../examples/stdlib/cli/log-summary/events.txt}}
```

## 跑一次

从 `log-summary/` 运行下面两条命令。

```console
{{#include ../../../../examples/stdlib/cli/log-summary/run.console:success}}
```

第一个 `--` 结束 `z42 run` 自己的参数，后面的内容交给程序。程序默认统计 `ERROR`，
也能通过 `--level WARN` 指定其他级别。

## 声明参数和入口

`Std.Cli` 的 **`Command`** 把一个命令表示成一个类。每个带 `[Argument]` 的字段接受一个
按位置传入的参数，每个带 `[Option]` 的字段接受一个带名称的选项。字段初始值就是选项的默认值。

```z42
// examples/stdlib/cli/log-summary/src/Main.z42
{{#include ../../../../examples/stdlib/cli/log-summary/src/Main.z42:parameters}}
```

这里需要一个必填的 `Input`。字段 `Level` 自动得到长选项 `--level`，短选项是 `-l`。
`valueName` 在帮助里将两者的取值标为 `<FILE>` 和 `<LEVEL>`。
`choices` 将输入限制在三种级别。说明中的 `{choices}` 和 `{default}`
从参数声明填入可选值与默认值，修改级别或默认值时帮助会随之更新。

```console
{{#include ../../../../examples/stdlib/cli/log-summary/run.console:help}}
```

`Main` 把原始参数交给 `Invoke`。它先处理帮助，或解析并校验参数，再调用 `Run()`。
`Environment.Exit` 把返回值交给启动程序的 shell。

```z42
// examples/stdlib/cli/log-summary/src/Main.z42
{{#include ../../../../examples/stdlib/cli/log-summary/src/Main.z42:main}}
```

## 输出结果，报告失败

构建应用时，工具链会先构建 `counter/` 中的计数库。
`CountByLevel` 接收一个流和级别，[逐行读取](streams.md#逐行统计)输入，遇到匹配的前缀就加一。

```z42
// examples/stdlib/cli/log-summary/counter/src/LogCounter.z42
{{#include ../../../../examples/stdlib/cli/log-summary/counter/src/LogCounter.z42}}
```

`Run()` 负责打开文件，把统计结果写到标准输出。它在命令入口处理失败，把说明写到标准错误，
让脚本可以单独读取成功时的 JSON。

```z42
// examples/stdlib/cli/log-summary/src/Main.z42
{{#include ../../../../examples/stdlib/cli/log-summary/src/Main.z42:run}}
```

```console
{{#include ../../../../examples/stdlib/cli/log-summary/run.console:errors}}
```

这个程序用三种退出码：

| 退出码 | 含义 |
| --- | --- |
| `0` | 成功输出 JSON 或显示帮助 |
| `1` | `Run()` 执行失败，例如文件无法读取 |
| `2` | `Command` 拒绝了输入参数，例如级别超出允许范围 |

## 验证并准备发布

计数库附带两条测试，直接用内存中的日志检验计数规则，一条覆盖匹配与跳过，另一条覆盖空输入。

```console
{{#include ../../../../examples/stdlib/cli/log-summary/run.console:tests}}
```

回到 `log-summary/` 后，应用的 `z42.toml` 已声明桌面应用。可以按[发布到别人的机器上](../practice/publishing.md)安装 desktop workload，
再对这个工程执行 `z42 publish`。

## 小结

- 用 `[Argument]` 声明位置参数，用 `[Option]` 声明选项，字段初始值提供默认值。
- `Command.Invoke` 处理参数、帮助和分派，`Run()` 执行命令。
- 让标准输出只承载结果，借助标准错误和退出码告知调用方失败原因。 [命令行参数 API](https://z42-lang.github.io/z42/reference/stdlib/cli.html)
