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
| 依赖库与部署方式 | [依赖管理](project-dependencies.md) |
| 自动发现、显式测试与基准 | [约定与开关](test-targets.md#约定自动发现) |
| 工作区成员、默认成员与构建图 | [工作区](workspace-manifest.md) |

### 键校验：本页没列的键一律报错

工程清单与工作区清单里**清单参考中未定义的键都是错误**，不会被静默忽略（拼错的 `[build] output-dir`
不会「配了以为生效、实际走默认」）。报错是构建工具的错误行，**不是诊断码**：

| 情况 | 实际输出 | 结果 |
|---|---|---|
| 工程清单有未知键 | ``z42c: <清单>: unknown key `<键>` in [<段>] (known: a, b, c)`` | 逐条报出，exit 2（用法错误），什么都不构建 |
| 工作区清单有未知键 | ``z42c build --workspace: <z42.workspace.toml>: unknown key `<键>` in [workspace] (known: …)`` | 规划阶段失败（exit 1），不构建任何成员 |
| `[lints]` 的值不对 | ``z42c: <清单>: [lints] `<规则>`: unknown severity "<值>" (known: none, hidden, info, warning, error)``；非串值报 ``unknown key `<键>` in [lints] (…)`` | 同工程清单未知键 |

键名本身就是用户数据、因而**不按本页审计**的位置：`[dependencies]` / `[plugins]` / `[native]` 下的
包名 / 子表名、`[lints]` 的规则名（值照样校验，见 [L5c](project-extensions.md#lints--逐规则-severity-覆盖)）、`[properties]` 与 `[profile.<n>.properties]` 的键、
`[profile.<n>.runtime]` 的旋钮名（按 VM 登记表校验，未知名仅警告，见
[运行时设置](runtime-settings.md#更早一层构建期的名字校验)）、`[optimize]` / `[syntax]` 的名字
（由各自的名表校验，未知名报错，见 [L5d](project-extensions.md#optimize--逐-pass-优化开关)）。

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
- SDK 自带的标准库使用 `z42.core`、`z42.io` 等包名，工程可以直接使用其中的类型。第三方依赖和 SDK 编译器库的声明方式见[依赖管理](project-dependencies.md)。

`[dependencies]` 引用包名，源文件的 `using` 引用命名空间。一个包可以包含多个命名空间。例如 `z42.collections` 提供 `Std.Collections`。 [命名约定](../conventions/naming.md)

**各 `kind` 的产物：**

| kind | 产物（相对 `output_dir`，使用默认 `dist_dir`） | 说明 |
|------|------|------|
| `exe` | `dist/<name>.zbin`（带入口） | 可执行程序；用到的依赖随产物部署 |
| `lib` | `dist/<name>.zbin` | 类库。桌面端 [`z42 publish`](cli-z42.md#z42-publish-options-manifest) 将主库发布为 `<name>.zbin`，供其他工程直接引用 |
| `plugin` | `dist/<name>.zbin` | 插件（analyzer / generator / hook）：只加载进工具链进程（z42c / z42b）运行，永不链入运行期产物；被其它工程通过 [`[plugins]`](project-extensions.md#plugins--加载进工具链进程运行不链入产物) 引用，见 [compile-time-extensions.md](compile-time-extensions.md) |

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

### 库分发配置

`z42 package pack` 使用工程的名称与版本。默认选择本库的 Release 文件，可用
`[package.managed]` 的 `to = "lib/"` 设置整组文件的包内目录。用 `from = "dist/"` 可以改为收集指定目录的托管文件。
逐项选择时用 `files` 替换这两个目录选项。分发时另选的原生文件写在
`[package.native.<os-arch>]`，资源组写在 `[package.resources]`，源码地址写在 `[package.source]`。
工程的 `[dependencies]` 和构建用的 `[native.<名称>]` 留在工程中。
路径配置参见[打包与解包](cli-z42.md#z42-package-packinspectunpack)。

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
# （发布目录是 [platform.*].publish_dir，默认 ${output_dir}/publish/<rid>）
incremental = true     # 启用增量编译，默认 true
```

**`[build]` 字段说明：**

| 字段 | 类型 | 默认（单工程） | 默认（workspace 成员） | 说明 |
|------|------|------|------|------|
| `output_dir` | string? | `<清单目录>/artifacts/<profile>`（= `${workspace_dir}/artifacts/${profile}`） | 展开 `[workspace.build].output_dir`（相对 workspace 根；未声明 = `artifacts/${project_name}/${profile}`） | 顶层输出根目录；`${output_dir}` 模板变量解析为此值。 |
| `cache_dir` | string? | `${output_dir}/.cache` | `[workspace.build].cache_dir` ?? `${output_dir}/.cache`（模板不含成员名时追加成员子目录防碰撞） | 中间产物（`.zbc` / 索引 / 增量元数据）。 |
| `dist_dir` | string? | `${output_dir}/dist` | `${output_dir}/dist` | 脚本编译结果（应用包、依赖、调试符号及运行配置）。 |
| `generated_dir` | string? | `${output_dir}/generated`（显式 `""` = 不落盘） | 同左 | generator 生成的源码。 |
| `incremental` | bool | `true` | `true` | 基于 source hash 跳过未改动文件。CLI `--no-incremental` 是一次性覆盖，**永远压过本键**；两者任一为「关」即关。 |
在[平台配置](platform-manifest.md)中用 `export_dir` 和 `publish_dir` 分别指定导出工程和发布目录。两者都支持 `${rid}`，也可以用对应命令的 `--output` 临时覆盖。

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

`z42 build` 把编译产物写入 `dist_dir`。要生成可部署的桌面启动器，可执行工程直接运行 `z42 publish --rid <rid>`。 [发布命令](cli-z42.md)

**`pack`（packed / indexed 布局）**：`[project].pack` 显式值优先；未写时按 profile 取默认——
`debug` → `false`（indexed），`release` → `true`（packed）。`pack` 只能写在 `[project]`。

**strip（剥离调试信息）**：没有独立的键或 CLI flag，**strip ≡ `--release`**。strip 时主 `<name>.zbin` 不含 DBUG body，配套产出 `<name>.zsym` sidecar（zpkg 0.4 `SymOnly` flag，含 MDBG + BLID）。runtime 加载主 zpkg 后自动探测同目录 sidecar 并按 build_id 配对合并，缺失或不匹配时静默退化（trace 维持函数名 + 签名）。

**产物输出**

下表中的路径相对 `output_dir`，假设未单独配置 `dist_dir` 和 `cache_dir`。
独立工程默认使用工程根目录下的 `artifacts/<profile>/`。例如，`z42 build` 将包写到
`artifacts/debug/dist/<name>.zbin`，缓存写到 `artifacts/debug/.cache/`。
`z42 build --release` 将包和调试符号写到 `artifacts/release/dist/`。
工作区成员默认使用工作区根目录下的[集中产物目录](workspace-manifest.md#l65-workspacebuild-集中产物)。

| pack 值 | strip（`--release`） | 产物 | 说明 |
|---------|---------|------|------|
| `false` | `false` | `dist/<name>.zbin`（indexed 主文件）+ `dist/<rel>.zbc` 散装 + `.cache/` | 开发态（debug 默认），DBUG 内嵌散装 zbc；未变文件 zbc 字节稳定 → 最小 patch |
| `false` | `true`  | ——（构建报错）| indexed 为开发态，与 `--release` strip 不兼容 |
| `true`  | `false` | `dist/<name>.zbin` (packed)                  | 发布态，DBUG 内嵌（便于现场 debug）|
| `true`  | `true`  | `dist/<name>.zbin` + `dist/<name>.zsym`      | 发布态，最小体积，离线可符号化 |

> **flat workspace 一律 packed**：`z42c build --workspace --output-dir <dir>` 让全部成员共用一个 dist，
> indexed 的散装 `<rel>.zbc` 会在成员之间按同名相对路径互相覆盖。所以这种构建下成员**总是** packed
> （debug 也一样）；成员显式写了 `pack = false` 则报错。per-member 布局（不带 `--output-dir`）不受影响。

**增量编译**默认启用。连续构建同一工程时可以复用缓存。用 `z42 build --no-incremental` 强制本次全量编译，或在 `[build]` 设置 `incremental = false`。工作区构建同样支持这个开关。

---

### 桌面发布设置

```toml
[publish]
self_contained = true

[publish.aot]
enabled = true

[publish.runtime]
mode = "full-aot"

[platform.desktop]
link = "dynamic"
```

`self_contained` 默认关闭。开启后随应用提供 z42 运行时与标准库，部署单位为整个目录。`publish.aot.enabled` 默认关闭。开启后发布器先完成裁剪，再为应用及随应用交付的每个包生成原生侧车，并保留包元数据。命令行选项优先于清单。两项均可与下方的裁剪选项分别组合。

`publish.runtime.mode` 选择启动方式。省略时，开启 AOT 的发布默认采用 `aot-interp`，其他发布沿用已有运行配置与宿主默认值。`full-interp` 与 `full-jit` 分别选择解释器与 JIT。`aot-interp` 和 `aot-jit` 在缺少原生代码时允许相应后备执行。`full-aot` 要求开启 AOT 并对每个发布包检查原生覆盖，运行时禁止回退。框架依赖应用的外部标准库镜像由目标机负责。

发布器生成共享库形式的 AOT 侧车，要求本机 RID、可用的本机链接器，以及自包含时的动态宿主。单文件打包尚未提供。

### 标准库裁剪

桌面自包含应用可在清单中设置发布策略。以下示例假设宿主按名称使用正则库，已核对所有动态入口。

```toml
[publish.trim]
mode = "safe"
closed_world = true
keep = ["z42.regex"]
```

| 字段 | 默认值 | 含义 |
|---|---|---|
| `mode` | `"off"` | `off` 完整发布，`report` 只报告候选项，`safe` 在可证明时省略包，`strict` 遇到无法确认的边界直接失败。 |
| `closed_world` | `false` | 设为 true 表示应用作者确认宿主回调、反射、配置和插件使用的额外标准库均已列入 keep。存在任意第三方插件时请保留默认值。 |
| `keep` | `[]` | 额外保留的标准库包名，不含 `.zbin`。保留整包及传递依赖。启用分析时未命中会报错。 |
| `members` | `false` | 允许进一步裁剪保留包中已认证的独立静态类型。显式列入 keep 的包始终完整保留。 |

只有 SDK 资格表命中且内容摘要匹配的包才可能被省略。缺少资格表、摘要不匹配、存在可用性探测或没有声明闭合边界时，safe 保留全部，strict 报错。应用仍须自行核对动态使用范围，工具无法验证声明是否完备。切换策略请使用本项目独立的输出目录。

仅在确认动态入口后向上表对应的配置中加入 `members = true`。例如只调用 `TomlValue.Parse` 时，发布器可以删除 `TomlSerializer` 及该类型的所有方法。首批还支持 `YamlSerializer` 和 `JsonSerializer`。使用反射枚举、宿主按名称调用或运行时拼接类型名时，应把涉及的库列入 `keep`。删除的类型在反射中也不可见。直接调用序列化器会保留整个类型。

先检查 report 中各包的 `members` 对象。字段 `type` 和 `methods` 表示候选类型及方法数，`applied` 表示是否实际重写。重写后应基于发布目录的最终文件重新生成 AOT 侧车，原来的调试符号不能用于重写后的库。

### 运行宿主设置

```toml
[run]
args = ["--lang", "zh"]

[run.browser-wasm]
port = 8080
args = ["--lang", "zh", "browser"]

[run.android-arm64]
device = "emulator-5554"

[run.iossim-arm64]
device = "booted"
```

`z42 run` 先读取 `[run]`，再按实际目标读取 `[run.<rid>]` 中提供的键。省略 RID 或传 `host` 时使用本机 RID。桌面、浏览器和移动端都支持字符串数组 `args`。浏览器还支持整数 `port`（0 至 65535，0 自动选择），Android 和 iOS 还支持字符串 `device`。公共表可以同时设置这三个键。

单次覆盖使用 `--set run.port=0`、`--set run.device=booted` 或 `--set 'run.args=["a b",""]'`。程序参数按整组替换，优先级从高到低为 `--` 后的参数、`--set run.args`、目标表、公共表。单独传入 `--` 清空默认参数。

这些设置仅用于启动。VS Code 工作区可记录本机调试参数或浏览器预览端口，原生工程和发布产物不写入这些设置。浏览器预览的参数可在本地预览脚本中查看，请勿用来传递密钥。VM 设置继续使用 `[profile.<配置>.runtime]` 和 `--set <键>=<值>`。

## L4 — 运行时 Profile

`z42c build` 用 `debug` profile，`z42c build --release` 用 `release` profile。解释器或 JIT 由宿主选择，工程清单中的 `mode` 会报错。单次运行使用 `z42 run --mode interp` 或 `z42 run --mode jit`，也可在启动进程时设置 `Z42_MODE`。`[profile.<n>]` 本身
**不接受任何直接写的键**，内容只能放进三个子表：

```toml
[profile.release.components]
debugger = "exclude"
profiler = "include"

[profile.release.runtime]
gc-mode = "generational"

[profile.debug.properties]     # 应用自定义配置 → 侧车 [properties]，逐 key 浅覆盖顶层 [properties]
api-endpoint = "http://localhost:8080"
```

| 子表 | 内容 | 详见 |
|------|------|------|
| `[profile.<n>.runtime]` | VM 运行时旋钮；构建期按 VM 登记表校验名字，未知名只警告 | [运行时设置 · 应用侧车](runtime-settings.md#应用侧车) |
| `[profile.<n>.properties]` | 应用属性，运行时经 `Std.Runtime.AppProperties` 只读 | [AppProperties](../stdlib/core.AppProperties.md) |
| `[profile.<n>.components]` | 选择随宿主交付的诊断组件 | 见下文 |

`debugger` 和 `profiler` 默认取 `"auto"`。Debug 携带宿主支持的组件，Release 省略它们。`"include"` 要求组件可用，否则报错。`"exclude"` 强制省略。携带组件不会启动调试监听或性能采样。

Web 优先使用 SDK 的预链接模块，单选组件时需要 Node 和 Emscripten 从静态库重链。Android 和 iOS 根据目标 ABI 的动态库或框架选择，桌面自包含发布按动态库选择。此表不修改共享 SDK 或预编译的静态宿主。

在 `[profile.<n>]` 下直接写键（`mode` / `optimize` / `debug` / `strip` / `pack` …）是**致命的构建错误**，
报错会指向该放进哪个子表。优化开关写 [`[optimize]`](project-extensions.md#optimize--逐-pass-优化开关)；`pack` 写
`[project]`；strip 随 `--release`（见 [L3](#l3--构建产物配置)）。


## 按主题查清单字段

<a id="l5--依赖管理"></a>
<a id="依赖必须无环no-circular-dependencies"></a>
<a id="l5b--测试--bench--example-目标配置"></a>
<a id="约定自动发现"></a>
<a id="清单校验构建期不是诊断码"></a>
<a id="l5c--plugins--lints插件与诊断开关"></a>
<a id="l5d--optimize--syntax逐项具名旋钮"></a>
<a id="l6--工作区workspace"></a>
<a id="显式构建图与包级并行"></a>
<a id="随包提供的原生库"></a>
<a id="platform-平台配置段"></a>

| 清单位置 | 参考 |
|---|---|
| `[dependencies]` | [工程依赖与部署](project-dependencies.md) |
| `[tests]`、`[benches]`、`[examples]` 及显式目标 | [测试、基准与示例目标](test-targets.md) |
| `[plugins]`、`[lints]`、`[optimize]`、`[syntax]` | [插件、诊断与编译开关](project-extensions.md) |
| `[workspace]`、`[workspace.build]` | [工作区清单](workspace-manifest.md) |
| `[native.*]`、`[platform.*]` | [平台配置与原生库](platform-manifest.md) |
