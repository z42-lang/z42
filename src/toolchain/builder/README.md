# toolchain/builder — z42 构建编排器（`z42b`）

## 职责

z42 项目「编译 → 发布」**全流程的构建编排器**：读 `z42.toml` / `--rid` →
装配并驱动 [`z42.build`](../../compiler/z42.build) 管线，逐相位调度执行
（Resolve → Compile → Trim → Assets → Configure → GenerateProject → NativeBuild → Package）。
编译为 `z42b.zpkg`（Exe-mode），由 launcher 命令分发调用
（`z42 build` / `publish` / `export` / `run --rid` / `test`）。

类比关系（沿用 launcher 的「z42 源 → zpkg → apphost」模式）：

```
src/toolchain/builder/src/*.z42  →  z42b.zpkg  →  apphost z42b
（同 launcher 模式：launcher/src/*.z42 → launcher.zpkg → z42）
```

**不做**：
- **编译本身** —— 经 `z42c.pipeline` 的 `ICompiler` 接口（定义于 `z42c.pipeline`）**在进程内**调编译器库（z42c）。
  与独立 `z42c.driver` CLI **引用同一份实现，不 fork z42c 子进程**；本模块只编排 + 注入。
- **平台专属实现** —— 住各 workload 的 `*.workload.zpkg`（`: WorkloadBase` 子类）。
- **管线接口/相位流程定义** —— 住 [`src/compiler/z42.build/`](../../compiler/z42.build)
  （`Pipeline` / `IPipelineContext` / `ICompiler` / `WorkloadBase` / `BuildHooks`）。本模块是**驱动方**。

## 功能索引

| 功能 | 入口 / 文件 |
|------|-----------|
| 命令路由（new / test / bench / clean / publish / build / export） | `src/builder_cli.z42` |
| 工作区根逐成员 build / test / bench / clean（`default_members`，`--workspace` = 全部） | `src/builder_workspace.z42` |
| 显式图 build 的隔离 worker 与完成产物复用 | `src/builder_workspace_worker.z42`，`--package-jobs` |
| 私有源码运行期闭包 | `src/builder_runtime_sources.z42`；只沿私有边选择成员，shared 分支不额外播种其子树 |
| 管线编排与编译器注入 | `src/builder.z42` 的 `_orchestrate` / `_hostCompiler` |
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
默认测量本次构建的 builder，也可以用 `Z42_PACKAGE_BENCH_BUILDER` 指定被测的 `z42.builder.zpkg`。基准按串行参考核对主包及 release sidecar 哈希，不代替真实工程整体 A/B。

`tests/fixtures/` 放 harness 驱动的夹具工程，不是 `[Test]` 单元。常规 CLI 断言用
[z42b 夹具](tests/fixtures/z42b/README.md)的 `expect.toml`，复用通用引擎；状态构造与插件顺序检查保留专用代码。约定见
[测试用例组织规范](../../../docs/internals/src/devinfra/test-layout.md)。

## 关联文档

- 设计与机制：[z42b 构建编排器](../../../docs/internals/src/toolchain/z42b.md)、[launcher](../../../docs/internals/src/toolchain/launcher.md)

## 核心文件（`src/`）

| 文件 | 职责 |
|------|------|
| `src/builder_cli.z42` | **CLI 路由**（对照 `launcher_cli.z42`）：`Std.Cli` 嵌套 router + dispatch。verbs：new / test / bench / clean / publish（用户经 `z42` 到达，帮助名写 `z42 <verb>`）+ build / export（编排方直接调用）|
| `src/builder.z42` | **编排核心**：`_orchestrate` 选路径 → 构造 `Pipeline`（注入 `ICompiler` + workload + hooks）+ `PipelineContext` → `Run`；`_hostCompiler` 直接构造静态依赖的 `Z42cCompiler`，部署须包含编译器闭包|
| `src/builder_commands.z42` | **命令处理**：build / export / publish 共用 `_runVerb`（ManifestLoader → Target → `_orchestrate`）|
| `src/builder_hooks.z42` | 项目 build hook 注入：`[plugins]` 里带 hook 位的插件（工程条目经 ICompiler 代建）反射全部 `BuildHooks` 具体类，多者经 `CompositeBuildHooks` 按声明序调用；`[dependencies]` 的预构建包先按包类型分流，普通库进入编译解析域，exe 按 deploy 策略装配其产物与 DEPS 闭包。哪些包是插件、依赖库里携带了哪些插件，判据与 z42c 是同一份（`z42c.pipeline` 的 `PluginResolution.TryRouteDeps` 与 `PluginCarry.CollectCarried`），这里只取 hook 位加载；旧 `[build] hooks` 目录写法已删除（1b） |
| `src/builder_prebuilt_deps.z42` | 普通预构建依赖按声明所在工程解析。构建独立 exe 时，根工程和源码 path 闭包成员的预构建运行依赖共同装配，使用各自的 deploy 策略与同一份目标路径冲突检查。 |
| `src/builder_new.z42` | **`new` 脚手架**：生成 z42.toml + src 模板（exe/lib）+ .gitignore + README；工程名校验、`--path` 为父目录 |
| `src/builder_test.z42` | **test / bench**：反射式 `[Test]`/`[Benchmark]` 运行器。target 双形态：已编译 `.zbc/.zpkg` 直跑 / 工程 `z42.toml`（或无 target）→ compile-then-test |
| `src/builder_workspace.z42` | **工作区根**：`_wsDispatch` 判目标、按 `WorkspacePlan.PlanDefault` / `PlanLayout` 逐成员跑；`WsSiblings` 登记本轮已建成员（编译期排在 Z42_LIBS 前、path 闭包复用、测试产物旁并置）|
| `src/builder_dev_targets.z42` | test / bench 目标从真 manifest 解析并在内存派生 `ProjectManifest`（保留父包身份）|
| `src/builder_publish.z42` | **desktop publish**：产 apphost + `[platform.desktop]` `bin`/`payload` 布局 + 依赖/native/payload 落位；launcher 转发 `z42 publish` 至此 |
| `src/builder_publish_build.z42` | publish 前每次经 z42c 增量编一遍；`--no-build` 保留「就用现成字节」供 xtask 的 SDK 组装 / 自举不动点路径 |
| `src/builder_publish_sidecar.z42` | publish 时把 `<name>.runtimeconfig.toml` 侧车随 zpkg 一起搬进部署布局 |
| `src/builder_apphost.z42` | **apphost patcher 的唯一实现**（`_pubProduceApphost`）；xtask 打包经 `z42b publish` 复用。MAGIC 须与 Rust stub 同步 |
| `src/builder_device{,_ios,_android}.z42` | 设备 RID 的 build + deploy + run 驱动（wasm / iOS 模拟器 / Android 模拟器），`xtask test app` 委托于此 |
| `src/builder_pins.z42` | 由 `scripts/versions.toml` 生成的平台版本常量（xtask 生成、不入库）|
| `hooks/hooks.z42` | z42b 自身的 build hook：编译前把 `versions.toml` 常量渲染成 `builder_pins.z42` |
| `tests/fixtures/` | harness 驱动的夹具工程（`manifest-targets/`、`z42b/`）|

## 依赖关系

- 静态依赖 [`z42c.pipeline`](../../compiler/z42c.pipeline)（编译契约与实现）、
  [`z42.build`](../../compiler/z42.build)（管线框架）、
  [`z42.package`](../../compiler/z42.package)（包元信息）与
  [`z42.project`](../../compiler/z42.project)（`z42.toml` 模型与依赖规划）。
- 编译阶段在进程内调用 `Z42cCompiler`；声明的 hook 插件与 workload 仍按构建配置加载。经 `extern` 调 VM native 原语
  （Sign / Archive / Hash / Download / ProbeVersion，住 `runtime`）。
- 被 launcher 命令分发调用（见 [`docs/internals/src/toolchain/launcher.md`](../../../docs/internals/src/toolchain/launcher.md)）。

Publish consumes a successful build’s per-application runtime selection; shared dist presence alone does not make a dependency private. Manually assembled `--no-build` input without a selection record keeps colocated DEPS traversal.
