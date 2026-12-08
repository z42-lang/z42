# 工程清单 z42.toml

一个工程在根目录放一份 `z42.toml`。`z42 new hello` 创建可执行工程，`z42 new hello --lib` 创建库工程。常见布局如下，测试和基准目录按需添加。

```text
hello/
├── z42.toml
├── src/
│   └── Main.z42
├── tests/
│   └── greeting.z42
└── benches/
    └── formatting.z42
```

在父目录运行 `z42 build hello`，工具只在 `hello/` 中查找清单。省略目标时逐层向上，找到最近的含清单目录就停止。只有一份时按顶层表识别工程或工作区，多份时列出候选，重跑时指定路径，例如 `z42 build hello/app.z42.toml`。 [工程定位](cli-z42.md#工程定位)

| 要配置的内容 | 清单位置 |
|---|---|
| 包名、类型和多个可执行目标 | [包身份](#l1--包身份最小工程) |
| 源码目录和排除规则 | [源文件配置](#l2--源文件配置) |
| 输出目录、增量编译与打包布局 | [构建产物](#l3--构建产物配置) |
| 应用属性和 VM 设置 | [运行时 Profile](#l4--运行时-profile) |
| 依赖库与部署方式 | [依赖管理](#l5--依赖管理) |
| 自动发现、显式测试与基准 | [约定与开关](#约定自动发现) |
| 工作区成员、默认成员与构建图 | [工作区](#l6--工作区workspace) |

### 键校验：本页没列的键一律报错

工程清单与工作区清单里**本页没列出的键都是错误**，不会被静默忽略（拼错的 `[build] output-dir`
不会「配了以为生效、实际走默认」）。报错是构建工具的错误行，**不是诊断码**：

| 情况 | 实际输出 | 结果 |
|---|---|---|
| 工程清单有未知键 | ``z42c: <清单>: unknown key `<键>` in [<段>] (known: a, b, c)`` | 逐条报出，exit 2（用法错误），什么都不构建 |
| 工作区清单有未知键 | ``z42c build --workspace: <z42.workspace.toml>: unknown key `<键>` in [workspace] (known: …)`` | 规划阶段失败（exit 1），不构建任何成员 |
| `[lints]` 的值不对 | ``z42c: <清单>: [lints] `<规则>`: unknown severity "<值>" (known: none, hidden, info, warning, error)``；非串值报 ``unknown key `<键>` in [lints] (…)`` | 同工程清单未知键 |

键名本身就是用户数据、因而**不按本页审计**的位置：`[dependencies]` / `[plugins]` / `[native]` 下的
包名 / 子表名、`[lints]` 的规则名（值照样校验，见 [L5c](#lints--逐规则-severity-覆盖)）、`[properties]` 与 `[profile.<n>.properties]` 的键、
`[profile.<n>.runtime]` 的旋钮名（按 VM 登记表校验，未知名仅警告，见
[运行时设置](runtime-settings.md#更早一层构建期的名字校验)）、`[optimize]` / `[syntax]` 的名字
（由各自的名表校验，未知名报错，见 [L5d](#l5d--optimize--syntax逐项具名旋钮)）。

---

## L1 — 包身份（最小工程）

用 `[project]` 声明包名、版本和产物类型。

```toml
[project]
name    = "hello"      # 包名，全小写（见下「包名命名规则」）
version = "0.1.0"      # SemVer
kind    = "exe"        # exe | lib | plugin
```

**字段说明：**

| 字段 | 类型 | 必填 | 说明 |
|------|------|------|------|
| `name` | string | ✅ | 全小写；作为输出文件基名和依赖引用键。命名规则见下节 |
| `version` | string | 可省略 | 发布版本，例如 `"0.1.0"`。插件工程省略时取 `"0.1.0"` |
| `kind` | string | 可省略 | `lib`（默认，类库）、`exe`（可执行程序）或 `plugin`（编译期插件） |
| `pack` | bool | ❌ 可选 | packed / indexed 布局，见 [L3](#l3--构建产物配置) |
| `description` / `authors` / `license` | string / string[] / string | ❌ 可选 | 纯元数据（`authors` 是字符串数组，`license` 建议写 SPDX 标识）；构建不使用 |

**入口不在清单里配**：`kind = "exe"` 的入口由编译器从编译后的 module 里找 `Main`——自由函数 `Main()` 或类里的
静态无参方法 `Main()`（优先限定名 `.Main`，其次为裸 `Main`、限定名 `.main`、裸 `main`）；实例方法不算。
缺少入口或同优先级有多个候选都会在编译时报错。`[project]` 里写 `entry` 是清单错误；
同一工程有多个入口时，用下文的 `[[exe]].include` 为各目标选取含入口的源文件。

### 包名命名规则

包是**分发单位**（一份 `[project]` = 一个包），与命名空间是两个独立概念，命名规则也不同。

```toml
[project]
name    = "z42.collections"      # ✓ 全小写，点分层级
version = "0.1.0"

[dependencies]
"acme.web"  = "1.2.0"            # ✓ 引用时也小写
"my-utils"  = "*"                # ✓ 单段名里的 `-` 也常见
```

- **全小写**。`z42.IO` 与 `z42.io` 不是同一个包名，别指望编译器帮你对齐大小写。
- **`.` 表示层级**，通常是"组织.功能"（`z42.io` / `acme.payments` / `unity.physics`）。
- **`-` 只在单段名内部用**（`my-utils` / `hello-world`），不要拿它当层级分隔符。
- **不用 `_`**，不用大写字母。
- SDK 自带的标准库使用 `z42.core`、`z42.io` 等包名，工程可以直接使用其中的类型。第三方依赖和 SDK 编译器库的声明方式见[依赖管理](#l5--依赖管理)。

`[dependencies]` 引用包名，源文件的 `using` 引用命名空间。一个包可以包含多个命名空间。例如 `z42.collections` 提供 `Std.Collections`。 [命名约定](../conventions/naming.md)

**各 `kind` 的产物：**

| kind | 产物 | 说明 |
|------|------|------|
| `exe` | `dist/<name>.zpkg`（带入口） | 可执行程序；用到的依赖随产物部署 |
| `lib` | `dist/<name>.zpkg` | 类库，由最终 exe 决定怎么部署 |
| `plugin` | `dist/<name>.zpkg` | 插件（analyzer / generator / hook）：只加载进工具链进程（z42c / z42b）运行，永不链入运行期产物；被其它工程通过 [`[plugins]`](#plugins--加载进工具链进程运行不链入产物) 引用，见 [compile-time-extensions.md](compile-time-extensions.md) |

packed / indexed 两种布局由 `pack` 决定，见 [L3 — 构建产物配置](#l3--构建产物配置)。

**多可执行目标（`[[exe]]`）：**

同一个工程可以从一组共享源码生成多个可执行包。每个 `[[exe]]` 的 `name` 决定产物名，`include` 从工程的 `[sources]` 中选出参与入口识别的文件。所有目标共享编译好的代码和依赖。省略 `include` 时在全部源码中查找。如果未找到入口或有多个同优先级候选，构建会指明出错的目标。

```toml
[project]
name = "tools"
version = "0.1.0"

[[exe]]
name = "greet"
include = ["src/greet.z42"]

[[exe]]
name = "farewell"
include = ["src/farewell.z42"]
```

`z42 build` 构建所有目标，`z42 run --bin greet` 选择要执行的目标。运行单个源文件可用 `z42 run hello.z42`。 [运行命令](cli-z42.md)

---

## L2 — 源文件配置

控制哪些 `.z42` 文件参与编译。

```toml
[project]
name    = "mylib"
version = "0.1.0"
kind    = "lib"

[sources]
include = ["src/**/*.z42"]           # glob，相对于 z42.toml
exclude = ["src/**/*_test.z42"]      # 排除测试文件
```

**字段说明：**

| 字段 | 类型 | 默认 | 说明 |
|------|------|------|------|
| `include` | string[] | `["src/**/*.z42"]` | glob 模式列表 |
| `exclude` | string[] | `[]` | 排除模式；优先于 include |

**常用 glob 模式**

| 模式 | 含义 |
|------|------|
| `*.z42` | 当前目录单层匹配所有 `.z42` 文件 |
| `**/*.z42` | 递归子目录（含当前目录）匹配所有 `.z42` 文件 |
| `src/**/*.z42` | 仅 `src/` 子树下递归匹配 |
| `src/**/foo.z42` | 子树中所有名为 `foo.z42` 的文件 |
| `src/lib/*.z42` | `src/lib/` 下单层匹配 |

要编译其他目录，把它们加入同一个 `include` 数组，例如 `["src/**/*.z42", "shared/**/*.z42"]`。路径相对当前清单目录。

**不支持的语法**：

- 负 pattern（`!path/to/exclude`）—— 用 `exclude` 字段表达
- 大括号扩展（`{a,b,c}`）—— 写成多条 include
- 字符类（`[a-z]`）—— 用具体路径或 `*`

**exclude 的匹配规则**：按路径段匹配——`**` 匹配零个或多个整段，`*` / `?` 只在段内通配（不跨 `/`）。
不含 `**` 的模式按**任意深度的路径后缀**匹配：`_skip.z42`、`tests/_skip/*` 出现在哪一层都算；
段边界严格——`**/a.z42` 不会误中 `ba.z42`。`dist/`、`.cache/` 下的文件总是被排除。

省略 `[sources]` 时，编译器递归选取 `src/` 下的 `.z42` 文件。文件可自行命名，可执行工程从源码中的入口函数启动。

---

## L3 — 构建产物配置

控制产物格式、输出目录和增量编译。

```toml
[project]
name = "myapp"
version = "0.1.0"
kind = "exe"
pack = false           # 可选；省略 → debug 为 indexed、release 为 packed

[build]
# 三个目录字段（output_dir / cache_dir / dist_dir）都是可选的，未设走级联默认。
# output_dir  = "/build/myproj"      # 顶层根目录（单工程默认 <清单目录>/artifacts/<profile>；workspace 成员见下表）
# cache_dir   = "/dev/shm/cache"     # 中间产物（默认 ${output_dir}/.cache）
# dist_dir    = "/build/dist"        # 最终产物（默认见下表：单工程未配 output_dir 时是 <清单目录>/dist）
# （发布目录是 [platform.desktop].publish_dir，默认 ${output_dir}/publish）
incremental = true     # 启用增量编译，默认 true
```

**`[build]` 字段说明：**

| 字段 | 类型 | 默认（单工程） | 默认（workspace 成员） | 说明 |
|------|------|------|------|------|
| `output_dir` | string? | `<清单目录>/artifacts/<profile>`（= `${workspace_dir}/artifacts/${profile}`） | 展开 `[workspace.build].output_dir`（相对 workspace 根；未声明 = `artifacts/${project_name}/${profile}`） | 顶层输出根目录；`${output_dir}` 模板变量解析为此值。 |
| `cache_dir` | string? | `${output_dir}/.cache` | `[workspace.build].cache_dir` ?? `${output_dir}/.cache`（模板不含成员名时追加成员子目录防碰撞） | 中间产物（`.zbc` / 索引 / 增量元数据）。 |
| `dist_dir` | string? | 未配 `output_dir` 时 **`<清单目录>/dist`**；配了则 `${output_dir}/dist` | `${output_dir}/dist` | 最终分发产物（`.zpkg` + `.zsym`）。 |
| `generated_dir` | string? | `${output_dir}/generated`（显式 `""` = 不落盘） | 同左 | generator 生成的源码。 |
| `incremental` | bool | `true` | `true` | 基于 source hash 跳过未改动文件。CLI `--no-incremental` 是一次性覆盖，**永远压过本键**；两者任一为「关」即关。 |
发布目录不在 `[build]`：它是 `[platform.desktop].publish_dir`，可由 `z42 publish --output` 覆盖。

**模板变量（`${...}`）**：

| 变量 | 解析为 |
|------|------|
| `${workspace_dir}` | workspace 根目录（单工程时 = toml 所在目录） |
| `${member_dir}` | member toml 所在目录 |
| `${member_name}` / `${project_name}` | member 的 `[project].name`（两者等价，推荐 `${project_name}`） |
| `${profile}` | 当前 build profile（`debug` / `release`） |
| `${output_dir}` | 经展开后的 `output_dir` 绝对路径 |

例如，只写 `[build] output_dir = "out"`，缓存和分发产物会分别落在 `out/.cache/` 和 `out/dist/`。

**workspace 成员继承规则**（对所有构建方式一致）：成员清单的 `[build]` **既没配
`output_dir` 也没配 `dist_dir`** ⇒ 整套走上表「workspace 成员」一列 —— 无论是 `z42c build --workspace`、
单独构建该成员（`z42c build <member>.z42.toml` / `z42 build`）、被别的工程当作 **path 依赖**代建，还是
`z42 run` / `z42 clean` / `z42 publish` 查询产物位置，都是同一处。成员自己配了 `output_dir` 或 `dist_dir`
⇒ 单独构建与 path 依赖代建按成员自己的配置（单工程规则）；`--workspace` 构建始终用 workspace 布局。
`cache_dir` 模板若不含 `${member_name}` / `${project_name}`，会自动追加成员子目录，避免不同成员缓存碰撞。

「成员」的判定：从清单目录的父目录向上找最近一层含 `[workspace]` 的清单，其 `members`（缺省 `["*"]`）命中该目录
相对 workspace 根的路径、且 `exclude` 不命中。最近的那个 workspace 不收它 ⇒ 按单工程处理（不越级）。

`z42 build` 把编译产物写入 `dist_dir`。要生成可部署的桌面启动器，设置 `[platform.desktop] apphost = true`，然后运行 `z42 publish --rid <rid>`。 [发布命令](cli-z42.md)

**`pack`（packed / indexed 布局）**：`[project].pack` 显式值优先；未写时按 profile 取默认——
`debug` → `false`（indexed），`release` → `true`（packed）。`pack` 只能写在 `[project]`。

**strip（剥离调试信息）**：没有独立的键或 CLI flag，**strip ≡ `--release`**。strip 时主 `<name>.zpkg` 不含 DBUG body，配套产出 `<name>.zsym` sidecar（zpkg 0.4 `SymOnly` flag，含 MDBG + BLID）。runtime 加载主 zpkg 后自动探测同目录 sidecar 并按 build_id 配对合并，缺失或不匹配时静默退化（trace 维持函数名 + 签名）。

**产物输出：**

| pack 值 | strip（`--release`） | 产物 | 说明 |
|---------|---------|------|------|
| `false` | `false` | `dist/<name>.zpkg`（indexed 主文件）+ `dist/<rel>.zbc` 散装 + `.cache/` | 开发态（debug 默认），DBUG 内嵌散装 zbc；未变文件 zbc 字节稳定 → 最小 patch |
| `false` | `true`  | ——（构建报错）| indexed 为开发态，与 `--release` strip 不兼容 |
| `true`  | `false` | `dist/<name>.zpkg` (packed)                  | 发布态，DBUG 内嵌（便于现场 debug）|
| `true`  | `true`  | `dist/<name>.zpkg` + `dist/<name>.zsym`      | 发布态，最小体积，离线可符号化 |

> **flat workspace 一律 packed**：`z42c build --workspace --output-dir <dir>` 让全部成员共用一个 dist，
> indexed 的散装 `<rel>.zbc` 会在成员之间按同名相对路径互相覆盖。所以这种构建下成员**总是** packed
> （debug 也一样）；成员显式写了 `pack = false` 则报错。per-member 布局（不带 `--output-dir`）不受影响。

**增量编译**默认启用。连续构建同一工程时可以复用缓存。用 `z42 build --no-incremental` 强制本次全量编译，或在 `[build]` 设置 `incremental = false`。工作区构建同样支持这个开关。

对于使用默认目录的独立工程，`z42 build` 将包写到 `dist/<name>.zpkg`，调试缓存写到 `artifacts/debug/.cache/`。工作区成员使用后文的[集中产物目录](#l65-workspacebuild-集中产物)。

---

## L4 — 运行时 Profile

`z42c build` 用 `debug` profile，`z42c build --release` 用 `release` profile。解释器或 JIT 由宿主选择，工程清单中的 `mode` 会报错。单次运行使用 `z42 run --mode interp` 或 `z42 run --mode jit`，也可在启动进程时设置 `Z42_MODE`。`[profile.<n>]` 本身
**不接受任何直接写的键**，内容只能放进两个子表：

```toml
[profile.release.runtime]
gc-mode = "generational"

[profile.debug.properties]     # 应用自定义配置 → 侧车 [properties]，逐 key 浅覆盖顶层 [properties]
api-endpoint = "http://localhost:8080"
```

| 子表 | 内容 | 详见 |
|------|------|------|
| `[profile.<n>.runtime]` | VM 运行时旋钮；构建期按 VM 登记表校验名字，未知名只警告 | [运行时设置 · 应用侧车](runtime-settings.md#应用侧车) |
| `[profile.<n>.properties]` | 应用属性，运行时经 `Std.Runtime.AppProperties` 只读 | [AppProperties](../stdlib/core.AppProperties.md) |

在 `[profile.<n>]` 下直接写键（`mode` / `optimize` / `debug` / `strip` / `pack` …）是**致命的构建错误**，
报错会指向该放进哪个子表。优化开关写 [`[optimize]`](#l5d--optimize--syntax逐项具名旋钮)；`pack` 写
`[project]`；strip 随 `--release`（见 [L3](#l3--构建产物配置)）。

---

## L5 — 依赖管理

声明项目依赖的外部 `.zpkg` 库。

```toml
[project]
name    = "myapp"
version = "0.1.0"
kind    = "exe"

[dependencies]
"my-utils" = "*"         # 在 libs/ 中找 name="my-utils" 的 .zpkg
"my-http"  = "*"         # 版本约束目前只做存在性校验，不做 semver 比较
```

**标准库不用声明**：`z42.core` / `z42.io` / `z42.text` 等随 SDK 分发（`libs/`），总是可用。在 `[dependencies]` 里写它们
会报 [W0610](../appendix/error-codes.md)（照常构建）；例外是要用下文的 `deploy = "copy"` 把它复制进 exe 自包含的。

**`path` 的两种形态**（对标 C# 的两种引用）：

| `path` 指向 | 语义 | 对标 |
|---|---|---|
| 工程清单文件或只含一份清单的工程目录 | z42c 先建该依赖闭包再解析 —— 私有组件跟随工程走 | `<ProjectReference>` / Cargo `{ path = … }` |
| **`.zpkg` 文件** | 已经是产物：**不代建**，直接引用 | `<Reference HintPath="….dll">` |

```toml
[dependencies]
"mylib"     = { path = "../mylib" }                 # 工程目录 → z42c 代建
"vendorlib" = { path = "../vendor/vendorlib.zpkg" } # 已构建产物 → 直接用
```

判据是**扩展名**（`.zpkg`），不是「这个路径上有没有文件」—— 否则把路径写错会被静默当成工程
引用，然后报一句「那里没有工程清单」，一条指向错误方向的诊断。

目录内有多份候选时，在 `path` 中指定文件，例如 `path = "../mylib/core.z42.toml"`。`path` 相对于声明依赖的工程清单。

#### SDK 库：按名声明即可引用编译器域的库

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

**`deploy` —— 这个依赖运行期从哪儿来**：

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
| 任何工程的 [`[plugins]`](#plugins--加载进工具链进程运行不链入产物) 条目 | 插件 zpkg 只加载进工具链进程运行，永不随产物走 |

（两处都与 `[dependencies]` 共用同一套条目语法，所以键写得出来 —— 报错是为了不让它静默无效。）

> `shared` **不要求那个包此刻存在于任何地方** —— 它的解析是运行期的事。构建期不校验
> 「运行期够不够得着」：那需要把 VM 的 probing-paths 展开规则（相对 entry、通配符、去重）
> 在构建侧重做一遍，两份规则必然漂移。

不属于标准库的包不能声明 `Std` 或 `Std.*` 命名空间，否则构建报 `E0605`。引用未声明的第三方包时报 `E0497`。 [错误码](../appendix/error-codes.md)

当前依赖版本不进行 SemVer 比较，也不生成锁文件。需要固定版本时，可以指定已构建的 `.zpkg` 或固定源码依赖的版本。

### 依赖必须无环（No Circular Dependencies）

包之间的依赖必须无环。源码路径依赖出现循环时，构建会报告 `circular path dependency` 和清单路径。工作区成员依赖出现循环时，会在编译前报告 `circular member dependency`。可以把双方共用的类型提到第三个库，或把紧密关联的源码放回同一包。

---

## L5b — 测试 / Bench / Example 目标配置

`[tests]`、`[benches]`、`[examples]` 设置一类目标的发现规则和共享依赖。用 `[[test]]`、`[[bench]]` 或 `[[example]]` 声明单个目标的名字、源码和专用依赖。同类目标同名时采用显式声明。

### 测试与基准的执行方式

| 目标源码 | 执行方式 |
|----------|----------|
| 带 `[Test]` 或 `[Benchmark]` 的方法 | 运行器通过反射发现并运行用例。断言失败时返回非零退出码。 |
| 有唯一可用的 `Main` 或 `main` | 启动子进程执行编译器选出的入口，保留程序退出码。 |

如果目标既有标注用例又有 `Main`，`z42 test` 和 `z42 bench` 运行标注用例。这样同一份基准源码也能保留单独分析性能时使用的 `Main`。只有没有标注用例时才选择程序入口，此时同优先级有多个入口会报错。

示例也按可执行程序编译，从所选源码自动识别入口。

### 约定（自动发现）

```
<package>/
├── z42.toml
├── src/                              ← 产品代码
├── tests/
│   ├── foo_basic.z42                 ← 单文件测试（独立编译单元）
│   ├── bar_errors.z42                ← 同上
│   └── integration_roundtrip/        ← 多文件测试（dir-mode）
│       ├── source.z42                ← 由 include 匹配的源码，文件名可自定
│       └── _helpers.z42              ← 和同目录的源码一起编译
├── benches/                            ← 与 tests/ 同构
│   └── lexer_throughput.z42
└── examples/                          ← 与 tests/ 同构（默认只编不跑，见下）
    └── hello.z42
```

**约定规则**：

1. 默认匹配 `tests/*.z42`、`benches/*.z42` 和 `examples/*.z42`。每个顶层文件是一个目标，名字取不带后缀的文件名。
2. 多文件测试、基准或示例目录需要显式纳入。例如 `[tests]` 写 `include = ["tests/*.z42", "tests/parser/**/*.z42"]` 可添加名为 `parser` 的目录目标，并保留顶层文件目标。
3. 用 `z42 test --list`、`z42 bench --list` 或 `z42 test --examples --list` 按名称列出目标。目录目标会递归编译其中的 `.z42` 文件。段上的 `exclude` 同时作用于发现和编译，可用于跳过个别辅助文件或整个子目录。
4. 默认启用自动发现时，如果运行命令发现零个目标，但目录里还有应由本工程运行的源码，就会报错。这个检查会跳过已排除的源码、直属的 `fixtures/` 和自带 `z42.toml` 或具名 `*.z42.toml` 的直属子工程。可用 `z42 test tests/<子工程>` 单独运行子工程的测试。

### `[tests]` / `[benches]` / `[examples]` 段

在工程根的 `z42.toml` 中可以分别关闭测试和基准的约定发现。显式声明的 `[[test]]`、`[[bench]]` 仍然生效。如果工程把反射用例直接写在自身的 `[sources]` 中，零目标时仍会运行该工程自身。

```toml
[tests]
auto = false

[benches]
auto = false
```

要在默认文件目标之外增加多文件目录，可以这样写。`exclude` 作用于自动发现的目标，显式目标仍使用自己的 `include`。

```toml
[tests]
include = ["tests/*.z42", "tests/parser/**/*.z42"]
exclude = ["tests/parser/generated/**"]

[tests.dependencies]
"test-fixtures" = { path = "../test-fixtures" }
```

`[benches]` 和 `[examples]` 的字段与 `[tests]` 相同：默认发现 `benches/*.z42` / `examples/*.z42`，多文件示例目录通过 `[examples].include` 或 `[[example]].include` 纳入，也可以用 `auto = false` 关闭约定发现。

### `[[test]]` / `[[bench]]` / `[[example]]` 数组（显式覆盖）

测试、基准或示例都可以用 `include` 指定一个目标的源文件集。下面的 `compile_perf` 目标将两个目录内的文件一起编译。

```toml
[[test]]
name    = "compile_perf"
include = ["tests/perf/*.z42", "tests/perf/_lib/*.z42"]
[test.dependencies]               # 该 target 独享 dev-dep（三层合并优先级最高）
"z42.compression" = "0.1.0"

[[example]]
name = "streaming"
include = ["examples/streaming.z42"]
test = true                       # `z42 test --examples` 编译后运行（默认只编不跑）
```

示例按可执行程序编译（依赖父包公开面，不能访问父包的 `internal` 成员），默认在 `z42 test --examples` 下只编译不运行；`test = true` 会同时运行并按退出码判定，`--name <名>` 点名的示例无论该字段为何都会运行。

### 选择测试、基准和示例

```bash
z42 test --list
z42 test --name compile_perf
z42 bench --list
z42 bench --name throughput
z42 test --examples --list
z42 test --examples --name streaming
```

`--name` 精确选择目标。指定的名称不存在时，命令报告可用名称并返回非零退出码。`--list` 只列名称。

### 三层依赖合并

编译目标时合并三层依赖：

```
final_deps = [dependencies]
          ∪ [<plural>.dependencies]      (test→[tests]，bench→[benches]，example→[examples])
          ∪ [[target]].dependencies      (若该目标声明了独享 dep)
```

冲突解决优先级：`[[target]]` > `[<plural>]` > `[dependencies]`（精确覆盖广泛）。

测试或基准的依赖可以用 `path` 指向源码工程或已有的 `.zpkg`。源码工程按合并后的依赖配置构建，并携带传递源码依赖。`z42 test` 和 `z42 bench` 按部署策略把私有预编译包及其所需文件放进所选目标的产物目录，运行时可以直接加载。

**Release 产物**：`z42 build`忽略所有 `[tests]`/`[benches]`/`[examples]`/
`[[test]]`/`[[bench]]`/`[[example]]` 字段；release zpkg 元数据只含 `[dependencies]`。

### 编译产物布局

默认情况下，`z42 test` 将目标编译到 `artifacts/test-targets/<目标名>/dist/<包名>.test.<目标名>.zpkg`，`z42 bench` 使用 `artifacts/bench-targets/<目标名>/dist/<包名>.bench.<目标名>.zpkg`，`z42 test --examples` 使用 `artifacts/example-targets/<目标名>/dist/<包名>.example.<目标名>.zpkg`。清单配了 `[build] output_dir`、或属于某个 workspace 时，开头的 `artifacts/` 换成 `<output_dir>/tests`（`z42 bench` 是 `<output_dir>/benches`，`z42 test --examples` 是 `<output_dir>/examples`）。`--out-root <目录>` 可以替换这里的产物根。这些目录都在 `z42 clean` 的范围内。生成的 `.zpkg` 可以交给 `z42 test`、`z42 bench` 或 `z42 run` 直接运行。

### 清单校验（构建期，**不是诊断码**）

在同一类目标中为每个显式声明使用唯一的 `name`。测试与基准可以使用相同的名字。入口冲突在编译该目标时报告。 [错误码与清单错误](../appendix/error-codes.md)

---

## L5c — `[plugins]` / `[lints]`：插件与诊断开关

完整用法（怎么写一个 analyzer / generator / hook、契约长什么样、`--fix` / `#suppress`）见
[编译期扩展（Analyzer / Generator / Hook）](compile-time-extensions.md)。本节只列**清单字段**。

### `[plugins]` —— 加载进工具链进程运行、**不链入产物**

```toml
[plugins]
"demo.hook"         = { include = ["hooks/**/*.z42"], exclude = ["hooks/skip/**"] }   # 源集（推荐，对齐 [tests]）：include/exclude 圈源码，合成最小清单后代建
"demo.gen"          = { path = "../gen" }     # 按工程路径：z42c 代建该工程，取其 dist
"noisy.lint"        = false                   # 关闭携带进来的插件（见 [plugins.export]）
```

源码插件使用 `[plugins]` 的工程路径或源文件集。已编译插件通过 `[dependencies]` 按名或 `.zpkg` 路径引用，构建工具会识别并加载插件。

| | `[dependencies]` | `[plugins]` |
|---|---|---|
| 何时用 | 编译目标代码时解析符号 | 加载进工具链（z42c / z42b）、构建期执行 |
| 进不进产物 | 进 | **不进** |
| 在哪找（按名） | 依赖目录（`Z42_LIBS` / SDK `libs/`）；命中插件包（读头分流）则认领进工具链 | **插件目录**（`Z42_PLUGINS` / `Z42_HOME/plugins`）——仅供携带链与 deps 分流解析，查找域刻意分开，插件不污染运行期解析域 |
| `include = [...]` | 不支持 | **源集条目（推荐）**：相对本工程目录的源码 glob（须以文件模式收尾），`exclude` 同语义——与 `[tests]` 同键同配置法 |
| `path = "..."` | 支持，z42c 代建整个**闭包**；`.zpkg` 文件 = 现成产物直连（读头分流） | 支持工程目录或清单文件（代建**那一个工程**，它的依赖由它自己解析）；指 `.z42` 源文件 / 无清单源目录已删除（改用源集条目），指 `.zpkg` 已删除（改写 [dependencies]）|
| 被引工程的 `kind` | `lib`；**独立分发的插件包例外**（deps-plugin-routing）：zpkg 头自述包类型（lib/exe/plugin/harness，flags bit6–7）——插件包按名（插件目录）或 `.zpkg` path 声明即**自动分流**进工具链，不链入产物；插件**工程目录**经 `[dependencies]` 仍拒绝（源码引用属 `[plugins]`）；libs 里出现插件包 = 硬错 | 必须是 `plugin`（引普通库会在定位阶段被拒：头里没有插件能力位）|

**源集条目（include/exclude，推荐）**：与 `[tests]` 同键同语义——`include` 是相对本工程目录的
源码 glob（须以文件模式收尾，如 `hooks/**/*.z42` / `hooks/hook.z42`），`exclude` 圈掉不要的。
工具链合成一份最小插件清单（`name` = 条目键、`kind = "plugin"`，落消费方 cache 目录）后走与
工程条目**完全相同**的代建路。零依赖插件（hook 几乎全是）从此不写 z42.toml；`include` 模式
自动排除出本工程源发现——**显式分区**：模式圈中的文件归插件，不被 `**/*.z42` 扫进 app 产物。
源集圈不到任何 `.z42` → 明确报错（不静默空）。`include` 与 `path` 互斥。
带 `[dependencies]` 的插件（如 z42.harness.lint）、要 `version` 的插件，仍用完整工程形态
（`path` 指插件工程目录；`z42 new --plugin` 可脚手架）——对齐 tests：单文件 / 源集 glob 测试
vs 独立测试工程。
`[plugins.export]` 不收源集条目：携带钉**精确版本**并按 dist 验发布件，插件须是有 `version`
的完整工程。

**工程路径**可以指向工程清单文件，或只有一份清单的目录。
插件的 `[project].name` 与条目名一致。工具链会定位它 → 校验 `kind = "plugin"` →
**代为构建**（用消费方的优化档）→ 把产出的 zpkg 按能力位交给对应宿主（analyzer / generator 进 z42c，
hook 进 z42b）。改了插件的源码，消费方下次构建会重编（指纹含该 zpkg 内容——`[dependencies]`
引用的插件产物同理，产物**字节**变了就失效缓存）。住在工程目录里的 path 插件目录会自动排除出
本工程的源发现，不会被 `**/*.z42` 扫进 app 产物。

> **代建产物不进消费方的解析域**：与 `[dependencies]` 的 path 闭包刻意不同 —— 插件只活在工具链
> 进程里，把它的 dist 并进依赖目录就等于让构建期代码对运行期代码可见。

**双向校验**：`kind = "plugin"` 的工程写进 `[dependencies]` → 报错（它永不链入产物，运行期不会
到场；按名引用也拦得住——读头能力位）；位全 0 的包出现在 `[plugins]` → 定位阶段即报「不是插件包」
（否则失败模式是「加载成功、发现 0 个 handler、什么都不做」的静默空转）。

一个段覆盖三类：z42c 从列出的每个 zpkg 里寻找 `: Analyzer` / `: Generator` / `: ModuleGenerator`，
z42b 反射出全部继承 `: BuildHooks` 的具体类——包提供哪几类由 zpkg 头能力位说明，条目里**不写类型**。

> ⚠️ 开发态构建产出的是 indexed zpkg（主文件 + 旁边散装 `.zbc`）。只拷主文件过去，加载时报
> **E0493**；连 `.zbc` 一起拷，或用 `--release` 得到单文件 packed zpkg。

### `[plugins.export]` —— lib 携带插件（消费方零配置自动获得）

```toml
# 写在 kind = "lib" 的工程里（插件工程 / exe 写它按清单错误报）
[plugins.export]
"foo.gen"  = { path = "../gen" }     # 工程路径：构建时读它的清单记「名 + 精确版本」进 zpkg PLGS 段
"foo.lint" = "0.1.0"                 # 按名携带（发布件形态；须写版本）
"foo.deep" = { path = "plugins/deep", internal = true }   # internal 授权（见下）
```

- **携带 = 引用而非内联**：lib 产物不含插件代码，只记引用；插件 zpkg 分发在**插件目录**——
  `Z42_PLUGINS` 显式指定，或 SDK 布局的 `<Z42_HOME>/plugins/`。携带方发布时须随行分发（release
  构建 lib 时会验证 path 条目的产物在、能力位非零、版本一致）。
- **消费方零配置**：依赖此 lib 的工程沿依赖闭包自动获得这些插件（显式 `[plugins]` 赢携带、
  同名先到先得）；`[plugins] "x" = false` 关掉某个携带项。携带分两档：**声明闭包携带是硬承诺**
  （缺件 / 版本不符 → 构建红、点名携带方）；**标准库携带是尽力而为**（标准库免声明、总是可见——
  z42.harness 经此把 lint 插件带给每个工程；插件目录没配齐时静默跳过，不判红）。
- 携带件缺失 / 版本不符 → 构建失败、诊断**点名携带方**——携带是发布承诺，不静默降级。
- 只对 lib 有意义：exe 无人依赖；插件工程不参与依赖图（携带链终止在 lib）。
- **`internal = true`（plugin-internal-access，仅 path 条目）**：宿主授权该插件以**同包待遇**编译——
  宿主的 internal 成员对插件源码可见（与测试单元看父包 internal 同一机制、同一个键位语义）。授权是
  宿主侧声明（插件自己声明无效）；只在 export 条目上合法（`[plugins]` 条目的插件先于宿主构建，引用
  宿主类型构成环）。可见性三级：**同包（自己）> 挂靠（internal 授权的插件、测试单元）> 依赖（public）**。

### `[lints]` —— 逐规则 severity 覆盖

```toml
[lints]
DEMO001            = "error"     # warning → error：编译失败、不产产物
"webgen.*"         = "none"      # 支持通配前缀
"W0607"            = "error"     # 内建诊断（多余的 using）同样按码调级
warnings_as_errors = true        # 特殊布尔键（不是规则名）
```

键是规则 ID，值是 severity 串。**精确 ID 优先于 `pkg.*` 前缀通配**。
内建诊断里只有多余 / 重复的 `using`（`W0607` / `W0608`）是规则，能在这里调级；其余 E/W 码的级别固定。
`warnings_as_errors` 是**保留的布尔键**，不当规则名解析。
`DiagRule.EnabledByDefault` 为 `false` 的规则默认不报，要在这里显式打开。

接受的 severity 串只有五个：

| 值 | 含义 |
|---|---|
| `"none"` | 抑制，不报 |
| `"hidden"` | 不显示，仅供 `--fix` 消费 |
| `"info"` | 建议 |
| `"warning"` | 警告 |
| `"error"` | 编译失败、不产产物 |

写错的 severity 串（`DEMO001 = "eror"`）、规则键写成非串值、`warnings_as_errors` 写成非布尔，都按清单错误
报出（与未知键同一通道，exit 2），不会被静默当成「无覆盖」。规则**名**不校验——analyzer 的规则表在编译期
才加载，写一个没有任何 analyzer 声明的规则名不报错。

---

## L5d — `[optimize]` / `[syntax]`：逐项具名旋钮

两段同形：**逐项 bool**，键是名字、值是开关。manifest 只搬运中性 name/value 对，
**解释权在 z42c**（`z42.project` 不认识这些名字的语义）。两段都**参与包级缓存身份**，
所以只改 toml、不碰源码也会触发重编 —— 否则旋钮会「全量生效、增量被忽略」。

### `[optimize]` —— 逐 pass 优化开关

```toml
[optimize]
inline    = true
const-fold = false
```

| 事项 | 说明 |
|---|---|
| 已知名 | `const-fold` / `copy-prop` / `dce` / `inline` / `cse` / `licm` / `stack-alloc` / `loop-alloc-reuse` / `readonly-load` / `pure-call` / `dead-branch` / `devirt`，外加 `all` / `none` |
| 优先级 | **CLI (`--opt` / `--no-opt`) > `[optimize]` > profile 默认**（release=全开、debug=全关）|
| 未知名 | **报错退出**，不静默忽略（与 CLI 侧 `--opt 乱写` 同一口径）|

### `[syntax]` —— 语法特性开关

关掉某个特性后，用到该语法的代码报 **E0301**。

```toml
[syntax]
control_flow  = false     # 关掉 if / while / for / foreach / do / switch + break / continue
exceptions    = false     # 关掉 try + throw
bitwise       = false     # 关掉 | ^ & << >>
ternary       = false     # 关掉 ?:
pattern_match = false     # 关掉模式（`x is 1` / `case 1:` / switch 表达式 / 解构声明）
using_stmt    = false     # 关掉 `using` **语句**（import / 别名**指令**不受影响）
```

| 事项 | 说明 |
|---|---|
| 未知名 | **报错退出**并列出已知名单，不静默忽略 |
| 默认 | 不写本段 = `Phase1Profile`（C# 12 子集全开）|
| 粒度 | 一般是**整个语法构造**；`pattern_match` 例外，它只关「进模式引擎」的那几条路 —— **`x is T` / `x is T v` 是类型测试，仍然可用** |
| 缓存 | 特性集折进包级缓存身份（`depsId`）⇒ 只改 toml 不碰源码也会重编，不会「全量生效、增量被忽略」|

以上六项可禁用相应语法。`pattern_match = false` 时，`switch` 语句的 `case` 分支会报告 E0301，`default` 分支仍可使用。

---

## L6 — 工作区（Workspace）

管理多工程 monorepo，统一构建与产物布局。

### L6.1 文件名与角色

工具按顶层表识别清单类型。`[project]` 描述单个包，`[workspace]` 描述一组成员和产物布局。两者必须恰有一个。两种清单都可以叫 `z42.toml`、`<名称>.z42.toml` 或 `z42.workspace.toml`。例如，工作区根和每个成员都可以各有一份 `z42.toml`。

### L6.2 顶层结构

```toml
# 工作区根的 z42.toml

[workspace]
members         = ["libs/*", "apps/*"]   # glob 与显式路径混用
exclude         = ["libs/sandbox-*"]     # 从 glob 结果排除
default_members = ["apps/hello"]         # 默认成员子集

[workspace.dependencies]                 # 表形式只认 version / path / deploy
"my-utils" = { path = "libs/my-utils", version = "0.1.0" }

[workspace.build]                        # 集中产物（见 L6.5）；整段可省略
output_dir = "artifacts/${project_name}/${profile}"
```

| 键 | 说明 |
|---|---|
| `members` | 成员目录（glob / 显式路径），缺省 `["*"]` |
| `exclude` | 从展开结果中剔除的成员路径 |
| `default_members` | 省略或为空时选择全部成员。条目可用成员名或相对工作区根的目录。`z42 build` 构建选中的成员及其依赖，`--workspace` 选择全部。`run`、`publish` 和 `export` 需要选定一个成员。依赖优先构建，无依赖约束时采用声明顺序，未知成员报 WS031。 [工作区命令](cli-z42.md#工作区) |
| `dependencies` | 中央依赖声明，条目写法同 `[dependencies]`。当前只解析与校验键名，构建不消费 |
| `build` | 接受 `output_dir`、`cache_dir` 和可选的 `graph` 子表，见 [L6.5](#l65-workspacebuild-集中产物) |

### L6.3 成员发现

`members` 可以混用成员目录和 glob，例如 `["libs/*", "apps/greet"]`。缺省为 `["*"]`。`exclude` 匹配相对工作区根的路径，优先于 `members`。工具跳过没有工程清单的目录。显式给出的路径不存在时报错。

成员目录需要一份工程清单。同一成员目录有多份候选时，工作区规划报 `WS005` 并列出路径。按名字重复声明已可见的成员会得到 `WS032` 提示。用 `path` 表达源码依赖时，被依赖成员会先构建。

### L6.4 z42c workspace 模式

`z42c build` 只有两种入口形态（全部选项见 `z42c build --help`）：

| 写法 | 行为 |
|---|---|
| `z42c build <manifest>` | 工程清单构建该工程，工作区清单构建其成员（工程依赖按 `[dependencies]` 解析，path 依赖闭包先建） |
| `z42c build`（不给清单） | 从 CWD 向上找最近的含清单目录：找到工程清单 → 同上；找到 workspace 清单 → 同 `--workspace` |
| `z42c build --workspace` | 按拓扑序编**全部**成员（`members` 展开结果；发射优先级 = `default_members` 声明序，见 L6.2） |

```bash
z42c build                      # 最近的清单（工程 → 单工程；workspace → 全部成员）
z42c build --workspace          # 全部成员，拓扑序
z42c build libs/core/core.z42.toml   # 只编一个成员（及其 path 依赖闭包）
z42c build --release            # release profile
z42c build --workspace --output-dir out   # flat 产物：全部成员写进同一个目录
```

#### 显式构建图与包级并行

没有 `[workspace.build.graph]` 时，工作区保持逐成员串行构建和既有解析顺序；没有依赖声明不表示两个成员独立。
显式图必须为每个发现的成员列出完整的直接前置成员，包含未选为默认目标的成员：

```toml
[workspace.build.graph]
"demo.a" = ["demo.b", "demo.c"]
"demo.b" = ["demo.c"]
"demo.c" = []
```

`z42 build <workspace> --package-jobs 2` 构建默认目标及其前置闭包；加 `--workspace` 构建全部成员。
`z42c build --workspace --package-jobs 2` 也支持显式图，始终构建全部成员。默认包级预算为 `1`。
每个成员最多执行一次，前置成员全部成功后才可启动；失败会阻断其下游，已运行的独立成员会完成并收尾。
日志按规划顺序输出。缺失成员、未知边、重复边、自环和环图均在启动 worker 前报错。

`z42 build <workspace>`（z42b）的图模式恒用隔离进程。`z42c build --workspace` 在没有成员声明编译器插件、
也没给 `--package-jobs` 时缺省在同一进程内逐包构建，以复用依赖扫描缓存、省掉每个 worker 的 VM 冷启动，
并打一行提示（`-q` 下去掉）；给了 `--package-jobs <n>`（含 `1`）或图里有编译器插件时用隔离进程。
两种执行方式都只让编译器看到前置成员自己的主产物，其他成员和旧 SDK 副本不可见。
打包复用已完成的依赖，不递归重编共享成员。输出和缓存目录必须独占；不支持共享 flat 输出布局。
源码 path 依赖必须纳入工作区图；插件须预先编译，不能在 worker 内代建插件源码。
builder 图模式的外部运行期依赖还须预先位于 `Z42_LIBS`；普通无图构建不受这些图模式限制。

#### 规划期错误

规划期（还没编任何成员）发现的问题一律报错退出、一个成员都不建：

| 情况 | 输出 |
|---|---|
| workspace 清单有不认识的键 | `<z42.workspace.toml>: unknown key …`（见[键校验](#键校验本页没列的键一律报错)） |
| 显式成员目录不存在 | `workspace: member \`<pat>\` does not exist under <dir>` |
| 两个成员声明同一 `[project] name` | `workspace: duplicate member name \`<name>\` (WS001): <清单 A>, <清单 B>` |
| 成员目录里有多份清单 | `… has more than one manifest (WS005): …` |
| 成员间依赖成环 | `workspace: circular member dependency` |


### L6.5 `[workspace.build]` 集中产物

默认按 `artifacts/<包名>/<profile>/` 分开各成员的缓存和分发产物。例如，`greet` 成员的 debug 包位于工作区根下的 `artifacts/greet/debug/dist/greet.zpkg`。

```toml
[workspace.build]
output_dir = "out/${project_name}/${profile}"
```

`[workspace.build]` 可设置 `output_dir`、`cache_dir` 和可选的 `graph` 子表。成员的分发目录为 `${output_dir}/dist`。

### L6.6 Member 清单

Member 清单就是普通工程清单（L1–L5 的全部键都可用，包括 `[profile.<n>.runtime]` /
`[profile.<n>.properties]`）。工作区专属的 `[workspace]` 写在 member 清单里按未知键报错。

### L6.7 路径模板变量

`[build]` 与 `[workspace.build]` 的目录字段（`output_dir` / `cache_dir` / `dist_dir` / `generated_dir`）
支持 `${...}` 模板，变量表见 [L3](#l3--构建产物配置)。`$$` 写字面 `$`；未知变量与未闭合的 `${`
原样保留、不报错。其它字段不展开模板。

```toml
[workspace.build]
output_dir = "artifacts/${project_name}/${profile}"   # 展开 → artifacts/hello/release
```

### 工作区示例

```text
greetings/
├── z42.workspace.toml
├── libs/greeting/z42.toml
├── apps/greet/z42.toml
└── apps/version/z42.toml
```

在这个工作区中，可以用 `members = ["libs/*", "apps/*"]` 收纳三个工程，用 `default_members = ["apps/greet"]` 选择默认应用。在根目录执行 `z42 build` 会先构建它的路径依赖，再构建 `greet`。`z42 build --workspace` 将另外的成员也纳入构建。 [可运行的工作区示例](https://github.com/z42-lang/z42/tree/main/examples/practice/workspaces/greetings)

## 随包提供的原生库

`[native.<库名>]` 中的 `dir` 指定预编译动态库的基目录，相对工程清单解析。把不同平台的二进制放进 `<dir>/<rid>/`，例如 `native/linux-x64/libmylib.so`。

```toml
[native.mylib]
dir = "native"
```

## `[platform.*]` 平台配置段

`z42c` 只校验这些段的键名、不消费；由 `z42 export` / `z42 publish` 消费。各子表接受的键：

| 段 | 键 |
|---|---|
| `[platform.desktop]` | `apphost` / `publish_dir` / `icon` / `bundle_id` / `bin` / `payload` / `link` |
| `[platform.ios]` | `bundle_id` / `display_name` / `version` / `min_ios` / `team_id` / `device_families` / `capabilities` |
| `[platform.android]` | `app_id` / `display_name` / `version_code` / `version_name` / `min_sdk` / `target_sdk` / `permissions` |
| `[platform.wasm]` | `title` |

### `[platform.ios]`

```toml
[platform.ios]
bundle_id      = "com.example.myapp"   # required: CFBundleIdentifier
display_name   = "My App"             # optional: CFBundleDisplayName（默认 = project name）
version        = "1.0.0"             # optional: CFBundleShortVersionString（默认 = project version）
min_ios        = "16.0"              # optional: IPHONEOS_DEPLOYMENT_TARGET（默认 "16.0" = SDK 的 platform.ios.min_ios）
team_id        = ""                  # optional: CODE_SIGN_TEAM（留空 = Automatic）
device_families = [1, 2]            # optional: 1=iPhone 2=iPad（默认 [1,2]）
```

### `[platform.android]`

```toml
[platform.android]
app_id       = "com.example.myapp"  # required: Gradle applicationId
display_name = "My App"             # optional: app_name string resource（默认 = project name）
version_code = 1                    # optional: versionCode（默认 1）
version_name = "1.0.0"             # optional: versionName（默认 = project version）
min_sdk      = 26                   # optional: minSdk（默认 26 = Android 8.0）
target_sdk   = 37                   # optional: targetSdk（默认 37 = Android 17；compileSdk 固定为 37）
```

### `[platform.wasm]`

```toml
[platform.wasm]
title = "My App"   # optional: HTML &lt;title&gt;（默认 = project name）
```

### `[platform.desktop]`

```toml
[platform.desktop]
apphost = true
publish_dir = "published"
bin = "bin/myapp"
payload = "programs/myapp/myapp.zpkg"
```

`apphost = true` 启用桌面启动器发布。`publish_dir` 相对工程目录解析，命令行的 `--output` 优先。`bin` 和 `payload` 是发布目录内的相对路径，分别指定启动器和程序包的位置。自包含发布使用 `link = "static"` 或 `"dynamic"` 选择运行时链接方式。 [发布命令](cli-z42.md)

发布当前平台的桌面程序可以用 `z42 publish`。导出其他平台的工程时，用 `--rid` 指定目标，例如 `z42 export --rid browser-wasm --output web`。 [平台导出](cli-z42.md)
