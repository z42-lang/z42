# toolchain/builder — z42 构建编排器（`z42b`）

## 职责

z42 项目生命周期与构建编排器：基于 `Std.Cli.Command` 提供 `new` / `build` / `test` / `bench` / `clean` 与桌面端 `publish`。
读 `z42.toml` / 工作区清单 / `-p` / `--rid` → 负责工作区 `default_members` 规划、成员间产物可见性（`WsSiblings`）、`BuildHooks` 相位注入、反射式 `[Test]` / `[Benchmark]` 执行以及桌面端 apphost 打包。
编译为 `z42.builder.zbin`（Exe-mode），由 launcher 单向转发调用（`z42 new` / `build` / `test` / `bench` / `clean` / 桌面端 `publish`），也可直接运行 `bin/z42b`。

类比关系（沿用 launcher 的「z42 源 → zpkg → apphost」模式）：

```
src/toolchain/builder/src/*.z42  →  z42b.zbin  →  apphost z42b
（同 launcher 模式：launcher/src/*.z42 → launcher.zbin → z42）
```

**不做**：
- **纯编译前端/后端实现** —— SDK 态 `z42b build` 与 `z42b publish` 将包编译委派给同址 `bin/z42c`（存在 `BuildHooks` 时经 `ApplicationCompiler` 包入 `BuildPipeline` 执行相位回调）；独立 / 开发树模式（无同址 `bin/z42c`）与派生 `test`/`bench` 目标通过 `z42c.pipeline` 的 `Z42cCompiler` 在进程内执行同一编译管线。
- **应用运行与跨平台工程导出** —— `run`、`export` 与非桌面端 `publish` 归顶层 `z42` launcher，z42b 不反向调用 launcher。
- **管线接口/相位流程定义** —— 住 [`src/compiler/z42.build/`](../../compiler/z42.build)
  （`BuildPipeline` / `IPipelineContext` / `ICompiler` / `WorkloadBase` / `BuildHooks`）。本模块是**驱动方**。

## 功能索引

| 功能 | 入口 / 文件 |
|------|-----------|
| 声明式命令树（`BuilderCommand`：new / build / test / bench / clean / publish）与 `CleanPlan` | `src/builder_cli.z42` |
| 单包构建、`-p` 成员定位、SDK `z42c` 委派与进程内编译回退 | `src/builder_commands.z42`、`src/builder_application.z42` |
| 工作区根逐成员 build / test / bench / clean（`default_members`，`--workspace` = 全部） | `src/builder_workspace.z42` |
| 显式图 build 的隔离 worker 与完成产物复用 | `src/builder_workspace_worker.z42`，`--package-jobs` |
| 私有源码运行期闭包 | `src/builder_runtime_sources.z42`；只沿私有边选择成员，shared 分支不额外播种其子树 |
| 管线编排与 hook 编译 | `src/builder.z42` 的 `_orchestrate` / `_hostCompiler` |
| 反射式 `[Test]` / `[Benchmark]` 运行 | `src/builder_test.z42` |
| desktop publish（apphost + payload；应用与依赖先预检再复制；按主包 DEPS 选择 dist 中的托管依赖） | `src/builder_publish.z42`、`src/builder_apphost.z42` |
| 设备 RID 构建 + 部署 + 运行 | `src/builder_device*.z42` |

## 基础用法

```bash
z42 build / z42 publish / z42 test     # 经 launcher 转发到 z42b
```

完整命令参考见 [z42 / z42c / z42b 命令参考](../../../docs/reference/src/toolchain/cli-z42c-z42b.md)。

## 如何测试验证

```bash
xtask test toolchain builder      # tests/fixtures/{manifest-targets,z42b}/ 夹具：[[test]] / [[example]] / [[bench]] target、清单段、build hook、孤儿源守卫
z42 bench src/toolchain/builder --name package-graph
xtask test stdlib       # z42b 作为 [Test] 运行器跑全部 stdlib 单元
```

`builder/z42.toml` 中的 `[[bench]]` 声明了四包菱形构建基准 `package-graph`。
从仓库根运行 `z42 bench src/toolchain/builder --list` 可列出该目标。
测试夹具和串行参考构建在计时前准备。每次测量包含父进程及 worker 启动，full-reset 场景还包含清除夹具产物。
默认测量本次构建的 builder，也可以用 `Z42_PACKAGE_BENCH_BUILDER` 指定被测的 `z42.builder.zbin`。基准按串行参考核对主包及 release sidecar 哈希，不代替真实工程整体 A/B。

`tests/fixtures/` 放 harness 驱动的夹具工程，不是 `[Test]` 单元。常规 CLI 断言用
[z42b 夹具](tests/fixtures/z42b/README.md)的 `expect.toml`，复用通用引擎；状态构造与插件顺序检查保留专用代码。约定见
[测试用例组织规范](../../../docs/internals/src/devinfra/test-layout.md)。

## 关联文档

- 设计与机制：[z42b 构建编排器](../../../docs/internals/src/toolchain/z42b.md)、[launcher](../../../docs/internals/src/toolchain/launcher.md)

## 核心文件（`src/`）

| 文件 | 职责 |
|------|------|
| `src/builder_cli.z42` | **CLI 路由**（对照 `launcher_cli.z42`）：`Std.Cli` 嵌套 router + dispatch。verbs：new / test / bench / clean / publish（用户经 `z42` 到达，帮助名写 `z42 <verb>`）+ build / export（编排方直接调用）|
| `src/builder.z42` | `_orchestrate` 构造 `BuildPipeline` 和 `PipelineContext`，沿用默认编译器并注入 workload 与 hooks。`_hostCompiler` 为 hook 检查和编译单独构造 `Z42cCompiler`。部署须包含编译器闭包。 |
| `src/builder_commands.z42` | **命令处理**：build / export 共用 `_runVerb`（ManifestLoader → Target → `_orchestrate`）|
| `src/builder_hooks.z42` | 项目 build hook 注入：`[plugins]` 里带 hook 位的插件（工程条目经 ICompiler 代建）反射全部 `BuildHooks` 具体类，多者经 `CompositeBuildHooks` 按声明序调用；`[dependencies]` 的预构建包先按包类型分流，普通库进入编译解析域，exe 按 deploy 策略装配其产物与 DEPS 闭包。哪些包是插件、依赖库里携带了哪些插件，判据与 z42c 是同一份（`z42c.pipeline` 的 `PluginResolution.TryRouteDeps` 与 `PluginCarry.CollectCarried`），这里只取 hook 位加载；旧 `[build] hooks` 目录写法已删除（1b） |
| `src/builder_prebuilt_deps.z42` | 普通预构建依赖按声明所在工程解析。构建独立 exe 时，根工程和源码 path 闭包成员的预构建运行依赖共同装配，使用各自的 deploy 策略与同一份目标路径冲突检查。 |
| `src/builder_new.z42` | **`new` 脚手架**：生成 z42.toml + src 模板（exe/lib）+ .gitignore + README；工程名校验、`--path` 为父目录 |
| `src/builder_test.z42` | **test / bench**：反射式 `[Test]`/`[Benchmark]` 运行器。target 双形态：已编译 `.zbc/.zbin` 直跑 / 工程 `z42.toml`（或无 target）→ compile-then-test |
| `src/builder_workspace.z42` | **工作区根**：`_wsDispatch` 判目标、按 `WorkspacePlan.PlanDefault` / `PlanLayout` 逐成员跑；`WsSiblings` 登记本轮已建成员（编译期排在 Z42_LIBS 前、path 闭包复用、测试产物旁并置）|
| `src/builder_dev_targets.z42` | test / bench 目标从真 manifest 解析并在内存派生 `ProjectManifest`（保留父包身份）|
| `src/builder_publish.z42` | **desktop publish**：产 apphost + `[platform.desktop]` `bin`/`payload` 布局 + 依赖/native/payload 落位；launcher 转发 `z42 publish` 至此 |
| `src/builder_publish_build.z42` | publish 前每次经 z42c 增量编一遍；`--no-build` 保留「就用现成字节」供 xtask 的 SDK 组装 / 自举不动点路径 |
| `src/builder_publish_sidecar.z42` | publish 时把 `<name>.runtimeconfig.toml` 侧车随 zpkg 一起搬进部署布局 |
| `src/builder_trim.z42` | 自包含发布的标准库资格、保留闭包和体积报告 |
| `src/builder_trim_members.z42` | 独立静态类型的认证、跨包引用检查和成员组重写 |
| `src/builder_apphost.z42` | **apphost patcher 的唯一实现**（`_pubProduceApphost`）；xtask 打包经 `z42b publish` 复用。MAGIC 须与 Rust stub 同步 |
| `src/builder_device{,_ios,_android}.z42` | 设备 RID 的 build + deploy + run 驱动（wasm / iOS 模拟器 / Android 模拟器），`xtask test app` 委托于此 |
| `src/builder_pins.z42` | 由 `scripts/versions.toml` 生成的平台版本常量（xtask 生成、不入库）|
| `hooks/hooks.z42` | z42b 自身的 build hook：编译前把 `versions.toml` 常量渲染成 `builder_pins.z42` |
| `tests/fixtures/` | harness 驱动的夹具工程（`manifest-targets/`、`z42b/`）|

## 依赖关系

- 静态依赖 [`z42c.pipeline`](../../compiler/z42c.pipeline)（编译契约与实现）、
  [`z42.build`](../../compiler/z42.build)（管线框架）、
  [`z42.binary`](../../compiler/z42.binary)（包元信息）与
  [`z42.project`](../../compiler/z42.project)（`z42.toml` 模型与依赖规划）。
- 编译阶段在进程内调用 `Z42cCompiler`；声明的 hook 插件与 workload 仍按构建配置加载。经 `extern` 调 VM native 原语
  （Sign / Archive / Hash / Download / ProbeVersion，住 `runtime`）。
- 被 launcher 命令分发调用（见 [`docs/internals/src/toolchain/launcher.md`](../../../docs/internals/src/toolchain/launcher.md)）。

Publish consumes a successful build’s per-application runtime selection; shared dist presence alone does not make a dependency private. Manually assembled `--no-build` input without a selection record keeps colocated DEPS traversal.
