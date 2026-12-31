# launcher：`z42` 命令怎么落到进程上

> 代码：`src/toolchain/launcher/src/`、`src/toolchain/workload/desktop/platform/apphost/src/`
>
> 命令与旗标怎么敲 → [工具链参考](https://z42-lang.github.io/z42/reference/toolchain/index.html)。

`z42` 是用户唯一敲的那个命令，但它几乎不干活：它是一个原生 stub 加一个 z42 程序，
负责**找到 z42vm、认出动词、把活派给 z42c / z42b / z42i，或者自己起一个子进程跑 app**。
**改命令面、改 SDK 目录布局、查「为什么跑到了另一个 z42vm」时读这页。**

## 两层结构

bootstrap 约束定了分界线：没有 VM 就跑不了 z42 代码，所以「找 VM、给 VM」这个最小核必须原生，
除此之外全部逻辑用 z42 写。

```
z42（apphost，Rust）
  │  探测 z42vm，payload 指向 programs/launcher/launcher.zpkg
  ▼
z42vm programs/launcher/launcher.zpkg -- <用户 argv 原样>
  │  解析动词 / 读 SDK 布局
  ▼
转发给 bin/z42c · programs/z42b · programs/z42i，或 spawn z42vm 跑用户 app
```

`z42` 与 per-app 的 apphost（`./xtask` 这类）**是同一个 stub、同一套解析逻辑**，只是内嵌的 payload
路径不同。stub 内嵌一段固定占位区：32 字节 MAGIC sentinel + 992 字节 payload（共 1024）；
patch 时按 MAGIC 定位，把 payload 覆写成「相对 exe 自身目录的 zpkg 路径 + NUL」。
patch 机制与 macOS 重签名见[部署模型](deployment-model.md)。

## SDK 目录布局

```
<SDK 根>/
├── z42                     # apphost；payload → programs/launcher/launcher.zpkg
├── bin/
│   ├── z42vm               # VM 主进程
│   ├── z42c                # apphost → programs/z42c/z42c.driver.zpkg
│   ├── z42b                # apphost → programs/z42b/z42.builder.zpkg
│   ├── z42d                # apphost → programs/z42d/z42.devtools.zpkg
│   └── z42i                # apphost → programs/z42i/z42.interactive.zpkg
├── libs/                   # stdlib
├── programs/distribution/ # launcher 与 z42d 共用的发行资产客户端
├── programs/<tool>/        # 各工具的 zpkg 与其同址兄弟包
├── native/                 # stdlib native 扩展动态库（libz42_compression.*，z42vm 启动时 dlopen）；嵌入件在 runtime 包
├── manifest.toml           # [package] version / rid / build-date + [contents] 清单
├── install.toml            # 安装脚本写的 version / rid / sha256
├── cache/                  # 单文件运行等的缓存根
└── runtimes/<ver>/workloads/<wl>/   # z42 workload install 装入的 workload
```

`z42` 在根而不在 `bin/`：它是包的统一入口，`bin/` 留给工具与 VM。
两处都进 PATH，于是 `z42`、`z42c`、`z42vm` 都能直接敲。

launcher 自己解析 SDK 根的顺序是 `$Z42_HOME` > 从 apphost 注入的 `$Z42_PORTABLE_VM` 反推 >
`$HOME/.z42`（Windows 回退 `%USERPROFILE%`）——与 apphost 和安装脚本同一顺序。

SDK 的安装与更新由安装脚本负责，launcher 不做自更新、也不管理多个运行时版本。

## z42vm 探测：所有原生入口共用一套

apphost 启动做两步。

**第一步 `ensure_portable_vm`（SDK 同址引导）**：若 `$Z42_PORTABLE_VM` 未设，且 exe 同址有 vm ——
`{exe_dir}/z42vm`（apphost 在 `bin/` 里，如 `bin/z42c`）或 `{exe_dir}/bin/z42vm`（apphost 在包根，
如 `z42`）—— 就把 `$Z42_PORTABLE_VM` 设成它。

为什么经环境变量而不是单开一档探测：① SDK 包里的工具必须用**自己那个包**的 vm，payload 与同包
`bin/z42vm` 的 zbc 版本必须配；② 环境变量会自动传给它 spawn 的子进程，于是 `z42` → launcher.zpkg
→ z42c/z42b 全链共用同一个 vm。exe 同址查找**只此一处**，范围收窄在 SDK 内部的程序上。

**第二步 `resolve_app_runtime`，most-local-wins：**

| 序 | 档 | 语义 |
|---|---|---|
| ① | `$Z42_PORTABLE_VM` | 显式钉死某个 vm（文件或其所在目录），也是上一步的载体 |
| ② | 从 exe 目录逐级上行的 `<d>/.z42` | 工程本地 SDK，必须压过任何全局设置 |
| ③ | `$Z42_HOME` | 用户显式指定的全局安装位置 |
| ④ | `$HOME/.z42` | 安装脚本的默认位置 |

每一档都当作 SDK 根用（`<root>/bin/z42vm` + `<root>/libs`）；全无 → 报错并列出已查路径、非零退出。
③ 必须排在 ④ 前面，否则装过默认位置之后 `$Z42_HOME` 就永远不生效。

角色分流全靠第一步有没有填上 ①：

- **`z42`**（包根，子 `bin/z42vm`）→ 命中 → 跑 `programs/launcher/launcher.zpkg`。
- **`bin/` 内的工具 apphost**（与 z42vm 同级）→ 命中 → 直接 `exec z42vm <自身 payload>`，
  **不经 launcher**；其包依赖经同址依赖搜索从 `programs/<tool>/` 解析、stdlib 从 `libs/`。
- **per-app apphost**（exe 近邻没有 vm）→ 不触发 → 落到 ② 的工程 `.z42`，venv 语义。

## 动词分派

命令树基于 `Std.Cli.Command` 声明式构建（`LauncherCommand`），`z42 [<cmd>] -h` 与 `-V/--version` 由同一套机制驱动。按执行归属分三类：

| 命令 | 谁实现 | 怎么到 |
|---|---|---|
| `version` / `help` / `<file>` 简写 | launcher 自己 | 路由前快捷处理（`help <cmd>` 改写为 `<cmd> --help`） |
| `package` | launcher 和 `Z42.Distribution` | `PackageCommand` 处理参数，分发库负责归档、源码下载、缓存与依赖解析，launcher 按目标布局部署 |
| `run` / `publish` / `export` / `workload` / `toolchain` | launcher 自己 | `LauncherCommand.Invoke` 绑定执行（`run` 与 `export` 的编译步骤、桌面端 `publish` 的 apphost 生成委派给 z42b） |
| `new` / `build` / `test` / `bench` / `clean` | **z42b** | `ForwardZ42bCommand`（透传参数）→ `_forwardZ42b`：`z42vm programs/z42b/z42.builder.zpkg -- <argv>`；launcher 不直连 `z42c` |
| `doc` | **z42d** | `ForwardZ42dCommand` → `_forwardZ42d`：`z42vm programs/z42d/z42.devtools.zpkg -- doc ...` |
| `repl` | **z42i** | `ReplCommand` → `_forwardRepl`：剥离 VM 级旗标后启动 `z42i`，另设 `ShareProcessGroup` |

简写 `z42 <app.zpkg|app.zbin|app.zbc|file.z42> [-- args]` 等价于 `z42 run <目标>`。

桌面端发布单个类库时，`_publishLibrary` 复用 `PackageArchive.Library` 收集主库、匹配的符号和 Indexed 成员。
它写出可直接引用的 `.zbin`，无需 apphost。工程模式的 `package pack` 将同一组文件和根清单编码成分发归档。

三点机制细节：

- **转发命令在 `LauncherCommand` 里使用 `[Argument(passthrough: true)]` 叶子命令登记**，连 `-h/--help` 在内的后续参数原样交给目标工具——避免命令面在两处各写一遍、各自漂移。
- **转发都显式传 `Z42_LIBS`**，指向 SDK 的 `libs/`。用单个目录而不是拼多段路径：Windows 上
  `:` 分隔会被盘符冒号截断。
- **`repl` 必须 `ShareProcessGroup`**：REPL 要驱动 tty，留在新建的后台进程组里拿不到控制终端
  （没有提示符、读 tty 触发 `SIGTTIN`）。`z42 repl -h` 由 `_forwardRepl` 合并打印 VM 级选项与 `z42i` 选项帮助。

`publish` 的桌面端转发多一步：apphost stub 的解析留在 launcher（它才管已装 workload），
解析结果经 `Z42_APPHOST_TEMPLATE` 传给 z42b，于是 z42b 的 publish 不含任何 runtime/workload 解析逻辑。桌面端允许 `publish_dir` 指向清单所在目录或其祖先目录（如仓库根），只要不与 `export_dir` 重合或落入 `export_dir` 内部。

⚠️ **转发桌面端 publish 的 argv 是按已校验字段重建的**（`_publishForwardArgv`）：新增桌面端 publish 旗标须同步在 `PublishCommand`（launcher 与 z42b 两处）及 `_publishForwardArgv` 登记。

`export` 经 `ManifestLoader.Load` 解析与审计清单（校验 `UnknownKeys` 并从 `ProjectManifest.Platform` 读平台字段），
缺省先调 `z42b build --rid <rid> --packed --quiet`（带 `--mode export` 供 `BuildHooks` 感知）保证导出的 `.zpkg` 与源码同步，`--no-build` 跳过构建直接复用已有产物。

## `z42 run`：目标构建与单遍解析

`run` 通过 `RunCommand` 的 `passthrough` 参数将原始参数交给 `launcher_run.z42` 做单遍扫参（保留 `-- <program args>` 严格截断）：
认 `--bin` / `--example` / `-p` / `--package` / `--rid` / `--no-build` / `--release` / `--mode` / `--config` / `--set`，
遇到 `--` 立即截断并把剩余参数全归程序，缺值或未识别的 `-*` 选项一律报退出码 2。

目标形态：

| 目标 | 做什么 |
|---|---|
| `<app.zpkg>` / `<app.zbin>` / `<app.zbc>` | 交给 VM 执行，需有入口（拒绝 `--bin` / `--example` / `--package` / `--release`） |
| 目录 / `z42.toml` / 不给目标（可选 `-p <member>`） | 定位清单 → 若带 `--example <name>`，经 `z42b test <manifest> --examples --name <name> --build-only --format json [--release]` 复用示例发现、父包构建与依赖同置，解析返回 JSON 里的 zpkg；否则先校验 `--bin` 再委派 `z42b build <manifest> --quiet [--release]`，按 `BuildLayout` 定位 dist → 跑产物 |
| `<file>.z42` | 合成清单 → 走上面同一条工程路径（支持 `--release`，拒绝 `--bin` / `--example` / `--package`） |

工程有多个 `[[exe]]` 目标时在构建前即校验 `--bin`（缺失或非法退出 2 并列出目标）；单目标工程传不匹配的 `--bin` 同样拒绝。
`-p` / `--package` 通过 `WorkspacePlan.PlanLayout` 按成员名或相对工作区目录定位目标清单。

### 单文件运行：合成清单

`z42 run hello.z42` **不另写一条单文件编译路径**，而是在缓存目录里合成一份最小清单，
之后完全复用工程构建路径——增量缓存、入口检测、运行配置侧车、`--release` / `--mode` / `--set` / `--config`
透传全部照旧。语义一致由构造保证，而不是靠测试去追平两套实现。

缓存目录：`<缓存根>/run/<源文件绝对路径的 SHA-256>/`。缓存根由 `Z42_CACHE_DIR` 覆盖，
**缺省是用户级缓存目录**（Windows `%LOCALAPPDATA%\z42\cache`；其他 `$XDG_CACHE_HOME/z42`
或 `$HOME/.cache/z42`）—— **不是 SDK 安装目录**：安装位常只读/需提权，多用户共享时缓存会串，
而且分发目录不该被运行期状态污染。
门在 `xtask package sdk --verify` 的单文件冒烟里，两段判据：SDK 根下不得有 `cache/`，且用户级目录下
**真的**有 `cache/run/<sha>/`（少后一段，「SDK 干净」也可能只是缓存整个没写成）。按**路径**而不是内容取哈希——同一文件反复改仍落同一条目，增量才生效。
清单每次重写，避免用户移动文件后清单陈旧。

🔴 **源文件绝不复制进缓存目录**：复制后所有诊断的位置都会指向缓存路径，读者回不到自己的文件。
清单里 `include` 的是源文件**绝对路径**，诊断呈现再由 z42c 相对化。

合成出的清单只有两段：

```toml
[project]
name = "<文件名规范化>"   # 小写，非 [a-z0-9._-] 换 -，首字符非字母数字则前置 z
version = "0.0.0"
kind = "exe"
pack = true

[sources]
include = ["<源文件绝对路径>"]
```

**没有 `[dependencies]` 段**（`_synthSingleFileManifest`）。这正是单文件模式只能用到 stdlib 的
「那一半」的原因：跨包命名空间在编译期过得去、运行期抛 `MissingSymbolException`。要声明依赖就得
建工程。缓存条目目前只增不减，清理靠手工删 `run/` 目录。

## 运行配置：两条独立通道

launcher 自己不解析旋钮，只负责把两个文件路径交给 z42vm，由 VM 按
[五层优先级链](../runtime/runtime-settings.md)归并：

- `--config <file>` → `Z42_CONFIG`，**用户配置层**。
- `<app>.runtimeconfig.toml`（与 app 同目录、同 stem）→ `Z42_APP_CONFIG`，**应用侧车层**。
  这个侧车由 `z42c build` 从清单的 `[profile.*]` 烤出，随产物分发。
- `--mode` 直接变成 z42vm 的 `--mode`；`--set k=v` 可重复，**原样透传**——
  key 合法性与类型诊断全归 z42vm，旋钮登记表在那边。

两者是**独立通道、逐 key 叠加、用户层赢**：用户 `export Z42_CONFIG=my.toml` 不会整份丢掉应用自带的
其余配置。per-app apphost 走的是自己的侧车发现（同目录同 stem），不经 launcher。

## 代码地图

| 组件 | 位置 |
|---|---|
| SDK 布局解析、`version`、公共数组辅助 | `src/toolchain/launcher/src/launcher.z42` |
| `run` 参数解析、`-p` 成员选取、`--example` 构建、单文件清单合成与 VM 启动 | `src/toolchain/launcher/src/launcher_run.z42` |
| 命令树、dispatch、三个转发函数 | `src/toolchain/launcher/src/launcher_cli.z42` |
| `export` 入口、`publish` 转发、apphost stub 解析、清单/产物定位 | `src/toolchain/launcher/src/launcher_export.z42` |
| `workload install/list/uninstall` | `src/toolchain/launcher/src/launcher_workload.z42` |
| `release-index.json` 读取、下载校验、解包 | `src/toolchain/distribution/` |
| apphost stub（MAGIC 占位区、运行时探测、exec） | `src/toolchain/workload/desktop/platform/apphost/src/{main.rs,hostrun.rs}` |

## 边界与限制

- **launcher 不做版本管理**：不选运行时版本、不自更新，SDK 单版本由安装脚本装/更新。
- **MAGIC 字符串有三处副本**（Rust stub 是权威，z42b 内联 patcher、desktop workload 的 patcher
  各一份），改它要三处同步。
- **publish 旗标必须逐个手工转发**，见上。
- **单文件清单无依赖段**，见上。
