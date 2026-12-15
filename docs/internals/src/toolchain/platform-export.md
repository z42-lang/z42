# 平台发布与导出：动词模型

> 代码：`src/toolchain/launcher/src/launcher_export.z42`、`src/toolchain/builder/src/builder_publish.z42`、`src/toolchain/builder/src/builder_device.z42`
>
> 命令与旗标怎么敲 → [工具链参考](https://z42-lang.github.io/z42/reference/toolchain/index.html)；
> 产物形态的坐标系 → [部署模型](deployment-model.md)；工程生成细节 → [export](export.md)。

编译器负责脚本产物。普通单工程与工作区使用 z42c 的同一套编译策略，工作区按 `default_members` 或显式 `--workspace` 规划。显式 RID 构建使用 z42b 的编排与钩子。各命令通过 BuildLayout 查询配置目录。

## RID 的类别决定平台

平台不是子命令，是 `--rid` 的**类别**。加一个平台不增加命令。

| 前缀 | 类别 |
|---|---|
| `macos-` / `linux-` / `windows-` | desktop |
| `ios-` / `iossim-` | ios |
| `android-` | android |
| `browser-wasm` | wasm |

launcher 与 z42b 各有一份同构的映射（`_ridCategory` / `_familyOfRid`）——
launcher 用它决定把活派给谁，z42b 用它选 workload 族。

## 动词矩阵

| 命令 | 停止点 |
|---|---|
| build | 脚本编译结果写入 `dist` |
| run | 启动 VM、本地 HTTP 服务或设备应用 |
| export | 生成可继续编辑的平台工程，默认位于工程的 `projects/<rid>` |
| publish | 组装平台产物，默认位于配置目录的 `publish/<rid>` |
| test | 运行测试并收集结果 |

平台运行的本地设置由 launcher 在启动前解析。移动端构建由 `launcher_mobile_build.z42` 调用平台工具，自动生成的工程在配置目录的 `projects/<rid>`。Web 发布和预览共享运行时装配。各平台均将应用版本和 SDK 版本独立解析。

### desktop publish 的分工

`z42 publish --rid <desktop-rid>` 的实现横跨两个进程，分界线画得很清楚：

- **launcher 管「已装的东西在哪」**：定位工程清单、解析已装 desktop workload 里的
  `apphost-<rid>` stub，经 `Z42_APPHOST_TEMPLATE` 传下去。
- **z42b 管「怎么做出产物」**：检查可执行工程的 apphost 配置、确保 zpkg 最新、
  patch stub、搬 payload 与依赖。

这样切的收益是 z42b 的 publish **不含任何 runtime / workload 解析逻辑**，
也就不依赖 `z42.project` / `z42.build`——这对兼作 stdlib 测试运行器的 z42b 是硬约束
（见 [z42b](z42b.md#定位与进入方式)）。

stub 的解析序是 **工程 `[build] hooks` 现场产出 → `Z42_APPHOST_TEMPLATE` → 报错**。
第一条让带 hook 的工程免装 desktop workload；本仓的 `./xtask` 走的就是这条。

desktop workload 是**一个 RID 无关的包**，里面带每个桌面 RID 的 `apphost-<rid>`，
所以任意 host 都能 `publish --rid <别的桌面 RID>`——除了 macOS 目标必须在 macOS host 上签名。

## on-device test：同一套 `[Test]`，两个运行面

| 运行面 | 命令 | 用途 |
|---|---|---|
| **宿主**（默认、快） | `z42 test` | 内循环 / CI 主门；z42b 在宿主 VM 上反射跑 `[Test]` |
| **设备上**（慢、真） | `z42b test <bundle> --rid <设备 RID>` | 抓平台专属行为：PAL/fs、native interop、ABI、真机差异 |

用例只写一份，没有 per-platform 测试代码。

设备路径的职责切分是这页最容易搞错的一处：**z42b 是单目标执行器，不是舰队编排器**。
z42b 跑在宿主的 z42vm 上，它当然不可能「是」浏览器里或模拟器里的那个 runner；
所谓 `--run` 是在宿主上拉起平台原生驱动（playwright / xcodebuild / gradlew），
把暂存好的部署件注入进去，再把报告读回来。原生工具链（node / 浏览器 / Xcode / NDK）由编排方
（xtask）**预备**并把位置传进来（`--project` / `--report-dir` / `--node-bin`），z42b 只拥有**调用逻辑**。

z42b 接收**预编译的 runtime pack**。`--stage-only` 时将 wasm 的 `pkg-web/` 或 Android 的 `native/*.so` 与 C 头文件接入宿主工程，或使用 iOS 静态库与 C 头组装 SwiftPM 的 XCFramework。布局见 [workload-distribution](workload-distribution.md)。
pack 由 `Z42_RUNTIME_DIR` 指定（SDK 安装、CI 组包或本地构建目录），缺省取 SDK 里已装的 `runtimes/<rid>/<ver>/`。
仓库里的 xtask 在 `Z42_RUNTIME_DIR` 未设时先构建本地暂存产物，其中 iOS 可直接提供 `native/Z42VM.xcframework`。

两个子步骤可以单独跑（CI / 调试用），不带任何一个就是 stage + run：

| 旗标 | 做什么 |
|---|---|
| `--stage-only` | 组装 `{app, libs, bundle}` 部署件，并把 runtime pack 铺进宿主工程 / 部署目录 |
| `--run` | 在设备/模拟器上跑、回收报告（原生 runtime 与部署件须已就位） |

## 边界与限制

平台运行需要匹配的 Runtime Pack 和宿主工具链。移动端需要已安装的设备工具，iOS 发布需要 macOS 与 Xcode。自包含桌面应用仍需提供嵌入式宿主和标准库。
