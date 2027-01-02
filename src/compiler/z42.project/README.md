# z42.project

## 职责
项目清单 `z42.toml` 的**类型化模型**（全 z42）。作为 z42c（编译器）与 z42.build（发布管线）共同依赖的单一真相：一处定义 schema，多处复用，避免模型重复与漂移。

工程配置是**确定的**——字段固定、不开放任意自定义键（含 `[platform.*]` 也用 typed 固定字段，不用开放 map）。
合法键表在 `ManifestKeys`；写了不认识的键（以及 `[lints]` 里不合法的值）由 loader 收集进 `UnknownKeys`，消费方报错。
受限自举子集写法：sealed class + 构造函数、`bool HasX` 替 nullable、`array + count` 替泛型。
schema 以 [z42-toml.md](../../../docs/reference/src/toolchain/z42-toml.md) 为准。

## 功能索引

[清单入口](src/ManifestLoader.z42) 按扩展、工作区、配置、依赖、目标和平台解析各段。[工作区](src/Workspace/) 负责成员关系，[源发现](src/Sources/) 负责输入文件。

命名空间 `Z42.Project`。

| 能力 | 入口 |
|------|------|
| 加载单项目清单 | `ManifestLoader.Load(path)` / `ParseText(text)`（fs-free，REPL / playground 可复用）|
| 加载 workspace 清单 | `ManifestLoader.LoadWorkspace(path)` / `ParseWorkspaceText(text)` |
| 解析分发包内的清单文本 | [DistributionManifest.ParseText](src/Manifest/DistributionManifest.z42) 独立读取 `[package]`、产物、资源、原生文件和依赖，不参与工程定位 |
| 清单键审计 | `ManifestKeys.AuditProject(root)` / `AuditWorkspace(root)` → `KeyAudit`（`Unknown()` / `Deprecated()`）|
| 源文件 glob 发现 | `SourceDiscovery.Discover(projectDir, includes, count)` |
| 路径模板展开 | `PathTemplate.Expand(template, ctx)` |
| 清单定位 | `ManifestLocator.FindUp` / `FindIn` |
| 产物目录解析 | `BuildLayout.Resolve(manifest, projectDir, isRelease)` |
| workspace 规划 | `WorkspacePlan.Plan` / `PlanLayout`（全部成员）/ `PlanDefault`（`default_members` + 依赖闭包）/ `SingleDefault` |
| 显式构建图与就绪状态 | `WorkspaceGraph` / `PackageTaskState`；无图保留隐式串行顺序 |
| worker 解析域与目录所有权 | `WorkspaceCompileDomain` / `OutputOwnership` |

## 如何测试验证
```bash
./xtask test stdlib z42.project    # tests/*.z42 全部单元
```
全部 `[Test]` 通过即成立。

## 关联文档
- schema：[z42-toml.md](../../../docs/reference/src/toolchain/z42-toml.md)
- 项目模型机制：[project-model.md](../../../docs/internals/src/compiler/project-model.md)

## 核心文件
### 加载与定位
| 文件 | 职责 |
|------|------|
| `src/ManifestLoader.z42` | TOML → 模型 加载器；解析全段含 `[profile.*]`/`[[exe]]`/`[platform.*]`/`[optimize]`/`[plugins]`（旧名 `[analyzers]`）/`[lints]`/`[native.*]`/`[tests]`·`[benches]`·`[examples]`/`[[test]]`·`[[bench]]`·`[[example]]` |
| `src/Manifest/ManifestKeys.z42` | 各段合法键表（清单契约的唯一真相源）+ `KeyAudit` 审计；loader 构造后调用，结果挂到 `UnknownKeys` |
| `src/Manifest/ManifestLocator.z42` | 清单定位：`FindUp`（向上找最近的含清单目录，唯一候选按顶层表分类，多份列出路径）/ `FindIn`（只看一层）/ `ErrorText`；launcher / z42b / z42c 共用 |
| `src/Sources/SourceDiscovery.z42` | `[sources].include` glob → 绝对路径列表（递归/单层，排除 dist/.cache，去重 + Ordinal 排序；`exclude` 走 `PathGlob`）|
| `src/Paths/PathGlob.z42` | 按路径段的 glob 匹配（`**` 跨段、`*`/`?` 段内），`[sources].exclude` 与 `[workspace] members/exclude` 共用 |
| `src/Paths/PathTemplate.z42` | 路径模板展开（`${project_name}`/`${profile}`/`${output_dir}` 等）+ `TemplateContext` |

### 布局与依赖规划
| 文件 | 职责 |
|------|------|
| `src/Paths/BuildLayout.z42` | 产物目录级联：`Resolve` → output / cache / generated / dist；z42c 写、launcher run 找、z42b clean 删共用。`Display(path)` 把目录呈现给终端（相对当前目录，带 `./`），进度行统一走它 |
| `src/Workspace/WorkspaceLayout.z42` | workspace 成员判定与成员产物布局的唯一来源；`BuildLayout.Resolve` 与 workspace 构建都经由它 |
| `src/Workspace/WorkspacePlan.z42` | workspace 成员发现 + 拓扑序 + per-member 布局 + `default_members` 选取（WS001 / WS005 / WS031）；`z42c build --workspace` 与 z42b 在工作区根共用 |
| `src/Dependencies/PathDepPlan.z42` | 路径依赖 `dep = { path = "../foo" }` 的传递闭包规划（拓扑序，叶子在前）及本次规划读取的清单；`z42c build` 与 `z42b build` 共用一份实现 |

### 清单模型（按段）
| 文件 | 段 | 职责 |
|------|----|------|
| `src/Manifest/ProjectManifest.z42` | 根 | 聚合各段的完整清单（单项目）；同文件还承载 `[optimize]`（`OptimizeNames`/`Values`/`Count`：逐 pass 具名开关的中性 name/value 对，消费方按名映射编译器 `Opt` 位）、`[plugins]`（`Plugins`/`PluginCount`：插件 zpkg 引用，加载进工具链、不链入目标程序；旧段名 `[analyzers]` 与残留字段已删除——unify-plugin-packages 1b）、`[lints]`（`LintNames`/`LintSeverities`/`LintCount`/`LintWarningsAsErrors`：严重级覆盖的中性 name/severity 串对，规则语义由消费方 z42c `LintConfig` 解释）|
| `src/Manifest/ProjectInfo.z42` | `[project]` | name / version / kind / pack；纯元数据 description / authors / license |
| `src/Sources/Sources.z42` | `[sources]` | include / exclude glob（array + count） |
| `src/Configuration/BuildConfig.z42` | `[build]` | output_dir / cache_dir / dist_dir / incremental |
| `src/Configuration/Profile.z42` | `[profile.*]` | pack / strip / mode / optimize / debug |
| `src/Dependencies/DepEntry.z42` | `[dependencies]`·`[plugins]` | 单项依赖（name / version / `path`）；`path` 非空 = 本地路径依赖，为 "" = 名字依赖走 Z42_LIBS |
| `src/Configuration/NativeSpec.z42` | `[native.<name>]` | 本包携带的私有 native 库声明（逻辑名 `Name` + 可选预编译基目录 `Dir`；文件名平台派生）。z42b publish 沿闭包：有 `[build] hooks` 跑 `ProvideNative`，否则从 `Dir` 按 rid 复制预编译文件 |
| `src/Targets/ExeTarget.z42` | `[[exe]]` | 多 exe 目标，按 include 选择入口源码 |
| `src/Targets/TargetSection.z42` | `[tests]`·`[benches]`·`[examples]` | dev 目标段：约定发现 glob（include/exclude/auto）+ dev-deps 隔离 |
| `src/Targets/RunTarget.z42` | `[[test]]`·`[[bench]]`·`[[example]]` | dev 运行目标（三类共用）：name / include / dependencies / test |
| `src/Platforms/PlatformSet.z42` | `[platform]` | 四平台 typed 配置集合（HasX 标志） |
| `src/Platforms/iOSConfig.z42` | `[platform.ios]` | bundle_id / 能力 / team_id / device_families |
| `src/Platforms/AndroidConfig.z42` | `[platform.android]` | app_id / version_code / sdk / permissions |
| `src/Platforms/DesktopConfig.z42` | `[platform.desktop]` | publish_dir / icon / bundle_id / bin / payload / link |
| `src/Platforms/WasmConfig.z42` | `[platform.wasm]` | title |
| `src/Workspace/WorkspaceManifest.z42` | `[workspace]` | monorepo 成员（单独解析） |

## 依赖关系
`z42.core`、`z42.io`（文件读取，仅 `Load*` 路径）、`z42.toml`（`Std.Toml`，TOML 解析）。下游：`z42.build` / `z42b` / `z42c.pipeline`。
