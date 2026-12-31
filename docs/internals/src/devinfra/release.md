# 打包与发版

> 代码：`scripts/src/package/`、
> `scripts/packages.toml`、`.github/workflows/release.yml`、
> `.github/workflows/ci.yml`（`publish-nightly`）、`scripts/versions.toml`
>
> 打包**引擎**（清单三层结构、组装流水、source-identity 门的实现）见[打包引擎](packaging.md)；
> 这页是操作面：产哪些包、怎么在本地产、怎么验、怎么发出去。

要读这页的场景：在本地打一个发行包来 inspect / 冒烟 / 给别人用；改了 `scripts/src/package/` 或
`packages.toml` 要验；或者要发一个 tag release。

## 1. 一次发布产出哪些包

| 包 | artifact 名模板 | 覆盖面 |
|---|---|---|
| **SDK**（完整开发包） | `z42-sdk-{version}-{rid}` | 只有 4 个 desktop RID |
| **runtime**（嵌入用） | `z42-runtime-{version}-{rid}` | 全部 9 个 RID |
| **workload** | `z42-workload-{label}-{wl}` | 5 个：`desktop` / `ios` / `android` / `wasm` / `dev` |

各包装什么、组件怎么登记见[打包引擎 §3](packaging.md)。两条对操作有影响的边界：

- runtime 包**不含** z42c / z42vm，所以它不能当自举种子——种子在 SDK 包的 `programs/z42c/` 里
  （见[自举与种子](../compiler/self-hosting.md)）。
- `dev` workload 平台无关、不进 `packages.toml`，CI 只在**一台 host** 上建一次，
  本地对应 `xtask package workload dev [<version>]`。

## 2. 9 个 RID

登记的唯一真相源是 `scripts/versions.toml` 的 `[rid.*]` 表（名字 ↔ cargo triple ↔ 类别 ↔
主 RID；xtask 的 `_ridToCargo` / `_ridCategory` / 本机 RID 探测 / release 归档矩阵都从它读）。下表是机制说明，
加一个 RID 改 toml，这里同步更新；workflow 里的 RID 矩阵（release.yml 的 package 矩阵、ci.yml 的 host-package 矩阵与
平台打包步骤）也要同步，`xtask check versions` 会对账、漏改即红。

| 类别 | RID | 能在哪些 host 上 build |
|---|---|---|
| Desktop | `linux-x64` / `linux-arm64` / `macos-arm64` / `windows-x64` | **只能同 RID host**（不跨编） |
| iOS | `ios-arm64` / `iossim-arm64` | 仅 macOS（需 Xcode + xcframework） |
| Android | `android-arm64` / `android-x64` | macOS / Linux（Windows 需 Android Studio 装 SDK+NDK） |
| wasm | `browser-wasm` | macOS / Linux / Windows（需 Node + rust-lld） |

白名单外的 RID 直接报错。想要全平台覆盖走 CI matrix（§5）。

## 3. 本地打包

```bash
./xtask package sdk                                   # host SDK 包（桌面 RID）
./xtask package sdk --profile debug                   # debug profile
./xtask package runtime --rid ios-arm64               # 平台 RID 的 runtime 包
./xtask package workload --rid linux-x64              # 单 RID 的 desktop workload
./xtask package sdk --archive [--label L]             # 同时出发布归档（sdk / runtime / workload 都可带）
./xtask package sdk --verify                          # 再验这份 SDK：packages.toml 自检 + 发行包夹具 + golden
./xtask package release <LABEL> [--dir D] [--channel C] [--tag T] [--version V]
                                                      # 汇总：合并四个 per-RID desktop workload → SHA256SUMS → release-index.json
```

**本地出发布归档**：打包命令带 `--archive`，本次产出的包目录旁边（`artifacts/packages/`）就多出与 CI 同名、
同格式的归档（label 缺省取 `versions.toml` 的版本；只有 release profile 的包会发布）。归档名自带平台 / 架构，
与包目录并排放不会撞。命名规则（下表）只在 `scripts/src/package/release.z42` 里写一次，release.yml、nightly 与本地共用。
tar 归档直接包含包内的顶层条目，不写入 `.` 根条目或 `./` 路径前缀。归档器只传入实际顶层条目：macOS 的 BSD tar 使用 NUL 分隔列表；Linux 与 Windows 的 GNU tar 使用参数数组及 `--`。
Windows 使用开发环境已有的 Git Bash GNU tar，并强制将盘符路径视为本地归档，
GNU tar 使用 PAX 格式及 UTF-8 编码；发布流程及自检的读取、解包也使用同一工具，避免 Windows 系统 tar 对非 ANSI 文件名的解码限制。
保留隐藏文件、空目录、含空格或换行的文件名，以及原有可执行位与符号链接；macOS 扩展属性仍不进入发布包。
Windows ZIP 的条目名统一使用 `/`，不随 PowerShell 的 .NET 目标框架切换为反斜杠，确保在 macOS / Linux 上也能还原目录。
`xtask check release-archives` 使用种子 SDK 与系统归档工具独立验证这些契约，不构建产品；覆盖所有 RID / workload 的小型归档及真实解包，也由 `package sdk --verify` 聚合执行。
`release` 默认就在 `artifacts/packages/` 上做，要求 9 个 RID 的归档齐全（单机凑不齐，它是汇总 job 的步骤）。

`--no-build` 让它消费已有的 z42c + stdlib 产物（CI warm 路径用）。
`--variant <suffix>` 给包名加后缀。产物落 `artifacts/packages/z42-<version>-<rid>-<profile>/`。

打包前提：`./xtask build stdlib`（+ 改了编译器才要 `build compiler`）。平台 RID 另需该平台的
工具链，见[平台构建与嵌入](build-platforms.md)。Wasm 在打包时从静态归档链接生成 `pkg-web/` 和 `pkg-nodejs/`。

## 4. 包内布局与验证

包是**扁平的**：一个 arch 一个自包含目录，解开即用，没有嵌套的 per-arch 子树。

```
desktop SDK:  z42  bin/  programs/  libs/  native/libz42_compression.<dyn>  manifest.toml
runtime:          libs/  native/{libz42.{a,dylib,so} | z42.{lib,dll,dll.lib}, libz42_compression.<dyn>, include/}
iOS runtime:      libs/  native/{libz42.a, z42.framework/, include/}  manifest.toml
iOS workload:     Sources/Z42VM/  Package.swift  manifest.toml
Android runtime:  libs/  native/{libz42.a, libz42.so, include/}  manifest.toml
Android workload: z42vm/src/main/{java,cpp}/  manifest.toml
wasm:         libs/  native/{libz42.a, z42.wasm}  pkg-web/  pkg-nodejs/  js/  package.json  manifest.toml
```

SDK 的 z42vm 动态加载统一 libz42；`native/` 同时携带 interp、JIT、compression 和匹配的共享 Rust std。
runtime 包另外提供静态嵌入归档与 C 头，保留各平台的链接形式。移动平台的 preset 将 compression 编进嵌入库。
发布的动态库都是可重定位的：macOS install name 是 `@rpath/<名>`，
Linux 带 SONAME（= 文件名），Windows 带 import lib `z42.dll.lib`（`z42.lib` 是静态库）。

Runtime 包在 `native/include/` 发布统一头 `z42.h` 与各独立协议头。iOS Runtime 在同一目录发布 `module.modulemap`。workload 安装器使用这组头与静态库组装 SwiftPM 的 XCFramework，Android 安装器将 JNI 构建指向 Runtime 的 include 目录。

顶层 `manifest.toml` 由 `_pkgEmitManifest` 生成：

```toml
[package]        # name / version / abi-version / rid / profile / build-date / build-host
[contents]       # bin / libs 清单
[contents.native]# static / dynamic / containers / includes
[contents.platform]
[compat]         # host-min-version
```

验证产物的三步（每个 RID 都做一遍）：

```bash
ls artifacts/packages/z42-<version>-<rid>-release/       # ① 目录结构对照上表

file .../native/libz42.dylib          # ② native 库架构（关键 invariant；desktop 看 runtime 包）
#   macos-arm64   → Mach-O 64-bit ... arm64
#   ios-arm64     → current ar archive（内部 arm64 Mach-O .o）
#   android-arm64 → ELF 64-bit LSB shared object, ARM aarch64
#   browser-wasm  → WebAssembly (wasm) binary module

./xtask package sdk --verify          # ③ packages.toml 自检 + 这份 SDK 的发行包夹具 + golden

# ④ desktop：C 宿主链接打出来的 runtime 包（静态 + 动态各一遍 R1–R7；CI host-package 每个 RID 都跑）
Z42_RUNTIME_DIR=artifacts/packages/z42-runtime-<version>-<rid> ./xtask test app desktop
```

`xtask package` 末尾还自动跑一道 **source-identity 门**：逐字节比对包内每一份从仓库拷进去的
副本与仓库源（stdlib zpkg、ABI 头、Swift / Kotlin / JS facade 源）。任一处不一致、或某条规则
的目标路径存在却没有文件可比，都直接 exit 1。规则表与设计取舍见[打包引擎 §5](packaging.md)。
**跨包 byte-identical 是它的推论**：`libs/` 与 `native/include/` 在每个包里都拷自同一份仓库源，
`A==源 ∧ B==源 ⟹ A==B`——所以不需要（也做不到，各包在独立进程 / 独立 CI job 里打）两两比对。
紧接着是**包结构门**：该有的文件在、不该发的不在、原生库的 install name / SONAME / 架构 / glibc 下限对
（逐类断言见[打包引擎 §5.1](packaging.md)）。两道门本地打包与 CI 跑的是同一份。

打包时带 `--verify`（只对 `package sdk`）就整包验：先跑 packages.toml 自检（解析 / 组件安装 / 发布归档三层），再在
这份 SDK 上跑发行包夹具 + golden（interp / jit；本机桌面 workload 不在会先打一份，apphost 腿要它的 stub）。

### 常见失败

| 症状 | 处置 |
|---|---|
| `rid '<x>' not in supported whitelist` | RID 不在 §2 的 9 个里 |
| `cross-compiling to '<x>' from host '<y>' not supported` | 换 host 或走 CI matrix |
| `error: stdlib not built at artifacts/intermediate/libraries/flat/release` | 先 `./xtask build stdlib` |
| `error: z42c not built ...` | 先 `./scripts/install-z42.sh` 或 `./xtask build compiler` |
| `cargo-ndk not found` | `cargo install cargo-ndk --locked` |
| `$ANDROID_NDK_HOME unset and NDK not found locally` | `./xtask setup --os android` |
| iOS `xcframework not created` | Xcode 未装或 `xcode-select -p` 指错 |
| Wasm 缺少链接工具 | 检查 Node、Rust 和 `wasm32-unknown-unknown` 目标 |
| source-identity 门报文件不一致 | 对应的源被改过而包没重打；重建源 + 重打包 |

## 5. 发 tag release

版本号的单一来源是 `scripts/versions.toml` 的 `[project].version`；`src/runtime/Cargo.toml`
`[workspace.package].version` 是它的镜像，`xtask check versions`（GREEN gate 的 `versions` stage）守这条漂移。

```bash
$EDITOR scripts/versions.toml              # ① 改 [project].version
./xtask check versions                     # ② 应当 fail（两处不一致）
$EDITOR src/runtime/Cargo.toml             # ③ 同步 [workspace.package].version
./xtask check versions                     # ④ 应当通过
cargo metadata --manifest-path src/runtime/Cargo.toml --format-version 1 --no-deps \
  | jq -r '.packages[].version' | sort -u  #    workspace 全部成员同版本

git commit -am "chore(release): bump version X → Y" && git push origin main
git tag vY && git push origin vY           # ⑤ 触发 .github/workflows/release.yml
```

`release.yml` 四段：

| job | 做什么 |
|---|---|
| `verify-version(linux-x64)` | 校验 `tag` 去掉 `v` 后等于 `versions.toml [project].version`，不等就 fail-fast |
| `compile-toolchain(linux-x64)` | 在 `linux-x64` 上一次自举当前 `z42c` + `stdlib` + `z42b`，供全部下游打包 job 复用 |
| `package-<rid>`（9 个 RID matrix） | 每 RID 一台 runner，通过 `xtask-bootstrap-artifact` 复用工具链快照再打包：desktop RID 跑 `package sdk` + `package runtime` + `package workload`（外加在 `macos-arm64` 上 `package workload dev`），平台 RID 跑 `package runtime --rid <rid>`（仅 `browser-wasm` 在打包前准备固定版本的 `wasm-opt`）；各打包命令带 `--archive --label <version>`，在本 runner 上随打包出归档 |
| `publish-release(linux-x64)` | 仅用种子 SDK 启动 `xtask`（`xtask-only`），汇总归档运行 `xtask package release <version> --dir dist`（合并 desktop workload → `SHA256SUMS` → `release-index.json` → `release-notes.md`），再由 `xtask ci publish-release <version> --dir dist` 核对版本和附件并创建发布 |

**artifact 命名**（`<v>` 在 nightly 里是字面量 `nightly`）：

| 内容 | 文件名 |
|---|---|
| SDK（Linux / macOS） | `z42-sdk-<v>-<rid>.tar.gz` |
| SDK（Windows） | `z42-sdk-<v>-<rid>.zip` |
| runtime | `z42-runtime-<v>-<rid>.zpkg` |
| workload（desktop 合并各平台的 apphost） | `z42-workload-<v>-<wl>.zpkg` |
| 编辑器扩展 | `z42-editor-<v>-<editor>.zpkg` |
| 安装脚本 | `install-z42.sh` / `install-z42.ps1`（同时发到 Pages 站点根） |
| 校验和 / 清单 | `SHA256SUMS`（coreutils 格式）/ `release-index.json` |

SDK 解压后即可使用，保留安装布局中的 `manifest.toml` 和 Unix 执行权限。其余组件使用 TAR + Zstd 的 `.zpkg`，根目录 `z42.toml` 的 `[package].role` 声明 `runtime`、`workload` 或 `editor`。

`xtask` 负责按 RID 组装组件和生成发行索引。Runtime、Workload 和编辑器扩展均直接调用
`z42 package pack <目录> -o <归档> --replace`。合并桌面 Workload 时调用
`z42 package unpack <归档> -o <新目录> --role workload`。组件清单转换和角色校验由
`toolchain/distribution` 统一处理，和用户安装时使用同一份实现。

`release-index.json` 是 launcher 的供给契约：从 `SHA256SUMS` 反推每个 RID 有哪些包、各自的
sha，以及每个 workload 能装在哪些 host、覆盖哪些目标 RID。

release 页正文 `release-notes.md`（不作附件）由同一条 `xtask package release` 按 `versions.toml` 生成：安装命令
（nightly 不带版本；tag release 显式带 `--version <v>` / `$env:Z42_VERSION`，因为附件与 Pages 上的安装器不带参数时装
nightly）+ 下载表（`[rid.*]` 的声明序与 `title`、`[workload].members` 与 `[workload.title]`）。nightly 在它前面加
滚动预发布说明，tag release 在它后面接 GitHub 自动生成的变更记录。加 RID / workload 只改 `versions.toml`。

**`--prerelease` 的自动条件**：版本号 < `1.0.0`（pre-1.0 阶段全部），或 tag 带 `-` 后缀
（`v0.2.5-rc1`）。GitHub UI 不把 prerelease 放进 "Latest release" 高亮位。

Actions UI 的 "Run workflow" 可以手动触发（输入的 version 必须与 `versions.toml` 一致），
但它跑完整三段、publish 段会真的建 release —— 手动触发等于一次正式发布。

| 症状 | 原因 |
|---|---|
| `verify` 报 `drift: tag=X versions.toml=Y` | tag 与 versions.toml 不一致，改正后重打 tag |
| 某个 `package-<rid>` fail | 先看 `ci.yml` 里对应的 package job 是否也红，通常是工具链 / 网络 / cache |
| `publish` 报 already exists | tag 重复；pre-1.0 一般不删 release，直接 bump 到下一版 |

## 6. nightly

`main` 上的 push 或手动 CI 满足发布条件后，`publish-nightly` 在串行队列内复核提交和发布范围。
通过后才汇总归档并**原地更新**已有的 `nightly` Release 和 tag。只有首次查询明确返回 HTTP 404
才走创建路径。不要删除重建，否则延迟删除可能让新发布失去 tag，下一轮 CI 也会失去自举种子。
nightly 标为预发布、不签名，文件名使用固定标签（`z42-sdk-nightly-<rid>.tar.gz` 或 `z42-sdk-nightly-<rid>.zip`）。

nightly 同时是**下一轮自举的种子**（`install-z42.sh` 默认拉它）。因此它的 `needs` 故意
**不**挂在几条下载种子的 job（`test-vm-jit` / `test-stdlib-jit`）上——
格式 bump 那一轮它们会暂时失败，挂上去就死锁且没有逃生口。见 [CI 拓扑](ci.md)。

```bash
curl -LO https://github.com/z42-lang/z42/releases/download/nightly/z42-sdk-nightly-linux-x64.tar.gz
curl -LO https://github.com/z42-lang/z42/releases/download/nightly/SHA256SUMS
shasum -a 256 -c SHA256SUMS --ignore-missing
```

nightly 是 main 的最新快照，不保证稳定；生产 / 集成用 tag release。

安装脚本是 `scripts/install-z42.sh` / `scripts/install-z42.ps1`：独立运行时默认 nightly、装到用户目录 `.z42`、
重跑即更新（在源码仓库里运行则用仓库固定版本，见 [开发环境](dev-setup.md)）。它随每个 release 上传，由
`deploy-book.yml` 发到 Pages 站点根，`ci.yml` 的 `package-host` 会用刚打出的包对它跑一遍离线安装冒烟。
附件里的安装器不带参数时装的是 nightly，所以 tag release 页面顶部由 `release.yml` 写一段安装区，命令显式带上
本版本（`sh -s -- --version <v>` / `$env:Z42_VERSION = "<v>"`），自动生成的变更记录接在其后。


## 7. 发布异常排查与离线演练

先记录运行 ID、尝试次数、目标 SHA、当前 tag SHA 和第一个失败步骤。
`ci-ok` 接受 `publish-nightly` 被取消，不能据此断定新版本已发布。先查接管运行，再核对远端发布回执。

| 现场证据 | 处理和停止条件 |
|---|---|
| 旧运行被跳过 | 对照 `check-publication` 的 `stale` 输出。已有更新的 nightly、工作流版本过期或 push 的等价资产已验证时，保留现有发布，不重跑旧提交。 |
| 无法核实提交关系或读取发布 | 先查权限、网络与 API 响应。首次读取遇到 403、服务错误或无效响应时停止写入。上传后的清单刷新或最终复核遇到 404 也必须停止，不能改走创建。 |
| 缺少归档、摘要不符或上传中断 | 确认各 RID 产物来自同一运行，核对 `SHA256SUMS` 和 `release-index.json`。写入可能已部分完成，暂停使用这批种子。按 [CI 的种子回退与恢复步骤](ci.md#31-自举种子从哪来) 检查最后可用的 SDK。 |
| 格式切换时下载的种子无法读取新包 | 先按[格式切换验证](format-bump.md)区分格式代差和真实构建失败，确认当前源码的编译、测试和打包结果。不要把依赖旧种子的检查加为发布前置。 |
| PR 未分配到 hosted runner | 核对当前 PR 提交、空步骤和获取失败注解。只有符合[重试条件](ci.md#macos-并行与-runner-获取失败恢复)的运行可自动重试，至多两次。已有测试步骤失败或混合故障时，直接查失败日志。 |

恢复后核对 nightly 为非草稿的预发布，tag 和目标提交都指向受测 SHA，每个预期附件都处于
`uploaded` 状态且字节数和 SHA-256 一致。正式版按第 5 节核验版本，不能套用 nightly 的更新流程。

在已有开发环境的仓库根目录运行 `./xtask flow check`。其中的发布与重试演练使用本地夹具和模拟 API，
覆盖过期运行、资产缺失、写入后复核失败和 runner 重试边界。演练不需要发布凭据，也不要手动触发发布工作流。
