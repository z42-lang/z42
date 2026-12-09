# scripts

## 职责

仓库的开发 CLI 与启动引导。绝大多数开发命令（build / test / package / setup /
bench）都已收敛到一个自举的 z42 程序 **xtask**：源码在本目录的 `src/`
（按职责分目录组织，见末尾），构建为**原生 apphost 可执行**（仓库根 `./xtask`，
内嵌 launcher + `xtask.zpkg`）：

```
z42 publish scripts/xtask.z42.toml             # 构建+部署 → 仓库根 ./xtask
xtask <command> [args]                         # 直接运行
```

> 改了 `scripts/src/**/*.z42` 后**直接重跑上面这条 publish 就够了**：publish 每次都过一遍 z42c
> 的增量编译，改了什么重编什么、没改就空转（~0.5s，一个字节都不重写），无需先 `z42 build`。

xtask 是独立的 z42 应用——它不是通用 `z42` launcher 的一部分（launcher 保持通用
运行时）。冷启动如何先产出 xtask 见下文「冷启动 bootstrap」。

桌面只定义一个 z42vm bin，通过 dlopen/LoadLibrary 加载 native/libz42 的进程入口。命令行策略在 Core 的 cli feature 内，通过 host 接口运行程序。native 只保留共享库闭包，不包含 z42vm.exe；build runtime 产出静态 std 的轻量入口，最终入口归并到 Core 所在的 runtime 输出；开发 SDK 只消费这份完整产物，不读取入口私有编译目录。

`src/` 下的 `.z42` 除 `hooks.z42`（z42b build hook，`namespace Build`）外全部是 xtask 模块（含 stdlib 构建逻辑 `src/build/stdlib.z42`）。
安装脚本运行在「还没有 z42 工具链」的最前端，故保持 shell / PowerShell：

- **`install-z42.{sh,ps1}`** —— 唯一的 SDK 安装器，同一文件两套默认值，只看脚本自身位置（不看当前目录）：
  - 仓库模式（以 `<repo>/scripts/install-z42.*` 的路径运行）：版本取 `versions.toml` 的 `[toolchain.z42].launcher`，
    装进 `<repo>/.z42`，不改 PATH，不读 `Z42_HOME` / `Z42_VERSION`；固定版本缺失或读不出时报错，不降级为用户安装。
  - 用户模式（下载的副本、`curl … | sh`、`irm … | iex`）：`Z42_VERSION` 或 nightly，`Z42_HOME` 或用户目录 `.z42`，配置用户 PATH。

  显式 `--version` / `--dest`（PowerShell：`-Version` / `-Dest`）覆盖两套默认值；另有 `--no-modify-path` /
  `--archive <本地包>` / `--force` / `--dry-run`。安装按归档自带的顶层条目整项替换，安装目录里的 `runtimes/`
  （已装 workload）、`cache/`、`install.toml` 保留——所以脚本里没有 SDK 顶层清单。发布在
  `https://z42-lang.github.io/z42/install-z42.{sh,ps1}` 与每个 release 的附件，重新运行即更新。
- **`install-z42.{bat,command}`** —— Windows CMD / macOS Finder 的启动转发，只传参数与退出码，不含安装策略。

安装器的默认值 / 参数 / 转发回归是 `package sdk --verify` 的自检（`src/test/sdk/installer_selfcheck.z42`，
dry-run 跑真实脚本，不联网）；真实 SDK 的离线安装由 CI package-host 的 Installer smoke 覆盖。

> **冷启动 bootstrap（鸡生蛋的真正破解点）**：`xtask.zpkg` 依赖 stdlib 才能编译，且
> 编译它的 z42c 自身也是 z42 写的。冷树上**下载上一版已发布 nightly 的 z42c 种子**
> （`z42c.driver.zpkg` + stdlib dist），用它 `z42c build scripts/xtask.z42.toml` 产出
> `xtask.zpkg` → 再 `xtask build stdlib`（即 `src/build/stdlib.z42`，z42c 从源码
> 重编 stdlib + 自建 z42c）。z42c 只读 `.zsym`、VM 扫目录（读各 zpkg 的 NSPC section 认领
> namespace），都不需要任何 namespace 索引即可编译/运行 xtask，所以这个次序无死锁。
> **工具链全程 z42 自举**。

> **种子从哪来（`build compiler` / `build stdlib` 共用一套解析，CI = 本地）**：冷树无
> in-tree 种子时，`_ensureSeed`（`src/build/seed.z42`）按 **`Z42_HOME`
> （`--toolchain` 设它，或 launcher/install 设）→ 运行 xtask 的 apphost SDK
> （`Z42_PORTABLE_VM` 反推）→ `./.z42`** 顺序找 SDK-toolchain 布局的根
> （`programs/z42c` + `libs`），把 `programs/z42c` + `libs` 拷进 in-tree 再自建；
> warm 树（已有 in-tree 种子）直接复用——**gen2 字节不动点靠它**，故不覆盖。所以
> `install-z42.sh` 之后本地 `xtask build compiler` 开箱即用；CI 只需设
> `Z42_HOME=<下载的 SDK>`（`.github/actions/ci-bootstrap`）。
> managed 布局的 `Z42_HOME`（`runtimes/`，无 `programs/`）不符 SDK-toolchain 布局 →
> 跳过（不误当种子源）；`Z42_LIBS` 显式覆盖仅在其确实含 `z42.core.zpkg` 时生效。

> 所有版本号的唯一真相源是 `scripts/versions.toml`（读它的几乎全是 xtask，故放这里；入口 `_versionsPath`）（xtask 经 `Std.Toml` 原生解析，
> 见共享模块 `src/common/versions.z42`）。

micro A/B 可用 `bench --micro-ab --plan <plan.json>` 消费已验证 owner 范围；手动选包用 `bench stdlib --owners z42.json,z42.io`。边界见[性能门禁](../docs/internals/src/devinfra/benchmarking.md)。
每次 micro A/B 会写 `artifacts/reports/benches/micro-execution.json`，记录捕获范围、每轮耗时和失败位置；CI 同时显示摘要并上传该报告。

## 全局选项

子命令前后皆可（根命令 `XtaskCommand` 的全局 option，见 `src/main.z42`）：

| 选项 | 作用 |
|------|------|
| `--toolchain <dir>` | 指定 `.z42` 布局的工具链（`programs/z42c` + `libs` + `bin`）；写入 `Z42_HOME`（单一「SDK 根」变量），被 seed / VM / libs 定位器读取 |
| `--verbosity` / `-v <level>` | 输出详略：`q[uiet]` \| `m[inimal]`（默认）\| `n[ormal]` \| `d[etailed]` \| `diag[nostic]`；写入 `Z42_VERBOSITY`，子进程继承 |

**verbosity 级别（累进，MSBuild 风格；实现见 `src/common/logging.z42`）：**

| 级别 | 打印 |
|------|------|
| `quiet` | 仅错误 |
| `minimal`（默认） | + `▶`/`✔` 每个流程的开始/结束标记（跟踪进度） |
| `normal` | + 每步最终选定的结果（如 `seed: z42c ← <path>`） |
| `detailed` | + 逐候选路径的选择过程（如 SDK 依次试 `Z42_HOME`→`Z42_PORTABLE_VM`→`./.z42`）+ 子工具逐文件输出 |
| `diagnostic` | + 每个流程的耗时（`⏱ … — N ms`） |

示例：`xtask -v detailed build compiler` 会打出冷启动供种的完整候选路径选择过程。

CI 调度使用 `ci supersede` 按资产差异取消旧 main 运行，`ci check-publication` 阻止 nightly 回退；边界与验证见 [CI 调度](../docs/internals/src/devinfra/ci.md)。
`ci refresh-plan --role host|host-package|stdlib|ios` 在 main 排队任务开始时复核成功祖先与完整发布资产，只更新本 job 的本地计划；未知状态保留原任务。
`ci publish-nightly` 消费已汇总的 `artifacts/packages`，原地更新发布并核对资产收据；本地执行同样要求 `GH_TOKEN`、`GITHUB_REPOSITORY` 和与当前检出一致的 `GITHUB_SHA`。

## 命令一览

| 命令 | 触发时机 | 关键依赖 | 主要产物 |
|------|---------|---------|---------|
| `setup [--os P] [--force]` | **首次 clone / 平台版本变动** | `versions.toml` | host 基础检查；`--os` 装该平台必备（rust targets + cargo-ndk / wasm-pack / NDK + 构建 SDK …） |
| `setup vscode` / `setup check [--os P]` | 装编辑器扩展 / 看本机缺什么 | `versions.toml` | 工作区 VSCode 扩展 / 在场报告（`--os` 时缺即非 0） |
| `check runtime-cargo` | 改 runtime Cargo 调用 / 构建配方后 | `cargo` | 最小 workspace 实编 alias / R0 / legacy 三类配置、压缩库部署、doctest 和 macOS 独立探针和子进程依赖加载；GREEN 的 runtime 单测阶段也会执行 |
| `check versions` | 改 `versions.toml` 后对账（也是 GREEN 的一个 stage） | `versions.toml` + 投影文件 | versions.toml ↔ Cargo.toml / build.gradle.kts / Package.swift 一致性 |
| `build stdlib` | 改了 stdlib `.z42` 源 | warm z42c 种子 | `artifacts/intermediate/libraries/flat/release/<lib>.zpkg`（扁平视图，无 namespace 索引） |
| `build compiler` | 改了 z42c 编译器源 | warm z42c 种子 | `artifacts/build/compiler/<member>/release/dist/*.zpkg`（编译器域全部成员，见 `src/compiler/z42.workspace.toml`） |
| `build workload` | 改了 `src/toolchain/workload` 源 | z42c/stdlib（缺则自建） | 4 个 workload lib → `artifacts/intermediate/libraries/flat/release/z42.workload.*.zpkg`（launcher 依赖） |
| `build toolchain [z42b]` | 改了 launcher/z42b/z42d/z42i 源 / 要可运行的 SDK | 同上 + 自动 `build workload` | z42 / z42c / z42b / z42d / z42i 五个 apphost `publish <toml>` → **各 toml 的 `[platform.desktop].publish_dir`**（路径从 toml 读，不硬编码）；`z42b` = 只按当前 z42c 编 z42b |
| `build runtime` / `build all` | 改了 Rust VM / 一次构建 runtime + compiler + stdlib | `cargo` | `z42vm` + libz42；`all` 另含 compiler、stdlib |
| `build docs [index]` | 读 / 预览 reference 的 stdlib 页、改了 `///` 或渲染器；`index` = `z42 doc` 要查 Rust 符号 | z42.doc 渲染器（xtask 自带）/ `cargo` | `docs/reference/src/stdlib/` 生成页（不入库）+ SUMMARY 区段；`index` → `artifacts/doc/rust.idx` |
| `build test` | 改了 golden 测试源 | z42c/stdlib（缺则自建） | `src/tests/**` → `.zbc` 镜像到 `artifacts/build/tests/`（golden 编译，不重建工具链） |
| `package dev-sdk [--out D]` | 组装开发态 SDK（只组装，不编译） | `build compiler` + `build stdlib` + `build runtime`（+ `build toolchain` 才有 apphost） | `.z42` 布局：`bin/{z42vm,z42c,z42b,z42d,z42i}` + `z42`(launcher 根) + `programs/*` + `libs/*`；apphost 从各 publish_dir 合并，没发布的跳过并列出 |
| `package ci <dest>` | 已建好构建树的 zpkg 快照 → CI 的 `toolchain-<os>` artifact（只组装；下游 job 原地还原） | z42c / stdlib / xtask + `build toolchain z42b` | `<dest>` 下按仓库相对位置的 zpkg / zsym |
| `package sdk [--profile] [--no-build] [--archive]` | 打 host SDK 发行包 | `cargo` + z42c | `artifacts/packages/z42-<ver>-<host>-release/{bin,libs,native}`（末尾 source-identity 门） |
| `package runtime [--rid R] [--archive]` | runtime 包（native+stdlib，平台随 rid） | `cargo` + z42c | host: `z42-runtime-<ver>-<rid>`；平台: `z42-<ver>-<rid>-release` |
| `package workload [--rid R \| test] [--archive]` | per-RID desktop workload / payload-only test workload | `cargo` | workload 包目录 |
| 上面三条带 `--archive [--label L]` | 同时出发布归档（CI 各 package job / 本地发布；只限 release profile） | 本次产出的包目录 | 包目录旁的 `artifacts/packages/z42-{sdk,runtime,workload}-<L>-….{tar.gz,zip}` |
| `package release <label> [--dir D] …` | 发布汇总：合并 desktop workload → SHA256SUMS → release-index.json → release-notes.md | 9 个 RID 的归档（默认在 `artifacts/packages/`） | 合并后的 desktop workload + `SHA256SUMS` + `release-index.json` + `release-notes.md`（release 页正文：安装命令 + 下载表，按 versions.toml 生成，不作附件） |
| `bench prepare --base <commit>` | 为已检出到 `base-src` 的基线准备 Linux/macOS A/B 工具链 | 当前 PR 工具链 + git + ln | 同形 base/head 库目录、VM 与 driver 路径；输出可供本地和 CI 测量复用 |
| `bench [--tier T] [--diff\|--ab]` | 性能基准 / 回归对比（场景在 `src/benches/`） | z42c + hyperfine | 各场景编译/执行耗时；`--diff` 比对两组结果，`--ab` 同 runner A/B 判红 |
| `profile <script> [--cpu\|--heap\|--threads\|--e2e]` | 深挖某个 `.z42` 脚本的性能（不带维度 = 四项全跑） | z42c +（可选）samply/dhat/hyperfine | `artifacts/reports/profile/<name>/`：CPU 火焰图 / dhat 堆报告 / peak-RSS / counter 摘要 + `report.md` |
| `test` | **每次 commit / 合并前必跑** | 下面各 stage | 串联全部验证 stage（`test --list` 查询清单；机制见 internals/devinfra/test-gate.md；完整 runtime 测试独立运行） |
| `test runtime` | 改了 Rust VM (`src/runtime/`) | `cargo` | Rust VM 单测/集成（`cargo test --test-threads=1`；含 zbc/zpkg format 基线）。**不在 `test` gate 内**（signal 测试在受限沙箱会挂）；CI 每腿单独一步 + 按需本地跑 |
| `test e2e [--dir <cat>] [--file <p>] [--mode interp\|jit]` | 跑 `src/tests/` 端到端（golden + cross-zpkg；最常用） | `cargo build` + golden 产物 | 默认全跑；`--dir`/`--file` narrow |
| `test stdlib [lib]` | stdlib 源 / 编译器变动 | `build stdlib` + z42b（z42.builder.zpkg） | 各 stdlib lib 的 `[Test]` 通过率 |
| `test compiler [--no-build]` | z42c 编译器变动 | 自建工具链，或通过 `--no-build` 使用已构建的工具链 | 全成员自举不动点（gen1==gen2）+ [Test] units + e2e |
| `check [<name>]`（`check -h` 列出全部；`check docs` / `check xtask` 是聚合） | 静态检查与 xtask 自身契约回归 | 种子 SDK；`release-archives` 另需系统归档工具，`bench-vm` / `runtime-cargo` 另需 cargo | 裸 `check` 把每项各跑一次并汇总；进 GREEN 的项同时也是 stage（`test --list`） |
| `package sdk --verify` | 改打包系统 / 发行版相关后，验证打包出的 SDK 能独立工作 | 组装出的这份 SDK（缺本机桌面 workload 就先打） | packages.toml 自检（解析 / 组件安装 / 发布归档 / 构建图输出布局）+ 发行包夹具 + packaged z42c/z42vm 跑 golden |
| `flow plan / run / graph / check / layout` | 本地与 CI 按改动选择流程；`layout` 打印 `artifacts/` 树或某项绝对路径 | `flows.toml` + Git | 可解释计划、JSON 与 Mermaid；详见[流程规划](../docs/internals/src/devinfra/flows.md) |
| `test changed [base] [--merge-base] [--head <ref>]` | 增量自测（按改动文件挑命令；范围的写法与 `flow plan` 相同） | 上述各命令（in-process 调度） | 仅跑受影响的 |
| `test app [platform] [step]` / `test docs [links\|examples]` / `test toolchain [comp]` 等 | 各专项门（完整清单 `xtask test -h`） | 视 stage | 嵌入宿主（desktop / wasm / iOS / Android）测试、文档死链、学习手册示例、工具链工程单测与 manifest target 夹具…… |
| `clean [tests\|bench\|all]` / `run <zpkg\|.z42>` | 清产物 / 经 launcher 直跑 | — | — |

> **构建输出约定**：
> - `artifacts/build/` **只放编译产物**（含测试的编译产物，成员内 profile 在外、`tests` 在内）；
>   其余中间物（夹具暂存拷贝、harness 工作目录、设备测试 bundle / 宿主副本、编译器自举快照、xtask 自检目录）落
>   `artifacts/intermediate/` 下 owner 的镜像（规则见 artifacts-layout.md §1、§3 与 test-layout.md §5）。
> - **toolchain 组件的输出/publish 路径一律从各 `z42.toml` 读**（`[build].dist_dir`/`output_dir`、
>   `[platform.desktop].publish_dir`，级联默认见 `docs/reference/src/toolchain/z42-toml.md`）——xtask 不硬编码，
>   改路径只动 toml。定位 helper：`src/common/components.z42` 的 `_desktopPublishDir` / `_toolchainZpkg`。
> - **workspace per-member 产物路径同样单源自 `z42.workspace.toml`**：`artifacts/build/{libraries,compiler}/<member>/<profile>/dist` 由
>   `[workspace.build].output_dir` 模板经 `src/common/layout.z42` 的 `_memberDist`
>   （`ManifestLoader.LoadWorkspace` + `PathTemplate.Expand`，与 `WorkspacePlan.PlanLayout`
>   同一份布局真相）展开——xtask 不字面拼接。flat dist / runtime out / build root 等 xtask 约定
>   （无 toml 归属）也集中到该模块单点定义。顶层桶（`tools` / `packages` / …）与两种镜像（编译产物 `_buildMirror`、中间物 `_workOut` / `_workRootOf` / `_compilerWsWork` 等）同样在该模块单点定义。

## 各命令处理流程

> 据源码逻辑绘制；函数名标在节点上，可对照源文件（z42c + z42vm 全程自举）。

### `test`（完整 GREEN gate，`src/test/gate.z42 :: _testAll`）

```
test ──► _testAll
  │  ⓪ 读取 _gateStages、校验 skip 键        未知键在构建前报错
  │  ① 构建波 (一次)                      _buildDebugVmAndCompression → _regenForTest
  │       └ cargo debug z42vm + compression cdylib → build stdlib + z42c
  │         + cargo release z42vm + golden .zbc
  └─► 依序跑各验证 stage，任一失败立即停 ──► GREEN
  # CI 只为并行用 `--skip` 把部分 stage 下放到独立 shard job（见 internals/devinfra/ci.md）。
```

> `xtask test --list` 从执行表打印完整 stage 顺序与 skip 键，不构建、不运行测试。
> 各类检查的职责见[测试门禁](../docs/internals/src/devinfra/test-gate.md)，源码入口见下方「源码结构」。

### `build stdlib`（`src/build/stdlib.z42 :: _buildStdlib`）

```
build stdlib ──► _buildStdlib
  ① 校验 warm 种子 (z42c.driver.zpkg + stdlib dist 存在)   缺 → _ensureSeed 冷启动供种 (SDK)
  ② z42c 自建编译器域全部成员    _buildCompilerViaZ42c (src/build/compiler.z42)
       └ z42c build --workspace（driver dist 自包含全部编译器成员包）
  ③ 快照 stdlib → .stdlib-run (只 stdlib；driver 运行期 Std.* 需稳定副本)   _copyAll(flatDir, .stdlib-run)
  ④ 直跑自包含 z42c.driver build --workspace --release    CWD=src/libraries, interp, Z42_LIBS=.stdlib-run
       └ per-member dist 覆盖 canonical 布局
  ⑤ verify 产物 + flat view (hard-link)    _assembleStdlibFlatView → intermediate/libraries/flat/release
```

### `build test`（`src/build/golden_assets.z42 :: _buildTest → _regenGolden`）

```
build test ──► _buildTest
  ① _ensureToolchainDeps: 缺则自建 z42c/stdlib/z42vm（build-if-missing）
  ② _regenGolden:
       枚举 golden 三种布局 (src/tests/<cat>/<name>/source.z42 · stdlib tests · flat *.z42)
       └ 排除 errors/parse (预期失败) + [Test]/[Benchmark] 目录
       并行批量 (8/批) z42vm 跑 z42c.driver --emit-zbc → .zbc → artifacts 镜像
       └ 全量时追加 z42.package/tests/fixtures/zbc-format：就地覆盖 (git diff = 格式漂移)
```

> `_regenCore`（rebuild stdlib+runtime+goldens）是 `test` gate 的 build-wave（`_regenForTest`）。
> 格式 bump 后重生 fixture：`build compiler && build stdlib && build test`。

### `package sdk` / `package runtime`（`src/package/dispatch.z42`）

```
package sdk [--profile P]            ──► host SDK 包（桌面 RID，含 host）
package runtime [--rid R] [--profile P] ──► 按 RID 分类 dispatch
  ├─ desktop  → src/package/desktop.z42
  │     sdk：z42c 种子 + z42vm + ext 动态库 + stdlib zpkg + manifest + 原生 apphost
  │     runtime：libz42（静态 + 动态）+ C-ABI headers + ext 动态库 + stdlib zpkg
  ├─ ios      → src/package/ios.z42      cargo rustc (staticlib) + SwiftPM facade
  ├─ android  → src/package/android.z42  cargo-ndk rustc (cdylib) + Gradle facade
  └─ wasm     → src/package/wasm.z42     cargo rustc (wasm) + npm facade
  ──► artifacts/packages/z42-<ver>-<rid>-<config>/ + manifest.toml + source-identity 门
```

### `setup`（`src/setup/`）

```
setup [--os P] [--force] ──► _setupInstall   纯安装（default action）
  ├─ 无 --os       当前 host 基础（跨平台 rust/node 检查，不装交叉栈）
  ├─ --os android  rust targets + cargo-ndk + JDK + 构建 SDK   src/setup/android.z42
  ├─ --os ios      rust targets + Xcode
  └─ --os wasm     rust targets + wasm-pack + hermetic node
setup vscode       ──► _setupVscode    编辑器资产 → <repo>/.vscode/extensions（工作区本地扩展）src/setup/vscode.z42
setup check [--os P] ──► _setupCheck   只读在场校验（presence 仅显式 --os 时计入退出码）src/setup/check.z42
```

版本漂移（versions.toml ↔ 投影文件）与机器无关，不归 setup：`check versions`（`src/test/check/versions.z42`）。
xtask 自己解析 NDK / SDK 位置，没有「导出环境变量」的命令。

用到才装（零命令面）：android emulator tier（~4GB）由 `test app android run`
自动装；node 兜底由 wasm 测试自动装。

## 典型流程

**首次 clone / 新 dev 环境**：
```bash
xtask setup check                   # 看本机缺什么
xtask setup --os android            # 需要打 android 时再装该平台必备
xtask setup check --os android      # 严格校验该平台依赖已就位（缺失即非 0）
```

**commit 前 / 合并前（必跑，workflow 阶段 5 全绿入口）**：
```bash
xtask test               # 串联全部验证 stage（组成见 internals/devinfra/test-gate.md；runtime 独立，见 test runtime）
```

> 不要单独只跑其中一个 stage 就当作通过 —— 例如 cross-zpkg subclass catch
> 这类 bug 只有 `test stdlib` 能发现。

**日常开发循环（最高频）**：
```bash
xtask build test              # 改了编译器后重生 .zbc 基线
xtask test e2e            # 跑 VM 端到端（interp + jit）
xtask test changed       # 或只测受改动影响的 stage
```

**改了 stdlib `.z42` 源**：
```bash
xtask build stdlib       # 重编 stdlib zpkg（扁平视图，无 namespace 索引）
xtask test e2e
```

**完整发行验证**：
```bash
xtask package sdk --verify    # 打 host-RID 发行包，再自检 + 端到端验证（发行包夹具 + packaged z42c/z42vm 跑 golden）
```

## 源码结构（按职责分目录）

> namespace 扁平（`Z42Xtask`），跨文件按裸名调用，目录纯为组织；`xtask.z42.toml` 的
> `[sources].include = ["src/**/*.z42"]` 递归收录 `src/` 下全部模块（`hooks.z42` 由 `[plugins]` 分走）。

```
scripts/
├── flows.toml             目录归属、影响图、执行前提与 CI 选择的单一配置
├── xtask.z42.toml          工程清单（源集 src/**/*.z42；output → artifacts/xtask/）
├── versions.toml           版本与平台承诺、workload / RID 登记（数据，见头注）
├── packages.toml           发行包内容清单 + runtime 组件打包知识与构建图输出布局（数据，见头注）
├── install-z42.{sh,ps1,bat,command}   SDK 安装器（见上文）
└── src/
    ├── main.z42            **根命令**：Main → XtaskCommand（全局选项 + 挂各命令族）+ `run` 直通；各族的 `Command` 类住在各自目录的 `command.z42`
    ├── hooks.z42           z42b build hook（`namespace Build`，非 Z42Xtask；`[plugins]` 的单文件条目，自动排除出 [sources]）：
    │                       publish 前现场 cargo 编 apphost stub，免装 desktop workload
    ├── clean.z42           `clean` 命令（production / tests / bench / intermediate / all，见 artifacts-layout.md §4）
    ├── common/             共享基建（非某个命令专属；不反调命令实现）
    │   ├── git.z42               flow / 本地选测共用的 Git 读取、改动文件与错误传播
    │   ├── repository.z42        仓库根（git）、源码里的常量、zpkg 文件头
    │   ├── toolchain.z42         用哪套工具链：运行中的 z42vm、`--toolchain` 选择器、Rust runtime 的 cargo 调用
    │   ├── logging.z42           verbosity 与流程的开始 / 结束 / 耗时标记
    │   ├── text.z42              通用的字符串 / 集合小工具 + 字符串数组转 JSON 数组（`_jStrs`）
    │   ├── projects.z42          共享目录 / workspace 成员定位，复用项目模型并拒绝歧义 / 包名冲突
    │   ├── layout.z42            构建树布局路径（per-member 读 workspace.toml 单源 + flat/runtime/build-root 约定 + 已建产物路径）
    │   ├── versions.z42          versions.toml 读取器 + RID / cargo target 映射 + 发布归档命名 + 版本号比较
    │   ├── packages_config.z42   packages.toml 读取器（package/component 注册表）
    │   ├── components.z42        workspace 成员、工具链组件与 TOML 产物/发布路径
    │   ├── process.z42           子进程：z42 进程工厂（stdlib、编译器 probing 与种子隔离）+ 通用执行 / 输出（_exec / _cmdOut / 时间戳 / sha256）
    │   ├── publish.z42           共用的 z42c build / z42b publish 调用（含编译模式与成员产物校验）
    │   ├── golden.z42            golden 枚举 / 测试单元识别 / 入口推导 / --dir、--file 选择（多 test stage + build test 复用）
    │   ├── toolset.z42           外部工具（cargo/gh/tar/... 与 Android NDK）的存在性与定位
    │   ├── cargo_artifacts.z42   Cargo JSON 构建日志 → 中间产物 / native 输入的搜索路径
    │   ├── cargo_capture.rs      转发 Cargo 输出的子进程捕获器（外层 Cargo 插件消费前先留存消息）
    │   ├── fs.z42                文件系统原语（_resetDir/_copyAll/_linkAll/_copyFile/_copyIfExists/_cleanGlob/_makeExe；写入前先断链）
    │   ├── selfcheck.z42         各族 `*_selfcheck.z42` 共用的断言 `_gateAssert`（条件，说明）与夹具助手（写夹具文件、临时仓库跑 git、造假进程结果）
    │   ├── runtime_index.z42     packages.toml `[runtime]` 域读取器：组件登记、命名模板、pack 形态、各构建图的 target-dir（`_rtTargetDir`）
    │   ├── runtime_graph.z42     runtime 组件图的定位与 cargo 配方：target-dir、profile 目录名、按 RID 的进程构造（动态 / 静态 / 入口 / 移动端）
    │   ├── runtime_build.z42     runtime 组件图的构建：动态 / 入口 / 移动端动态 / compression 图与共享 std 暂存（build runtime、package、test 共用）
    │   ├── runtime_static.z42    静态组件图的构建：Cargo 配方与旧树两条路径、rlib 重组归档、剔除 core 闭包成员、MSVC 导入库暂存
    │   └── harness/              test 与 bench 共用的执行机制（只被 test/、bench/ 调用，不进发布判定）
    │       ├── fixtures.z42          声明式夹具（`expect.toml`）的通用引擎：z42c / z42b 命令行夹具与发行包夹具共用
    │       ├── tooling.z42           共享工具路径与 z42b unit 进程工厂
    │       ├── fixture_tools.z42     开发树夹具共用的 z42c / z42b / VM 进程工厂
    │       ├── fixture_build.z42     多包 / 多入口夹具的构建、隔离 libs、产物定位与汇总
    │       ├── manifest_targets.z42  test/bench 整包委派与结果聚合（stdlib / targets / example 三个 flow 共用）
    │       │                         + micro bench 结果聚合 `MicroBenchAgg`（`bench stdlib --json`）
    │       ├── package_units.z42     unit 级转发（`--list` 发现与委派 `z42b <verb> [--jobs N]`）
    │       ├── unit_projects.z42     workspace 真实工程集合、声明包名选择与按 kind 分片
    │       └── execution_profile.z42 执行剖面词汇（tier × aot_pkgs × VM caps）
    ├── build/              编译各组件、生成文档产物
    │   ├── command.z42           `build` 族的命令类
    │   ├── stdlib.z42            build stdlib（z42c build --workspace + 扁平视图）
    │   ├── compiler.z42          build compiler（workspace 自建与依赖准备）
    │   ├── seed.z42              自举种子：冷树从 SDK 供种（_ensureSeed）+ 种子 driver 的运行期 libs（代际锚、搬迁、补齐、回落）
    │   ├── compiler_prebuild.z42 自举输入的 path 依赖预建（不继承源 workspace 的隐式 SDK 成员可见性）
    │   ├── runtime.z42           build runtime（cargo z42vm）
    │   ├── toolchain.z42         build workload / build toolchain [z42b]（apphost publish，路径从各 toml 读）
    │   ├── golden_assets.z42     **`build test` 的实现**（golden .zbc 编译；_buildTest / _regenGolden / _regenCore）
    │   └── docs/
    │       ├── generate.z42      `build docs`：reference 的 stdlib 生成页 + SUMMARY 区段
    │       ├── index.z42         `build docs index`：Rust 符号索引（`z42 doc` 查询用）
    │       └── book.z42          `build docs book`：构建全部四本 mdBook + 校验 `[ERROR]` / 未解析 include / 空代码块
    ├── test/               `test` 命令族与各类验证，按被测对象分子目录（见 test-layout.md §1）
    │   ├── command.z42           `test` 族的命令类 + LibUnitsCommand（test stdlib / bench stdlib 共用）
    │   ├── tooling.z42           stdlib / 目标 / example 共用的工具链准备与显式工具链覆盖
    │   ├── gate.z42              GREEN / e2e 编排 + stage 单源登记 / 只读列表 / 计时
    │   ├── gate_selfcheck.z42    stage 编排回归（skip / 必跑 / 首败 / 退出码），随 `check xtask` 与 GREEN 的 `xtask contracts` stage 跑
    │   ├── changed.z42           `test changed` / `test --changed`：直接消费 flow 计划的命令与 stage
    │   ├── changed_selfcheck.z42 真实 Git 的工作区归属、重命名、SDK 职责与读取失败回归，由必跑 flows stage 执行
    │   ├── catalog.z42           `test list`：只读语料目录（pretty / json）
    │   ├── runtime/
    │   │   ├── runner.z42              Rust runtime 完整 / 窄版测试的共用执行器与 GC 模式回归
    │   │   ├── cargo_selfcheck.z42     `check runtime-cargo`：真实 cargo + 微型 workspace 验证目录 / 配置发现
    │   │   └── loader_selfcheck.z42    macOS 动态库加载优先级回归（同名双库）
    │   ├── e2e/                  `test e2e`
    │   │   ├── goldens.z42             golden 跑分（+ --dir/--file 子选择）
    │   │   ├── goldens_selfcheck.z42   golden 跑分器的输出比对回归，随 stage 编排自检跑
    │   │   ├── cross_zpkg.z42          cross-zpkg 多包
    │   │   ├── cross_discovery_selfcheck.z42  cross-zpkg 夹具发现回归，随 stage 编排自检跑
    │   │   ├── multi_exe.z42           multi-exe（一工程 → N 个 exe zpkg）
    │   │   └── fixture_runs_selfcheck.z42  真实进程退出码与主产物选择回归，随 multi-exe 跑
    │   ├── stdlib/               `test stdlib` / `bench stdlib`
    │   │   ├── runner.z42              stdlib / 编译器域 [Test]/[Benchmark] 命令与编排；共用 runner `_testPkgsCore`
    │   │   ├── shards_selfcheck.z42    分片参数、冲突选择与空分片零构建 / 空 benchmark 报告回归，随 stage 自检跑
    │   │   └── lib_discovery_selfcheck.z42  workspace members/exclude、声明包名、非默认成员与 test / bench 分片回归
    │   ├── compiler/             `test compiler`（默认 = GREEN 的三项；按需专项 `incremental` / `bootstrap`）
    │   │   ├── runner.z42              编排与独立测试工程（统一清单定位、工程布局和主产物选择）
    │   │   ├── e2e.z42                 z42c 命令行与构建夹具套件（用例在 `src/compiler/z42c.driver/tests/fixtures/cli/`）
    │   │   ├── selfhost.z42            自举不动点重建与包比较（包头字段、段集合 / 数据、BLID 排除、目录范围校验）
    │   │   ├── selfhost_selfcheck.z42  不动点比较的 BLID 排除、包头 / 业务段差异与损坏目录回归，随 `check xtask` 与 GREEN 的 `xtask contracts` stage 跑
    │   │   ├── projects_selfcheck.z42  真实编译器测试工程的标准清单、自定义 dist 与旧包干扰回归
    │   │   ├── bootstrap.z42           上一版 nightly z42c 能否编当前源（分阶段纪律边界检查）
    │   │   └── incremental{,_workspace}.z42  增量编译暴力对账（逐文件 touch：增量产物 == 全量，逐字节；`_workspace` 为 stdlib 整体读回）
    │   ├── toolchain/            `test toolchain`
    │   │   ├── units.z42               src/toolchain/<comp>/ 下各工程的 [Test] unit
    │   │   ├── targets.z42             `test toolchain builder` / `bench targets` 入口（_testTargetsCore）+ fixture 工程与 tooling 准备
    │   │   ├── builder_fixtures.z42    builder 命令行与 manifest 目标声明式夹具套件；损坏状态与插件顺序检查留在 targets
    │   │   ├── targets_selfcheck.z42   真实 z42b 发现链路的候选名去重与缺失选择回归，随 manifest targets 跑
    │   │   ├── projects_selfcheck.z42  工具链工程发现、声明包名与标准 / 命名清单的真实 runner 回归
    │   │   └── example.z42             工程清单 `[[example]]` 编排（转发 `z42b test --examples` 并汇总报告）
    │   ├── app/                  `test app`：设备 / 平台测试
    │   │   ├── app.z42                 一条命令跑完设备测试（stage / build / assets / bundle / run）
    │   │   ├── platform.z42            平台 3 段测试的 dispatcher + 共享 phase②
    │   │   ├── {desktop,wasm,ios,android}.z42  各平台 backend
    │   │   ├── device_host.z42         宿主工程暂存（package-wasm 也用）
    │   │   ├── embedded.z42            嵌入式 test-host 调度（desktop/wasm/ios/android）
    │   │   ├── embedded_corpus.z42     语料枚举 SoT（`test app desktop` 与 `test list` 共用）
    │   │   ├── embedded_golden.z42     golden `.zbc` 与 stdlib 单元（经 `z42b --build-only`）发射及清单 JSON 组装
    │   │   ├── embedded_selfcheck.z42  bundle 回归：RID 类别采样与分片全覆盖随 `check xtask` 与 GREEN 的 `xtask contracts` stage 跑；编译失败与旧 manifest 的回归要 release VM，随 manifest targets 跑
    │   │   └── platform_selfcheck.z42  JUnit 报告的属性转义回归，随 `check xtask` 与 GREEN 的 `xtask contracts` stage 跑
    │   ├── docs/                 `test docs`
    │   │   ├── links.z42               相对链接死链 + 文档分层 / README 关联文档检查
    │   │   ├── examples.z42            `test docs examples`：学习手册配套示例门
    │   │   ├── examples_{book,run,transcript}.z42  书↔examples 引用校验、`*.console` 会话重放与改写
    │   │   ├── examples_parallel.z42  examples 会话的并行 worker 队列（每个 worker 独占结果槽；报告与 --bless 留在调用方）
    │   │   ├── examples_selfcheck.z42  examples stage 跳过与显式 SDK 消费回归，随 stage 自检跑
    │   │   └── learn-prose-diag-allow.txt  学习手册正文里可不配演示的诊断码（examples_book 读）
    │   ├── check/                `check <name>`：静态检查与 xtask 自身契约回归（也是 GREEN 的 stage）
    │   │   ├── command.z42             `check` 的命令类：聚合与叶子都从登记表生成，这里不放名单
    │   │   ├── registry.z42            检查登记表（单源）：叶子名 = `check` 子命令 = GREEN 的 skip 键；docs、xtask 两个聚合，以及种子 SDK 契约回归的名单与执行器
    │   │   ├── registry_selfcheck.z42 登记表自身的回归：名字唯一、聚合有效、GREEN 与叶子一一对应、契约回归只有一个挂载点
    │   │   ├── {diagcodes,layout,ci_shell,proc_env,versions}.z42  诊断码 / 测试布局 / CI shell / 子进程环境 / 版本一致性
    │   │   ├── doc_lints.z42           stdlib 文档注释 W08xx 检查
    │   │   ├── readme_tree.z42         本 README「源码结构」树 ↔ `scripts/` 下入库文件的双向对账
    │   │   ├── runtime_deps.z42        `check runtime-deps`：校验 interp-only / wasm32 依赖图不含 cranelift / z42-jit
    │   │   ├── layout_selfcheck.z42    requires-caps 的解析与校验回归（运行期只读首行、第二条声明报错），随 `check xtask` 与 GREEN 的 `xtask contracts` stage 跑
    │   │   └── checks_selfcheck.z42    诊断码检查与 ci-shell 扫描器回归，随 `check xtask` 与 GREEN 的 `xtask contracts` stage 跑
    │   └── sdk/                  桌面 SDK 验证：`package sdk --verify` 的执行器与自检（README 有功能索引）
    │       ├── verify.z42              入口 + 发行包夹具套件（用例在 `src/toolchain/launcher/tests/fixtures/package/`）+ golden 腿
    │       ├── goldens.z42             发行包 golden 编译 / 分模式运行，输出与退出码共同判定
    │       ├── goldens_selfcheck.z42   真实退出 0 / 7、输出不符和编译失败回归
    │       ├── package_selfcheck.z42   packages.toml 自检的聚合（`--verify` 的第一步）
    │       ├── {packages_config,install,release}_selfcheck.z42  清单解析 / 组件安装 / 发布归档各自的自检层
    │       ├── {cargo_artifacts,cargo_capture}_selfcheck.z42  Cargo 产物输入定位 / 捕获传输（stdout 逐字节一致、保留子进程退出码）的回归
    │       ├── runtime_output_selfcheck.z42  packages.toml `[runtime.output]` 的回归：各构建图 target-dir 由表决定、缺表回落、静态图须在动态图之下
    │       └── installer_selfcheck.z42 install-z42.{sh,ps1,bat,command} 的默认值 / 参数 / 转发 / 离线安装回归
    ├── package/            package 各 RID 类别 + 开发态组装 + 发行档组装
    │   ├── command.z42           `package` 族的命令类
    │   ├── dispatch.z42          sdk / runtime / workload 入口、cargo 助手、native/stdlib 拷贝与 source-identity 门
    │   ├── {desktop,ios,ios_dynamic,android,wasm}.z42  各 RID 类别的管道
    │   ├── dev.z42               `package dev-sdk` / `package ci`（只组装已编好的产物）
    │   ├── install.z42           组件安装：按 packages.toml 安装产物，将所有者 C 声明聚合为 native 统一头
    │   ├── installer_smoke.z42   `package installer-smoke`：用真实 install-z42.{sh,ps1} 对打包出的 SDK 归档跑离线安装冒烟
    │   ├── layout.z42            包结构门（`_pkgLayoutCheck`）
    │   ├── components.z42        runtime 组件装包：桌面动态闭包、移动端动态组件、静态归档与第三方导入库拷进包内 native/（SDK 与 runtime 包共用）
    │   ├── runtime_copier.z42    统一复制器：pack × rid → 源 → 目标清单（runtime 包、SDK 闭包、自检共用）
    │   ├── manifest.z42          runtime 包的 manifest.toml（嵌入者可机读的链接配方）
    │   ├── component_link.z42    同构建共享库闭包的重定位与签名
    │   ├── component_verify{,_c,_ios,_wasm}.z42  组件校验：Rust 宿主 / 纯 C 宿主 / iOS 导出 / WASM 重链接（`--verify` 与 bundle 校验）
    │   ├── fixtures/             组件校验用的 WASM 宿主夹具
    │   │   ├── wasm_components.rs    链接发行 .a 的 C-ABI 消费者（no_std，不经 Cargo 依赖）
    │   │   └── wasm_components.mjs   Node 侧加载 wasm 组件并执行探针的驱动脚本
    │   ├── test_workload.z42     **`package workload test`**：打 payload-only 的 test workload（`test` 是 workload 名，不是「测试」）
    │   ├── release.z42           `--archive`（包目录 → 归档）/ `package release`（desktop 合并 → SHA256SUMS → index → release-notes）
    │   └── release_rid.z42       `package release-rid`（单 RID 发布归档编排）、`--stage-dir` 暂存与已打包宿主 SDK/runtime 定位
    ├── flow/               `flow plan / run / graph / check / layout`：按改动文件选择要跑的流程（机制见 flows.md）
    │   ├── command.z42           `flow` 族的命令类
    │   ├── config.z42            flows.toml 解析与校验（键白名单、环检测、命令与输出名）
    │   ├── owners.z42            workspace 成员发现（改动选测与单包 runner 共用同一份结果）
    │   ├── unit_projects.z42     计划涉及的 stdlib / bench 工程与分片交集
    │   ├── planner.z42           归属匹配、影响传播、执行序、stage / 输出 / 本地命令推导
    │   ├── git.z42               PR base 解析、diff 与快照摘要（`flow plan` 建计划的输入）
    │   ├── library_impact.z42    stdlib 成员 → 引用它的测试 / bench 工程的影响面
    │   ├── serialization.z42     计划的 JSON 读写、GitHub Outputs、`flow plan / run` 入口与执行
    │   ├── graph.z42             输入、影响与前提边的 Mermaid 导出
    │   ├── layout.z42            `flow layout`：artifacts/ 的目录树与按路径查询（条目的路径取自 common/layout.z42 的单一定义）
    │   ├── selfcheck.z42         `check flows` / `flow check`：规划器回归入口
    │   ├── scope_selfcheck.z42   归属范围、库影响与发布准备条件的回归
    │   ├── consumers_selfcheck.z42  共用助手覆盖每个消费者的回归：按标识符引用找 common 下助手的消费者，核对其规则的 CI 产出
    │   ├── git_selfcheck.z42     真实 Git 下的计划创建与消费方回归
    │   └── merge_selfcheck.z42   PR 合并基线与 bench 拒绝条件的回归
    ├── ci/                 `ci <op>`：GitHub Actions 上的控制策略（验证范围、重试、发布、取消被取代的运行）
    │   ├── command.z42           `ci` 族的命令类
    │   ├── github.z42            GitHub API 传输层（可注入，离线自检用假实现）
    │   ├── host.z42              `ci test-host`：按共享计划选本机要跑的 stage 与 stdlib 矩阵
    │   ├── host_selfcheck.z42    宿主验证策略回归
    │   ├── main_scope.z42        `ci main-scope`：main 累计验证范围与是否需要发布
    │   ├── main_scope_selfcheck.z42  main-scope 回归
    │   ├── refresh.z42           `ci refresh-plan`：排队中的 main 任务对照已验证祖先 / 已发布资产刷新计划
    │   ├── refresh_selfcheck.z42 refresh-plan 回归
    │   ├── publication.z42       `ci check-publication`：拒绝过期或未校验的 nightly 发布
    │   ├── published.z42         nightly 应有资产清单与已发布清单的核对
    │   ├── nightly.z42           nightly release 的建立、上传与校验（传输可注入）
    │   ├── nightly_files.z42     `ci publish-nightly`：nightly 资产清单与发行说明
    │   ├── nightly_selfcheck.z42 nightly 发布回归
    │   ├── release.z42           `ci verify-release-version` / `ci publish-release`：正式 tag 发布的版本校验、prerelease 判定与创建
    │   ├── upload.z42            `ci upload-release`：发行资产上传（瞬态错误有界重试 + 回执校验）
    │   ├── upload_selfcheck.z42  upload-release 回归
    │   ├── retry.z42             `ci retry-runner`：hosted runner 未分配时的有界重试判定
    │   ├── retry_selfcheck.z42   retry-runner 回归
    │   ├── pr_supersede.z42      `ci supersede` 入口 + PR 上被新提交取代的旧运行取消
    │   ├── main_supersede.z42    main 上资产已被取代的旧运行取消
    │   ├── {pr,main}_supersede_selfcheck.z42  supersede 回归
    │   ├── bench.z42             `ci bench-scope`：bench-pr.yml 的基准检查范围
    │   ├── bench_gap.z42         `ci bench-gap`：base 与 PR 的 zbc/zpkg 格式与 stdlib 命名空间代差检测
    │   ├── selection_selfcheck.z42  改动选择与工作流文本的回归
    │   ├── shell_selfcheck.z42   对 ci-bootstrap / ci.yml 内联 shell 的实跑探针
    │   └── testdata/bootstrap-probe.sh  探针用的 z42c / z42vm / xtask 替身脚本
    ├── setup/              `setup`：各平台依赖 / 编辑器资产
    │   ├── command.z42           `setup` 族的命令类（不带子命令 = 安装）
    │   ├── install.z42           `setup [--os]`：按 versions.toml 装开发依赖
    │   ├── android.z42           Android SDK·NDK·模拟器
    │   ├── check.z42             `setup check`：只读在场校验
    │   ├── ci_tools.z42 / book_tools.z42 / wasm_opt.z42  固定版本的文档工具与 Binaryen 安装
    │   ├── ci_installers_selfcheck.z42  原生安装器离线回归（进程替身，无 Shell 探针）
    │   └── vscode.z42            生成 z42.tmLanguage.json + **`check vscode-syntax` 门**
    ├── bench/              性能测量：bench
        ├── command.z42           `bench` 族的命令类（不带子命令 = e2e；stdlib / vm / targets）
        ├── bench.z42 / baseline.z42  e2e 场景捕获 / 离线 baseline 对比
        ├── ab.z42 / statistics.z42  同 runner e2e A/B 编排 / 两层共用的判定数学（`--ab-selftest`）
        ├── statistics_selfcheck.z42  判定数学的纯函数夹具（`--ab-selftest` 的执行体）
        ├── prepare.z42 / prepare_files.z42 / prepare_selfcheck.z42  `bench prepare`：同形 base/head A/B 工具链准备（VM 别名、包拷贝、driver 回执）及其回归
        ├── micro_diff.z42         micro 报告匹配与跨轮判定
        ├── gc_pause.z42          GC 停顿指标解析（bench 场景头 `// gc-pause: report`）
        ├── micro.z42 / micro_selfcheck.z42  脚本 micro A/B 整轮捕获、可疑复测与失败传播（本地 / CI 共用）
        ├── micro_scope_selfcheck.z42  micro A/B 的 owner 范围回归，随 micro 自检跑
        ├── micro_report.z42      每次捕获的计时、范围与结果报告
        ├── vm.z42 / vm_selfcheck.z42  Rust VM Criterion runner 与真实 Cargo 夹具
        ├── criterion.z42         Criterion 置信区间报告
        ├── thresholds.z42 / thresholds_selfcheck.z42  bench 门禁阈值的单源（各模式默认值、停顿三元组、CI 门禁阈值）及其与 bench-pr.yml 的对账
        └── verdict_selfcheck.z42  `bench check`：入库判定夹具与退出码
    └── profile/            `profile`：单脚本性能剖析（cpu / heap / threads / e2e；samply / dhat / hyperfine + counter JSON）
        ├── command.z42           `profile` 族的命令类
        └── profile.z42           编译被测脚本并按维度剖析，四个维度的执行与 report.md 汇总
```

每个命令的详细 Usage 见 `xtask -h`（每层子命令 `-h` 自动生成）与各源文件顶部注释。

上面这棵树与 `scripts/` 下的入库文件由 `test/check/readme_tree.z42` 双向对账（`xtask check readme-tree`，
也随 `check docs`、`check xtask` 与 GREEN 执行）：在 `scripts/` 下增删文件要同步改树，否则检查报红；目录下的 `README.md` 不计入。

### 目录分层规则

`src/common/` 提供路径、进程、文件系统与共享索引操作，不反调命令实现；其中 `common/harness/` 是 test 与
bench 共用的执行机制，只被这两族调用。命令入口负责解析参数，具体处理函数按职责放在 `build/`、`test/`、
`package/`、`setup/`、`bench/`、`profile/`、`flow/`、`ci/`。`test/` 负责组合构建、执行与静态检查（静态检查在 `test/check/`，对外仍是
`xtask check <name>`；VSCode 检查复用 `setup/` 的生成逻辑）。`test/` 下按被测对象分子目录：产品用例放回所属组件，
xtask 的计划 / 调度回归作为 `*_selfcheck.z42` 与被测模块放在一起、接入对应自检；断言统一用 `common/selfcheck.z42` 的
`_gateAssert`（条件，说明），不在各自检文件里另写一份。新增用例的位置、执行器和确认步骤见
[测试用例组织规范](../docs/internals/src/devinfra/test-layout.md#1-用例放哪)。

被两个以上族用到的东西，就该上移到 `src/common/`——最底层的文件系统原语在
`src/common/fs.z42`，路径布局在 `src/common/layout.z42`，外部工具探测在 `src/common/toolset.z42`。

> ⚠️ **编译器不会拦你**：namespace 扁平（`Z42Xtask`）+ `include = ["src/**/*.z42"]`，
> 任何文件都能裸名调任何文件的函数，反向依赖不会报错、只会让人读代码时在目录间打转。
> 这条规则只能靠 review 守。

### 文件命名规则

目录说明职责，文件名不再带 `xtask_` 与族前缀。新增文件时按下表取名：

| 文件承担的角色 | 命名 | 例 |
|---|---|---|
| 某命令族的 `Command` 类 | `<族目录>/command.z42` | `src/build/command.z42`、`src/test/check/command.z42` |
| 命令或其一段的实现 | 所在目录 + 描述职责的名字 | `src/build/stdlib.z42`、`src/test/e2e/goldens.z42`、`src/package/wasm.z42` |
| 被多个命令共用的执行机制（不对应任何命令） | `src/common/harness/<名>.z42` | `src/common/harness/manifest_targets.z42` |
| 某模块的 throw-on-mismatch **自检层** | 与被测模块同目录的 `<模块>_selfcheck.z42` | `src/test/sdk/packages_config_selfcheck.z42`、`src/test/gate_selfcheck.z42` |

> `src/package/test_workload.z42` 打的是名为 `test` 的 workload，不是测试代码。

## 迭代注意点（自举边界与验证）

> 按改动类型的完整验证速查（改了编译器/stdlib/VM/xtask 各跑什么）：
> [`docs/internals/src/devinfra/testing.md`](../docs/internals/src/devinfra/testing.md)。

改本目录（乃至全仓）代码时，最容易踩的是**自举边界**：

- **语法/格式越界**：当前源码**不得使用比上一版已发布 nightly z42c 更新的语法或 zbc·zpkg 格式**
  ——新语法必须"support 先行、晚一个 nightly 再 use"，否则跨版本自举断链。改动 z42c
  （lexer/parser/codegen/格式 writer）或引入新语法后**必跑**边界检查：

  ```bash
  xtask test compiler bootstrap      # 下载 nightly z42c 编当前源，验证无越界
  ```

- **删种子/兜底路径**：必须与"为所有 cold-start 入口供种"作为**同一原子变更**；本地只能验
  warm 路径，cold 路径的全绿以 CI 为准。完整纪律见 [编译器自举](../docs/internals/src/compiler/self-hosting.md)。

- **改 xtask 源码后**：先重建再验证——`z42c build scripts/xtask.z42.toml --release` 产新
  `xtask.zpkg`，再跑 GREEN gate。


**commit 前验证**（GREEN 标准，按改动选范围）：

```bash
xtask test changed --dry-run                      # 计划：本地命令 + gate 取舍（见 internals/devinfra/flows.md）
xtask test --changed origin/main --merge-base     # 按改动范围的 GREEN（stage 组成见 internals/devinfra/test-gate.md）
```

开发中反复跑 `test changed`（按改动挑命令）或单跑某 stage（`test e2e --dir/--file` /
`test stdlib <lib>` / `--no-build`）；完整 gate 用于冷验证与改门禁自身。改打包系统时
另跑 `package sdk --verify`（packages.toml 自检 + 打包出的 SDK 端到端）；改增量编译
（IncrementalBuild / CacheStore / ZbcReader / IncrementalDriver）时另跑
`test compiler incremental`（暴力对账器：语料逐文件 touch，断言增量产物 == 全量产物逐字节 + 计时）。

## 关联文档

本 README 是**基础层**（干什么 / 怎么用 / 怎么开发）；设计思路与实现机制（深入层）见 book 工具链部分：

- [xtask：自举 dev CLI](../docs/internals/src/devinfra/xtask.md) —— 自举链路、CLI 分发架构、`--toolchain` 机制
- [按改动规划流程](../docs/internals/src/devinfra/flows.md) —— 本地与 CI 共用的配置、影响图、执行前提与计划校验
- [构建编排](../docs/internals/src/devinfra/build.md) —— 编译器 workspace 自建拓扑、stdlib 三阶段、不动点验证、golden 重生
- [开发基础设施概览](../docs/internals/src/devinfra/README.md) —— xtask 三条产线全景
- 操作手册（构建/测试的完整流程）：[`docs/internals/src/devinfra/`](../docs/internals/src/devinfra)

## 按改动选择 CI 资源

`flows.toml` 是目录归属、资源前提与正确性 / 性能消费者的配置入口。`check xtask` 用种子 SDK 验证规划、执行、清单、工作流契约与 runtime 构建图布局；`check bench-vm` 用小型 Rust 夹具验证 VM benchmark runner。`check docs` 聚合链接、诊断码、布局与 README 源码树；`check release-archives` 独立验证发布归档，不需要产品构建。检查登记在 `src/test/check/registry.z42`，一个检查只登记一次：叶子名就是 `check` 的子命令名，也是它作为 GREEN stage 时的 skip 键。控制层改动不因同属 xtask 而触发所有产品测试。
`test stdlib --plan` 与 `bench stdlib --plan` 保留计划所属包及分片；`bench vm --base <树>` 直接对两棵 Rust 树做 Criterion A/B。完整配置说明见[流程规划](../docs/internals/src/devinfra/flows.md)。

CI 文档工具安装使用 `xtask setup book-tools`，Binaryen 静态构建使用 `xtask setup wasm-opt`。
两者从 `versions.toml` 读取固定版本，默认安装到 `artifacts/tools/<tool>`；`--root` 指定目录，
`--force` 强制重装。成功后输出 bin 目录，并在 Actions 中写入 `GITHUB_PATH`。
文档工具在 Linux x64 优先下载发布包，下载不可用或其他宿主改用 Cargo；wasm-opt 需 Git、CMake 与 POSIX install。
`xtask ci check-installers all` 离线验证安装分支，不访问外部网络。

`xtask setup book-tools --check` / `xtask setup wasm-opt --check` 仅校验已有安装，不下载或构建，也不创建安装目录；
不能与 `--force` 同用。CI 在独立任务中准备一次 Binaryen，由 WASM 打包和浏览器分片恢复同一份产物并校验，
详见 [CI 拓扑](../docs/internals/src/devinfra/ci.md)。

示例会话重放默认按 CPU 数并行领取任务，输出按路径排序；会话内部仍按命令顺序执行。
`xtask test docs examples --jobs 1` 可串行复现，`--bless` 始终串行改写；完整语义见[学习手册示例](../docs/internals/src/devinfra/learn-examples.md)。

桌面 SDK 打包使用自己构建的 components 运行时编译并发布工具链程序，入口缺失直接报错。CI 的 host-package bootstrap 延后 VM 构建，仅准备 Rust、缓存和共享 zpkg；完整组件图及验证仍由 `package sdk` 执行。
