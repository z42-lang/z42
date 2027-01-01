# scripts

## 职责

仓库的开发 CLI（**xtask**，自举 z42 程序，构建为仓库根原生 apphost `./xtask`）与冷启动安装脚本（`install-z42.{sh,ps1,bat,command}`）所在地。所有版本号单一来源为 `versions.toml`，包布局由 `packages.toml` 定义，运行时组件与编译配方由 `src/runtime/runtime.toml` 定义，按改动选测/CI 路由单一来源为 `flows.toml`。

自举破环原理、三层委派原则（CI → xtask → SDK）、`--toolchain`/`Z42_HOME` 机制、构建输出布局与 CI 控制策略均在实现内幕中维护，本页只保留命令入口、验证方式与源码树索引（`## 源码结构` 由 `xtask check readme-tree` 强校验）。

## 功能索引

全局选项（子命令前后皆可）：`--toolchain <dir>`（指定 `.z42` 布局 SDK 根，写入 `Z42_HOME`）、`--verbosity` / `-v <q|m|n|d|diag>`（默认 `minimal`）。

| 命令族 | 职责 | 主要子命令（详 `xtask <cmd> -h`） |
|---|---|---|
| `build` | 编译各组件、生成文档产物 | `runtime` / `compiler` / `stdlib` / `workload` / `toolchain [z42b]` / `test` / `all` / `docs [index]` |
| `test` | 按契约运行测试与增量自测 | 裸 `test`（GREEN gate）/ `changed` / `e2e` / `stdlib` / `compiler` / `toolchain` / `runtime` / `app` / `docs [links\|examples]` / `list` |
| `check` | 静态检查与 xtask 契约回归 | 聚合 `docs` / `xtask`；叶子 `doc-links` / `diagcodes` / `doc-lints` / `layout` / `readme-tree` / `flows` / `ci-shell` / `proc-env` / `versions` / `vscode-syntax` 等 |
| `package` | 组装开发态/发行包与发布汇总 | `dev-sdk` / `ci` / `sdk [--verify]` / `runtime` / `workload` / `release`（`--archive` 出归档） |
| `flow` | 按改动规划、执行与导出依赖图 | `plan` / `run` / `graph` / `check` / `layout` |
| `ci` | GitHub Actions 调度、宿主/设备测试编排与发布控制 | `test-host` / `test-ios` / `test-android` / `verify-prebuilt-vm` / `enable-kvm` / `main-scope` / `refresh-plan` / `check-publication` / `publish-nightly` / `upload-release` / `supersede` / `bench-scope` / `check-installers` |
| `setup` | 本机与 CI 平台依赖安装 / 校验 | `setup [--os android\|ios\|wasm]` / `setup vscode` / `setup book-tools` / `setup wasm-opt` / `setup check` |
| `bench` / `profile` | 性能基准、A/B 回归、缓存预热与单脚本剖析 | `bench [--quick\|--ab\|--micro-ab\|stdlib\|vm\|warm\|seed-base\|check\|prepare]` / `profile <script>` |
| `clean` / `run` | 清理产物 / 透传调用 launcher | `clean [tests\|bench\|intermediate\|all]` / `run <zpkg\|.z42>` |

## 基础用法

```bash
# 改了 scripts/src/**/*.z42 后增量重建 ./xtask（无需先 z42 build）
.z42/z42 publish scripts/xtask.z42.toml

# 常用开发命令
./xtask setup check                               # 检查本机依赖
./xtask build all                                 # 从源码编译 runtime + compiler + stdlib
./xtask test changed                              # 按改动运行受影响的窄检查
./xtask test changed origin/main --merge-base --gate  # 本地命令与 GREEN 合并去重
./xtask test changed origin/main --merge-base --gate --dry-run  # 只看执行顺序和跳过项
```

## 如何测试验证

```bash
./xtask check xtask                               # 仅需种子 SDK 的 xtask 规划与契约回归（含 readme-tree）
./xtask check docs                                # 文档链接、诊断码、布局与 scripts 源码树对账
./xtask test changed origin/main --merge-base --gate  # 合并前验证
```

> 改了 `scripts/src/` 后须先重建 `xtask`（`z42 publish scripts/xtask.z42.toml` 或 `z42c build scripts/xtask.z42.toml --release`），再跑上述检查；新语法/新 API 须遵守自举种子边界（`xtask test compiler bootstrap`）。

## 关联文档

- [xtask：自举 dev CLI](../docs/internals/src/devinfra/xtask.md) —— 三层委派、CLI 命令树、`--toolchain` 与冷启动自举链路
- [开发环境准备](../docs/internals/src/devinfra/dev-setup.md) —— 首次 clone、并行 worktree 供种与平台差异
- [按改动规划流程](../docs/internals/src/devinfra/flows.md) —— `flows.toml` 归属、影响传播与计划校验
- [构建编排](../docs/internals/src/devinfra/build.md) · [测试门禁](../docs/internals/src/devinfra/test-gate.md) · [怎么跑测试](../docs/internals/src/devinfra/testing.md) · [产物目录布局](../docs/internals/src/devinfra/artifacts-layout.md)
- [CI 拓扑](../docs/internals/src/devinfra/ci.md) · [打包引擎](../docs/internals/src/devinfra/packaging.md) · [性能基准与回归门禁](../docs/internals/src/devinfra/benchmarking.md)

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
    ├── Global.z42          包级公共全局导入（`Std.{Cli,Collections,IO,Json,Time,Toml}`）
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
    │       ├── generate.z42      `build docs`：在构建目录合成 reference、标准库 API、概览及类型导航
    │       ├── index.z42         `build docs index`：Rust 符号索引（`z42 doc` 查询用）
    │       └── book.z42          `build docs book`：在临时副本安装 Mermaid，构建门户与三本书 + 校验 `[ERROR]` / 未解析 include / 空代码块
    ├── test/               `test` 命令族与各类验证，按被测对象分子目录（见 test-layout.md §1）
    │   ├── command.z42           `test` 族的命令类 + LibUnitsCommand（test stdlib / bench stdlib 共用）
    │   ├── tooling.z42           stdlib / 目标 / example 共用的工具链准备与显式工具链覆盖
    │   ├── gate.z42              GREEN / e2e 编排 + stage 单源登记 / 只读列表 / 计时
    │   ├── gate_selfcheck.z42    stage 编排回归（skip / 必跑 / 首败 / 退出码），随 `check xtask` 与 GREEN 的 `xtask contracts` stage 跑
    │   ├── changed.z42           `test changed [--gate]`：直接消费 flow 计划的命令与 stage
    │   ├── changed_run.z42       选测输入复核与每次执行的独立 JSONL 记录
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
    │   │   ├── reference.z42           关键字与运算符表核对、章节覆盖报告和参考程序重放
    │   │   ├── links.z42               相对链接死链 + 文档分层 / README 关联文档检查
    │   │   ├── skills.z42              校验协作技能的元数据与索引登记
    │   │   ├── examples.z42            `test docs examples`：学习手册配套示例门
    │   │   ├── examples_{book,run,transcript}.z42  书↔examples 引用校验、`*.console` 会话重放与改写
    │   │   ├── examples_parallel.z42  用 Parallel.ForThreads 重放会话，按输入顺序汇报，--bless 串行执行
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
    │       ├── goldens_selfcheck.z42   退出码、输出、编译与启动失败、JIT 过滤回归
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
    │   ├── dev_workload.z42      **`package workload dev`**：打平台无关的 `dev` 能力 workload（`templates/` 工程模板集 + `z42.testagent.zbin`）
    │   ├── editors.z42           发布汇总用的独立编辑器扩展归档
    │   ├── install.z42           组件安装：按 packages.toml 安装产物，将所有者 C 声明聚合为 native 统一头
    │   ├── installer_smoke.z42   `package installer-smoke`：用真实 install-z42.{sh,ps1} 对打包出的 SDK 归档跑离线安装冒烟
    │   ├── layout.z42            包结构门（`_pkgLayoutCheck`）
    │   ├── components.z42        runtime 组件装包：桌面动态闭包、移动端动态组件、静态归档与第三方导入库拷进包内 native/（SDK 与 runtime 包共用）
    │   ├── runtime_copier.z42    统一复制器：pack × rid → 源 → 目标清单（runtime 包、SDK 闭包、自检共用）
    │   ├── manifest.z42          runtime 包的 manifest.toml（嵌入者可机读的链接配方）
    │   ├── component_link.z42    同构建共享库闭包的重定位与签名
    │   ├── component_verify{,_c,_ios,_wasm}.z42  组件校验：Rust 宿主 / 纯 C 宿主 / iOS 导出 / WASM 重链接（`--verify` 与 bundle 校验）
    │   ├── release.z42           `--archive`（包目录 → 归档）/ `package release`（合并桌面零件、打包扩展、生成校验清单与索引）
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
    │   ├── compiler_graph_selfcheck.z42  编译器工作区的依赖方向、成员与循环检查，随 `check xtask` 执行
    │   ├── github.z42            GitHub API 传输层（可注入，离线自检用假实现）
    │   ├── host.z42              `ci test-host`：按共享计划选本机要跑的 stage 与 stdlib 矩阵
    │   ├── host_selfcheck.z42    宿主验证策略回归
    │   ├── device.z42            `ci verify-prebuilt-vm` / `ci enable-kvm` / `ci test-ios` / `ci test-android`：预建宿主 VM 校验与模拟器执行编排
    │   ├── device_selfcheck.z42  `setup-z42-sdk` 安装器委派、Android 模拟器运行器与 `.github/` 全量 `xtask` 委派纪律回归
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
    │   ├── track.z42             失败用例和最终 A/B 回归的 Issue 跟踪
    │   ├── track_selfcheck.z42   日志分类、复测和去重回归
    │   ├── pr_supersede.z42      `ci supersede` 入口：清理被新提交取代或已关闭/合并的 PR 运行与已必败的旧 main 运行
    │   ├── pr_supersede_selfcheck.z42  过期/已关闭 PR 与必败旧 main 运行清理回归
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
        ├── command.z42           `bench` 族的命令类（不带子命令 = e2e；stdlib / vm / warm / seed-base / targets）
        ├── bench.z42 / baseline.z42  e2e 场景捕获 / 离线 baseline 对比
        ├── ab.z42 / statistics.z42  同 runner e2e A/B 编排 / 两层共用的判定数学（`--ab-selftest`）
        ├── statistics_selfcheck.z42  判定数学的纯函数夹具（`--ab-selftest` 的执行体）
        ├── prepare.z42 / prepare_files.z42 / prepare_selfcheck.z42  `bench prepare`：同形 base/head A/B 工具链准备（VM 别名、包拷贝、driver 回执）及其回归
        ├── micro_diff.z42         micro 报告匹配与跨轮判定
        ├── gc_pause.z42          GC 停顿指标解析（bench 场景头 `// gc-pause: report`）
        ├── micro.z42 / micro_selfcheck.z42  脚本 micro A/B 整轮捕获、可疑复测与失败传播（本地 / CI 共用）
        ├── micro_scope_selfcheck.z42  micro A/B 的 owner 范围回归，随 micro 自检跑
        ├── micro_report.z42      每次捕获的计时、范围与结果报告
        ├── vm.z42 / vm_selfcheck.z42  Rust VM Criterion runner、缓存预热 / 基线依赖拷贝与真实 Cargo 夹具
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
bench 共用的执行机制（`unit_projects.z42` 的单元工程集同时供 `flow/unit_projects.z42` 规划切片）。命令入口负责解析参数，具体处理函数按职责放在 `build/`、`test/`、
`package/`、`setup/`、`bench/`、`profile/`、`flow/`、`ci/`。`test/` 负责组合构建、执行与静态检查（静态检查在 `test/check/`，对外仍是
`xtask check <name>`；VSCode 检查复用 `setup/` 的生成逻辑）。`test/` 下按被测对象分子目录：产品用例放回所属组件，
xtask 的计划 / 调度回归作为 `*_selfcheck.z42` 与被测模块放在一起、接入对应自检；断言统一用 `common/selfcheck.z42` 的
`_gateAssert`（条件，说明），不在各自检文件里另写一份。新增用例的位置、执行器和确认步骤见
[测试用例组织规范](../docs/internals/src/devinfra/test-layout.md#1-用例放哪)。

被两个以上族用到的东西，就该上移到 `src/common/`——最底层的文件系统原语在
`src/common/fs.z42`，路径布局在 `src/common/layout.z42`，外部工具探测在 `src/common/toolset.z42`。

> ⚠️ **扁平命名空间的分层门禁**：namespace 扁平（`Z42Xtask`）+ `include = ["src/**/*.z42"]`，
> 编译器自身不拦截反向调用；`src/flow/consumers_selfcheck.z42`（随 `xtask check xtask` 与 GREEN 运行）
> 机械扫描标识符引用，禁止 `common/` 反向引用各命令族或 `common/harness/`，并限制 `common/harness/` 只被 `test/`、`bench/`、自检（`*_selfcheck.z42` / `flow/selfcheck.z42`）及规划切片（`flow/unit_projects.z42` → `unit_projects.z42`）消费。

### 文件命名规则

目录说明职责，文件名不再带 `xtask_` 与族前缀。新增文件时按下表取名：

| 文件承担的角色 | 命名 | 例 |
|---|---|---|
| 某命令族的 `Command` 类 | `<族目录>/command.z42` | `src/build/command.z42`、`src/test/check/command.z42` |
| 命令或其一段的实现 | 所在目录 + 描述职责的名字 | `src/build/stdlib.z42`、`src/test/e2e/goldens.z42`、`src/package/wasm.z42` |
| 被多个命令共用的执行机制（不对应任何命令） | `src/common/harness/<名>.z42` | `src/common/harness/manifest_targets.z42` |
| 某模块的 throw-on-mismatch **自检层** | 与被测模块同目录的 `<模块>_selfcheck.z42` | `src/test/sdk/packages_config_selfcheck.z42`、`src/test/gate_selfcheck.z42` |

> `src/package/dev_workload.z42` 打的是名为 `dev` 的能力 workload（工程模板 + test-agent），不是开发草稿。
