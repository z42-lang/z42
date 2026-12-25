# xtask：仓库开发 CLI

> 代码：`scripts/src/main.z42`、各领域目录的 `command.z42`、`scripts/src/common/`
>
> 每个子命令的旗标以 `xtask <命令> -h` 为准（帮助文本由命令类自动生成）；逐文件职责表见
> [`scripts/README.md`](https://github.com/z42-lang/z42/blob/main/scripts/README.md)，本页不复列。

`xtask` 是仓库里所有开发动作（构建 / 测试 / 打包 / 依赖 / 基准 / 剖析）的唯一入口，
本身是一个用 z42 写、由 z42c 编译、跑在 z42vm 上的 z42 程序。
**要改一条开发命令、加一个命令族、或搞清楚 `--toolchain` 为什么能一处生效处处生效，读这页。**

## 1. 命令树

顶层命令由各领域注册，`xtask -h` 打印的就是这棵树的根：

| 命令 | 管什么 |
|---|---|
| `flow` | 按改动规划、执行与导出依赖图，配置见[按改动规划流程](flows.md) |
| `ci` | 计划驱动的宿主/模拟器测试编排、预构建 VM 校验、GitHub 运行恢复、累计发布选择、资产上传及离线检查，见[CI 拓扑](ci.md) |
| `build` | **编译**各组件：`runtime` / `compiler` / `stdlib` / `workload` / `toolchain [z42b]` / `test` / `all`；**生成**文档产物：`docs`（reference 的 stdlib 生成页）/ `docs index`（把 Rust 运行时各 crate 的条目与 rustdoc 写进 `artifacts/doc/rust.idx`，`z42 doc` 由此也能查 Rust 符号，见[文档索引与 `z42 doc`](../toolchain/doc.md)）|
| `package` | **组装**（只把已编好的产物摆成某种布局，缺产物即报错并点名该跑的 `build`）：发行包 `sdk` / `runtime` / `workload`（都可带 `--archive [--label L]` 同时出发布归档；`sdk --verify` 再在这份 SDK 上跑 packages.toml 自检 + 发行包夹具 + golden）、开发态 `dev-sdk [--bundle-goldens]`（`.z42` SDK 布局与可选共享 `goldens.tar`）/ `ci`（已建好构建树的 zpkg 快照，CI 的 `toolchain-<os>` artifact）、发布汇总 `release`（CI 汇总 job 专用：合并 desktop workload → SHA256SUMS → release-index.json；见[打包引擎](packaging.md)）|
| `test` | 跑用例，按「契约属于谁」分：`e2e` / `stdlib` / `compiler` / `toolchain` / `runtime` / `app` / `docs`，外加 `changed`、`list`；裸 `test [--no-build] [--skip …]` = 完整 GREEN gate（见[怎么跑测试](testing.md)、[测试门禁](test-gate.md)）|
| `check` | 静态检查与 xtask 自身契约回归：每个叶子一个子命令（`check -h` 列出），`check docs` / `check xtask` 是聚合；不带名字时每项各跑一次并汇总。登记表是 `scripts/src/test/check/registry.z42`，进 GREEN 的叶子同时也是 stage，见[怎么跑测试](testing.md) |
| `bench` | 基准、`check` 判定夹具、`criterion-report`、原生 VM `vm` 以及 CI 缓存预热 `warm` / 基线拷贝 `seed-base`；裸 `bench` = e2e 场景（见[性能基准与回归门禁](benchmarking.md)）|
| `setup` | 准备本机：裸 `setup [--os android\|ios\|wasm] [--force]` = 安装，`setup vscode` = 编辑器扩展，`setup check` = 只读在场校验（见 §7）|
| `profile` | 对单个 `.z42` 脚本做 cpu / heap / threads / e2e 剖析 |
| `clean` | 删构建产物（`tests` / `bench` / `intermediate` / `all`，默认删生产 cache/dist；各自删什么见[产物目录布局](artifacts-layout.md) §4）|
| `layout` | 打印产物布局路径：无参列出全部 `key  path`，`layout <key>` 只打印一条（给 CI / 脚本查询，见[产物目录布局](artifacts-layout.md)）|
| `run` | 把 `run` 之后的参数原样透传给 **PATH 上的 `z42` launcher**（找不到 launcher 即报错退出）|

> `build regen` 这个命令名不存在——golden 基线重生现在是 `build test`。

## 2. 三层委派原则：CI → xtask → SDK 工具

仓库的工程自动化遵循单向的三层委派：

```mermaid
graph LR
    CI["CI workflows / actions<br/>（调度、矩阵、缓存、产物传递）"] -->|调用统一命令| XT["xtask<br/>（仓库级编排、规划、门禁汇总）"]
    XT -->|委派通用构建 / 测试 / 打包| SDK["SDK 工具：z42 / z42b / z42c<br/>（面向所有 z42 项目的通用机制）"]
```

- **CI 调用 `xtask`（除 `install-z42` 安装器与冷启动引导外）**：workflow YAML 与复合 action 只负责 runner 分配、矩阵拆分、缓存与 artifact 传递，
  所有构建、测试、校验、打包、发版与分析逻辑都落成 `xtask <cmd>`（由 `xtask check flows` 机械扫描 `.github/` 全部执行块守卫）。开发者在本地可以直接跑同一条命令复现与
  验证，避免「只活在 CI inline shell 里的逻辑」与本地体验分裂。
- **`xtask` 尽量调用 SDK 工具（`z42` / `z42b` / `z42c`）**：编译、工程/workspace 构建、发布打包、测试与基准单元的
  发现和执行、清单校验、文档提取等通用能力优先由 SDK 工具承担，而不是在 `scripts/` 里维护平行实现。
  当 `xtask` 为绕开 SDK 缺口不得不自己拼流程时（例如批量编译、并行测试调度、发布闭包完整性检查），应持续把
  该能力下沉进 `z42b` / `z42c`——仓库自身就是 SDK 最大的 dogfooding 现场。
- **保留在上层的合理边界**：
  - **冷启动与自举破环**：下载上一版 nightly 种子并通过 `scripts/install-z42.{sh,ps1}` 离线安装到 `.z42`（`setup-z42-sdk`，同一台 runner 已存在有效 `.z42` 时直接复用）、启动 `.github/ci/xtask` 垫片，
    以及 `z42c` ⇄ `z42.package` 等跨代破环步骤无法交由尚未建好的当前 SDK 自身完成。
  - **Rust 运行时**优先使用 Cargo 的原生产物。具体分工见下文。
  - **CI 基础设施**：runner 获取、Swatinem `rust-cache`、GitHub Actions artifact 传递与无检出的分支保护/状态上报步骤（`ci-ok`、`queue-status`）
    属于平台编排层。

### Rust 运行时优先使用 Cargo 原生产物

设计构建流程时，先验证开发者在 `src/runtime` 直接运行 Cargo 能得到哪些可用产物。Cargo 能完成的步骤交给 Cargo，只有原生工具无法满足的部分才由 `xtask` 补充。

- **构建配方**写在 `Cargo.toml` 和 `.cargo/config.toml`。用 Cargo 的目标、特性、profile 和命令别名控制编译与链接。直接复用生成的文件，避免为打包再次编译同一启动器或覆盖原产物。
- **交付规则**写在 `scripts/packages.toml`。构建后按同一份配置选择平台、库形态、依赖和安装位置，供装包、生成清单和校验共用。具体命令和组件配置见[打包引擎](packaging.md)。
- **额外加工**限于必要的编排、转换和验证。例如，特性必须隔离时由 `xtask` 依次调用两条 Cargo 命令，多个静态归档需要一起链接时再剔除重复的 Core 对象。新增特殊处理前，先说明直接使用原生产物缺少什么，并验证加工后的包能独立使用。

## 3. 为什么用 z42 写

| 决策 | 选择 | 理由 |
|---|---|---|
| 实现语言 | z42（不是 bash / cargo-xtask） | dogfooding：工具链本身是语言与 stdlib 最大的真实用例（`Std.Cli`/`Std.IO`/`Std.Toml`/`Std.Process` 都被它压出来的）；跨平台无 shell 方言差 |
| 命令路由 | `Std.Cli` 声明式 `Command` 树 | 每层的 `-h` 由命令树自动渲染；命令面是数据结构，可静态审阅 |
| 工具链选择 | 全局 `--toolchain <dir>` → 环境变量 `Z42_HOME` | 一处声明、处处生效，命令实现不必逐个透传参数（见 §5）|
| 运行形态 | 原生 apphost 可执行（仓库根 `./xtask`，内嵌 launcher + `xtask.zpkg`）| 单文件、不依赖 PATH 上的 launcher；与用户发布自己的 app 走同一套 apphost 机制 |

代价是**自举依赖**：编 xtask 需要 z42c 和 stdlib，而它们又由 xtask 编排构建（见 §6）。

依赖面：`Std.*` 不列，按名从 `Z42_LIBS` 解析；编译器域的 `Z42.Project` / `Z42.Build` 声明为 SDK 库
（`{ version = "*", deploy = "sdk" }`，见 [z42-toml.md](https://z42-lang.github.io/z42/reference/toolchain/z42-toml.html)）。xtask 本来就
强依赖 SDK：本地 `./xtask` 与 CI 垫片都用仓库根 `.z42/` 编它、跑它。所以**不复制**：编译期从这份 SDK 的
`programs/z42c/` 解析；运行期侧车自动带 `${Z42_HOME}/programs/z42c`，VM 从自己的位置（`.z42/bin/z42vm`）推出
`.z42`，取的是同一份。编 xtask 的是上一 nightly，所以 xtask 用这两个包的新 API 要晚一个 nightly
（[编译器自举](../compiler/self-hosting.md)「stdlib API 面」）。

### 改了 `scripts/*.z42` 之后

```
z42 publish scripts/xtask.z42.toml     # → 仓库根 ./xtask
```

publish 每次都过一遍 z42c 的增量编译：改了什么重编什么，全命中时约 0.5 s、一个字节都不重写。
**不需要先 `z42 build`**，也不存在「zpkg 已存在就跳过编译」的短路——publish 见到既有产物照样过
增量编译，否则会把旧 payload 重新签一遍而人不知情。

## 4. CLI 分发：命令即类，就近声明

命令树用 `Std.Cli` 的声明式 `Command` 搭（API 见 [z42.cli](https://z42-lang.github.io/z42/reference/stdlib/cli.html)）：
一个命令一个类，参数是贴了 `[Option]` / `[Argument]` 的字段，动作是 `Run()`，层级由父命令在构造器里
`AddCommand(child)` 挂上。`Main` 只做一件事：

```mermaid
graph LR
    M[Main] --> E[_ensureDriverVm<br/>校验 z42vm 可用]
    E --> I[XtaskCommand.Invoke]
    I --> B[解析 + 绑定字段]
    B --> G[XtaskCommand.BeforeRun<br/>--toolchain → Z42_HOME<br/>--verbosity → Z42_VERBOSITY]
    G --> R[目标命令 Run → handler]
```

- **全局选项**是根命令 `XtaskCommand` 上的 `[Option(global: true)]` 字段：子命令前后皆可写（`--` 之后、
  `run` 之后不算），`BeforeRun` 把它们写进环境变量，子进程随之继承。
- **默认动作**：`test` / `setup` / `bench` 在构造器里 `SetDefaultAction(…)`，不带子命令时执行它们自己的
  `Run()`（裸 `test` = 完整 GREEN gate、裸 `setup` = 安装、裸 `bench` = e2e 场景）；默认动作的选项列在该层
  `-h` 的 DEFAULT ACTION OPTIONS 段。
- **`run`** 的参数是 `[Argument(passthrough: true)]`：`run` 之后的一切（含 launcher 自己的选项与 `--` 尾巴）
  原样转给 launcher。
- 取值校验（`choices:`、数字类型、必填）由命令层统一报错（退出码 2），handler 不再手写 usage 检查。

**每个命令族的类与它的 handler 同住领域目录**——没有集中的 CLI 目录：

```
scripts/src/main.z42                Main + XtaskCommand（根、全局选项、挂各族）+ RunCommand
scripts/src/build/command.z42       build 族（build docs → build/docs/generate.z42）
scripts/src/clean.z42               clean
scripts/src/package/command.z42     package 族
scripts/src/test/command.z42        test 族 + LibUnitsCommand（test stdlib / bench stdlib 共用）
scripts/src/test/check/command.z42  check（静态检查的单跑入口；GREEN 里它们仍各是一个 stage）
scripts/src/flow/command.z42        flow 族（`flow layout` → flow/layout.z42）
scripts/src/ci/command.z42          ci 族
scripts/src/setup/command.z42       setup 族
scripts/src/bench/command.z42       bench 族
scripts/src/profile/command.z42     profile 族（实现 → profile/profile.z42）
```

**加一个命令** = 在领域目录写一个 `Command` 子类，并在父命令的构造器里 `AddCommand` 一行。
namespace 扁平（全仓 `Z42Xtask`）、工程 `include = ["**/*.z42"]` 递归收录，所以放在哪个目录都不需要改 import。

## 5. `--toolchain` / `Z42_HOME` 的作用范围

设了之后，**所有**解析「用哪套 z42c / stdlib / z42vm」的路径函数（`_toolchainDir` →
`_toolchainDriverHome` / `_toolchainLibs`）都优先取该目录，否则回落 build-tree
（`artifacts/build/`）。它不是某几个命令的参数，而是全局的「工具链根切换」——例如
`build test --toolchain <dir>` 会用该工具链的 z42c 去编 golden 基线。

`Z42_HOME` 跨两种布局：

| 布局 | 形状 | 来源 |
|---|---|---|
| SDK-toolchain | `programs/` + `libs/` + `bin/z42vm` | `--toolchain`、便携 SDK、CI 下载的 `current-sdk` |
| managed 安装 | `runtimes/` + `config.toml` | launcher / installer 装出来的 `~/.z42` |

消费端按「`programs/` 与 `bin/z42vm` 在不在」守卫：managed 布局的 `Z42_HOME` 不符 SDK-toolchain
形状时**自动回落 build-tree**，不会错位地拿一个不完整的根当种子。

## 6. 自举链路：冷启动一次，此后越滚越新

```mermaid
graph TD
    A[install-z42.sh / .bat / .command<br/>唯一的非 z42 环节] -->|下载上一版 nightly| B[种子: z42c.driver.zpkg<br/>+ stdlib dist + z42vm]
    B -->|种子 z42c 编 scripts/xtask.z42.toml| C[artifacts/xtask/xtask.zpkg]
    C -->|z42 publish → ./xtask| D[xtask 原生 apphost]
    D -->|build compiler / build stdlib| E[自建 z42c + stdlib<br/>就地替换种子产物]
    E -.->|下一轮用自建产物：warm 路径| D
```

冷启动只发生一次。此后是 warm 循环：xtask 编排 z42c 自建自己和 stdlib，产物就地替换。
次序上没有死锁的原因是 **z42c 只读 `.zsym`、VM 扫目录读各 zpkg 的 `NSPC` section 认领 namespace**——
编译和运行 xtask 都不需要任何 namespace 索引先存在。

**种子从哪来**（`build compiler` / `build stdlib` 共用一套解析，CI 与本地同路径：两边都把上一版 nightly 装在
仓库根 `./.z42`，xtask 本身也跑在它上面，见 [CI §1](ci.md)）：冷树上
`_ensureSeed`（`scripts/src/build/seed.z42`）按 `Z42_HOME` → 运行 xtask 的 apphost 所属 SDK
（从 `Z42_PORTABLE_VM` 反推）→ `./.z42` 的顺序找 SDK-toolchain 布局的根，把 `programs/z42c` + `libs`
拷进 in-tree 再自建。warm 树（已有 in-tree 种子）**直接复用、不覆盖**——gen2 字节不动点靠的就是这一点
（见[构建编排](build.md)）。

为什么种子必须存在、新语法为什么要晚一个 nightly 才能用，见[编译器自举](../compiler/self-hosting.md)。

## 7. `setup`：依赖的两层模型

工具链依赖按「没有它，那个平台的构建/测试能不能跑」分两层：

- **平台必备**——`setup --os <p>` 显式装。android = rust targets + cargo-ndk + JDK +
  build-tier SDK；ios = rust targets + Xcode 检查；wasm = rust targets + rust-lld + hermetic node。
  **无 `--os` = 只管当前 host 的基础**，不铺开装交叉栈（交叉平台栈一律显式 opt-in）。
- **用到才装**——重型 / 兜底依赖零命令面，消费步骤检测到缺失后自动装：android emulator tier
  （emulator + system-image + AVD + Gradle，约 4 GB）由 `test app android run` 安装，
  node 兜底由 wasm 测试步骤安装。**安装失败 = 该步骤失败**，不吞不跳过。

下载来的东西一律落 `artifacts/tools/`（如 `artifacts/tools/node`、`artifacts/tools/android-sdk`），
不碰系统 PATH，见[产物目录布局](artifacts-layout.md)。

命令面：

| 命令 | 语义 | 退出码策略 |
|---|---|---|
| `setup [--os] [--force]` | 纯安装 | 失败即失败 |
| `setup vscode` | 重新生成语法 + 把扩展链进工作区（主机集成，用户显式触发，见[编辑器集成](../toolchain/editor-integration.md)）| 失败即失败 |
| `setup check [--os]` | 只读：本机依赖在不在、版本够不够 | **仅在显式 `--os <p>` 时致败**；裸跑只报告（没有平台 SDK 的机器缺这些是预期的） |

`versions.toml` ↔ 投影文件（`Cargo.toml` / `build.gradle.kts` / `Package.swift`）的漂移**与机器无关**，
不归 setup，是静态检查 `xtask check versions`（也是 GREEN gate 的 `versions` stage）。

没有「导出环境变量」的命令：xtask 自己解析 NDK / SDK 位置（`versions.toml` 的 `install_root`，
`ANDROID_NDK_HOME` / `ANDROID_HOME` 可覆盖）并注入给它起的 cargo-ndk / gradle 子进程；`setup --os android`
装完打印的 export 只给在 xtask 之外直接调这些工具的人用。

## 8. 边界

- **冷启动依赖网络**：fresh checkout 无种子时必须能下载 nightly（CI 的全新 runner 同理）。
- **格式漂移窗口**：zbc/zpkg 格式 bump 之后，旧 nightly 种子读不了新产物，要等新 nightly 发布。
- **z42vm 前置**：xtask 启动即校验 z42vm 可用（`_ensureDriverVm`）；多数命令以子进程驱动 z42vm / z42c。
  这些子进程一律经 `_z42Proc(exe, libs)` 建（z42b 用 `_z42bProc(vm, libs)`，另挂编译器包 probing；z42c driver 用
  `_z42cProc(vm, libs, driver)`，driver 住在 `<sdk>/programs/z42c/` 时设 `Z42_HOME=<sdk>`）——`Z42_LIBS` /
  `Z42_PROBING_PATHS` 不在调用点手写，GREEN 的 `proc-env` 门守着（见[测试门禁](test-gate.md)）。
- **`xtask` 与 `z42b` 的分工**：`src/toolchain/builder/`（`z42b`）承担面向用户的工程 / workspace 级
  `build` / `publish` / `test` / `bench` / `clean` / `export` / `new`；`xtask` 只承担仓库级编排
  （多 workspace 自举、跨平台 runtime 打包、CI 规划与门禁汇总），具体测试两层分工见[测试流水线两层模型](test-pipeline.md)。
