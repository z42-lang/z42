# 打包引擎（`packages.toml`）

> 代码：`scripts/packages.toml`、`scripts/src/package/`
>
> 本地怎么打一个包、RID 支持矩阵、发版流程、失败排查 → [打包与发版](release.md)；本页写**引擎本身**：
> 清单怎么组织、组件怎么产出、组装完为什么还有一道逐字节的门。

`xtask package` 把仓库产物组装成发行包。核心是数据清单 `scripts/packages.toml`：
**包装哪些组件由清单声明，怎么装由 kind 决定**——打包时按 include 顺序把每个组件**直接装进包目录**。
**加减包内组件只改一行 include，打包代码不动。**

## 1. 约束与取舍

- **数据驱动**：包的内容是清单（TOML），不是代码里硬编码的拷贝序列。
- **无隐形组件**：一切进包的东西都在组件注册表逐个登记（名字 → 产出方式 → 落点）。
- **声明 / 实现分离**：清单只说「哪个包有哪些组件、各落在哪」；「怎么装」按 kind 分派在
  `scripts/src/package/install.z42`，加组件不改分派代码。
- **跨平台同构**：四个 RID 类别（desktop / ios / android / wasm）共享同一套清单机制。

| 决策 | 选择 | 理由 |
|---|---|---|
| z42 程序类组件怎么产出 | 统一走 `z42 publish`（apphost kind）| 与用户发布自己的 app 是**同一套机制**——z42c / z42b 不享特殊待遇，机制被日常 dogfood |
| 组件间依赖 | **不设依赖段**：组件独立产出；include 顺序只影响拷贝顺序 | 组件内部依赖（如 z42c.driver 的兄弟包）由 `z42 publish` 自行解析拷贝，包层无需知道 |
| per-package 落点覆盖 | 不支持（dest 固定在组件注册表）| 当前无组件在两个包里需要不同落点；真需要再加，不预先设计 |
| runtime 包内容 | 仅 native + stdlib（不含 z42c / z42vm CLI）| runtime 包会跨 host 安装（如 android runtime 装在 macOS host），host 专属工具放进去无意义；自举种子由 SDK 包提供 |
| 运行时原生产物放哪 | SDK 的 `native/` 提供 Core、解释器、JIT、profiler、compression、crypto 与调试器；runtime 包另提供静态嵌入归档与 C 头 | SDK 使用动态运行时；runtime 保留各平台的嵌入链接形式 |

### SDK 动态运行时与 runtime 静态嵌入

z42vm 是薄启动器，通过 dlopen/LoadLibrary 加载统一 libz42，并解析版本化进程入口 `z42_main_v1`。参数处理、配置、panic hook、tracing 与宿主实现位于库内的 cli feature，启动器不调用 Rust VM 接口。

启动器优先使用 `Z42_RUNTIME_LIBRARY`，否则按可执行文件位置解析部署目录；开发构建路径由 xtask 注入。各桌面平台共用一个 z42vm bin，Windows 的 DLL 搜索方式在同一入口内适配，native/ 只承载库，不包含另一份 z42vm.exe。该进程入口由启动器按符号解析，不随嵌入 SDK 发布单独的进程入口头文件。

运行时组件在 `src/runtime/runtime.toml` 的 `[runtime.lib.*]` 中登记。`rids` 限定目标，`requires` 声明同包依赖，`forms` 指定独立交付的库形态，默认包括静态库和动态库。`[runtime.build.*]` 设置各平台的 Cargo 特性。`provider = true` 在移动端及 Web 增加独立构建的静态组件，保留 Core 的内置回退。提供方和标有 `portable_optional` 的组件不加入这些平台的默认链接列表。通用链接参数归 `src/runtime/.cargo/config.toml` 管理。

在 `src/runtime` 直接执行 `cargo z42-dynamic --profile release-dynamic`，即可在同一目录得到启动器、Core、JIT、调试器、分析器、压缩库和加密库。再执行 `cargo z42-interp --profile release-dynamic`，补齐同目录下的解释器。在裸构建目录运行依赖脚本标准库的程序时，将 `Z42_LIBS` 指向已编译的标准库目录。完整 SDK 按部署布局自动发现标准库。单独的 Cargo 调用避免特性合并导致 Core 重复导出解释器入口。只有这种需要隔离特性的组件才声明 `dynamic_alias`。

`xtask build runtime` 构建自举 VM。指定 `--rid host` 或具体 RID 时构建对应的嵌入库。`--linkage` 默认 `all`，可选 `static` 或 `dynamic`，Web 仅支持静态。Android 通过 cargo-ndk 指定 ABI。Wasm 的宿主文件按 profile 隔离。

```bash
./xtask build stdlib
./xtask build runtime --rid android-arm64
./xtask package runtime --rid android-arm64 --no-build
```

`package runtime` 默认编译所需原生库。`--no-build` 要求已有对应 RID 和 profile 的原生库及标准库，缺少原生构建产物时在清理旧包前报错。`--verify` 仍会编译验证用的消费端。`package release-rid --no-build` 复用发行流程准备的编译器与标准库，各目标的原生库仍由对应 runner 构建。

`scripts/packages.toml` 的 `[runtime.pack.*]` 选择组件和交付形态。复制、链接清单和布局检查都按目标与库形态筛选。`component.z42vm.runtime_pack` 引用桌面动态包，SDK 只取其中的动态库。标为 `tool` 的库不自动进入运行时包。SDK 组件可通过 `kind = "runtime-library"` 指定库和安装目录，应用私有库则由应用构建钩子发布，按项目的 `platform.desktop.payload` 所在目录校验。

Windows 完整 SDK 的 `native/` 包含 `z42.dll`、`z42_interp.dll`、`z42_jit.dll`、`z42_profiler.dll`、`z42_compression.dll`、`z42_crypto.dll` 和 `z42_debugger.dll`。Linux 和 macOS 使用对应的 `lib*.so` 和 `lib*.dylib`。桌面动态 Core 会加载 `z42_interp`，包括 JIT 回退和调试场景。静态宿主和移动端沿用内置解释器。行编辑器 `z42_repl` 只随 `programs/z42i/` 分发。

桌面 SDK 仅构建和分发一份 Core。普通运行与 `z42d dbg --dap` 使用同一个 `z42vm` 和 Core。调试会话启动时才加载 `z42_debugger`，未附加调试器的解释器使用无停点探测的执行循环。精简开发 SDK 与嵌入 runtime 包不附带调试组件。

发布库静态链接 Rust std。macOS 采用 @rpath 和 @loader_path，Linux 采用 $ORIGIN 与 $ORIGIN/../native，Windows 由启动器按 DLL 所在目录解析依赖。发布前检查闭包完整性，并将产物搬移到独立目录验证。

桌面 runtime 同时提供动态闭包和静态归档。Core 的 `libz42.a` / `z42.lib` 与其余组件归档同样由静态图产出的 rlib 经 `rustc --crate-type=staticlib` 统一生成并平铺在静态输出目录；宿主/workload 按需链接所选组件归档并显式调用 `z42_component_register_static` 登记。自定义分配器与 dhat 使用最终静态宿主 z42vm_static，避免改变动态组件的分配契约。

平台链接形式分别验证：Linux/macOS/Windows 与 Android 提供静态、动态两种形式；iOS 按 RID 提供 libz42.a 和 z42.framework，不在 runtime 包重复发布 XCFramework。SwiftPM 的静态适配封装由 workload 在本地生成。Browser WASM 提供静态归档及 C ABI 模块。不支持 JIT 的平台不编译 JIT/Cranelift。

静态封装从同一 Cargo 图的 JSON `compiler-artifact` 与 `build-script-executed` 记录读取依赖目录、宿主 proc-macro 目录和原生库搜索目录；不依赖 Cargo 内部的 `deps/` 布局。构建记录保留在构建目录，不随运行时包分发。 Android 的 cargo-ndk 会消费这些消息，因此静态构建通过透明的 Cargo 可执行文件转发器同时记录原始 stdout；元数据预检、编译参数、NDK 环境及退出码仍由原工具处理。转发器是宿主构建工具，不属于运行时包。

只读编译消费者可使用普通构建或 components 运行时，按所需 profile 选择已有入口；该选择不改变 Cargo 输出路径。静态 runtime 的探针使用本次同 profile 的 components 生产者，test workload 与桌面 C ABI 夹具也能消费该入口。仅验证打包 runtime 的桌面 C ABI 时不准备 z42b 和普通 VM；显式请求嵌入语料或单个 zbc 时仍准备 builder。

SDK 的工具链编译和 apphost 发布使用本次 components 产物目录中的 z42vm，与待发布的原生闭包同源。安装上下文只保留该产物目录，不再单独指定另一份宿主 VM；入口缺失或为空时拒绝执行，不回退普通构建目录。

共享 Rust std 在生产图构建成功后按该工具链暂存到产物目录。SDK、开发 SDK 和预编译 CI 产物的消费方从该目录复制匹配的 std，不查询接收机器的 rustup。缺失或有歧义时拒绝组包；刷新构建目录的 std 时清除旧版本。

### Native 统一头与模块所有权

C 声明统一位于 `src/runtime/include/`：宿主声明在 `z42_host.h`，组件链接声明在 `z42_components.h`，
共享原生协议在 `z42_abi.h` / `z42_native.h`，压缩模块声明在 `z42_compression.h`；`include/z42.h` 是统一发布入口，
只聚合这些声明，不保存领域的实现或重复声明。源码树与 SDK 消费方共享同一目录形态。

`_copyAbiHeaders` 在 `native/include/` 安装统一头 `z42.h` 和同目录的 `z42_abi.h`、`z42_host.h`、`z42_native.h`。
`_runtimeHeaderText` 将 `z42_compression.h` 和 `z42_components.h` 的声明展开到统一头。
Swift modulemap、JNI 与完整 C 调用方使用 `z42.h`。单独使用宿主 API 的调用方可包含 `z42_host.h`。

iOS 设备测试与发布安装都从 Runtime 构建 XCFramework，Swift 直接导入静态库提供的模块。Android 暂存与安装只记录 Runtime 头文件目录，JNI 构建从该处读取。
source-identity 检查比较发布头与同一展开过程的结果，其余源文件继续逐字节比较。

## 2. 构建 → 安装

```mermaid
graph LR
    subgraph 构建
        R[cargo build<br/>z42vm / libz42 / compression] --> CO[cargoOut]
        T[z42c 编工具链 zpkg<br/>launcher / z42b / z42d / z42i / workloads]
        L[build stdlib] --> F[stdlib flat]
    end
    CO -->|cargo-bin / cargo-native / cargo-native-ext| P[artifacts/packages/&lt;artifact&gt;/]
    F -->|stdlib-glob（按成员清单）| P
    T -->|apphost：z42b publish --output 包目录| P
    P --> M[manifest 生成<br/>+ source-identity 门]
```

先构建（cargo、工具链 zpkg、stdlib），再按包定义的 include **逐组件直接装进包目录**
（`_pkgInstallPackage` → 按 kind 分派），最后生成 manifest、跑 source-identity 门（§5）。

> 🔴 **没有暂存根**：组件不先产出到 `artifacts/publish/<comp>/` 再整目录拷进包，而是直接发布进包目录。理由：
> ① 固定形态组件本来就是从构建产物拷出来的，暂存只是多拷一遍；apphost 组件的 publish **不清空** `--output`，
> 各落各的 `bin/<名>` + `programs/<名>/`，可以直接发布进包目录；② ios / wasm / android 打包与 `package dev-sdk` 都直接往包目录写，两套做法并存没有必要；③ apphost 组件的工程路径
> 若在清单与打包代码里各写一份会漂移，所以只读清单的 `project`。runtime 包与 sdk 共享 stdlib 与 ext 动态库，
> 各自从同一份构建产物装，字节一致。

## 3. 清单的三层结构

| 层 | TOML 段 | 内容 |
|---|---|---|
| 包定义 | `[package.<name>]` | `artifact` 命名模板 + `include` 组件清单 + `manifest` 策略 |
| 组件注册表 | `[component.<name>]` | `kind`（产出方式）+ `project` + `dest`（包内落点）|
| 产出方式 | `kind` 枚举 | `apphost`（`z42 publish`）/ `cargo-bin` / `cargo-native` / `cargo-native-ext` / `stdlib-glob` |

三个包：

| 包 | include | 用途 |
|---|---|---|
| `sdk` | `z42vm`、`stdlib`、`z42c`、`launcher`、`z42b`、`z42d`、`z42i`、`desktop-debugger`、`docs`、`distribution` | 完整开发包 |
| `runtime` | `native`、`stdlib` | 嵌入场景（唯一带 libz42 + C 头的桌面包）；跨 host 安装 |
| `workload-desktop` | `apphost-stub` | 仅 apphost stub，per-RID 产出，`package release` 合并四 RID |

组件分两类，**纯按「谁控制它的构建」区分**：

- **① z42 组件**（`launcher` / `z42c` / `z42b` / `z42d` / `z42i`）自带 `[platform.desktop]`
  的 bin/payload 配置，统一经 `z42 publish` 产出。这套配置是**用户面**机制——任何人发布自己的 app
  用的都是它。`z42c.driver` 的非 stdlib 项目依赖（`z42c.optimization` / `z42c.semantics` / `z42c.emission` / `z42c.pipeline` 等）由
  `z42 publish` 自动解析、拷到同一落点 `programs/z42c/`，**因此不单独登记组件**，include 里只写
  一次 `"z42c"`（编译器域的其它包同样随 publish 落进 `programs/z42c/`，不进 `libs/`）。
  `z42i` 的托管入口和终端行编辑器部署在 `programs/z42i/`，共享的编译器包由运行时配置中的
  `probing-paths = "../z42c"` 解析。发行和开发 SDK 组装时都移除 apphost 的发布回执，回执用于增量发布时追踪文件归属。
- **② 固定形态组件**不经 publish，由 `scripts/src/package/install.z42` 按 kind 从构建产物
  拷进包，但**同样逐个登记**，不留「隐形」组件：`z42vm` / `apphost-stub` 是 `cargo-bin`；
  `native` 是 `cargo-native`（嵌入件 `libz42.{a,dylib,so}` / `z42.{lib,dll,dll.lib}` + 头文件 + ext 动态库，
  多文件但来源单一：同一个 cargo 工作区一次 build 产出）；`native-ext` 是 `cargo-native-ext`（只有 stdlib
  扩展动态库 `libz42_compression.*`）；两者都按**精确文件名白名单**从共享 cargoOut 拷（`_isEmbedLib` /
  `_isNativeExtLib`），残留的移动 facade、repl cdylib、compression 静态库因此进不来；`stdlib` 是
  `stdlib-glob`（加库会变，需要显式声明落点）。`distribution` 是 `zpkg`，SDK 只在
  `programs/distribution/` 放一份，launcher 和 `z42d` 经各自的运行时配置加载。

`dest` 与 `artifact` 一样支持 `{version}` / `{rid}` 展开——`apphost-stub` 需要它（落点按 RID 变化）。

**加一个新组件**（如某个新工具）= 它自己的 toml 写 bin/payload + 在 `packages.toml` 的 include
加一行。**新增一类产物**（新 `kind`）才需要动注册表的「形状」。`kind = "apphost"` 的组件登记后
自动进入 `build toolchain` 与 SDK 打包的构建序列（`_toolchainApphostTomls` 按注册表派生，工程在
`src/toolchain/` 下即算工具链程序），无需再往任何构建脚本里抄路径。

`build toolchain` 和 `package sdk` 共用组件编译步骤，每个工具链程序只直接编译一次。
launcher 的三个 workload 和 z42i 的 REPL 由 z42c 解析路径依赖时构建。所有程序编好后再用本轮的 z42b 发布。
`package sdk --verify` 检查各 workload 是否已随 launcher 安装。`build workload` 仍可单独编译这些库。

## 4. payload-only workload

除四个 per-RID **平台 tooling** workload（desktop / ios / android / wasm）外，还有**纯 payload** 的
**能力 workload**——目前是 **dev**（`templates/` 工程模板 + `z42.testagent.zpkg`，见[测试流水线两层模型](test-pipeline.md)）：
平台无关、无 per-RID apphost、无 runtime pack。三个特点：

- **不进 `packages.toml`**：由 `scripts/src/package/dev_workload.z42` 的 `_buildDevWorkload`
  **内联**编 agent、拷贝工程模板 + 写 manifest，不走 `[package.*]` 的 include-组件模型——它只包含预建
  zpkg 与静态模板树。`package workload dev [<version>]` 直接产出。
- **manifest 复用 `kind="workload-tooling"`** + `host=["*"]` + 无 runtime pack，载荷由
  `[contents.payload]` 段描述。安装侧 `runtimes=[]` ⇒ 天然跳过 bedding（与 desktop 同路径），
  故不需要新 kind 或新分支。
- **无 merge**：无 per-RID piece，一步 build 的目录即最终归档。CI 在 **macos-arm64 单 host** 建一次
  （平台无关，避免 4× 重复与同名冲突）。

## 5. source-identity 门：逐字节，且失联即红

每个包组装完（`_pkgFinish`）都跑 `_pkgSourceIdentityCheck`：**比对包内每一份从仓库拷进去的副本 vs
仓库源，逐字节**。C 聚合头以所有者 include 展开后的内容为源，使用与发布相同的展开过程。

**不是哈希**——直接读两个文件比字节，比 hash 更强（无碰撞面、不依赖外部工具）。
函数名不含 sha。仓里、CI 日志里出现的 "SHA invariant" 字样指的就是这道门。

规则表是「包内相对路径 ↔ 仓库源路径」（`_pkgIdentityRules`，`scripts/src/package/dispatch.z42`）：

| 规则 | 包内路径 | 仓库源 |
|---|---|---|
| stdlib libs | `libs/`（`.zpkg` + `.zsym`）| 扁平 stdlib dist |
| C ABI headers | `native/include/*.h` | `src/runtime/include/`；所有者相对 include 展开后的内容 |
| Runtime Swift module | `native/include/module.modulemap` | `src/toolchain/workload/ios/module.modulemap` |
| iOS Swift | `Sources/Z42VM/*.swift` | `src/toolchain/workload/ios/platform/Sources/Z42VM/` |
| Android Kotlin | `z42vm/src/main/java/**/*.kt` | `src/toolchain/workload/android/platform/…` |
| Android JNI bridge | `z42vm/src/main/cpp/z42vm_jni.c` | 同上 |
| Android CMakeLists | `z42vm/CMakeLists.txt` | 同上 |
| wasm js facade | `js/` | `src/toolchain/workload/wasm/platform/js/` |

一张表服务全部包类别：**包内不存在该路径 ⇒ 整条规则跳过**（desktop 没有 `Sources/`，ios 没有 `js/`）；
**源侧没有对应物 ⇒ 该文件不在本门管辖内**（包里可以有源树没有的产物）。

两条容易踩的设计点：

1. **「路径存在却 0 个文件可比」= 失败，不是警告。** 那意味着规则与拷贝点脱钩了，门在验一个不相干
   的东西 = 假保障。若只打 ⚠ 不计失败，则「本门要防的那个形状」自己复发时门是黄的不是红的。
2. **这个判据依赖「不预建空目录」。** 若 `_pkgSetupDir` 无条件预建 `libs/` 与 `native/include/`，
   而 ios/android/wasm 的 **workload pack** 根本不装这两类（它们在另一个 **runtime pack** 里）
   → 门会看见空壳，把「本包没有这一类」误判成「规则脱钩」，三个平台的 package job 全红。
   现在是**谁写谁建**：`_pkgCopyLibsOf` / `_copyAbiHeaders` / `_copyNativeLibs` 各自 ensure 自己的
   目标目录，空目录不会出现在发布包里。
**为什么是「包 vs 源」而不是「包 vs 包」**：上表每一类文件，各包里的副本都拷自**同一份仓库源**，
故 `A==源 ∧ B==源 ⟹ A==B`——**跨包 byte-identical 是本门的推论**。反过来不成立：两两比对只能证明
「大家一样」，证不了「大家都对」（所有包一致地拷了陈旧副本时跨包比对全绿）。且各包在独立 xtask
进程 / 独立 CI job 里打，`_pkgFinish` 只见得到一个 pkgDir，真做跨包比对得先改 CI 拓扑。

门跑在 SDK pack、desktop runtime pack，以及 ios/android/wasm 的 **runtime pack 与 workload pack** 上。
移动端/wasm 的 runtime pack 才是 `libs/` + `native/include/` 的真正落点。

### 5.1 包结构门：该有的在、不该有的不在、原生产物形态对

source-identity 只比「拷进来的东西和源一不一致」，管不到「该拷的拷没拷、不该发的发没发、编出来的原生库
形态对不对」。这些由 `_pkgLayoutCheck`（`scripts/src/package/layout.z42`）在同一个 `_pkgFinish` 里
接着判，桌面 workload 在生成处判；逐项打印 ✓ / ✗，一次报全。按包种类：

| 包 | 断言 |
|---|---|
| 桌面 SDK | `manifest.toml`、`libs/`、`bin/z42c[.exe]`、ext 动态库 `libz42_compression.*` 与 `libs/z42.compression.zpkg` 在；Core、解释器、JIT、采样器与调试器均在 `native/`，行编辑器仅在 `programs/z42i/`。静态归档、导入库、C 头与 apphost **不在**（只随 runtime 包 / 桌面 workload 发）；Linux 上 `bin/z42vm` 的硬 glibc 需求 ≤ `versions.toml` 声明 |
| 桌面 runtime | C 头在；macOS `libz42.a` + 各组件 dylib 的 install name 是 `@rpath/…`（`otool -D`）；Linux `libz42.a` + 各组件 `.so` 的 SONAME 正确（`readelf -d`）且硬 glibc 需求不超声明（`objdump -p`，只看 verneed flag `0x00`，`0x02` 是 Rust std 的弱引用）；Windows `z42.lib` / `z42.dll` / `z42.dll.lib` |
| 桌面 workload | `manifest.toml` + `apphost-<rid>` |
| iOS | tooling 提供 Swift 源码与 Package.swift。runtime 提供 libz42.a、z42.framework、`native/include/`（C 头与 `module.modulemap`）和 libs/。检查 Framework 的 arm64 架构、真机/模拟器平台、@rpath 身份与签名。XCFramework 由安装器组装 |
| Android | tooling 提供 Gradle 工程、Kotlin 门面和 JNI 桥。runtime 提供 `libz42.{so,a}`（用 `file` 检查 `.so` 架构）、`native/include/` 和 `libs/` |
| wasm | tooling：`package.json`、`js/`；runtime：`z42.wasm`（`wasm-tools validate` 通过且有导出）、`libz42.a`、`pkg-web/`、`pkg-nodejs/`、`libs/` |

读外部工具输出失败即判红并提示该装什么——「没装就跳过」等于没有门。

## 6. 实现分布

| 组件 | 位置 | 要点 |
|---|---|---|
| 顶层分发（按 RID）| `scripts/src/package/dispatch.z42` | desktop / ios / android / wasm 四管道；`_pkgFinish` = identity 门 + 结构门 |
| 包结构门 | `scripts/src/package/layout.z42` | `_pkgLayoutCheck(root, pkgDir, kind, rid)`，见 §5.1 |
| 清单解析 | `scripts/src/common/packages_config.z42` | `[package.*]` + `[component.*]` 读取、include 名解析 |
| 组件与共享调用 | `scripts/src/common/components.z42` / `scripts/src/common/process.z42` / `scripts/src/common/publish.z42` | 构建/打包共用组件列表、路径与工具进程参数 |
| runtime 组件图 | `scripts/src/common/runtime_index.z42` / `runtime_graph.z42` / `runtime_build.z42` / `runtime_static.z42` | `[runtime]` 域读取；各构建图的 target-dir 与 cargo 配方；动态 / 入口 / 移动端 / compression 图与静态图的构建、共享 std 暂存（`build runtime`、打包、设备测试共用）|
| runtime 组件装包 | `scripts/src/package/components.z42` | 从产物目录拷进包内 `native/`：桌面动态闭包、移动端动态组件、静态归档与它们点名的第三方导入库 |
| 组件安装 | `scripts/src/package/install.z42` | `_pkgInstallPackage`：按 include 逐组件、按 kind 分派直接装进包目录（固定形态组件拷贝，apphost 走 `z42b publish --output`）|
| desktop 管道 | `scripts/src/package/desktop.z42` | SDK 分段组装 |
| 移动 / 浏览器管道 | `scripts/src/package/{ios,android,wasm}.z42` | native 产物 + 平台 facade（SwiftPM / Gradle / npm）|
| 能力 workload | `scripts/src/package/dev_workload.z42` | 见 §4 |
| 发布归档 / 索引 | `scripts/src/package/release.z42` | 打包命令的 `--archive` 归档包目录。`package release` 合并桌面 workload、打包独立编辑器扩展、生成 `SHA256SUMS` 与 `release-index.json` |
| 自检 + 端到端 | `scripts/src/test/sdk/` 中的自检、`scripts/src/test/sdk/verify.z42` 与 `scripts/src/test/sdk/goldens.z42`，入口 `package sdk --verify` | 解析 / 组件安装 / 发布归档三层自检，再在这份 SDK 上跑发行包夹具 + golden；golden 要求退出 0 且输出匹配 |

发行包夹具的每个外部命令限时 180 秒。超时判失败，报告用例、工具和多步用例的步骤编号。
发行包 golden 由包内编译器编译一次。解释器运行全部用例，JIT 复用相同字节码并跳过仅限解释器的用例。
每种模式用 `Parallel.ForThreads` 动态分配用例，默认最多使用 8 个线程且不超过 CPU 核数。
设置 `Z42_DIST_JOBS=1` 可串行复现。失败信息按语料顺序输出，启动失败、非零退出和输出不符均判失败。

## 7. 边界与限制

- 组件落点全局唯一，无 per-package dest override（真需要时再引入）。
- `workload-desktop` 单机只产 host RID（每个 `apphost-<rid>` 只能在本平台编），四 RID 的合并发生在 CI 的汇总
  job（`package release <label>` 的第一步）。合成一份发布、一次装齐，任何宿主都能 `publish --rid` 到其它桌面平台。
- `package sdk --verify` 的 apphost 腿要本机的 desktop workload（stub 模板来自 workload 包的 `apphost-<rid>`，
  SDK 包按设计不带它），不在就先打一份。

原生验证分别执行静态归档链接、共享库链接和运行时 dlopen。共享库消费者禁用静态来源与运行时加载后仍须成功，并验证禁用共享来源时明确拒绝。compression 的链接声明随所属 crate 维护，由统一 host 分发头展开；设备暂存不新增逐库转发头。
