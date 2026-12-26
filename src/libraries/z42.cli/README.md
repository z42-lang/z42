# z42.cli

## 职责

CLI 命令行参数解析库（`Std.Cli`），提供声明式命令树（`Command` + `[Option]`/`[Argument]`）与底层 `ArgParser` / `SubcommandRouter`，覆盖 flag、option、positional、自动 `-h/--help`、`-V/--version`（`EnableVersion` / `VersionText`）与拼写建议。完整公开 API 与语法规则由源码 `///` 生成，见 [z42.cli 参考页](https://z42-lang.github.io/z42/reference/stdlib/cli.html)。

## 功能索引

| 功能 | 入口 / 文件 |
|---|---|
| 声明式命令树（推荐） | `Std.Cli.Command`、`[Option]`、`[Argument]`、`EnableVersion`（`src/Command.z42`、`src/CommandAttributes.z42`） |
| 强类型 / 命令式参数对象 | `Std.Cli.Option`、`Argument`、`CliOption<T>`、`CliArgument<T>`（`src/Option.z42`、`src/Argument.z42`、`src/CliOption.z42`） |
| 底层参数解析与结果 | `Std.Cli.ArgParser`、`ParseResult`（`src/ArgParser.z42`、`src/ParseResult.z42`） |
| 嵌套子命令路由 | `Std.Cli.SubcommandRouter`、`CommandResolution`（`src/SubcommandRouter.z42`、`src/CommandResolution.z42`） |
| 错误异常 | `Std.CliException`（`src/CliException.z42`） |
| 可选枚举帮助生成插件 | `z42.cli.help`（`plugins/help/`，从枚举成员 doc 字段生成 `<project>.cli-help.json`） |

## 基础用法

```z42
using Std.Cli;
using Std.IO;

class GreetCommand : Command {
    [Option(description: "repeat count", shortName: "n", valueName: "COUNT")] public int Count = 1;
    [Argument(description: "target name")] public string Name = "world";
    public GreetCommand() : base("greet", "print a greeting") {}
    public override int Run() {
        for (int i = 0; i < this.Count; i++) { Console.WriteLine($"Hello, {this.Name}!"); }
        return 0;
    }
}

void Main() { Environment.Exit(new GreetCommand().Invoke(Environment.GetCommandLineArgs())); }
```

## 如何测试验证

```bash
xtask test stdlib z42.cli       # 本库全部 [Test]
```

## 关联文档

- 用法与规则（参考手册）：[z42.cli](https://z42-lang.github.io/z42/reference/stdlib/cli.html)
- 学习手册：[命令行程序](../../../docs/learn/src/stdlib/cli.md)
- 设计 / 机制（实现内幕）：[标准库三层架构](../../../docs/internals/src/stdlib/architecture.md) · [包划分与 interop 归属](../../../docs/internals/src/stdlib/organization.md)

## 待办

- 科学计数负数（`-1e5`）不回退为 positional（`e` 更像短名）——刻意行为，重新评估时先看误吞风险

## 核心文件

| 文件 | 类型 | 职责 |
|---|---|---|
| `src/Command.z42` / `.Params.z42` / `.Bind.z42` | `class Command`（partial） | 声明式命令树、参数声明与解析绑定 |
| `src/CommandAttributes.z42` | `OptionAttribute` / `ArgumentAttribute` | 字段级声明式参数特性 |
| `src/Option.z42` / `src/Argument.z42` / `src/CliOption.z42` | `Option` / `Argument` / `CliOption<T>` | 参数规格与强类型句柄 |
| `src/ArgParser.z42` / `.Parse.z42` / `.Help.z42` / `.Persistent.z42` | `class ArgParser`（partial） | 底层 argv 解析、帮助生成与持久选项 |
| `src/SubcommandRouter.z42` / `src/CommandResolution.z42` | `SubcommandRouter` / `CommandResolution` | 多层嵌套子命令路由与互斥解析结果 |
| `src/ParseResult.z42` / `src/CliException.z42` | `ParseResult` / `CliException` | 解析结果读取与参数错误异常 |
| `src/_ParamType.z42` / `_DescriptionTemplate.z42` / `_Suggest.z42` | internal | 值类型规则、占位符渲染与拼写建议 |
| `plugins/help/` | 编译期插件工程 | 可选 `z42.cli.help` 枚举帮助资产生成器 |

## 依赖关系

依赖 `z42.core`、`z42.text`（`StringBuilder` 拼接帮助文本）、`z42.io`（`AddOptionWithEnv` 读取环境变量）；纯脚本、零 interop。
