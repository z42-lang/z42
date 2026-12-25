# `z42c` / `z42b` / `z42d`

> 代码：
> `src/compiler/z42c.driver/src/Main.z42`（z42c 入口与版本输出）、
> `src/compiler/z42c.driver/src/Commands/DriverCommand.z42`（顶层命令树与 `dump` 子命令族）、
> `src/compiler/z42c.driver/src/Commands/BuildCommand.z42`（`build` 声明式选项绑定）、
> `src/compiler/z42c.optimization/src/Passes/OptSet.z42`（优化名表）、
> `src/toolchain/builder/src/builder_cli.z42`（z42b 命令树）、
> `src/toolchain/devtools/src/cli/devtools_cli.z42`（z42d 命令树）
>
> 日常用法走 [`z42` 命令面](cli-z42.md)；这几个二进制是它转发的目标，也可以直接敲。

SDK 的 `bin/` 下有四个可以直接敲的可执行工具（均支持 `-h/--help` 与 `-V/--version`）：

- **`z42c`** — 纯编译器。对工程、工作区（恒为全部成员）或单个源文件做平台无关编译，产出 `.zpkg` / `.zbc`。不感知 `--rid`、`default_members` 或 `BuildHooks`。
- **`z42b`** — 项目生命周期与构建编排器。拥有 `new` / `build` / `test` / `bench` / `clean` 与桌面端 `publish`；`z42` 将项目类命令单向转发给它，它再把纯包编译委派给同址 `bin/z42c`（无 `bin/z42c` 的开发树回退进程内 `Z42cCompiler`）。
- **`z42d`** — 开发者工具，提供 `doc`（查询文档）、`install`（安装编辑器集成）、`symbolicate`（还原崩溃栈）、`query diagnostics`（JSON 语法诊断）、`query definition|references`（方法导航）、`serve`（本地预览）与 `lsp` / `dbg` 会话。
- **`z42i`** — 交互式 REPL 宿主（支持 `-c/--command <expr>` 单次求值；`z42 repl` 转发至此）。

z42c 还提供 `z42c dump <keywords|tokens|ast|doc|bound|ir>` 编译阶段转储子命令，面向改编译器本身的人，不在本书范围。

## 退出码

工具链统一遵循同一套退出码契约（`Z42.Core.ExitCode`）：

| 码 | 常量 | 含义 |
|---|---|---|
| `0` | `ExitCode.Ok` | 成功 |
| `1` | `ExitCode.BuildError` | 编译 / 构建失败，诊断已输出 |
| `2` | `ExitCode.UsageError` | 命令行或工程文件用法错误（参数缺失、未知选项、找不到清单、清单歧义） |

---

## `z42c build [<目标>] [options]`

编译工程并将 `.zpkg` 写入分发目录。debug 默认使用 indexed 布局，release 默认使用 packed 布局。目标可以是目录或清单文件。省略目标时按[工程定位](cli-z42.md#工程定位)规则从当前目录向上找。显式指定目录时只在该目录查找清单。
`z42c build path/to/workspace` 和 `z42c build path/to/workspace/suite.z42.toml` 构建指定的工作区。`z42c build --workspace path/to/member` 从指定成员确定所属工作区。z42c 的工作区构建恒编**全部**成员、
不看 `default_members`——按 `default_members` 或 `-p` 选成员是编排器 z42b 的职责（`z42 build` 统一经 z42b 编排，
见 [`z42` · 工作区](cli-z42.md#工作区)）。

```console
$ z42c build
cached: 0/1 files
wrote -> ./artifacts/debug/dist/hello.zpkg (indexed, 1 zbc)
cache -> ./artifacts/debug/.cache (1 files)
```

| 选项 | 作用 |
|---|---|
| `--release` | release profile（默认 debug） |
| `--packed` | 单工程产出 packed `.zpkg` 而不改变其 profile |
| `--workspace` | 按拓扑序编译工作区全部成员 |
| `-o` / `--output` / `--output-dir <dir>` | 产物（zpkg / zsym / 侧车）写到 `<dir>`。单工程：generator 生成的源码写到 `<dir>/generated/<name>`，**不写增量缓存**（该模式本就不读缓存，写了只会在工程目录旁留下残留）。与 `--workspace` 连用时全部成员共用它，成员一律 packed，缓存按成员落 `<dir>/.cache/<name>`（见 [z42.toml · pack](z42-toml.md)） |
| `--no-incremental` | 全量重建，忽略构建缓存 |
| `--internal-of <包名>` | internal 授权：把 `<包名>` 当作宿主、本包以**同包待遇**编译——宿主的 internal 成员对本包源码可见（与测试单元看父包 internal 同一机制）。正常由编排侧传入：lib 的 `[plugins.export]` 条目写 `internal = true` 时，z42b 代建该插件自动带上；手写它等于替宿主做了授权，见 [z42.toml · `[plugins.export]`](z42-toml.md) 与[插件](compile-time-extensions.md) |
| `--libs-dir <dir>` | 在 `Z42_LIBS` 之前前置一个包搜索目录（可重复；从该目录命中的包按非框架依赖参与 exe 同置，供 `z42b` 透传已构建的工作区兄弟 `dist`） |
| `--opt <name>` | 开启一项优化（可重复） |
| `--no-opt <name>` | 关闭一项优化（可重复） |
| `--syntax <key>=<val>` | 覆盖 `[syntax]` 语法特性或升级兼容档位（可重复，如 `--syntax compat=migrate`） |
| `--jobs <n>` | 包内文件级并行编译度，默认 `min(4, CPU 核数)`；`0` = 全部核数；`1` = 串行。产物与并行度无关、逐字节一致 |
| `--package-jobs <n>` | 显式 `workspace.build.graph` 的包级进程预算，最多同时运行 `n` 个隔离 worker。显式给出（含 `1`）即用隔离 worker；不给时，没有成员声明编译器插件的图在本进程内构建（见下一行），其余图用 `1` 个 worker。图 worker 的文件级预算默认 `1`；包级预算大于 `1` 时不接受同时启用文件级多并行。普通单工程或无图工作区不支持大于 `1` 的包级预算 |
| `--workspace-in-process` | 在同一个编译器进程内按显式图逐包构建，包内仍可用 `--jobs`。没有编译器插件、也没给 `--package-jobs` 的图缺省就走这条路，并打一行进度提示（`-q` 下去掉）。要求包级预算为 `1`、使用独占的成员产物目录，并且不加载编译器插件 |
| `--fix` | 把 analyzer 携带的代码修复就地写回源文件 |
| `-q` / `--quiet` | 不输出进度行，诊断照常打印 |
| `-h` / `--help` | 显示帮助 |

未识别的选项或非法参数报错退出 2。

### 优化开关

优化是**可独立勾选的集合**，不是「高档含低档」的档位。`--opt` / `--no-opt` 各自可重复，
先加后减：

```console
$ z42c build --opt inline --opt dce --no-opt copy-prop
```

| 名字 | 作用 |
|---|---|
| `const-fold` | 常量折叠 + 代数恒等式 |
| `copy-prop` | 拷回冗余消除 + use-site 级联 |
| `dce` | 纯指令死代码删除 |
| `inline` | 函数内联 |
| `cse` | 公共子表达式消除 |
| `licm` | 循环不变量外提 |
| `stack-alloc` | 逃逸分析栈上分配 |
| `loop-alloc-reuse` | 循环内分配外提 + 对象复用 |
| `readonly-load` | `readonly` 字段读消重与外提 |
| `pure-call` | 纯函数调用消重与外提 |
| `dead-branch` | 常量条件死分支消除 |
| `devirt` | 基于 `sealed` 的去虚化 |
| `compact-regs` | 在优化结束时压紧寄存器编号，减少函数帧预留的槽数 |
| `loop-rotate` | 将顶测纯条件循环旋转为底测循环并合并单前驱无条件跳转链 |
| `all` | 上面全部 |
| `none` | 一个都不开 |

未知名字报错退出 2，并在错误行中列出全部合法名称。

**profile 默认**：`--release` = `all`，debug = `none`（`-O0`，忠实可调试）。一旦命令行
出现任何 `--opt` / `--no-opt`，本次构建的优化集就以 profile 默认为基、按命令行加减得出。

**命令行是唯一的覆盖入口**——清单里写 `[optimize]` 段不会改变本次构建开了哪些优化。

### `--fix`

analyzer 在报诊断的同时可以携带一个「代码修复」（一组文本编辑）。`--fix` 让编译时把这些
修复**就地重写**回源文件；不加 `--fix`、或 analyzer 没带修复时源文件不动。被 `[lints]`
或 `#suppress` / `[Suppress]` 抑制的诊断不会应用修复。

修复由 analyzer 自身产出，包括第三方 `[plugins]` zpkg——「谁报诊断谁产修复」。
**只对单包 `build` 生效**，`--workspace` 下不应用。

## `z42c emit-zbc <file.z42> <out.zbc> [--opt-all]`

把单个源文件编译为裸 `.zbc`，供编译器和字节码工具使用。可部署程序请用 `z42 build --release` 生成 packed `.zpkg`。
有编译错误时逐条打印诊断、退出 1、**不写产物**；
无错但有 warning 时照样把 warning 打出来。

```console
$ z42c emit-zbc bad.z42 bad.zbc
z42c: 1 error(s) in bad.z42
  bad.z42(2,15): E0443: undefined type: NoSuchTypeAtAll
$ echo $?
1
```

`--opt-all` 按 release 全优化编。不给它时走的是 `emit-zbc` 自己的默认优化集，比 release
少若干 pass。批量编译同语义条目可使用 `z42c emit-zbc-batch <manifest>`（共享一次 `Z42_LIBS` 扫描）。

设了 `Z42_LIBS` 时会扫该目录做跨包依赖解析，`using` 到的 stdlib 符号才能 emit 出正确的
全限定函数名；没设则回落为「无依赖单文件」编译。

### `Z42_LIBS` 是编译期的依赖解析面

z42c 编译你的工程时，`[dependencies]` 从 `--libs-dir`（若有）与 `Z42_LIBS` 解析；从 `Z42_LIBS` 解析到的依赖按框架包处理、不复制进 `dist/`
（见 [`deploy`](z42-toml.md) 的默认规则）。

z42c 自己是 z42 程序，运行期加载它自己依赖的库走 VM 的搜索序：入口 zpkg 所在目录 → `Z42_PROBING_PATHS` → `Z42_LIBS`。
所以要让 z42c **自己**运行时用另一份库、而编译你的工程仍对着 `Z42_LIBS`，把那份库挂在 `Z42_PROBING_PATHS` 上即可
（[运行时设置](runtime-settings.md#probing-paths--依赖的额外搜索目录)）——probing 不进编译期解析面。

> **什么时候需要它**：**自举**。用上一代 z42c 编译当前源码时，这两件事要的是**不同版本的库**
> —— z42c 自己要它那一代的，而它编译的源码要当前源新建出来的。挤在一个变量里就无路可走：
> 新库放进去 z42c 自己先死；放旧库编译看不见新符号；两份都放会因「同一个全限定名来自两个包」
> 被判 [`E0606`](../appendix/error-codes.md)。普通工程用不到它。

产出的裸 `.zbc` **没有烤入口**：直接 `z42 run x.zbc` 会报 `no entry point`，因为
`z42 run` 没有传入口函数名的旗标。要得到能跑的产物用 `z42 build` / `z42c build`
（它把 `Main()` 烤进 zpkg）。

## `z42b`

z42b 编译为 `z42.builder.zpkg`，只拥有项目生命周期、构建编排与桌面端发布（不提供 `run` 或 `export`，不反向调用 `z42`）：

| z42b 命令 | 用户入口 | 说明 |
|---|---|---|
| `new` | `z42 new` | 创建工程骨架，旗标见 [`z42` 命令面](cli-z42.md) |
| `build` | `z42 build` | 统一承接单工程与工作区构建：支持 `-p/--package`、`default_members`、`--workspace`、`--rid`、`BuildHooks` 与全部编译器构建选项；SDK 态委派 `bin/z42c` 编译，无 `bin/z42c` 的独立宿主回退进程内 `Z42cCompiler` |
| `test` | `z42 test` | 编译并反射运行 `[Test]` / `[[example]]` / 设备测试包 |
| `bench` | `z42 bench` | 编译并反射运行 `[Benchmark]` |
| `clean` | `z42 clean` | 清理构建与测试目标产物 |
| `publish` | `z42 publish`（桌面端） | 产出桌面端 apphost（launcher 先解析已装 desktop workload 的 stub 再经 `Z42_APPHOST_TEMPLATE` 转发） |

`z42b publish` 直接发布桌面应用时需要指定 `--rid`。使用 `z42 publish` 可以默认选择本机宿主；移动端与浏览器 RID 的 `publish` 以及全部 `export` / `run` 由顶层 `z42` 负责。

`z42b build <workspace> --package-jobs <n>` 与工作区的 `z42 build` 共用显式图和预算规则；
纯桌面 `--workspace` 全量构建（无 hook 来源且存在 `bin/z42c`）整工作区委派给 `z42c build --workspace`，其余工作区构建由 z42b 按拓扑序或隔离图 worker 调度。
`test` / `bench` / `clean` 保持逐成员执行。

### z42b 编译时认清单的哪些段

`z42 test` / `z42 bench`（以及 `z42b build`）编译工程时与 `z42c build` **按同一套规则读 `z42.toml`**：

| 段 / 键 | 效果 |
|---|---|
| `[project].version` | 版本写入产物。可执行目标从其源码中识别 `Main` 入口。 |
| `[optimize]` | 与 `z42c build` 同口径；未知优化名是用法错误 |
| `[syntax]` | 关掉的特性在源码里出现即报 **E0301** |
| `[lints]` / `[plugins]` | analyzer 照常加载运行、严重度按 `[lints]` 调整 |
| `[dependencies]` | 声明了却找不到的依赖报错；用到未声明的包报 **E0497**（`z42.` 前缀的标准库包豁免） |
| `--release` | 主包剥离调试信息、旁挂 `.zsym`（同 `z42c build --release`） |

测试 / bench 目标**继承父包**的 `[optimize]` / `[syntax]` / `[lints]` / `[plugins]`。

在 SDK 态下，`z42b build` 委派 `bin/z42c` 编译，完整支持 indexed debug 布局、`[[exe]]` 多入口、`--packed`、`--opt` / `--no-opt`、`--jobs` 与 `--fix`；无 `bin/z42c` 的独立宿主（进程内 `Z42cCompiler`）只产出 packed 单产物（显式写 `pack = false` 是用法错误）。
两条路径均支持 `--no-incremental` 与 `-q` / `--quiet`，并复用同一套 `generated_dir` 落盘、文件级 IR 增量缓存与可执行目标 `.runtimeconfig.toml` 侧车生成。编译**警告**以 `warning:` 前缀打到 stderr。

## `z42d query diagnostics`

从终端、脚本或模型工具检查单个文件的词法和语法。SDK 的 `bin/` 在 PATH 中即可运行。

```sh
z42d query diagnostics src/Main.z42
printf 'class Broken {' | z42d query diagnostics --stdin draft.z42
```

`--stdin` 接受完整的 UTF-8 源文本。可选的路径用于标识这份输入，磁盘文件保持原样。第二条命令的结果如下。

```json
{"path":"draft.z42","positionEncoding":"utf-16","diagnostics":[{"range":{"start":{"line":0,"character":14},"end":{"line":0,"character":14}},"severity":1,"code":"E0203","source":"z42c","message":"unexpected end of input, expected '}'"}]}
```

标准输出是一份 JSON 对象。行、列从零开始，列按 UTF-16 代码单元计数，结束位置排他。`severity` 的 1、2、3 分别表示错误、警告和信息。成功完成查询返回 0，调用方检查 `diagnostics` 数组判断是否有诊断。读取失败返回 1，用法错误返回 2，错误说明写入 stderr。项目依赖和类型检查使用 `z42 build`。

## `z42d query definition` 与 `z42d query references`

在源码中的静态或实例方法名上指定光标，查找同一工程内的定义或调用点。参数与 LSP 一致，行和列从零开始，列按 UTF-16 代码单元计数。比如第 1 行为 `int Run() { return Choices.Pick(1); }` 时，`Pick` 的起始列为 27。

```sh
z42d query definition src/Caller.z42 --line 0 --character 27
z42d query references src/Caller.z42 --line 0 --character 27 --include-declaration
z42d query references src/Caller.z42 --line 0 --character 27 --manifest app.z42.toml
```

stdout 返回 JSON 数组，每项含本地文件的 `uri` 与标识符的 `range`。查询从调用或声明出发，按编译器选中的重载匹配。引用默认只包含调用点，按文件路径和源码位置排序。未命中返回 `[]`。添加 `--stdin` 可用完整的 UTF-8 文本覆盖被查询文件的磁盘内容。

多份候选会随查询错误列出。`--manifest` 可直接选择工程清单。编辑器的 LSP 客户端可在定义或引用请求的 `params.z42Manifest` 传工程清单的绝对路径。VS Code 可按工作区文件夹设置 `z42.projectManifest`。

查询读取最近工程清单选中的源码，工程外的独立文件按单文件分析。对于类和结构体的实例方法，查询按接收者的编译期类型定位。例如，子类继承的方法指向基类声明，子类重写的方法有独立的引用列表。接口派发、外部依赖和局部变量的导航尚待支持。

## `z42d lsp`

编辑器客户端启动 SDK 中的 `bin/z42d lsp`，通过标准输入输出交换 LSP 消息。每条消息带
`Content-Length`，单位是 JSON 正文的 UTF-8 字节数。日志写入标准错误。
服务端响应 `initialize` 与 `shutdown`。收到 `exit` 后，已经关闭的会话退出码为 0，
提前退出为 1。初始化声明全文文档同步。客户端可发送 `textDocument/didOpen`、`didChange` 和 `didClose`，并接收 `textDocument/publishDiagnostics`。客户端通过 `textDocument/definition` 和 `textDocument/references` 获得与 CLI 相同的导航结果。服务端优先读取已打开文档的当前文本。常驻模型工具也可使用此接口。

## `z42d dbg --dap`

在启用调试钩子的原生运行时上，先启动 IDE 远程附加会话，再执行 `z42vm app.zpkg --debug --debug-transport tcp --debug-port 4711 --debug-timeout-ms 15000`。令牌取自 `Z42_DEBUG_TOKEN`，调试模式使用解释器，应用参数放在 `--` 后。

远程附加使用 `z42d dbg --dap --remote`。客户端经标准输入输出发送 DAP `attach`，提供 `sourceRoot`、`packageName`、`port` 与一次性十六进制 `token`（32 至 128 位）。提供精确的 `browserOrigin` 时使用 WebSocket，省略时使用 TCP。监听地址固定为 `127.0.0.1`。完成断点配置后再启动调试宿主。

桌面 SDK 提供本地源码调试。先在工程目录运行 `z42 build`，再用 VS Code 的 **运行和调试** 选择 z42 启动配置。扩展通过 `z42.serverPath` 查找 SDK 的 `z42d`。

```json
{
  "type": "z42",
  "request": "launch",
  "name": "Debug the package",
  "program": "${workspaceFolder}/artifacts/debug/dist/app.zpkg",
  "sourceRoot": "${workspaceFolder}",
  "cwd": "${workspaceFolder}",
  "args": []
}
```

`program` 指向带调试行表的 `.zpkg`，`sourceRoot` 是编译该包时的工程目录。`cwd` 默认为适配器的工作目录，`program` 和 `sourceRoot` 的相对路径从 `cwd` 解析。`args` 传给被调试程序。

首版支持入口包的行断点、暂停、继续、单步和调用栈。最内层帧可查看只读字节码寄存器。断点按实际可执行行绑定，同名文件按包内路径区分。托管控制台输出显示在调试控制台，程序的标准输入到达 EOF。

## `z42d serve <directory>`

预览 `z42 export --rid browser-wasm` 生成的目录。例如运行 `z42d serve web`，再在浏览器打开命令打印的网址。

服务监听 `127.0.0.1`，默认端口为 `8080`。`--port <port>` 可指定端口，`--port 0` 由系统分配端口。按 `Ctrl+C` 停止。
导出目录须包含完整的浏览器组件和应用依赖。预览提供页面、运行时文件和启动时读到的导出清单所列资源。重新导出后可重启预览以载入新清单。

## `z42d install <target>`

联网下载并安装当前 SDK 发行版的编辑器扩展。

```sh
z42d install vscode
```

| 目标 | 装到哪 |
|---|---|
| `vscode` | `~/.vscode/extensions/z42.z42-lang/` |

也可在 VS Code 中选择 **Install from VSIX…** 安装独立扩展包，命令行等价操作为 `code --install-extension <插件文件.vsix>`。语法诊断仍使用本机 SDK 的 `z42d`。

安装后重启编辑器。升级 SDK 后可以重复执行同一命令更新扩展。

安装器使用 SDK 清单中的发布标签。nightly 使用滚动发布，正式 SDK 使用对应的版本标签。下载来自发布索引列出的独立归档，安装前核对 SHA-256。使用镜像时，可传 `--base-url <URL>` 指向存放 `release-index.json` 和归档的目录。

退出码：

| 码 | 含义 |
|---|---|
| `0` | 装好了 |
| `1` | SDK 清单或发布资产不可用，下载、校验、解包或安装失败 |
| `2` | 目标名不认识（会打印已知目标列表） |

> 在可信工作区打开 z42 文件即可获得实时语法诊断。扩展默认从 PATH 启动 `z42d`，也可以在用户设置 `z42.serverPath` 中填写 SDK 可执行文件的绝对路径。

## `z42d symbolicate`

见 `z42d symbolicate --help`：把发布档的崩溃栈（`at <fn> +0x<off>`）配合归档的 `.zsym`
还原成 `file:line:col`。


### shared 源码依赖的构建产物

`deploy = "shared"` 的源码项目及其依赖仍会参与编译所需的构建，但不会仅因进入了构建闭包而被复制到 exe 的私有 dist。
另一条私有依赖路径仍可要求部署同一库。再次构建时，已移除的私有路径不再保留工具链拥有的旧副本；用户修改过的文件保留。

Successful exe builds record their selected managed runtime dependencies beside output. Publish honors that selection even when dist is shared by multiple apps. `--no-build` rejects stale/corrupt records before replacing payload; rebuild the app to refresh them. Manually assembled output without a record retains existing colocated dependency behavior and does not require source manifests for dependencies.
