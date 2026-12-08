# 测试流水线：两层模型（z42b 执行器 + xtask 编排器）

> 代码：`src/toolchain/builder/src/builder_test.z42`、`builder_device*.z42`、`src/libraries/z42.harness/src/BundleRunner.z42`、`scripts/src/test/app/embedded.z42`、`src/toolchain/workload/test/`
>
> gate 由哪些 stage 组成 → [测试门禁](test-gate.md)；各层怎么单跑、用例放哪 →
> [测试怎么跑](testing.md)。本页写**架构**：一份 test-bundle 是怎么从仓库语料走到设备上的。

z42 把「跑测试」拆成两层，各有单一 owner，**以 bundle manifest 为缝**：

| 层 | 角色 | 职责 |
|---|---|---|
| **z42b** | 单-bundle **执行器** | 编译 → 部署 → 运行**一个**目标 / bundle：`z42b test <target> [--rid <rid>]` |
| **xtask** | 语料 / fleet **编排器** | 仓库语料发现、编译、分片、聚合、门禁 |

缝 = 一份 test-bundle：`manifest.json`（`{cases:[…]}`）+ 可部署布局 `{app, libs, bundle}`。
xtask 组装 bundle，交 z42b 执行（host）或组装设备 deployable（device）。组装时 golden 用例经
`z42c --emit-zbc-batch` 按 worker 分片批量编译（与 `build test` 共用 `_compileGoldenBatch`），
stdlib `[Test]` 单元经 `z42b test --release --build-only` 并行编译。
每次重建先清空目标 bundle 目录；所有选中用例编译成功后才写 `manifest.json`。任一用例失败或选择集为空，
整包构建失败，不发布部分语料，也不保留上一轮的 manifest。单个 golden 用例使用同一条组包路径。

```
                  ┌──────────── xtask（fleet 编排器）────────────┐
 语料发现/编译/分片 → _buildTestBundle → manifest.json + {app,libs,bundle}
                  └──────────────────────┬───────────────────────┘
                                         │ 缝：bundle manifest / deployable
                  ┌──────────────────────▼───────────────────────┐
                  │            z42b（单-bundle 执行器）            │
 host:   z42b test <manifest.json> --rid host          → BundleRunner.RunBundle（in-process）
 device: z42b test <manifest.json> --rid <dev> --out D → 组装 {app,libs,bundle} deployable
                  └──────────────────────┬───────────────────────┘
                                         │ device deployable
        native build（wasm-pack / xcframework / cargo-ndk）+ 设备 RUN
        （Playwright / xcodebuild-sim / gradle）
```

## 1. 共享执行核：`Std.Harness.BundleRunner`

一份 test-bundle 的**执行算法**沉在 stdlib 的 `z42.harness`，被两个宿主共用：on-device agent
（`Z42.TestHost.Agent`，嵌入式 z42vm，每个平台同一段字节码）与 host 上的 z42b（in-process，
z42b 本就跑在 z42vm 上、依赖 `z42.harness`）。

```
BundleRunner.RunBundle(BundleCase[] cases, string bundleDir, string libsDir) → TestResult[]
    ├── golden case（Entry != null） → ModuleLoader.RunIsolated（每例独立 VM）+ 比对 stdout/expected
    └── unit case  （Entry == null） → Runner.RunModuleResults（共享 VM）
    → 聚合成一份 TestResult[]（golden 先、unit 后）
```

**关键设计**：`BundleRunner` **不吃 manifest 路径、不解析 JSON**——`z42.harness` 是基础库，
`TestReport` 刻意手写 JSON 以**避免依赖 `z42.json`**。因此 `manifest.json` → `BundleCase[]` 的解析
留在**各宿主**（agent 与 z42b 各自本就依赖 `z42.json`，各写一小段 adapter），只**共享算法**
（golden 隔离比对 + unit 跑 + 聚合），I/O glue 按宿主分。这样一份 bundle 在 host 与设备上跑出
**逐字节一致**的报告。

## 2. host 路径：z42b in-process，没有 testhost / agent 进程

`z42b test <manifest.json> --rid host`（或省略 rid）→ `builder_test` 识别 `.json` →
`_runBundleHost`：解析 manifest → `BundleRunner.RunBundle` → 按 `--format`（`pretty` / `json`）渲染
+ 退出码（任一失败 = 1）。golden 仍由 `RunGoldensIsolated` 起独立 VM，隔离语义不变。
xtask 的 `_testEmbedded` desktop 分支因此收缩为「组 bundle → 委托 `z42b test --rid host`」。

> **`--format json` 的契约是 stdout 只有机器可读的那一份。** 构建进度（`compiled: …`）必须改走
> stderr，否则消费方解析不了——实测症状是 xtask 转发 bench 时基线**静默捕获到 0 条**（且不报错）。
> 由 `BuildLog.SetToStderr(format == "json")` 保证。

`z42b test` / `z42b bench` 的其余目标形态（非 `.json`）：`.zbc` / `.zpkg` 直接当已编译产物跑；否则当项目清单处理
——清单里声明了 `[[test]]` / `[[bench]]` 等 dev target 就**按目标编译 + 运行**（目标在内存里派生
manifest、不落文件，父包身份直达编译器 ⇒ 测试可见父包 internal；`--jobs N` / `-j N` 由 `z42b` 原生
先建一次父包再分波拉起独立 worker 进程，按确定序汇总输出、JSON 与逐目标 JUnit），没声明则回落到「编译项目自身」。
显式目标的必填名与重名校验统一由 `z42.project` 的 `ManifestLoader` 承担。

工程测试与 benchmark 的宿主编排共用 `common/harness/tooling.z42` 的 `TargetTooling`：
工具路径与 z42b 参数在同一处组装，`test/tooling.z42` 统一准备 VM、driver、标准库和 builder，
单包直接委派给 `z42b <verb> <toml> [--jobs N]`。
example 目标直接使用 `Z42.Project.RunTarget`，源文件匹配交给 `SourceDiscovery`；
依赖按目标、section、工程的顺序合并，首个同名依赖生效。

## 3. device 路径：xtask 备好原生 runtime，z42b 组装 + 运行

`z42b test <manifest.json> --rid <device> [--out <dir>] [--project <host>] [--report-dir <dir>]`（libs 走 `Z42_LIBS`，runtime pack 走 `Z42_RUNTIME_DIR`）。
z42b 使用预编译的 runtime pack（wasm `pkg-web/`，iOS 静态库与 `native/include/`，Android `native/*.so` 与 `native/include/`）。
环境变量 `Z42_RUNTIME_DIR` 指定包目录，缺省取 SDK 里已装的包。xtask 在该变量未设时从源码编出暂存产物（`_buildDeviceRuntime` → `…/tests/runtime`），iOS 会直接提供已组装的 XCFramework。
sub-step flag 选粒度，默认无 flag = stage + run：

| flag | 语义 |
|---|---|
| `--stage-only` | 组装 deployable `<out>/{app,libs,bundle}`（`browser-wasm` 额外产 `files.json`，枚举前按 ordinal 排序保确定序），并把 runtime pack 铺进宿主工程（wasm 则铺进 `<out>`）|
| `--run` | 触发设备 runner + 回收报告（需 `--project`）|

per-platform driver（`builder_device.z42` 管 wasm；`builder_device_ios.z42`；
`builder_device_android.z42`）：

| rid | 原生 runtime（xtask 预备）| run（z42b spawn 原生工具）| report |
|---|---|---|---|
| `browser-wasm` | `wasm-pack build --target web` → `pkg-web/`；z42b 铺进 deployable，xtask 再叠 harness | `npx playwright test --config playwright.embedded.config.ts` | playwright 退出码（`run.js` 自断言 `window.__report`）|
| `ios-arm64` / `iossim-arm64` | cargo × slices（host + device/sim）+ `xcodebuild -create-xcframework`；z42b stage embedded 语料进 XCTest `Resources/embedded` | `xcodebuild test -scheme Z42VM -destination <sim>`（sim UDID 由 `xcrun simctl` 解析；**一次 boot 同跑全部**）| 解析 `Test Case … passed/failed` → `<--report-dir>/junit.xml` |
| `android-arm64` / `android-x64` | `cargo ndk -t <abi> build --release` → jniLibs（ABI 由 rid 解析）；z42b stage 语料进 `androidTest/assets/embedded` | `gradlew :z42vm:connectedAndroidTest`（**一次 emulator run 同跑全部**）| gradle 自产 junit |

合法 RID 值域：`host`（默认，in-process）、`browser-wasm`、`ios-arm64`、`iossim-arm64`、
`android-arm64`、`android-x64`；未知 RID 报错并列出合法值。`--run` 需 `--project`，
stage 需 `--out`。

xtask 保留**语料发现 / 编译 / 分片**与 native 工具**供给**（node / Xcode / NDK），把单目标的
deploy/run 交给 z42b；原生 runtime 的**构建**也留在 xtask。设备由运行它的工具启停（规则见
[测试用例组织规范](test-layout.md) §6）：iOS 模拟器由 `xcodebuild` 启动；android 由 z42b 负责——
`adb devices` 里已有设备（CI 的 emulator action、本地手动起的模拟器、手机）就复用、跑完不关；没有且给了
`--avd <name>` 就以 headless 方式启动该 AVD、等 `sys.boot_completed`、跑完只关自己起的那台
（`_runAndroidGradle`；adb / emulator 取调用方导出的 `ANDROID_HOME`）。

## 4. test-agent 的解析：dogfood `test` workload

设备 RID 上运行的 on-device test-agent（`z42.testagent.zpkg`）不是 xtask 树内现编、经参数交给 z42b
的临时产物，而是**已发布 `test` workload 的 payload**（见[打包引擎](packaging.md) §4）。
z42b 从**自己所在的 SDK** 解析它（`_ensureAgent`，`builder_device.z42`）：

```
1. home = Z42_HOME | reverse(Z42_PORTABLE_VM)            # <sdk>/bin/z42vm → <sdk>
2. 扫 <home>/runtimes/<ver>/workloads/test/z42.testagent.zpkg（按版本号从高到低，取装有它的最高版本）
3. 缺 → spawn `<home>/z42 workload install test [--from $Z42_WORKLOAD_SRC]` 后重扫
```

- **真实已装 SDK**：`z42 workload install test` 已把 agent 放进 workload 目录（步骤 2 命中），
  首次缺失走步骤 3 的 install-if-missing。装了多个版本时取最高版本——agent 与 runtime pack
  （同样取 `<home>/runtimes/<rid>/` 下的最高版本）是同一代发布的，要配对使用；版本按数值比
  （`0.10.0` 高于 `0.9.0`），`dev` 这类不是版本号的目录名低于任何版本号，只在别无选择时命中。
- **CI 的设备 job（dev-tree，没有 launcher）**：编译时把现编 agent 直接输出到 z42b 所属 SDK home
  的同一 workload 目录——`package workload test dev` 产出后拷进 `<home>/runtimes/dev/workloads/test/`
  （`<home>` 由 `Z42_PORTABLE_VM` 反推）。步骤 2 直接命中 ⇒ **无需 launcher spawn、无需下载归档**。
  这样 CI dogfood 的是「workload 布局 + z42b 解析」这套机制，用的却是当前源现编的 agent。

## 5. 为什么是这个形状

| 问题 | 取向 |
|---|---|
| 执行算法放哪 | 沉进 stdlib（`z42.harness`），**两个宿主共用一份**——否则 host 与设备会各写一套，报告迟早不一致 |
| manifest 解析放哪 | 留在宿主侧。基础库不能为了解析 JSON 而依赖 `z42.json`，而两个宿主本来就依赖它 |
| 设备构建放哪 | z42b。它是「单-bundle 执行器」这个角色的自然延伸；xtask 只做 fleet 级的事 |
| emulator / simulator 的生命周期放哪 | **不在 z42b**（android 尤其明显）。供给一台可用设备是 CI / 本地脚本的事 |
