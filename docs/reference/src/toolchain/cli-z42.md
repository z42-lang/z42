# `z42` 命令面

> 代码：
> `src/toolchain/launcher/src/launcher_cli.z42`（命令树与路由）、
> `src/toolchain/launcher/src/launcher.z42`（`run` / `version` / SDK 布局）、
> `src/toolchain/launcher/src/launcher_export.z42`（`publish` / `export`）、
> `src/toolchain/launcher/src/launcher_workload.z42`（`workload`）、
> `src/compiler/z42.project/src/Manifest/ManifestLocator.z42`（工程定位）、
> `src/toolchain/devtools/src/cli/doc_cmd.z42` 与 `src/compiler/z42.doc/src/`（`doc`）
>
> 清单字段（`[project]` / `[[exe]]` / `[platform.*]` / `[profile.*]`…）见
> [工程清单 z42.toml](z42-toml.md)；`z42c` / `z42b` 的直接命令面见
> [z42c 与 z42b](cli-z42c-z42b.md)；运行时旋钮见[运行时设置](runtime-settings.md)。

`z42` 是 SDK 的唯一命令入口。本页给出全部子命令、旗标、退出码，以及命令共用的四条约定
（工程定位、产物位置、参数透传、SDK 根定位）。查「某个旗标叫什么、还在不在」时看这里。

## 子命令全表

| 命令 | 作用 | 谁执行 |
|---|---|---|
| `z42 new` | 创建工程 | 转发 z42b |
| `z42 build` | 编译工程或工作区 | 转发 z42b（纯编译由 z42b 委派 z42c） |
| `z42 run` | 构建并运行 | launcher（编译委派 z42b） |
| `z42 test` | 运行 `[Test]` | 转发 z42b |
| `z42 bench` | 运行 `[Benchmark]` | 转发 z42b |
| `z42 clean` | 删除构建产物 | 转发 z42b |
| `z42 package` | 打包、检查、解包、下载源码、管理缓存和恢复依赖 | launcher |
| `z42 repl` | 交互式 REPL | 转发 z42i |
| `z42 doc` | 按名字查符号的签名、doc 注释与位置 | 转发 z42d |
| `z42 publish` | 发布应用或类库 | launcher（桌面端 apphost 委派 z42b） |
| `z42 export` | 生成平台工程或 VS Code 工作区 | launcher（编译委派 z42b） |
| `z42 toolchain` | 安装与检查 Web C 链接工具链 | launcher |
| `z42 workload` | 安装 / 列出 / 卸载平台 workload | launcher |
| `z42 --version` | 打印版本 | launcher |
| `z42 [<命令>] --help` | 显示帮助 | launcher |

帮助中的 `COMMANDS` 列出顶层命令，`OPTIONS` 列出帮助与版本。顶层没有 `install` / `uninstall` / `self-update` / `info` / `list` /
`default` / `link` / `which`——SDK 是单版本的，launcher 不管理多个运行时版本，
安装与更新由安装脚本负责。

## 通用约定

### 帮助

每个命令都接受 `-h` / `--help`；`z42 help <命令>` 与 `z42 <命令> --help` 等价
（`z42 help` 无参数时列出命令表）。

### 工程定位

省略目标时，工具从当前目录向上找到最近的含清单目录。显式给目录时只查该目录，给文件时直接读取该文件。`z42.toml`、`*.z42.toml` 和已有的 `z42.workspace.toml` 都是同级候选。

只有一份时，顶层 `[project]` 表示工程，`[workspace]` 表示工作区，两者必须恰有一个。出现多份时，工具按文件名顺序列出路径，并以状态码 2 退出。复制想用的路径重跑即可，脚本也可以从一开始就传路径。

```console
$ z42 build demo
error: multiple manifests found; specify one:
  demo/app.z42.toml
  demo/z42.toml
$ z42 build demo/app.z42.toml
```

查到文件系统根仍无清单时会得到提示：

```console
$ z42 build
error: could not find z42.toml in the current directory or any parent directory
  (create a project with: z42 new <name>)
```

### 工作区

定位到含 `[workspace]` 的清单后，按命令选择成员。

**`build` / `test` / `bench` / `clean`：逐成员执行。** 成员集合是 `default_members`
（没写或写成 `[]` = 全部成员）；加 `--workspace` 改为全部成员，在成员目录里加也成立
（找它所属的工作区）。

无显式构建图的 `build`，以及 `test` / `bench` / `clean`，保持以下逐成员规则：

- 按成员依赖的拓扑序执行，依赖在前；每个成员先打一行 `[i/n] <包名>`。
- 选中成员依赖的其它工作区成员也会先构建，但不是目标：不跑它们的
  测试，`clean` 不删它们的产物。成员之间按名依赖即可，构建过的成员对后面的成员可见。
- `build` 任一成员失败即停止；`test` / `bench` 跑完全部目标，任一失败即非零退出。`clean` 先检查所有选中成员的待删目录。
- `--format json` 只能对着一个目标：选中多个成员时报错退出 2。

`build` 可通过完整的 `[workspace.build.graph]` 选择隔离包级调度：
`z42 build <workspace> --package-jobs 2` 同时最多运行两个就绪成员，默认预算为 `1`。
前置闭包中的共享成员只构建一次；失败阻断其下游，已经运行的独立成员完成并收尾，日志按规划顺序回放。
无图工作区和普通单工程不支持大于 `1` 的包级预算。图必须列出全部成员及直接前置关系，具体规则与
输出、插件限制见[工作区构建图](workspace-manifest.md#显式构建图与包级并行)。

**`run` / `publish` / `export`：只落地一个工程。** `default_members` 恰好选中一个成员时用它；
否则报错退出，列出选中的成员清单，由用户给出其中一个。

`default_members` 的条目写成员目录（相对工作区根）或成员的 `[project].name`。有条目匹配不到
任何成员时报 WS031、一个成员都不执行：

```console
$ z42 build
z42 build: workspace: default_members entry `apps/nope` matches no member (WS031); members: core, hello, tool
```

### 产物位置

按清单 `[build]` 段解析，默认 `artifacts/<profile>/dist/`（脚本编译结果）与同级的 `.cache/`（缓存）、`generated/`（生成代码）。z42c 写、`run` 找、`clean` 删是同一套规则。字段与级联默认见
[工程清单 z42.toml](z42-toml.md) 的 `[build]` 一节。

```console
$ z42 build
cached: 0/1 files
wrote -> ./artifacts/debug/dist/probe.zbin (indexed, 1 zbc)
cache -> ./artifacts/debug/.cache (1 files)
```

### 程序参数怎么透传

`z42 run` 的程序参数写在 `--` 之后。`--` 之前出现未识别的选项**直接报错**，不会被猜成
路径：

```console
$ z42 run --bogus
z42 run: unknown option `--bogus`
  (program arguments go after `--`; see `z42 run --help`)
```

程序读到的数组**既不含程序名，也不含 `--`**：

```console
$ z42 run app.z42 -- a b --flag
```

```z42
Environment.GetCommandLineArgs()   // == ["a", "b", "--flag"]，Length 3
```

细节见[Environment](../stdlib/core.Environment.md)的 `GetCommandLineArgs()` 一节。

### SDK 根目录

launcher 按这个顺序定位 SDK 根：`Z42_HOME` 环境变量 → apphost 注入的
`Z42_PORTABLE_VM`（`<sdk>/bin/z42vm`）反推两层 → `~/.z42`（Windows 用 `%USERPROFILE%`）。
根目录下的布局：

| 路径 | 内容 |
|---|---|
| `z42` | launcher 自身的 apphost |
| `bin/` | `z42vm` / `z42c` / `z42b` / `z42d` / `z42i` |
| `programs/<tool>/` | 各工具的 zpkg |
| `libs/` | 标准库 zpkg |
| `manifest.toml` | `[package]` 的 `version` / `rid` / `build-date` |
| `runtimes/<ver>/workloads/<wl>/` | 已安装 workload 的工具部分 |
| `runtimes/<rid>/<ver>/` | 已安装 workload 的运行时包 |

## 退出码

| 码 | 含义 | 发射点 |
|---|---|---|
| `0` | 成功 | — |
| `1` | 构建 / 执行失败（诊断已输出） | `Main.z42`（`ExitCode.BuildError`）、`launcher.z42`（`_cmdRun`） |
| `2` | 用法错误：未知命令 / 未知选项 / 找不到工程 / 找不到工具 | `launcher_cli.z42`（`_runLauncher`）、`launcher.z42`（`_home` / `_cmdRun`）；`Main.z42`（`Main`，含 `ExitCode.UsageError`） |

**被运行程序的退出码原样透传**——launcher 把子进程的退出码直接交回
（launcher.z42（`_cmdRun`））：

```console
$ z42 run exit7.z42          # 程序里 Environment.Exit(7)
$ echo $?
7
```

转发命令（`new` / `build` / `test` / `bench` / `clean` / `repl` / `publish`）同样原样
透传被转发工具的退出码。

---

## `z42 new [<name>] [--template <tpl>] [--lib] [--plugin] [--list] [--path <dir>]`

在 `<dir>/<name>`（`--path` 默认当前目录）按模板创建工程或工作区。

| 旗标 | 作用 |
|---|---|
| `-t, --template <tpl>` | 选择工程模板：`hello-world`（默认可执行工程，`exe` 同义）、`lib`、`plugin`、`workspace`，或已安装 `dev` workload 中的自定义模板目录名 |
| `--lib` | 库工程快捷旗标（等价于 `--template lib`） |
| `--plugin` | 插件工程快捷旗标（等价于 `--template plugin`；构建期扩展，加载进工具链、不链入 app，骨架是 build hook 样例） |
| `--list` | 列出标准模板及已安装 `dev` workload 提供的额外模板 |
| `--path <path>` | 创建到哪个父目录下（默认当前目录） |

`--template`、`--lib`、`--plugin` 三者互斥；`--list` 不与工程创建参数混用，违反时退出 2。
工具链优先从已安装的 `dev` workload（`<SDK 根>/runtimes/<ver>/workloads/dev/templates/<tpl>/`）加载模板目录并替换 `{{name}}` / `{{namespace}}` 占位符；未安装 `dev` workload 时内置回落支持 `hello-world`、`lib`、`plugin`、`workspace` 四种标准模板。

`<name>` 须匹配小写字母 / 数字 / `-` / `_` / `.`，且首字符是字母或数字；不合规直接报错退出 2：

```console
$ z42 new Probe-K
z42 new: invalid project name `Probe-K`
  use lowercase letters, digits, `-`, `_` or `.`, starting with a letter or digit (e.g. `my-app`)
```

单包模板生成四个文件——`z42.toml`、`src/Main.z42`（`lib` 为 `src/Lib.z42`；`plugin` 为
`src/ProjectHooks.z42`）、`.gitignore`、`README.md`；`workspace` 模板生成 `z42.workspace.toml`、`apps/hello/` 与 `libs/core/` 多包骨架：

```console
$ z42 new hello
Created executable project `hello` in hello/

  cd hello
  z42 run
```

```toml
# 生成的 z42.toml
[project]
name = "hello"
version = "0.1.0"
kind = "exe"

[sources]
include = ["src/**/*.z42"]
```

`z42 test` 默认发现 `tests/*.z42`，`z42 bench` 默认发现 `benches/*.z42`。可分别用 `[tests].auto = false` 和 `[benches].auto = false` 关闭。 [工程清单](test-targets.md#约定自动发现)

## `z42 build [<目标>] [options]`

目标可以是工程目录或清单文件。例如在父目录运行 `z42 build greeter`，会按[工程定位](#工程定位)规则在 `greeter/` 中查找清单，再经 `z42b` 增量构建。目录中有多份清单时，可以直接指定 `z42 build greeter/app.z42.toml`。帮助用法行写作 `z42b build`。

目标是工作区（定位到工作区清单、给出工作区目录或清单，或带 `--workspace`）时按依赖顺序构建，规则见[工作区](#工作区)；工作区的并行构建选项见同一节。

| 旗标 | 作用 |
|---|---|
| `--release` | release profile（默认 debug） |
| `--workspace` | 构建工作区全部成员（缺省只建 `default_members`），见[工作区](#工作区) |
| `-p, --package <member>` | 选择工作区成员，与 `--workspace` 互斥 |
| `--rid <rid>` | `host` 解析为本机 RID。单工程与工作区均支持同一套编译选项。桌面保留原有包格式，移动端和 Web 可执行应用强制 Packed（Debug 落 `dist/packed/`）。工作区指定输出目录（非平铺 `--workspace`）前请用 `-p` 选择成员 |
| `--packed` | 单工程使用 Packed 容器，保留当前编译配置 |
| `-o, --output <dir>` 或 `--output-dir <dir>` | 产物（zpkg / zsym / 侧车）写到 `<dir>`，generator 生成的源码写到 `<dir>/generated/<name>`；单工程**不写增量缓存**（该模式不读缓存）|
| `--no-incremental` | 全量重建（忽略构建缓存） |
| `--opt <name>` | 开启一项优化（可重复） |
| `--no-opt <name>` | 关闭一项优化（可重复） |
| `--syntax <key>=<val>` | 覆盖 `[syntax]` 语法特性或升级兼容档位（可重复，如 `--syntax compat=migrate`） |
| `--jobs <n>` | 包内文件级并行编译度（默认 `min(4, CPU 核数)`；`1` = 串行）。产物与并行度无关、逐字节一致 |
| `--fix` | 把 analyzer 携带的代码修复**就地写回**源文件 |
| `-q` / `--quiet` | 不输出进度（诊断照常打印） |

工程或其依赖闭包存在 `BuildHooks` 时，`build`、工程 `run`、`export` 和普通 `publish` 统一在 `z42b` 的构建管线中调用 SDK 编译器，同时保留编译器的索引包、优化与并行选项。使用 `--no-build` 跳过脚本编译时，桌面发布仍可使用原生宿主钩子提供 apphost。

优化名与 profile 默认见 [z42c 与 z42b](cli-z42c-z42b.md)。未识别的选项报错退出 2。

## `z42 run [options] [<目标>] [-- <程序参数>]`

默认在本机 VM 中运行。对工程使用 `--rid browser-wasm` 启动本地预览，`--rid android-arm64` 或 `android-x64` 使用 Gradle 与 adb，`iossim-arm64` 和 `ios-arm64` 使用 Xcode 与 xcrun。
`--no-build` 复用所选配置的应用包，仍会准备宿主。移动端和 Web 要求 Packed 包。默认 Debug 下，`build --rid <目标>` 与 `run --rid <目标>` 使用 `dist/packed/`，保留 `dist/` 下的索引包。Release 或显式 `pack = true` 时共用 `dist/` 下的 Packed 包。移动端与 Web 的构建、运行以及需要 Packed 包的工程导出都会显式请求打包。桌面普通构建仍遵循清单，`pack = false` 与 `--release` 同用会报错。
`--no-install` 禁止自动安装浏览器组件。移动端需要预装相应 workload、Runtime Pack 和系统工具链。

```sh
z42 build --rid browser-wasm
z42 run --rid browser-wasm --no-build --set run.port=8081 -- "hello world"
z42 run --rid android-arm64 --set run.device=emulator-5554
```

启动参数见[清单的运行设置](z42-toml.md#运行宿主设置)。所有平台都可使用 `--` 传递程序参数。`--mode` 仅适用于本机运行。

Web、Android 和 iOS 支持通过 `--config local.toml` 中的 `[runtime]` 或 `--set gc-mode=stw` 临时选择垃圾回收模式。优先级从高到低为 `--set`、`--config`、应用自带的 runtimeconfig。当前跨平台覆盖只接受 `gc-mode`，其他运行时键会报错。覆盖值写入本次运行的宿主目录，保留应用的其他设置，下一次运行重新生成。编译产物及导出、发布目录不受影响。

使用 `--no-build` 复用工程产物时，启动器检查包头、可执行标记、目标名称及索引包所需的模块文件。桌面发布多个入口时先检查所有选中包。检查不比较源码时间，也不会自动重新编译。


目标可以是单个 `.z42` 源文件、工程目录、清单文件，或带有程序入口的 `.zbin` 编译文件。
类库没有应用入口。`z42 package pack` 生成的 `.zpkg` 分发归档由 `z42 package` 处理。
不给目标时按[工程定位](#工程定位)向上找，先构建（`--quiet`：只留诊断，进度行不混进程序
输出）再运行。

`.zbc` 也在接受之列，但裸 `.zbc` 没有烤入口，而 `z42 run` 没有传入口函数名的旗标，
于是会停在 `Error: no entry point`——要跑的产物用 `z42 build` 产的 `.zbin`。

简写 `z42 <app.zbin|app.zbc|file.z42> [-- args]` 等价于 `z42 run <目标>`。

| 旗标 | 作用 |
|---|---|
| `--rid <rid>` | 选择本机（`host`）、浏览器或移动端 |
| `--no-build` | 复用当前配置的工程产物 |
| `--sdk-ver <ver>` | 选择 Web 或移动端 SDK 版本，与 `export` 和 `publish` 一致 |
| `--base-url <url>` | 指定浏览器组件的下载镜像 |
| `--no-install` | 禁止自动下载浏览器组件，缺少运行时会报错 |
| `--bin <name>` | 工程声明了多个 `[[exe]]` 时选一个（**必须选**，否则在构建前报错退出 2 并列出目标）；单目标工程传不匹配的名字同样报错 |
| `--example <name>` | 构建并运行工程的 `[examples]` / `[[example]]` 目标（与 `--bin` 互斥；支持 `-- <程序参数>` 与全部运行选项） |
| `-p`, `--package <member>` | 在工作区（或其成员目录内）按成员包名或相对工作区目录选择一个成员运行 |
| `--release` | 使用 release profile 构建并运行（默认 debug；单文件与 `--example` 均支持） |
| `--mode <interp\|jit>` | 本次运行的执行模式 |
| `--config <file>` | 用户运行时配置文件（TOML，`[runtime]` 表，Web 和移动端仅支持 `gc-mode`） |
| `--set <key>=<value>` | 覆盖 `run.args`、Web 的 `run.port`、移动端的 `run.device`、跨平台 `gc-mode` 或本机 VM 设置，可重复 |

本机运行时，`--mode`、`--config` 和 `--set` 中的非 `run.*` 设置交给 z42vm；旋钮名与取值见[运行时设置](runtime-settings.md)。
`--mode` 的取值只有 `interp` 与 `jit`，传入其它值由 z42vm 报错退出。
所有带值选项缺少参数值（或紧接另一个选项或 `--`）时立即报错退出 2；`--` 之后的参数全部原样透传给目标程序，不参与选项解析。

launcher 只透传，旋钮名校验归 z42vm：

```console
$ z42 run --set gc-mdoe=1
z42: unknown runtime knob `gc-mdoe` in --set; did you mean `gc-mode`?
     Run `z42vm --list-knobs` (or `--list-knobs --all`) to see every knob.
```

定位到工作区清单时，默认运行 `default_members` 选中的那一个成员；选中多个时可用 `-p <member>` 指定，否则报错并列出它们，见[工作区](#工作区)。

### 单文件运行

目标是单个 `.z42` 源文件时，在缓存目录的 `run/<源文件绝对路径的 SHA-256>/` 下合成一份最小清单（`kind = "exe"`，`include` = 源文件
**绝对路径**），此后完全复用工程构建路径——增量缓存、入口自动检测、runtimeconfig 侧车
一致。

**缓存目录在哪**（`Z42_CACHE_DIR` 覆盖；缺省是**用户级**目录，**不在 SDK 安装目录里**）：

| 平台 | 缺省 |
|---|---|
| Windows | `%LOCALAPPDATA%\z42\cache` |
| 其他 | `$XDG_CACHE_HOME/z42`，未设则 `$HOME/.cache/z42` |

> 📌 缺省不放在 `<SDK 根>/cache`。往安装目录写缓存有三个问题：安装位常是
> 只读/需提权的（`Program Files` / `/usr/local` / 容器镜像层）；多用户共享同一份安装时缓存
> 互相串；分发目录被运行期状态污染。SDK 里残留的 `cache/` 可以直接删，没有别的
> 东西读它。

三条边界：

- **源文件目录不产生任何产物**，源文件也不会被复制进缓存；
- 单文件只能使用标准库（合成清单不含 `[dependencies]`），需要依赖时用 `z42 new` 建工程；
- `--bin` 与单文件同用报错（单文件只有一个入口）。

诊断位置按当前工作目录相对化呈现——在当前目录之下的绝对路径显示为相对路径，之外的保持
绝对（不生成 `../../..`）。

## `z42 test [options] [<目标>]`

构建工程并运行 `[Test]`。工程声明了测试目标（约定发现的 `tests/*.z42`，或 `[tests]` /
`[[test]]`）时逐个构建运行，否则运行工程自身的 `[Test]`。目标也可以是已编译的
`.zbin` / `.zbc`，或 device 部署用的 `bundle.json`。目标是工作区时逐成员测试，
见[工作区](#工作区)。

| 旗标 | 作用 |
|---|---|
| `--workspace` | 测试工作区全部成员（缺省只测 `default_members`） |
| `--examples` | 只处理 `[examples]` / `[[example]]` 目标：全部按可执行程序编译（依赖父包公开面，不开放父包 `internal`），标了 `test = true` 的编译后运行；`--name` 点名的那个总会运行。可与 `--list` / `--build-only` / `--name` / `--filter` / `--format json` / `--out-root` / `--workspace` 组合 |
| `--list` | 只列出目标名（一行一个），不编译不运行 |
| `--build-only` | 只编译目标并同置依赖，不运行；配合 `--format json` 输出各目标的 `zpkg` / `zsym` 路径与状态；支持 `--jobs` 并行编译 |
| `--name <n[,n2,...]>` | 只构建运行**名字精确匹配**的单个或多个目标（逗号分隔）；任一点不中退出 2 |
| `--filter <s>` | 只保留**目标名**含子串 `<s>` 的目标；一个都不匹配时打印提示并退出 0 |
| `--format <pretty\|json>` | 输出格式（默认 `pretty`） |
| `--release` | release profile（默认 debug） |
| `--reuse-parent` | 父包 dist 已存在则复用、不重建 |
| `--jobs <N>`, `-j <N>` | 并行测试目标 worker 数（默认 `1`）：父包与路径依赖闭包只建一次，随后按指定并发度并行构建（含 `--build-only`）并运行各目标，按确定序输出与汇总 JSON / JUnit |
| `--mode <interp\|jit\|both>` | 测试目标的执行模式（默认继承宿主 VM 模式）：编译阶段仍在宿主模式执行且每个目标只编译一次；`both` 会对同一份编译产物依次在 `interp` 与 `jit` 下运行（不能与 `--format json` 联用） |
| `--out-root <dir>` | 产物根：目标输出落 `<dir>/<kind>-targets/<目标>`（`test` / `bench` / `example`）；父包未显式配 `output_dir` 时落 `<dir>/<包名>/<profile>`；未声明目标、回落到编项目自身时同样生效。不给时，清单配了 `output_dir` 或属于某个 workspace 就用 `<output_dir>/tests`（`z42 bench` 是 `benches`，`--examples` 是 `examples`），否则用 `<清单目录>/artifacts` |
| `--rid <rid>` | `host`（默认，在本进程内跑）或 `device`（组装可部署件） |
| `--out <dir>` | device：组装出的 `{app,libs,bundle}` 输出目录 |
| `--stage-only` | device：只组装可部署件，不运行 |
| `--run` | device：在设备 / 模拟器上运行并收报告（预编译的原生 runtime 与可部署件须已就位；不带 `--stage-only` 时先组装再运行） |
| `--project <dir>` | device：宿主工程目录（Playwright 页面 / SwiftPM 包 / Gradle 工程）——runtime pack 铺进它，`--run` 在其中启动平台驱动 |
| `--report-dir <dir>` | 另写一份 JUnit 报告。host 上跑 bundle、产物或测试目标时写 `<dir>/junit.xml`（一个工程有多个测试目标时各写 `<dir>/<目标>.xml`；Main 包只有退出码，不写），device `--run`（iOS）也写 `<dir>/junit.xml`。工作区选了多个成员时不能用，退出 2 |
| `--node-bin <dir>` | device `--run`：前置到 PATH 的 node bin 目录 |

 device `--stage-only` 使用预编译的 runtime pack。wasm 使用 `pkg-web/`，iOS 用静态库与 `native/include/` 组装 XCFramework，Android 使用 `native/*.so` 与 `native/include/`。由环境变量 `Z42_RUNTIME_DIR` 指定包目录，缺省取 SDK 里已装的 `runtimes/<rid>/<ver>/`（最高版本）。

`--name` 与 `--filter` 是**两种语义**，都作用在**目标名**上：`--name` 是「精确点名（支持逗号分隔多目标），
任一点不中退出 2」，`--filter` 是「筛一批，筛空了只是没事可做」。两者都给时取交集。
`--filter` **不筛单个测试方法名**——用它匹配方法名会得到「一个目标都没匹配上」。

失败（有 `FAIL` 的用例，或编译不过）退出 1；工程完全没有测试目标时打印「无事可做」并
退出 0。

```console
$ z42 test
── test target: Basic ──
  PASS ProbeKProj.Tests.BasicTests.Passes$0
  FAIL ProbeKProj.Tests.BasicTests.Fails$0: Std.TestFailure: values not equal (expected 1, actual 2)

  Result: 1 passed, 1 failed, 0 skipped
```

`--format json` 输出单行 JSON：

```json
{"tool":"z42b","module":"…/probe.test.Basic.zbin","summary":{"total":2,"passed":1,"failed":1,"skipped":0},"results":[{"name":"…Passes$0","status":"passed","is_benchmark":false},{"name":"…Fails$0","status":"failed","is_benchmark":false,"reason":"Std.TestFailure: values not equal (expected 1, actual 2)"}]}
```

## `z42 bench [options] [<目标>]`

同 `test`，运行 `[Benchmark]`。旗标是 `test` 的子集：`--workspace` / `--list` / `--build-only` / `--name` / `--filter` /
`--format`（`json` 时额外带 `bench_stats`）/ `--release` / `--reuse-parent` / `--jobs`（`-j`）/ `--mode`（`interp|jit`）/ `--out-root`（目标输出落 `<dir>/bench-targets/`）/ `--rid`。
没有 device 那组旗标。

## `z42 clean [--workspace] [<manifest|dir>]`

删除工程的构建产物（debug 与 release 两个 profile）：dist 目录，以及 `artifacts/`——
`[build] output_dir` 未配置时整个删除；配置了时只删解析出的 cache / generated 目录，
不删可能与其它工程共享的 `output_dir` 本身。目标是工作区时逐成员清理（`--workspace` = 全部成员），
见[工作区](#工作区)。

删除前会检查两个 profile 的所有待删目录。如果目录是工程根目录或其上级，或包含 `z42.toml`、`*.z42.toml`、`.z42-project`、`.z42-web-project`，整个清理请求会以退出码 2 停止。比如设置 `dist_dir = "."` 后，请先将产物改到专用目录。工作区内某个成员未通过检查时，其他成员的产物也会保留。

```console
$ z42 clean
removed ./artifacts/debug/dist
removed ./artifacts
```

## `z42 repl [options]`

启动交互式 REPL。在会话中声明 `union Signal { Off, On(int n) }` 后，下一轮可输入 `Signal.On(3) is Signal.On(3)`，结果为 `true`。普通联合和泛型联合都会出现在 `.types` 中。

| 旗标 | 作用 |
|---|---|
| `--mode <interp\|jit>` | 执行模式 |
| `--config <file>` | 用户运行时配置文件 |
| `--set <key>=<value>` | 本次会话的运行时旋钮，可重复 |
| `-c <expr>` | 求值 `<expr>`、打印结果、退出 |

会话内的元指令以 `.` 开头：

| 元指令 | 作用 |
|---|---|
| `.help` | 列出元指令 |
| `.vars` | 显示已绑定变量 |
| `.types` | 显示已声明类型 |
| `.usings` | 显示生效的 using |
| `.using <ns>` | 增加一条 using |
| `.version` | 显示版本 |
| `.clear` | 清屏 |
| `.reset` | 重置会话状态 |
| `.exit` / `.quit` | 退出（或 Ctrl-D） |

`z42 repl -c "-h"` 求值字符串 `-h`，而不是显示帮助——`-c` 的值不参与帮助探测。

## `z42 doc [options] [<符号>]`

按名字查符号：签名、[doc 注释](../language/doc-comments.md)与 `file:line`。直接读源码，不需要先构建；改完代码
立即可查。

| 旗标 | 作用 |
|---|---|
| `-m`, `--members` | 类型或命名空间的轮廓：每个成员一行 |
| `-s`, `--search <文字>` | 按名字与摘要搜索（忽略大小写），名字命中的排在前面 |
| `--private` | 轮廓与搜索里也列 private 成员（直接查名字时总能查到） |
| `--pkg <包名>` | 只看这一个包 |
| `--root <目录>` | 索引根；缺省是向上第一个 git 仓库根，不在仓库里时取最近的工程目录 |
| `--json` | 以 JSON 输出命中的条目 |
| `--format mdbook` | 生成 reference 包页（配合 `--out` 与 `--pkg`） |
| `--format zdoc` | 导出语法级文档旁挂文件（配合 `--out` 与 `--pkg`） |
| `--zdoc <文件>` | 直接查询指定的文档旁挂文件 |
| `--out <目录>` | `--format` 的输出目录 |
| `--page <md>` | 解析一页书里引用的符号，逐行输出 `符号 → file:line` |
| `--docs <符号>` | 反查：哪些书页 / README 引用了这个符号 |

**名字怎么写**：完整 ID（`Sample.Shapes.Circle.Scale(int)`）、限定名的后缀（`Circle.Scale`）或短名（`Scale`）
都行，按这个顺序匹配，再不行就忽略大小写，最后按短名包含。重载一起列出；命中多个不同的符号时每个一行列候选。
写命名空间名得到该命名空间下的类型与顶层函数。

```console
$ z42 doc Circle.Area
public double Area()    Sample.Shapes.Circle
  返回面积 πr²。
  @ src/Shapes/Shape.z42:22

$ z42 doc Circle --members
class Sample.Shapes.Circle    src/Shapes/Shape.z42:13
  圆。
  +double Radius           半径，不小于 0。  :15
  +Circle(double radius)   用半径构造。  :19
  +double Area()           返回面积 πr²。  :22
  +Circle Scale(double k)  按比例缩放半径。  :25
  +Circle Scale(int k)     按整数倍缩放（重载）。  :28
```

轮廓里每行开头的一个字符是可见性：`+` public、`#` protected、`~` internal、`-` private。位置相对索引根；
与表头同一文件的成员只写 `:行号`。

**索引范围**：索引根下全部 `.z42` 源文件，跳过隐藏目录与 `artifacts` `target` `node_modules` `tests` `benches`
`examples` `fixtures`。索引按文件缓存在用户缓存目录（`Z42_CACHE_DIR` 可覆盖）的 `doc/` 下，只重新解析改过的文件。
索引根下 `artifacts/doc/*.idx` 里的外部条目（例如别的工具为 Rust 代码产出的索引）一并可查；外部索引比它的源文件旧时，
stderr 提示重建，查询照常进行。

退出码为 `0` 表示成功，`1` 表示没有匹配，`2` 表示用法错误（例如 `--root` 不是目录）。
普通查询至少提供符号名、`--search`、`--page` 或 `--docs` 之一。

**生成 reference 包页**：`z42 doc --format mdbook --out <目录> --pkg <包名>` 把该包渲染成
`<目录>/<包名>.md`（页面结构见[标准库](../stdlib/index.md)各页）。`@param` / `@throws` 等标记会渲染成
参数表与异常条目，private 成员不进页。仓库内批量重生成由 `xtask build docs` 驱动。

**无源码查询**。先导出一个包的文档，再将旁挂文件交给需要查询的人。

```console
$ z42 doc --format zdoc --pkg z42.random --out ./api
$ z42 doc --zdoc ./api/z42.random.zdoc Std.Random.Random --members
```

导出默认收录公开符号，`--private` 同时收录非 public 符号。`@hidden` 声明和 `@for-generator` / `@generator` 文案组在导出时省略。
使用 `--zdoc` 时只查指定文件，须提供符号名或 `--search`，不能与 `--format`、`--page` 或 `--docs` 同用。

安装的 SDK 自带标准库文档。
符号查询先匹配当前工作区的名称，再查 SDK 中工作区缺少的包。关键词搜索同时包含这些 SDK 包。

**书里的代码引用**：`z42 doc --page <页.md>` 从索引根解析相对路径，检查围栏代码块以外的行内代码。
同名符号优先匹配页头「代码」列出的路径。命中时输出 `符号 → file:line`，未解析的多段名称标 `?`，
未解析的单个名称省略，手写行号引用标 `✗`。用 `--docs <符号>` 反查引用它的书页和 README。

**还不支持**：只看源码语法，参数类型按源码写法显示、不做全限定；没有继承来的文档；标记与链接只解析、
不校验。

## `z42 publish [options] [<manifest>]`

发布应用或类库。`--rid` 默认宿主 RID。目标是工作区时取 `default_members` 选中的那一个成员，
见[工作区](#工作区)。

在桌面端发布 `kind = "lib"` 的单个类库时，命令构建 Release 版本，输出
`.zbin` 和匹配的调试符号（若有）。使用 `--no-build` 可复用已有输出。
例如以下命令会生成可直接引用的 `vendor/graphics.zpkg`。

```sh
z42 publish graphics/z42.toml -o vendor
```

该命令只发布主库自身，包括 Indexed 布局所需的 `.zbc`。
其他依赖需另行提供。发布目录中被手动修改的同名文件会保留并报告冲突。
需要携带原生文件和资源时，使用 `z42 package pack` 生成分发包。托管依赖由编译文件提供。

| 旗标 | 作用 |
|---|---|
| `--rid <rid>` | 目标 RID（默认 `host`，即本机 RID） |
| `--output <dir>` | 输出目录（覆盖 `[platform.*].publish_dir`） |
| `--project-dir <dir>` | 显式选择已导出的可信工程，必须与应用名称和 RID 一致，发布目录与工程目录相互独立 |
| `--no-build` | 直接部署已构建的 zpkg（默认先编译，只重建改动过的） |
| `--self-contained` | 随应用交付 z42 运行时，由 `[platform.desktop] link` 选择静态链接或附带动态运行库。 |
| `--framework-dependent` | 使用目标机安装的运行时，覆盖清单的自包含设置。 |
| `--trim off\|report\|safe\|strict` | 覆盖桌面应用的裁剪策略。仅处理随应用发布的包。 |
| `--aot` / `--no-aot` | 为本机桌面应用生成或停止生成原生侧车。默认关闭，独立于裁剪。 |

例如 `z42 publish --rid host --project-dir ide -o release` 会在本机用 CMake 构建工程的 `app` 目标，输出启动器与 `payload/`，运行时需要 PATH 上的 z42。Android 和 iOS 会使用指定工程内的 Gradle 或 Xcode 配置。这些原生构建会执行工程脚本，请只选择可信目录。发布前会刷新工程中的应用包为 Release 版本。Web 只从工程读取 `index.html` 和 `index.js`，应用包、依赖和默认 Wasm 模块由发布流程准备。额外静态资源需自行复制。选择工程时不能同时使用 `--entry`、`--bundle-id`、`--app-id` 或 `--self-contained`。

默认发布到 `<output_dir>/publish/<rid>/`。命令行 `-o` 或 `--output` 相对调用目录解析，清单中的 `publish_dir` 相对工程目录解析。各平台的[输出目录](platform-manifest.md)均可使用 `${rid}`。
`-p` 选择工作区成员，`--bin` 选择可执行目标。桌面共享运行时发布默认携带同名应用包和私有依赖。多入口默认全部发布，自包含发布需选中一个入口。
可执行工程默认启用桌面启动器；可显式设置 `[platform.desktop] apphost = false` 禁用。

| RID | 输出和要求 |
|---|---|
| `browser-wasm` | 静态网站，包含 `z42.js`、`z42.wasm`、应用和可达依赖。支持 `--no-install`、`--sdk-ver`、`--entry` 和 `--base-url` |
| `android-arm64`、`android-x64` | `--format apk`（默认）或 `aab`，未签名 APK 需签名后安装 |
| `ios-arm64` | macOS 上生成 Xcode 归档。选择 `--format ipa` 时需在 `<output_dir>/projects/ExportOptions.plist` 提供签名导出选项 |

`--self-contained` 输出一个应用目录，包括可执行文件、`app.zbin` 和 `libs/`。动态链接时还包含运行时动态库与其依赖。应用有配置侧车时，发布目录中的文件名为 `app.runtimeconfig.toml`。输出根依次取 `--output`、`[platform.desktop].publish_dir`、`<output_dir>/publish/<rid>`。

把整个目录复制到相同操作系统和架构的机器上即可启动，无需安装 z42。系统动态库仍由目标机提供。动态宿主由同版 SDK 提供，静态宿主需由工程钩子或开发环境提供。自包含发布要求主包、私有包和标准库都采用 packed 格式，即使关闭裁剪也检查依赖是否齐全。请为两种部署方式分别指定输出目录。

```sh
z42 publish --self-contained --trim off --no-aot -o out/portable
z42 publish --self-contained --trim safe --aot -o out/portable-aot
z42 publish --framework-dependent --aot -o out/shared
```

框架依赖发布只分析私有依赖闭包，报告中 `scope` 为 `private`。当前私有包没有成员裁剪资格，省略量为零。已安装的共享库由运行时维护。执行模式和原生侧车的约束见[桌面发布设置](z42-toml.md#桌面发布设置)。

自包含发布需要目标 RID 的嵌入式 apphost 和配套标准库。通过工程的 `[build]` 钩子登记这些产物，或把宿主与标准库目录分别传给 `Z42_EMBED_APPHOST` 和 `Z42_EMBED_LIBS`。使用 `[platform.desktop] link = "dynamic"` 时，还须通过钩子或 `Z42_EMBED_DYLIB` 提供运行时动态库。

先执行 `z42 publish --self-contained --trim report`。发布器将一行 JSON 写到标准输出，列出标准库原始字节数、候选字节数、实际省略字节数及每个包的保留原因。候选值不含宿主、运行时和私有包，也不代表最终安装包的缩减比例。核对[动态入口与保留清单](z42-toml.md#标准库裁剪)后用 `--trim safe` 发布。若要恢复完整标准库，用 `--trim off` 重新发布。

复用发布目录时，工具会移除自己登记过、当前不再需要且内容未被修改的文件。
未登记的文件与用户修改过的文件会保留。托管依赖只发布应用主包 DEPS 可达且已位于 dist 的包；共用 dist 中的其他应用与无关 `.zbin` 不会被带走或阻断发布。可达包损坏仍会报错。indexed 输入的散装字节码随主包和依赖一起发布；dist 中 native 库仍按原生库文件名规则携带。
多个项目共用目录时，相同依赖内容可以共享；覆盖另一个项目仍登记使用的不同内容会报 `conflicting deployment payload`，且不写入该批复制文件。请分开输出目录，或先让其他项目移除该依赖并重新构建/发布以解除归属。
发布先为应用主包、侧车与选中依赖构建复制计划，并检查源文件内容和其他项目归属冲突；校验失败时不替换已有发布产物。该预检不锁定文件系统，也不保证回滚之后发生的 I/O 或签名失败。
清单不再需要运行旋钮、应用属性和 SDK probing 时，构建会移除之前生成的运行侧车，发布目录也会清除其已登记副本。用户手写的运行侧车会保留。

## `z42 export --rid <rid> [options] [<manifest>]`

### 选择 IDE 和目标平台

`--rid` 指定运行目标，`--ide` 选择开发入口。省略 `--ide` 时按 RID 导出平台工程。原生 IDE 选项会先校验目标组合，导出时不会启动 IDE 或执行 CMake 配置。

| IDE 入口 | 目标 | 工程与调试 |
|---|---|---|
| `vscode` | 本机桌面 | 源码工作区，F5 使用 Z42 扩展调试脚本 |
| `vscode` | `browser-wasm` | 预览任务，Chrome 或 Edge 调试 Web 宿主 |
| `vscode` | Android、iOS | 编辑源码、构建脚本和导出宿主。Android 可调用 Gradle 和 adb，iOS 运行及发布任务只在 macOS 提供 |
| `vscode` | 其他桌面 RID | 构建、导出和发布，无本机运行和调试配置 |
| `visual-studio` | `windows-x64` | 打开 CMake 目录或通过预设生成解决方案，启动项目为 `app` |
| `cmake` | 桌面 | 可在 CLion 等支持 CMake 的 IDE 中打开 |
| `xcode` | `macos-arm64` | CMake 预设生成带 `app` Scheme 的 Xcode 工程 |
| `xcode` | `ios-arm64`、`iossim-arm64` | 直接生成 Xcode 工程，使用 Xcode 配置签名和调试宿主 |
| `android-studio` | Android | 打开 Gradle 工程，使用 Android Studio 调试 Kotlin 和 JNI |

iOS 可以在其他编辑器中编写和构建脚本。部署需要 macOS 上的 Xcode 工具链、目标 SDK 以及模拟器或已配置签名的设备。命令行通过 `xcodebuild` 和 `xcrun` 调用这些工具。iOS 模拟器没有发布任务。

### VS Code 工作区

```sh
z42 export --ide vscode -o editor
code editor/z42.code-workspace
```

工作区引用原始源码，推荐安装 `z42.z42-lang` 扩展。导出时无需编译、安装目标平台 SDK 或启动编辑器。省略 `--rid` 时使用本机，默认写入 Debug 输出目录的 `ide/<rid>/`。再次导出会保留手工修改的工作区文件。

任务通过 PATH 中的 `z42` 执行。库工程只提供构建任务。可执行工程根据上表生成任务，使用和命令行相同的 [启动设置](z42-toml.md)。例如下面的配置分别设置桌面调试参数、浏览器预览端口和移动设备。

```toml
[run.windows-x64]
args = ["sample.txt"]

[run.browser-wasm]
port = 8088

[run.android-arm64]
device = "emulator-5554"

[run.iossim-arm64]
device = "booted"
```

```sh
z42 export --ide vscode --rid browser-wasm -o editor-web
code editor-web/z42.code-workspace
```

在运行和调试面板中选择 Chrome 或 Edge，按 F5。预览任务输出本地地址后浏览器会打开页面。结束调试后可以用“终止任务”停止预览。端口为 0 时地址由系统分配，工作区只生成运行任务供手动打开预览，不生成浏览器启动项。浏览器调试针对 JavaScript 和浏览器可见的 Wasm，尚不支持 Z42 脚本断点。

本机桌面 F5 先构建，再由扩展调试 Debug 包。工作区会记录桌面调试参数或预览端口，修改清单后需重新导出。运行任务每次读取清单。可在工作区调整 `settings`、`tasks` 和 `launch`。桌面 CMake 的本机设置可以放在 `CMakeUserPresets.json` 中。移动端用 [平台配置](platform-manifest.md) 设置应用标识、最低 SDK、链接方式等。原生调试器可调试宿主代码。自定义嵌入式设备还需要独立的目标工具链和调试适配器，目前没有通用板卡烧录或远程调试任务。

### 桌面原生 IDE 工程

在 Windows 上安装 Visual Studio 2022 的 C++ 桌面开发工具和 CMake 3.21 或更高版本。运行以下命令后，可以打开 `out/vs2022/z42_host.sln`。

```sh
z42 export --ide visual-studio --rid windows-x64 -o desktop
cd desktop
cmake --preset vs2022
cmake --build --preset vs2022-debug
```

macOS 桌面使用 `macos-arm64`，在导出目录执行 `cmake --preset xcode` 和 `cmake --build --preset xcode-debug`。也可以在各桌面平台使用通用的 `debug` 或 `release` 预设。CMake 管理原生宿主，宿主运行时需要在 PATH 中找到 `z42`。修改脚本后需重新导出载荷，CMake 的构建配置只控制原生代码，脚本调试信息由导出时的 `--debug` 控制。

### 平台工程

生成可编辑的 CMake、Xcode、Gradle 或 Web 工程。`--rid` **必给**。目标是工作区时同 `publish`，
取 `default_members` 选中的那一个成员。

| 旗标 | 作用 |
|---|---|
| `--rid <rid>` | `host` / 桌面 RID / `ios-*` / `iossim-*` / `android-*` / `browser-wasm` |
| `--output <dir>` | 覆盖 `[platform.*].export_dir`，支持 `-o`。默认清单所在目录下的 `projects/<rid>/` |
| `--sdk-ver <ver>` | 指定移动端或 Web 所用的平台 SDK 版本 |
| `--skeleton` | 仅生成 Android 或 iOS 工程骨架，不能与 `--bin` 或 `--no-build` 同用 |
| `--bundle-id <id>` | iOS `CFBundleIdentifier`（仅 ios） |
| `--app-id <id>` | Android application ID（仅 android） |
| `--entry <Type.Method>` | wasm 入口点，如 `Hello.Main`（仅 wasm） |
| `--debug` | 导出带源码位置的 Debug Packed 应用，默认使用 Release。不能与 `--skeleton` 同用 |
| `--no-build` | 复用所选配置的 Packed 包。默认 Debug 布局使用 `dist/packed/`，Release 或显式 `pack = true` 使用 `dist/` |
| `--no-install` | 只使用本机已有的 Wasm 组件。组件缺失时生成可离线编辑的工程骨架（仅 wasm） |
| `--base-url <url>` | 下载 Wasm 组件所用的发行索引根地址（仅 wasm） |

桌面导出的 CMake 工程使用本机 SDK，`payload/` 只带应用包、可选的运行配置和私有依赖。Web、Android、iOS 的应用宿主需要独立加载脚本包。生成时从应用的依赖记录逐层查找，先查应用包所在目录，再查目标 SDK 的 `libs/`，并包含启动必需的 `z42.core.zbin`。运行和发布缺少依赖会报错。Web 离线导出缺少 SDK 时可以先生成工程，安装组件后需再次导出。

重复生成到同一目录时，`.z42-platform-*` 文件记录上次复制的脚本包和运行配置。移除依赖或切换入口后，工具只会清理已登记、内容未变且本次不再需要的文件。未登记的旧版输出和手动修改的过期文件会保留。Web 预览只加载当前 `libs/files.json` 列出的依赖。若要从旧版迁移到内容完全可控的发布目录，请首次发布到空目录。

桌面和移动端首次导出要求空目录。再次导出时，`.z42-project` 标记必须匹配应用名和 RID。旧标记缺少应用名时，请先导出到新目录再迁移改动。工具根据 `.z42-templates-*` 的记录更新未改动的模板，保留手改文件。完整工程不能降级为骨架。再次导出 Web 工程时，工具根据 `.z42-web-project` 分别检查 `index.html`、`index.js` 和链接脚本。未修改的文件随标题、入口和运行配置更新。手改过的文件和没有生成记录的旧文件会保留，缺少的文件会重新生成。想恢复一个文件的自动更新，可以先把该文件移到工程外备份，再次导出。请保留工程标记，发布命令会检查该标记，避免覆盖编辑中的文件。

CLI 旗标覆盖清单里 `[platform.ios]` / `[platform.android]` / `[platform.wasm]` 的同名字段；
必填项两处都没有就报错：

```console
$ z42 export --rid ios-arm64
z42 export ios: bundle_id required — add [platform.ios] bundle_id in ./z42.toml or pass --bundle-id
```

桌面导出生成 CMake 与 C++ 启动程序，运行需要 PATH 中的 z42。可用 `--bin` 和 `-p` 选择目标。移动端可用 `--skeleton` 只生成工程骨架。iOS 和 Android 的平台组件由 `z42 workload install` 安装。

浏览器导出默认选用当前 SDK 对应的 Wasm workload 和运行时，可用 `--sdk-ver` 指定版本。
缺少组件时会自动下载，安装失败时导出报错。仅需工程骨架时用 `--no-install`。
`--debug` 保留应用脚本行号。要启用浏览器断点，在导出目录运行 `node link/link.mjs <native目录> z42.wasm --debugger`。所有组合共用 `native/libz42.a` 和压缩组件。`--debugger` 额外链接同级的 `libz42_debugger.a`，可同时指定 `--profiler`。可加 `--interp` 登记独立解释器归档，或加 `--emcc` 使用已激活的 emsdk 从 C 入口生成模块。运行时与归档应来自相同版本的 SDK。

导出结果可用 [`z42d serve`](cli-z42c-z42b.md#z42d-serve-directory) 本地预览。

## `z42 package pack|inspect|unpack`

每个 `package` 子命令最多接受一个位置参数，用来指定输入。写入归档的 `pack`、`unpack`、`extract` 和 `source` 需要用 `-o` 或 `--output` 指定输出文件或目录。`restore` 仅在部署到目标目录时需要输出选项。

对于没有原生文件的普通类库，先构建，再把工程清单路径交给打包命令。

```sh
z42 build graphics/z42.toml --release
z42 package pack graphics/z42.toml --dry-run
z42 package pack graphics/z42.toml -o graphics.zpkg
z42 package inspect graphics.zpkg --files --verbose
```

`pack --dry-run` 在内存中生成归档，显示压缩后字节数、每个文件的原始字节数、来源到包内路径的映射和最终清单。
预览无需 `-o`，即使提供输出路径和 `--replace` 也不会写入文件。
`inspect --files` 列出归档内所有文件的字节数和路径，包括清单与资源目录中的文件。
加上 `--verbose` 可同时核对归档大小和清单。打包来源路径只在本地预览中显示。

命令按工程的 Release 配置定位已构建的类库，校验名称和版本，在包内生成一份
`z42.toml`。编译库在包内使用 `.zbin`，原构建文件保持不变。若有同名调试符号，
构建标识必须匹配。Indexed 库只携带索引引用的 `.zbc`。更新源码后请先重新构建。

**工程打包**时可以在已有的工程清单里直接写 `[package.managed]`、`[package.native.<os-arch>]`、
`[package.resources]` 和 `[package.source]`。包名和版本从 `[project]` 继承。
省略 `[package.managed]` 时只选当前库的 Release 产物。无需填写 `from` 或构建目录。
只想改变包内目录时，使用以下配置。它将本库、匹配的符号和 Indexed 成员一起放到 `lib/` 下。

```toml
[package.managed]
to = "lib/"
```

已有专用产物目录时，可以在工程或独立打包目录中指定来源。下面的配置将 `dist/` 中的托管文件放到包内的 `lib/`。

```toml
[package.managed]
from = "dist/"
to = "lib/"
```

`from` 相对清单所在目录，省略 `to` 时保留来源目录。两个目录都必须以 `/` 结束。
目录选择会收录第一层的所有非隐藏 `.zbin`、`.zsym` 和 `.zbc`，以及 Indexed 库引用的子目录成员。
显式指定的目录不存在或没有托管文件时会报错。多个工程共用输出目录时，建议省略 `from` 以免收录其他库。
若要逐项选择，用 `files` 替换目录选项，不能混用。
`files` 里的字符串相对工程清单所在目录，默认沿用原路径。
工程不自动扫描其他目录，含构建用 `[native.<名称>]` 的工程需明确指定分发的原生文件。

**独立目录打包**时，给 `pack` 传入目录路径。例如 `stage/z42.toml` 的内容如下。

```toml
[package]
name = "graphics"
version = "1.0.0"

[package.managed]
files = ["lib/graphics.zbin", "lib/graphics.zsym"]

[package.native.linux-x64]
files = ["native/linux-x64/libgraphics.so"]

[package.resources]
images = ["icons/"]
```

路径相对于暂存目录，按原路径入包。目录名可自选，只有根清单固定为 `z42.toml`。
托管库和 Native 文件逐项列出，资源可列单个文件或以 `/` 结尾的目录，递归收录目录内的文件。
不支持通配符。按上述相对路径准备文件时，目录如下。

```text
stage/
  z42.toml
  lib/graphics.zbin
  lib/graphics.zsym
  native/linux-x64/libgraphics.so
  icons/logo.png
```

```sh
z42 package pack stage -o graphics.zpkg
z42 package inspect graphics.zpkg --verbose
z42 package unpack graphics.zpkg -o extracted
id=$(z42 package add graphics.zpkg)
z42 package restore "$id" -o host --rid linux-x64
```

`unpack` 得到 `extracted/icons/logo.png`。桌面部署得到 `host/payload/graphics.zbin`、
`host/payload/graphics.zsym`、`host/payload/native/libgraphics.so` 和
`host/payload/resources/images/icons/logo.png`。其他平台见下方的部署表。

如果工程中的目录和归档不同，可以将路径字符串替换为 `{ from, to }`。下面的写法产生同样的包内布局。

```toml
[package]
name = "graphics"
version = "1.0.0"

[package.managed]
files = [
    { from = "dist/graphics.zbin", to = "lib/graphics.zbin" },
    { from = "dist/graphics.zsym", to = "lib/graphics.zsym" }
]

[package.native.linux-x64]
files = [{ from = "build/libgraphics.so", to = "native/linux-x64/libgraphics.so" }]

[package.resources]
images = [{ from = "assets/icons/", to = "icons/" }]
```

`from` 相对打包目录，`to` 相对包根目录，两者都不能向上跳转。资源目录两端都要以 `/` 结尾。
同一目标不能对应多个来源。打包时只将目标路径写入包内清单，工程里的原文件保持不变。

`pack` 生成 TAR + Zstd 分发包，`inspect` 校验并输出角色、包名、版本，加 `--verbose` 还会显示归档字节数和原始清单。`unpack` 写入新目录。
输出目录必须尚不存在。只有显式使用 `pack --replace` 才可替换已有归档。解压后的 Tar 上限为 256 MiB。三个命令都不下载依赖或执行构建。
`.zpkg` 是分发归档，解包后可运行带入口的 `.zbin`。

独立打包目录可以只写 `[package]` 的 `name` 和 `version`。
未配置的区段分别按下表发现文件，显式配置覆盖整个对应区段。最终清单会列出实际选取的路径。

| 省略的区段 | 默认目录 | 选取规则 |
|---|---|---|
| `package.managed` | `lib/` | 直接子文件中的 `.zbin`、`.zbc`、`.zsym` 和索引引用的子目录成员 |
| `package.native` | `native/<os-arch>/` | 各平台目录中的直接子文件 |
| `package.resources` | `resources/<组>/` | 每个组递归收录，部署时只保留一层 `resources/<组>/` |

普通库省略 `role` 时按 `library` 处理。`package.managed.files` 逐项列出编译文件、发布用 `.zbc`
和可选的 `.zsym`，只收录声明的文件及资源目录。库分发清单不接受 `[dependencies]`。
系统组件使用 `[package].role` 指明 `runtime`、`workload` 或 `editor`，
打包时收录暂存目录的全部文件，请使用专用暂存目录。
对于已组装的组件目录，`pack` 也可直接读取声明角色的 `manifest.toml`，
在包内统一写作 `z42.toml`，保留原目录。SDK 首次安装仍使用 tar.gz 或 zip。
普通 `unpack` 保留包内布局。指定 `--role` 后先校验角色再按组件安装布局解包，
Runtime 和 Workload 恢复 `manifest.toml`，编辑器扩展只提取扩展内容。

```sh
z42 package pack runtime-dir -o runtime.zpkg --replace
z42 package unpack runtime.zpkg -o installed-runtime --role runtime
z42 package pack workload-dir -o workload.zpkg --replace
z42 package unpack workload.zpkg -o installed-workload --role workload
```

## `z42 package add|list|verify|tree|extract|source|remove|prune`

`add` 接受本地库分发包或 HTTP(S) 地址，包括 GitHub Release 的附件链接。
远程下载必须用 `--sha256` 指定来自可信发布者的 64 位十六进制摘要。本地文件也可指定摘要。
校验通过后命令输出包的 SHA-256。缓存位于用户缓存根下的 `packages/`，可通过 `Z42_CACHE_DIR` 指定缓存根。

```sh
id=$(z42 package add graphics.zpkg)
z42 package list
z42 package verify "$id"
z42 package tree "$id"
z42 package extract "$id" -o offline-copy
z42 package remove "$id"
z42 package prune
```

`list` 显示名称、版本和完整摘要。同名同版本、内容不同的包可以共存。
`verify` 离线校验摘要、归档和托管依赖，不写入恢复目录，也不选择平台。查找依赖库时跳过损坏的缓存并报告摘要，直接指定损坏的摘要会失败。
`tree` 使用相同的离线解析规则，以缩进显示每个托管库的依赖。外部库标出提供它的包名、版本和 SHA-256，
SDK 库标为 `[SDK]`，已展开的库再次出现时标为 `(already shown)`。纯资源包只显示根包。
解析失败时命令返回非零状态。若多个缓存包提供同一个所需库，错误信息列出依赖链和各候选包的完整身份。
`extract` 离线解包，`extract` 和 `source` 都要求目标目录尚不存在。

`remove` 删除指定归档，并清理其恢复目录中有部署记录且内容未改动的文件。
`prune` 对已失去归档的恢复目录执行相同清理。两者均保留用户改动、额外文件和外部 Workload 输出。

`source` 接受已缓存包的摘要，按包内 `[package.source]` 下载。也可直接提供 HTTP(S) 地址，无需先获取分发包。

```sh
z42 package source "$git_url" -o graphics-src --rev "$commit"
z42 package source "$archive_url" -o graphics-copy --sha256 "$digest"
```

Git 仓库需要安装 Git 并提供完整的 40 位提交号。ZIP 或 tar.gz 需要 64 位 SHA-256，
校验通过后按原目录结构解压。下载不会自动执行构建。确认源码后，工程可用
`graphics = { source = "../graphics-src" }` 引用含工程清单的目录。

## `z42 package restore`

只传摘要时，`z42 package restore "$id"` 将托管库闭包恢复到用户缓存中的
`packages/restored/<摘要>/`，输出编译器的库搜索目录。按库内部名称恢复文件，
通过构建标识匹配 `.zsym`，保留 Indexed 主文件所引用的成员路径。仅有资源的包可直接走目标部署。

指定输出目录时，向已有的 Workload 项目或新目录部署缓存中的库。命令读取 `add` 输出的完整 SHA-256，
按 `--rid` 确定布局，始终离线运行。交叉发布需提供目标信息。

```sh
z42 package restore "$id" -o host --rid linux-x64 --libc glibc --libc-version 2.31
z42 package restore "$id" -o android-project --rid android-arm64
```

工程清单的 `[dependencies]` 仍可使用 `zpkg`、`source` 或 `zbin`。打包工程时只选取本库的发布文件。
恢复和校验从每个托管库的 `DEPS` 读取所需库名。先找同包库和 SDK 的 `libs/`，再按库内部名称查找缓存归档，
递归处理找到的库。包名和归档内的文件名都可以与库名不同。部署时一并处理这些归档的资源和原生文件。

`DEPS` 没有版本和下载地址。缺少库时先用 `package add` 缓存提供该库的包。
多个归档提供同一个所需库时，移除多余归档或用独立的 `Z42_CACHE_DIR`。
缺库和歧义都会在写入目标前报错。纯资源包没有托管引用，需要单独部署。

`[package.native.<os-arch>]` 的候选整组选取。指定了 `abi`、`libc` 的候选要求
`--abi`、`--libc` 匹配，`min_os` 和 `min_libc` 需要 `--os-version` 和 `--libc-version`
达到相应下限。版本逐段比较，2.10 高于 2.9。仅选择各项约束都不弱于其余匹配项的唯一候选。
未声明 Native 的包无需提供这些信息。

| 目标 | 托管文件 | 资源组 | Native 文件 |
|---|---|---|---|
| 桌面 CMake 项目 | `payload/` | `payload/resources/<组>/` | `payload/native/` |
| Android 项目 | `app/src/main/assets/` | `app/src/main/assets/resources/<组>/` | `app/src/main/jniLibs/<ABI>/` |
| iOS 应用源目录 | `libs/` | `libs/resources/<组>/` | `libs/native/` |
| 浏览器输出目录 | `libs/` | `resources/<组>/` | `libs/native/` |

托管库按内部名称部署，资源保留相对路径。Native 文件使用文件名，目标重名会报错。
重复运行会清理上次部署后未被修改的过期文件，保留用户修改。
此命令部署文件，不执行构建脚本、链接原生代码或修改工程清单。

## `z42 toolchain install|doctor|list|path|uninstall`

管理 `browser-wasm` 的 C 链接工具。普通 Web 运行和发布使用预链接的模块，不触发安装。自定义静态链接可选用 emsdk 4.0.15 对应的官方 Emscripten 二进制包，其中包含 LLVM、Binaryen 和 sysroot。宿主需有 Node.js、Python 3、tar，在线安装还需 curl。Linux 使用 sha256sum，macOS 使用 shasum，Windows 使用 certutil。

```sh
z42 toolchain install --rid browser-wasm --backend emscripten
z42 toolchain doctor
z42 toolchain list
z42 toolchain path
z42 toolchain uninstall
```

- 当前支持 Linux 和 macOS 的 x64、arm64 以及 Windows x64。按宿主选择文件，目标 RID 默认 `browser-wasm`。版本由启动器固定，`--tool-version 4.0.15` 可显式校验。其他版本会报错。
- 安装时可用 `--base-url` 指定具有官方目录结构的 HTTPS 镜像，或用 `--from <文件>` 完全离线安装。两者互斥。安装先校验大小和 SHA-256，在同级临时目录解包并试链接，成功后再移入 `<SDK>/toolchains/emscripten/4.0.15/<宿主 RID>/`。重复安装会检查并复用现有版本。
- `doctor` 按下述链接顺序检查工具版本、sysroot 和 C 到 Wasm 的实际链接。`list` 列出当前宿主和版本的托管安装，`path` 输出其绝对路径。卸载只清理带有匹配安装标记的当前版本，保留外部 emsdk。
- 导出工程中的 `node link/link.mjs … --emcc` 优先使用 `Z42_EMSCRIPTEN_ROOT` 指定的工具包，其次保留已激活的 emsdk，随后查找 `Z42_HOME` 或用户目录下 `.z42` 的托管版本，最后查找系统 emcc。使用自定义 SDK 位置时可将 `z42 toolchain path` 的结果设为 `Z42_EMSCRIPTEN_ROOT`。

## `z42 workload install|list|uninstall`

安装 / 列出 / 卸载平台与能力 workload。workload 名：`ios` / `android` / `wasm` / `desktop` /
`dev`。

`z42 workload install <workload>`：

| 旗标 | 作用 |
|---|---|
| `--from <dir>` | 本地工具包目录（省略则走网络安装） |
| `--runtime <dir>` | 本地运行时包目录 |
| `--base-url <url>` | 网络安装的 manifest 根（默认 GitHub releases） |
| `--version <ver>` | 版本（默认取自包 manifest；网络安装**必给**） |
| `--rid <rid>` | 运行时 RID（默认取自运行时目录名） |

`z42 workload uninstall <workload> [--version <ver>]`——`--version` 省略时卸载全部版本。

`z42 workload list` 每行一个 `<wl>  (<ver>)`；一个都没装时：

```console
$ z42 workload list
(no workloads installed)
```

安装落位：工具部分进 `<SDK 根>/runtimes/<ver>/workloads/<wl>/`，平台运行时包进
`<SDK 根>/runtimes/<rid>/<ver>/`（两者分开，同一份工具可配多个 RID 的运行时）。

## `z42 --version`

`--version` / `-V` 输出版本后退出。`z42 version` 也是可用的写法。输出格式为
`z42 <version> (<rid>, <build-date>)`。

```console
$ z42 --version
z42 0.6.0 (macos-arm64, 2026-09-17)
```

数据来自 SDK 根目录的 `manifest.toml`；从源码树直接组装、没有该文件的 SDK 打印
`z42 (dev build)`。

## `z42 --help`

`--help` / `-h` 输出当前命令的用法与选项。使用 `z42 --help` 查看所有命令，使用
`z42 <命令> --help` 查看指定命令。`z42 help [<命令>]` 提供相同的入口。
