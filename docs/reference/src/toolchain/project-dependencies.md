# 工程依赖与部署

在 [工程清单](z42-toml.md) 的 `[dependencies]` 中声明编译时需要的包，并按运行环境选择部署方式。

## 声明来源

```toml
[project]
name    = "myapp"
version = "0.1.0"
kind    = "exe"

[dependencies]
"my-utils" = "*"         # 在 libs/ 中找 name="my-utils" 的 .zpkg
"my-http"  = "*"         # 版本约束目前只做存在性校验，不做 semver 比较
```

随 SDK 安装在 `libs/` 下的标准库包默认可用。普通工程按名声明 `z42.core`、`z42.io` 等标准库包时，
编译器会提示 [W0610](../appendix/error-codes.md)，默认仍会构建。指定 `path` 或
[`deploy = "copy"`](#部署方式) 时保留该声明，不触发这条警告。

[工作区成员](workspace-manifest.md)之间的依赖不报 W0610。工作区构建时，若按名声明同一工作区的成员，
且未指定 `path` 或 `deploy`，会收到 `WS032` 提示。

可以指定源码工程或已构建的包。

```toml
[dependencies]
theme = { zpkg = "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef" }
math = { source = "../math" }
graphics = { zbin = "../vendor/graphics.zbin", deploy = "copy" }
```

`zpkg` 指定已缓存分发包的完整 SHA-256。先运行 `z42 package add <归档>`，
再用其输出运行 `z42 package restore <摘要>`，并将示例摘要替换成实际值。
编译时按依赖名查找已恢复的托管库，编译器不联网。
`source` 指向本地工程目录或工程清单。构建器按依赖顺序先构建该工程。
`zbin` 指向已编译类库，文件主名和库名均须与依赖名一致。复制部署时保留原文件名并携带同名调试符号。
同一直接依赖在搜索目录中同时存在同名的 `.zbin` 与旧版 `.zpkg` 时，构建会列出两个路径并报告冲突。
每项依赖只能指定 `zpkg`、`source`、`zbin`、`path` 中的一种。相对路径以声明它的清单为基准。此处不下载远程源码。

| `path` 指向 | 行为 |
|---|---|
| 工程清单或者只含一份清单的目录 | 先构建该依赖及其依赖的源码工程，再解析产物 |
| `.zbin` 或 `.zpkg` 文件 | 直接解析已构建的包 |

```toml
[dependencies]
"mylib"     = { path = "../mylib" }                 # 工程目录 → z42c 代建
"vendorlib" = { path = "../vendor/vendorlib.zpkg" } # 已构建产物 → 直接用
```

工具按 `.zbin`、`.zpkg` 扩展名区分产物路径，即使文件不存在也按包路径处理。
目录内有多份清单时，直接指定清单文件，例如 `path = "../mylib/core.z42.toml"`。

## SDK 库：按名声明即可引用编译器域的库

**SDK 库** = 随 SDK 分发、但不在 shipped `libs/` 里的包：编译器域的 `z42.project` / `z42.build` /
`z42.package` / `z42.scripting` / `z42c.*`，住在 SDK 的 `programs/z42c/`。它们**默认不可见**，在
`[dependencies]` 里**按名声明**即开启——不写路径，位置由工具链自己找：

```toml
[dependencies]
"z42c.syntax" = "*"
```

| 事项 | 行为 |
|---|---|
| 谁能看见 | `kind = "exe"` / `"lib"`：**声明了才可见**（连同它们在 SDK 库内的传递依赖）。`kind = "plugin"`：**自动可见**，免声明（见 [compile-time-extensions.md](compile-time-extensions.md)） |
| 不声明会怎样 | `E0494: 命名空间 … 不存在`，并点名提供它的 SDK 库与声明写法：`它由 SDK 库 \`z42c.semantics\` 提供 —— … "z42c.semantics" = "*"` |
| 部署 | exe：用到的 SDK 库**连同传递依赖**拷进输出目录（runtime 包里没有它们），拷走能跑；lib：不打包，由最终 exe 决定；plugin：不拷，由宿主进程（z42c / z42b）提供 |
| 位置怎么找 | 本机编译器目录：开发树（`Z42_LIBS` 位于仓库的 `artifacts/` 下时）→ `Z42_HOME/programs/z42c` → 由 `Z42_PORTABLE_VM` 反推的 SDK 根 |
| stdlib 副本 | `programs/z42c/` 里还有一套 stdlib 副本，对解析**不可见**——stdlib 永远从 `libs/` 解析、不会被拷 |

> ⚠️ SDK 库**不是稳定 API**：编译器内部随版本调整，不承诺兼容。拷进产物后运行期不受 SDK 升级影响，
> 但用新 SDK 重编时可能要跟着改代码。

**不存在 `${compiler_libs}` 路径宏**：写 `{ path = "${compiler_libs}/z42c.syntax.zpkg" }` 会**当场报错**，
并给出等价的按名写法 `"z42c.syntax" = "*"`。依赖的 `path` 不支持任何宏。

产物引用的三条语义：

- 它**所在目录**并入解析域 —— 于是它自己的兄弟依赖也解析得到（把一组 zpkg 一起 vendored
  进同一个目录就能用）；
- zpkg 里的 `[project].name` **必须**与清单里的 key 一致，否则报错。指错文件是最容易犯的错，
  而包名就写在 zpkg 头里，校验零成本；
- **运行期自动随产物走**：vendored 目录不是 shipped `libs/`，所以 exe 构建时会把它复制进
  `dist/` —— 不需要额外声明什么。**它自己的依赖也一起走**：见下「间接依赖」。

**间接依赖**：复制进 `dist/` 的包，它**自己**依赖的包也会被复制进去（递归，直到遇到框架包
或 `deploy = "shared"`）。你只声明自己直接用到的包，不必替别人的依赖操心：

```toml
[dependencies]
"mid" = { path = "../vendor/mid.zpkg" }   # mid 自己依赖 leaf
# 不需要写 "leaf" —— 你的代码里没有它，声明它是替包管理器干活
```

来源是 **zpkg 自己记的依赖表**，不是对方的源码清单 —— 引用一个产物时，对方的 `.z42.toml`
通常根本不在你机器上。

## 部署方式

构建工具从编译产物记录的依赖边发现运行期依赖。仅为编译可见性声明、而未进入产物依赖表的包不会随常规的依赖闭包复制。

```toml
[dependencies]
"bigdata" = { version = "1.0", deploy = "shared" }   # 不复制，运行期从 probing-paths 解析
"z42.io"  = { version = "0.1.0", deploy = "copy" }   # 强制复制进 exe 的 dist（即使它是框架包）
"z42.project" = { version = "*", deploy = "sdk" }     # SDK 库：不复制，运行期从所在 SDK 解析
```

| 值 | 行为 |
|---|---|
| `copy` | 构建期复制进 exe 的 `dist/`，私有、不共享 |
| `shared` | **不复制**，运行期从 [`probing-paths`](runtime-settings.md#probing-paths--依赖的额外搜索目录) 或 `libs/` 解析 |
| `sdk` | **SDK 库专用**：不复制；z42c 在侧车 `probing-paths` 自动补一条 `${Z42_HOME}/programs/z42c`，运行期从**所在 SDK** 解析。用在非 SDK 库上报错 |
| 省略 | 由默认规则决定：**从 shipped `libs/` 找到的不复制**（框架；即 `Z42_LIBS`），从别处找到的复制（私有）|

> ⚠️ `deploy = "sdk"` 让程序**依赖目标机器装了 SDK**，且运行期用的是**那台机器 SDK 里的版本**，不是编译时那份——
> SDK 库不是稳定 API，版本不同就可能出问题。它适合「和特定 SDK 一起发布、在该 SDK 上运行」的工具；普通应用用默认
> （复制）最稳。只装了 runtime 的机器上运行会失败，报错附「是否没有安装 z42 SDK？」。

只接受这三个值，写错（`Copy` / typo）**报错** —— 否则会被当成未声明静默走默认规则。校验在编译**之前**
跑，对**所有 `kind`** 生效。

`deploy` 在两个地方**没有意义、写了报错**：

| 写在哪 | 为什么 |
|---|---|
| `kind = "plugin"` 工程的 `[dependencies]` | 插件永不链入运行期产物，它的依赖也就没有「部署到哪」 |
| 任何工程的 [`[plugins]`](project-extensions.md#plugins--加载进工具链进程运行不链入产物) 条目 | 插件 zpkg 只加载进工具链进程运行，永不随产物走 |

（两处都与 `[dependencies]` 共用同一套条目语法，所以键写得出来 —— 报错是为了不让它静默无效。）

> `shared` **不要求那个包此刻存在于任何地方** —— 它的解析是运行期的事。构建期不校验
> 「运行期够不够得着」：那需要把 VM 的 probing-paths 展开规则（相对 entry、通配符、去重）
> 在构建侧重做一遍，两份规则必然漂移。

不属于标准库的包不能声明 `Std` 或 `Std.*` 命名空间，否则构建报 `E0605`。引用未声明的第三方包时报 `E0497`。 [错误码](../appendix/error-codes.md)

当前不进行 SemVer 范围求解，也不生成锁文件。要固定分发包内容，使用 `zpkg` 指定完整 SHA-256。
要固定源码，先用 `z42 package source` 按提交号或归档摘要下载，再用 `source` 引用本地工程。路径本身不能防止本地内容变化。

## 依赖必须无环（No Circular Dependencies）

包之间的依赖必须无环。源码路径依赖出现循环时，构建会报告 `circular path dependency` 和清单路径。工作区成员依赖出现循环时，会在编译前报告 `circular member dependency`。可以把双方共用的类型提到第三个库，或把紧密关联的源码放回同一包。
