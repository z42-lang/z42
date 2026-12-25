# 工作区清单

工作区清单统一管理项目成员、构建顺序与产物布局。成员的 `[project]` 字段见 [工程清单](z42-toml.md)。

## L6.1 文件名与角色

工具按顶层表识别清单类型。`[project]` 描述单个包，`[workspace]` 描述一组成员和产物布局。两者必须恰有一个。两种清单都可以叫 `z42.toml`、`<名称>.z42.toml` 或 `z42.workspace.toml`。例如，工作区根和每个成员都可以各有一份 `z42.toml`。

## L6.2 顶层结构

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

[workspace.syntax]                       # 全工作区默认语法与升级兼容配置；整段可省略
compat = "migrate"
```

| 键 | 说明 |
|---|---|
| `members` | 成员目录（glob / 显式路径），缺省 `["*"]` |
| `exclude` | 从展开结果中剔除的成员路径 |
| `default_members` | 省略或为空时选择全部成员。条目可用成员名或相对工作区根的目录。`z42 build` 构建选中的成员及其依赖，`--workspace` 选择全部。`run`、`publish` 和 `export` 需要选定一个成员。依赖优先构建，无依赖约束时采用声明顺序，未知成员报 WS031。 [工作区命令](cli-z42.md#工作区) |
| `dependencies` | 中央依赖声明，条目写法同 `[dependencies]`。当前只解析与校验键名，构建不消费 |
| `build` | 接受 `output_dir`、`cache_dir` 和可选的 `graph` 子表，见 [L6.5](#l65-workspacebuild-集中产物) |
| `syntax` | 工作区级默认语法特性与升级兼容配置，写法同工程清单 [`[syntax]`](project-extensions.md#syntax--语法特性与升级兼容开关)；成员自己的 `[syntax]` 与 CLI `--syntax` 可逐项覆盖 |

## L6.3 成员发现

`members` 可以混用成员目录和 glob，例如 `["libs/*", "apps/greet"]`。缺省为 `["*"]`。`exclude` 匹配相对工作区根的路径，优先于 `members`。工具跳过没有工程清单的目录。显式给出的路径不存在时报错。

成员目录需要一份工程清单。同一成员目录有多份候选时，工作区规划报 `WS005` 并列出路径。按名字重复声明已可见的成员会得到 `WS032` 提示。用 `path` 表达源码依赖时，被依赖成员会先构建。

## L6.4 z42c workspace 模式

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

### 显式构建图与包级并行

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

### 规划期错误

规划期（还没编任何成员）发现的问题一律报错退出、一个成员都不建：

| 情况 | 输出 |
|---|---|
| workspace 清单有不认识的键 | `<z42.workspace.toml>: unknown key …`（见[键校验](z42-toml.md#键校验本页没列的键一律报错)） |
| 显式成员目录不存在 | `workspace: member \`<pat>\` does not exist under <dir>` |
| 两个成员声明同一 `[project] name` | `workspace: duplicate member name \`<name>\` (WS001): <清单 A>, <清单 B>` |
| 成员目录里有多份清单 | `… has more than one manifest (WS005): …` |
| 成员间依赖成环 | `workspace: circular member dependency` |


## L6.5 `[workspace.build]` 集中产物

默认按 `artifacts/<包名>/<profile>/` 分开各成员的缓存和分发产物。例如，`greet` 成员的 debug 包位于工作区根下的 `artifacts/greet/debug/dist/greet.zpkg`。

```toml
[workspace.build]
output_dir = "out/${project_name}/${profile}"
```

`[workspace.build]` 可设置 `output_dir`、`cache_dir` 和可选的 `graph` 子表。成员的分发目录为 `${output_dir}/dist`。

## L6.6 Member 清单

Member 清单就是普通工程清单（L1–L5 的全部键都可用，包括 `[profile.<n>.runtime]` /
`[profile.<n>.properties]`）。工作区专属的 `[workspace]` 写在 member 清单里按未知键报错。

## L6.7 路径模板变量

`[build]` 与 `[workspace.build]` 的目录字段（`output_dir` / `cache_dir` / `dist_dir` / `generated_dir`）
支持 `${...}` 模板，变量表见 [L3](z42-toml.md#l3--构建产物配置)。`$$` 写字面 `$`；未知变量与未闭合的 `${`
原样保留、不报错。其它字段不展开模板。

```toml
[workspace.build]
output_dir = "artifacts/${project_name}/${profile}"   # 展开 → artifacts/hello/release
```

## 工作区示例

```text
greetings/
├── z42.workspace.toml
├── libs/greeting/z42.toml
├── apps/greet/z42.toml
└── apps/version/z42.toml
```
