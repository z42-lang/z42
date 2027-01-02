# 桌面应用部署模型

> 代码：`src/toolchain/builder/src/builder_publish.z42`、`src/toolchain/workload/desktop/`
>
> `[platform.desktop]` 有哪些键 → [`z42.toml` 参考](https://z42-lang.github.io/z42/reference/toolchain/z42-toml.html)；
> 谁产出这些形态 → [平台发布与导出](platform-export.md)。

发布器分别决定运行时供给、链接、宿主、文件布局、裁剪、预编译和执行模式。应用包始终携带运行时所需的元数据。

## 发布选项

| 轴 | 取值 | 决定什么 |
|---|---|---|
| **A 运行时供给** | `shared` / `self-contained` | z42vm + stdlib 来自目标机已装的 SDK，还是随 app 打包 |
| **B 运行时链接**（仅 A=self-contained） | `static` / `dynamic` | libz42 静态链入 exe，还是旁挂共享库 |
| **C 宿主形态** | `zpkg` / `apphost` | 裸 zpkg（经 launcher 跑）还是原生启动器 exe |
| **D 文件合并** | `loose` / `single-file` | 目录多文件，还是单个物理文件 |
| **E 执行模式** | `full-interp` / `full-jit` / `full-aot` / `aot-jit` / `aot-interp` | 运行时可使用哪些引擎 |
| 类库裁剪 | `off` / `report` / `safe` / `strict` | 哪些受发布器管理的包和成员可以省略 |
| 预编译 | `publish.aot.enabled` | 是否为最终包生成本机镜像 |

### A — 运行时供给

- **`shared`（默认）**：目标机装了 z42 SDK。apphost 按[探测顺序](launcher.md#z42vm-探测所有原生入口共用一套)
  找到外部 `z42vm`，以子进程启动它并等待（同时设 `Z42_LIBS`），转发其退出码；stdlib 从 SDK 的 `libs/` 解析。部署体积最小。
- **`self-contained`**：z42 运行时随 app 打包，目标机无需装 z42。经 `z42 publish --self-contained` 产出，
  **in-process 运行**（`z42_host_run_app`），不 spawn 外部 vm。

两者的产物是**两个不同的原生程序**，不是同一个 stub 的两种配置：

| | shared | self-contained |
|---|---|---|
| exe 来自 | apphost **stub** + patch 内嵌路径 | 预编好的 **embed apphost**，直接拷 |
| exe 怎么找 app | 内嵌的「相对自身目录的 zpkg 路径」 | 固定名 `app.zbin`（与 exe 同目录） |
| stdlib | 目标机 SDK 的 `libs/` | 随包的 `libs/` |
| 怎么跑 app | 子进程跑 `z42vm <zpkg>` 并等待，转发退出码（子进程被信号杀死时为 1） | 进程内调 `z42_host_run_app` |

本机动态发布默认取同一 SDK 的 `bin/apphost-embed`、`native/`、`libs/`。运行时和标准库随应用目录部署，操作系统依赖仍由目标系统提供。
开发流也可经工程 `[build] hooks` 现场产出（注册 `embed-apphost-<link>` / `embed-libs` /
`embed-dylib` 三类 Output；z42b 此时传 `Target.Mode = "publish-self-contained"`，hook 据此只在需要时才编），
或用 `Z42_EMBED_*` 环境变量直接指定。`embed-libs` 必须是**只有 stdlib** 的目录（本仓 = stdlib flat）——
发布器会校验最终保留的每个包及其 DEPS 闭包，关闭裁剪时校验全部包。缺少核心库或传递依赖会在部署前失败。

### B — 运行时链接

`[platform.desktop] link` = `static`（libz42 静态链入 exe）或 `dynamic`（桌面默认）
（旁挂 `libz42.<dyn>`，运行时加载）。取值只对 self-contained 有意义——
shared 供给下 vm 是外部进程，这条轴不存在。非法取值直接报错退出。

### C — 宿主形态

- **`zpkg`**：产物就是 `dist/<name>.zbin`，经 `z42 run` 执行，没有原生可执行文件。
- **`apphost`**：`[platform.desktop] apphost = true` 是 publish 产 apphost 的**门**（gate）——
  缺省或 false 时 publish 直接报「not configured to publish a desktop apphost」退出。
  `publish_dir` / `--output` 只是输出位置，不充当开关。

### D — 文件合并

- **`loose`（当前唯一）**：产物是一个目录。shared 布局由 `[platform.desktop]` 的 `bin` / `payload`
  两个相对路径决定（都不设则平铺：exe 落 `<root>/<name>`、zpkg 留在原地被内嵌）；
  self-contained 固定 `<appDir>/{<name>[.exe], app.zbin, libs/*.zbin[, libz42.<dyn>]}`。
- **`single-file`（规划）**：把分离的 zpkg（self-contained 时连 libz42 / stdlib）内嵌进 apphost 二进制。
  对齐 .NET `PublishSingleFile`——**内嵌的是分离 zpkg，不是合并成一个 zpkg**。需要 apphost/vm 支持
  「从内嵌 bundle 解析 zpkg」，所以它是运行时侧特性，不是纯 publish 步骤。

  > **为什么不做「把依赖合编进一个 zpkg」**：那会丢模块边界、改 `internal` 可见性语义、
  > 依赖被重编、失去独立增量缓存。.NET 正因这些代价刻意不做 assembly 合并。z42 采同一取舍：
  > 「合成一个文件」归 D 轴的 single-file，不引入托管合并原语。
  > 合成范围只含**私有依赖**；stdlib 永远是独立 zpkg。

### E — 执行模式

`publish.aot.enabled` 只控制原生镜像生成。构建器先计算部署闭包，执行[白名单裁剪](z42b.md#桌面自包含发布的类库裁剪)，再按最终包的字节生成同名 `.aot.so`、`.aot.dylib` 或 `.aot.dll`。应用私有文件和 SDK 文件独立管理。框架依赖模式仅编译应用与私有包，外部标准库的原生覆盖由运行时提供。重新发布时按回执撤回上次生成的镜像。

`publish.runtime.mode` 写入目标包同名的运行配置，保留其他配置。开启预编译且未显式选择模式时采用 `aot-interp`。`full-aot` 发布通过 `--aot-require-native` 检查每个随包镜像。动态运行时始终需要解释器组件作为基础引擎，按执行模式补充 JIT 和 AOT 组件。

`z42_host_initialize_desktop` 以当前可执行文件所在目录为根，仅从根目录读取 `app.zbin` 和可选的 `app.runtimeconfig.toml`，从 `libs/` 读取托管依赖，找不到依赖即失败。桌面解析器提供受信任的包路径，原生加载器按路径查找并校验相邻镜像。一般内存解析器默认不提供路径。运行时组件搜索目录限定为应用根目录，私有原生库还可来自 `libs/`。

## 现状

| 轴 | 取值 | 状态 | 承载 |
|---|---|---|---|
| A | shared | ✅ | apphost 默认以子进程启动外部 z42vm |
| A | self-contained | ✅ | `z42 publish --self-contained`（embed libz42，in-process） |
| B | static / dynamic | ✅ | `[platform.desktop] link` |
| C | apphost | ✅ | `[platform.desktop] apphost = true` |
| C | zpkg | ✅ | `z42 run <app.zbin>` |
| D | loose | ✅ | publish 目录布局 + 私有依赖 colocate |
| D | single-file | 🔴 规划 | 需运行时支持内嵌 bundle 解析 |
| E | interp / jit | ✅ | z42vm |
| E | aot | 本机动态侧车 | `z42 publish --aot` 保留 `.zbin` 元数据，见 [AOT 机制](../runtime/aot.md) |

## apphost 是怎么做出来的

shared 路径的 exe 不是编出来的，是**改字节**改出来的：native stub 内嵌一段 1024 字节的占位区
（32 字节 MAGIC sentinel + 992 字节 payload），patcher 按 MAGIC 在文件里定位，
把 payload 覆写成「app zpkg **相对 exe 自身目录**的路径 + NUL + 零填充」，写出、置可执行位。
于是 `<exe + app.zbin>` 可以整体搬迁。

**macOS 必须重签名**：patch 字节会让 stub 的 ad-hoc 签名失效，内核直接拒绝运行（表现为 hang）。
patcher 在 macOS 目标上 patch 完就 `codesign -s - -f <out>`；先 patch 再签（codesign 只动签名 blob，
不碰 `__DATA` 里的占位区）。`codesign` 只在 macOS 上有，所以**产 macOS apphost 必须在 macOS host 上做**，
patcher 会显式拒绝在别的 host 上产 macos 目标。Linux 无签名；Windows 跑无签名 exe 无碍。

MAGIC 与 patch 逻辑目前有三处副本——Rust stub 是权威（`platform/apphost/src/main.rs`），
desktop workload 的 `Apphost.PatchBytes`、z42b 的内联 patcher 各一份。
z42b 内联而不复用 workload 的那份，是因为 z42b 兼作 stdlib 的测试运行器，
那个上下文的 `Z42_LIBS` 里只有 stdlib，看不到 workload 包。改 MAGIC 要三处同步。

## 私有依赖 vs 标准库

部署时「哪些 zpkg 随 app 走、哪些留外部」由**是否真属标准库**判定，**不看名字前缀**：

- **私有依赖**（本地 path 依赖、不在 `src/libraries/`）：随 app 走。
  shared 布局下 `_pubBundleProjectDeps` 沿 path 依赖闭包把它们平铺进 dist / payload 目录；
  self-contained 下进 `libs/`。名字即便以 `z42.` 开头（如 host-only 的 `z42.repl`）也算私有。
- **标准库**（真属 `src/libraries/` / 随包 `libs/`）：shared 下留在 SDK 的 `libs/` 按名解析，
  self-contained 下作为独立 zpkg 随嵌。

私有 **native** 依赖走另一条窄路：沿同一条闭包只跑每个依赖的 `ProvideNative` 钩子，
把目标 RID 那份产物平铺到 payload 目录，不盲跑通用的 `BeforeAssets`。

运行配置侧车（`<stem>.runtimeconfig.toml`）跟着 zpkg 走，且**按目标 stem 改名**：
自包含布局把 zpkg 改名成 `app.zbin`，侧车必须同时变成 `app.runtimeconfig.toml`——
发现约定是「同目录、同 stem」，拷过去还叫原名等于没拷，工程 `[profile.*]` 里写的旋钮
在发布出来的二进制上会完全不生效且无提示。

## 边界与限制

- **apphost 不读 `<app>.runtimeconfig.toml` 以外的东西**，也不经 launcher——
  它只做「找 vm + 跑 app」。要 launcher 那一层的解析就用 `z42 run`。
- 单文件仍在规划中。桌面发布生成 AOT 共享镜像时要求本机 RID 和支持动态加载的宿主。
- **跨平台产 apphost 的签名缺口**：patch 本身跨平台可行，
  但 macOS 目标的 ad-hoc 签名只能在 macOS host 上做。
