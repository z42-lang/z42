# 命令行程序

把[流式 I/O](streams.md)里的计数程序做成一个可交付的工具。这个工具接收日志路径和级别，
逐行统计匹配的记录，并输出一行 JSON，供人或脚本读取。

## 跑一次

进入 `examples/stdlib/cli/log-summary/`，用工程自带的 `events.txt` 作为输入，运行下面两条命令。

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

应用的 `z42.toml` 用以下配置引用 `counter/` 中的计数库。依赖名与 `counter/z42.toml` 中的工程名一致。

```toml
[dependencies]
log-summary-counter = { path = "counter" }
```

工具链会先构建该库，再构建应用。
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

## 给服务配置日志等级

切换到同级的 `service-log/` 工程。这里用一个请求完成事件演示如何组合配置。不传参数时最低等级是 `info`。传入配置文件时，程序先读取其中的 `level`，再读取非空环境变量 `SERVICE_LOG_LEVEL`，最后用第二个命令行参数覆盖前面的值。每一层都要合法。下面的命令假设没有设置该环境变量。

会话里的 `[stderr]` 标记表示接下来的输出写到标准错误。只传 `service.toml` 时，文件将最低等级设为 `warn`，这条请求日志不会显示。指定 `info` 可以看到请求编号，指定 `error` 会过滤这条消息。时间戳随运行时间变化。传入无效等级时，程序向标准错误报告配置错误并以状态码 2 退出。

```console
{{#include ../../../../examples/stdlib/cli/service-log/run.console}}
```

查看 `src/Service.z42` 中的 `Completed` 方法。它先判断等级，再选择要记录的字段。`Log.WithRequestId` 将请求编号绑定到当前任务的 `request_id` 字段，离开作用域时恢复原值。请求中的认证信息不会写入日志。`Log.WithSink` 允许测试临时改用 `TextWriter`。测试把输出写入内存，检查字段选择、并发写入和失败后的行为。

## 小结

- 用 `[Argument]` 声明位置参数，用 `[Option]` 声明选项，字段初始值提供默认值。
- `Command.Invoke` 处理参数、帮助和分派，`Run()` 执行命令。
- 让标准输出只承载结果，借助标准错误和退出码告知调用方失败原因。 [命令行参数 API](https://z42-lang.github.io/z42/reference/stdlib/cli.html)
