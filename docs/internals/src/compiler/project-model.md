# 工程模型、依赖解析与工作区编译

> **页型**: 机制页 ｜ **代码**: `src/compiler/z42.project/` · `src/compiler/z42c.pipeline/` · `src/compiler/z42.package/src/DependencyIndex.z42`
> **相关**: [源代码编译流程](source-compile.md) · [架构总览](architecture.md) · [zbc 字节码格式](../formats/zbc.md) · [zpkg 包格式](../formats/zpkg.md)

## 概述

一个包由 manifest（`z42.toml`）描述；编译时它对外部包的引用经**依赖索引**与 **TSIG** 解析成跨包符号；多个包组成的工作区按依赖拓扑序逐个编译，最终组装成 dist。本章讲这三件事——从"包怎么被描述"到"依赖怎么跨包解析"，再到"工作区怎么按序编译"。

```mermaid
graph LR
    W[workspace.toml] --> D[成员发现] --> T[依赖拓扑排序]
    T --> B[逐包编译<br/>复用源代码编译流程] --> A[ZpkgBuilder 组装] --> O[dist]
    B -.跨包符号.-> R[DependencyIndex + TSIG]
```

## 机制

### 工程模型（manifest）

`z42.toml` 含 `[project]` 时描述单个包，核心三段：`[project]`（name / version / kind / pack）、`[sources]`（include / exclude）、`[dependencies]`（依赖包名与版本）。含 `[workspace]` 的清单用 `members` 声明工作区成员。

#### 未知键审计：收集在 z42.project，呈现在消费方

清单里能写哪些键只有一张表：`z42.project/src/ManifestKeys.z42`（各段 `/` 分隔的合法键；`[lints]` 只校验值）。`ManifestLoader` 解析完后跑 `ManifestKeys.AuditProject` / `AuditWorkspace`，把结果挂到
清单对象上，**不抛异常**——有的调用方（xtask `_loadManifestOr`）会吞异常回落默认，抛了反而把错误藏起来：

| 字段 | 含义 | 谁呈现 | 怎么呈现 |
|---|---|---|---|
| `ProjectManifest.UnknownKeys` | 不认识的键（错误行） | `ManifestKnobs.Resolve`（`z42c build` 与 z42b 共用） | 进 `KnobResult.Errors` → 用法错误 |
| `WorkspaceManifest.UnknownKeys` | 同上，workspace 清单 | `WorkspacePlan.Plan` / `PlanLayout` / `PlanDefault` | 抛出，driver / z42b 原样呈现，一个成员都不建 |

不审计的位置是「键名本身就是用户数据」的段：依赖 / analyzer / native 的子表名、`[optimize]` / `[syntax]`
（消费方按名表校验）、`[lints]` 规则名（值仍校验：severity 串 / `warnings_as_errors` 布尔）、`[properties]`、`[profile.<n>.runtime|properties]`；`[profile.<n>]`
下直接写的键另走 `Profile.BadKeys`。

改名分两阶段跨 nightly（种子读仓内清单，见自举种子纪律）：阶段 1 loader 新旧两个键都读、新名优先，旧名只报
警告；阶段 2 仓内清单切新名并删掉旧名支持，旧名回落成未知键。2026-10 的 `default_members` /
`warnings_as_errors` 已走完两阶段，警告通道随之删除——下一次改名再按需加回。

**加一个新键**同理跨两阶段：阶段 1 只给 loader 加解析 + 进 `ManifestKeys` 键表，**仓内清单不写**它；nightly
发布后（阶段 2）才在仓内清单里用它。只由刚建出的编译器构建的测试夹具不受此限，但拿不准就按种子算。
`xtask` 直接按原始 TOML 读的键（如 `_stdlibList` 读 `workspace.default_members`）与仓内清单**同一个提交**一起切。

`SourceDiscovery` 按 `[sources]` 的 include/exclude 规则展开出参与编译的源文件清单，交给源代码编译流程。
`DiscoverWithExclude(projectDir, includes, excludes)` 是纯 glob 原语：先按 include 展开（`**/*.z42` 递归 /
`<prefix>/**/<suffix>` / 单层），去重 + Ordinal 排序，再逐条按 exclude glob（`<dir>/**` 前缀 / `**/<suffix>`
后缀 / 精确相对路径）过滤（另恒排除 `dist/`、`.cache/`）。

**「hooks 目录自动排除」策略在调用方（z42c `_build`），Discover 保持无策略**：若 manifest 声明
`[build] hooks = "<dir>"`，z42c 把 `<dir>/**` 并入有效 exclude（`有效 exclude = [sources].exclude ++
(<hooks>/** if [build] hooks)`），使 hooks 源不进 app zpkg。动机：hooks 由 z42b 经 `[build] hooks` **单独
编译**（`ModuleLoader.Load` 加载 `ProjectHooks : Z42.Build.BuildHooks`）；若被 app 的 `**/*.z42` glob 一起
扫进 app zpkg，会多一个**跨包死类**（base `BuildHooks` 非本包构建期依赖 → own-only + 跨包基类 → 运行期
vtable fixup 触发假警报）。这条策略经 workspace 两条构建路径的共同委托点 `_build` 生效，覆盖单包 / workspace
成员 / path 依赖。

**两条编译入口都排除 hooks（fix-hooks-source-scan 阶段4.2）**：上述有效 exclude 的组装在两处对称存在，
使无论走哪条路径 hooks 源都不进 app zpkg：

- **z42c.driver `BuildRun.z42` 的 `_build`**（`z42c build <toml>` 直编，阶段2）：直接从 `pm.Sources` / `pm.Build` 组装。
- **z42b in-process `Pipeline.Compile`**（`z42b build`/`run`/`export`，头相位经 `ICompiler` 在进程内调编译器库）：
  从 `ctx.Manifest` 组装同样的有效 exclude，填入 `CompileRequest.Excludes`；`Z42cCompiler.Compile` 读
  `req.Excludes` 传给 `DiscoverWithExclude`。字段先行 / 读取晚一 nightly（bootstrap-seed 轴②：z42c 源引用
  stdlib 新字段须待其随 nightly 发布），故拆 4.1（`CompileRequest` 加 `Excludes` 字段）+ 4.2（组装并读取）两步。

> ⚠️ **边界**：`Z42cCompiler` 对 app 源恒用 `**/*.z42` 从工程根递归发现，且 `_excluded` 只跳 `dist/`·`.cache/`
> **不跳 `build/`**。故当 `[build] output_dir` 落在源树内（默认 `<src>/artifacts`）时，递归 glob 会捞到 z42b
> 在 app 编译前 stage 到 `artifacts/.../build/hooks/` 的 hooks **副本**（其 rel 以 `artifacts/` 开头，不被
> `hooks/**` 匹配），死类经副本重新混入。真实消费者（z42.repl / z42.builder / xtask）`output_dir` 均落源树外的
> 共享 artifacts 树，不触发此路径；该 gap 属「递归 glob 捞构建产物」的既有问题，与 hooks 排除正交。

#### `[dependencies]` 值形态：名字依赖 vs 本地 path 依赖

`[dependencies]` 每一项的值可为**字符串**（版本）或**表** `{ version?, path? }`：

```toml
[dependencies]
"my-utils" = "0.1.0"                 # 名字依赖：按名在解析面（vendored / 外部档）里找 <name>.zpkg
"z42.repl" = { path = "../repl" }    # 本地 path 依赖：源在相对本 manifest 目录的 ../repl
"foo"      = { version = "0.1.0", path = "../foo" }  # path 依赖可并带 version（path 优先，version 供将来校验）
```

含 `path` 者为**本地路径依赖**：依赖工程的源位于 `path`（相对本 manifest 所在目录），编译时由 z42c 先建该依赖闭包再解析——是「非标准库的私有组件级依赖跟随工程走」的表达（对标 Cargo `{ path = ... }`）。解析层落在 `DepEntry.Path`（`""` = 名字依赖）。

#### path 依赖的闭包构建（消费机制）

path 依赖与名字依赖的关键差异：名字依赖假定其 zpkg **已在** `Z42_LIBS`（stdlib / 预建）；path 依赖是**私有**、随消费方走，编译时才**现建**。`z42c build <consumer>`（single build）与 **workspace per-member 成员**遇到 path 依赖时：

1. **闭包发现（`PathDepPlan.Resolve`，`z42.project`）**：从消费方 manifest 沿 `DepEntry.Path` 非空的边做 **post-order DFS**——`visiting` 集（in-progress）检测回边报环，`visited` 集（按**规范化** toml 绝对路径）去重使钻石依赖只建一次，post-order 发射得到**叶子在前**的传递闭包（消费方自身不发射）。每条源码边通过 `ManifestLocator` 解析工程文件或目录，目录中有多份清单时须指定文件。规划结果保留每个拓扑节点的已解析清单，供校验、布局、编译和依赖装配复用。
2. **逐成员构建 + libsDirs 累积（driver `_build`）**：按闭包序（叶子在前）逐个 `_build`，把已建成员的 dist 目录累积起来，作为**后续成员**与**最终消费方**的 `libsDirs`（并入继承的 `Z42_LIBS`）。因是 post-order，任一成员被建时其 path 依赖的 dist 都已在累积集里——单遍即可，无需二次扫描。
3. **私有组件 colocate（`_bundleExeDeps`）**：消费方为 exe 时，把 **闭包全体**的 `<name>.zpkg`（+ `.zsym`）从 libsDirs **复制进消费方 dist**，使 `z42 run dist/<exe>.zpkg` 能从 entry-zpkg 同目录解析到它们（运行期惰性加载器把 entry-zpkg 所在目录并入搜索路径）。待拷名单 = **消费方直接依赖 ∪ 第 1 步算出的 path 闭包全体**（去重）；闭包名单由 `_build` 透下来，**不在这里重算**——非 top-level 子建（`libsDirsCount>0`）本就跳过闭包解析，那个语境下重算会抛 `No such file or directory`。复制判据是**真-stdlib**（`<srcRoot>/libraries/<name>` 存在）走 `Z42_LIBS` 不复制、其余（path 依赖 / 非 stdlib 命名依赖）复制——与 publish 侧 `_pubBundleProjectDeps` 一致；path 依赖名即便形如 `z42.*`（如 `z42.repl`）也因不在 `src/libraries/` 而被正确复制。

   > 📜 **为什么搬闭包全体而不是只搬「直接依赖」**：`bar → foo → baz` 时若只搬直接依赖，`bar/dist/` 里只有 `foo.zpkg`，编译期正常（闭包 dist 早已并进 libsDirs）、运行期 `MissingSymbolException`。**`bar` 根本没引用过 `baz` 的任何符号**（是 `foo` 内部在用），要求消费方声明一个自己不用的包，正是包管理器该替你做的事。
   >
   > ⭐ **深度为 1 时「直接依赖」恰好等于「闭包」**，会完整遮住这类缺陷，所以 path 依赖的 e2e 要造到 2 层。

> 🔧 **workspace 与 path 闭包的几处约束**：
> - **workspace 成员也解析闭包**，不止 top-level（`libsDirsCount==0`）：workspace 调用总带着 libsDirs，若不解析 ⇒
>   成员指向 workspace **外**的 path 依赖永不代建（报「未找到……path 依赖由 z42c 代建」，自相矛盾）。闭包里的
>   成员跳过（`WsTier.IsMember`，由 workspace 循环建）；代建出的 dist **追加在 libsDirs 末尾**——前 `MemberDirs`
>   个必须仍是成员 dist（`WsTier.Admits` 按下标分档），外部包归外部档。
> - **基础解析域是已决议的 libsDirs**（单包 = `Z42_LIBS`；workspace = 成员 dist + 外部档），代建不另读一份（否则代建与消费方的解析面分叉）。
> - **闭包代建默认 packed**（调用约定 `tier == null && libsDirsCount > 0`；显式 `pack` 优先）。否则 debug 构建的 exe
>   只要有 path 依赖就运行期 `undefined function`：indexed 主文件被拷进 dist，它的散装 zbc 没跟过去。门：z42c.driver 的 CLI 夹具 `path-dep-closure` / `path-dep-ext-libs`。
> - **其余来源的 indexed 依赖（workspace lib 成员等）连散装 zbc 一起装配**：`ZpkgReader.ReadIndexedZbcRels` 列出依赖 FILE 目录里的散装 zbc，按原相对布局
>   拷进 exe 的 dist（加载器按「主文件所在目录 + rel」找）。与**本包自己的**散装 zbc、或**本轮另一个依赖**拷入的
>   同路径文件撞名 ⇒ 构建期报错（上一轮拷来的旧副本直接覆盖）。exe 构建记录已复制文件的路径和内容指纹。下次构建完成依赖解析后，复制当前闭包并移除已不再需要且内容未被改动的旧副本。
>   packed 主包、indexed 散装 zbc 和符号文件采用同一规则。未登记的文件与当前项目产物不会被依赖清理移除。
>   indexed 项目按上一份主包的 FILE 表识别自己的旧散装文件。fresh 与 preserved 构建共用依赖装配流程。

`DeploymentCopies` 在有界内存内保留此次计划的源字节。
应用计划时读取目标，若逐字节一致则复用源的 BLAKE3 收据值。字节不同时计算目标摘要并按所有权处理；
写入前重新验证源内容。收据格式和冲突检查共用于首次部署及重复构建。

#### 按名/产物引用的依赖也建闭包

上面第 3 步的「闭包全体」来自 `PathDepPlan.Resolve`，而它只沿 **`path` 指向工程目录** 的边走。
另两类依赖（按名引用、`path` 指向 `.zpkg` 产物）没有工程目录可递归，闭包来源换成 **zpkg 自己的
`DEPS` 段**（`ZpkgReader.ReadDependencies`）：`_bundleExeDeps` 的复制循环每拷成功一个包，就打开它、
读出它的依赖名、把未见过的追加到待拷队列尾部 —— 同一个 `while` 里做 BFS，队列即工作表。

源码 path 成员使用 vendored 产物时，构建结果保留该成员实际使用的搜索目录，部署遍历从该成员的
DEPS 边开始沿用这些目录。搜索目录只交给部署队列，消费方编译域不因此扩大。两个解析域给同一个
运行期包名选中不同文件时报告冲突，因为 exe 的 dist 只有一个同名落点。

三条边界：

| 情形 | 行为 | 理由 |
|---|---|---|
| 判定为框架包（从 shipped `libs/` 找到）| 不拷、**也不递归** | 它的依赖同在 `libs/`，运行期找得到 |
| `deploy = "shared"` | 循环开头就 `continue` | 闭包是运行期的事（probing-paths 展开规则不在构建侧重做）|
| 间接依赖未在消费方或其所属源码成员的 `[dependencies]` 声明 | `deploy` 取 `""` ⇒ 走默认判据 | 它没有声明，只能按「在哪个目录找到的」判 |

递归只对**已复制**的包做 —— 「拷了它」和「该看它的依赖」是同一个条件，不是两个。

> 📜 **为什么来源必须是 DEPS 而不是源码树 toml**：产物引用的场景下对方的 `.z42.toml` 通常
> 不在本机（`{ path = "../vendor/mid.zpkg" }` 只有 zpkg）。按名引用同理。
>
> ⭐ **这个缺口的症状离原因很远**：`app → mid → leaf`、`dist/` 里只有 `mid.zpkg` 时，拷出去运行
> **死在 `mid` 的方法里**（`MissingSymbolException: NcLeaf.Deep`）—— 报的像是「mid 的代码有问题」，
> 实际是打包漏了 `leaf`。编译期全绿（vendored 目录早已并进 libsDirs）。

> 📌 **路径依赖规划由 `z42.project` 共享**：`PathDepPlan` 只依赖清单模型，
> 不依赖编译后端或构建框架。driver 与 builder 共用这份图规划，分别负责执行：driver 调 `_build`
> 走增量缓存与侧车，builder 调 `_orchestrate` 走 rid/workload/hooks。
> builder 静态依赖 `z42c.pipeline` 并在进程内调用编译器；模型和依赖图规划仍归 `z42.project`。

> 📌 **发布（`z42 publish`）不另建一份闭包**：payload 里的依赖 zpkg 全部来自
> `_pubPlanDistDeps → 预检 → Apply(dist → payload)`，即上面这份 dist。守着这条不变式的门 = `scripts/src/build/toolchain.z42` 的 `_assertPayloadComplete`。

> **packed 前提（运行期约束）**：colocate 的依赖 zpkg 必须是 **packed**（release 布局）——运行期惰性加载器只把 packed zpkg 当依赖候选，**indexed**（debug 多文件开发态布局）不作候选。故私有 path 依赖的**部署构建走 `--release`**（消费方与其闭包一并 packed；z42.interactive→z42.repl 即如此）。debug 单包 build 仍可编译解析（编译期读 `.zsym`），只是产出的 indexed 依赖不适合 colocate 运行——这是惰性加载器的既有约束。

> **与 workspace 编译的关系**：两者都做「拓扑序逐成员建」，但正交——workspace 沿*成员目录内*的依赖边（`z42.workspace.toml` 的 `members`），path 依赖沿*manifest 显式 `path`* 边跨目录。single build 才触发 path 闭包；workspace 成员建带 `libsDirsOverride`（已由 orchestrator 组装 libsDirs）→ 跳过 path 闭包解析。native 库的同族跟随见 [Native 库的布局与解析](../runtime/native-libraries.md)。

### 插件的解析域与 `[plugins]` 的 path 条目

`[plugins]` 声明的插件 zpkg（analyzer / generator / hook 本体）**加载进工具链进程、构建期运行、永不链入目标产物**。这条与 `[dependencies]` 正交的通道有三件事要保证：契约够得着、插件工程能被路径引用、携带与 deps 分流的按名解析只在插件目录（`Z42_PLUGINS` / `Z42_HOME/plugins`——查找域分离；`[plugins]` 自身的按名 / `.zpkg` path 条目已删除，制品引用统一走 `[dependencies]`）。

#### 解析域：SDK 库（编译器域包）的可见性

编译器域的包（`z42c.semantics` 等 Generator 契约所在，以及 `z42.project` / `z42.build` …，统称 **SDK 库**）**不在 SDK 的
`libs/`**，而在**编译器目录**：SDK 的 `programs/z42c/`（z42c.driver 的自包含闭包）。

编译器目录由 `CompilerDomain.Dirs()`（`z42c.pipeline/src/BuildSession.z42`）按序探测，存在者都收，同名包取先到的：
① 开发树——自 `Z42_LIBS` 逐级上溯（至多 4 级），第一个含 `build/compiler/z42c.driver/release/dist/` 的祖先命中（与
`programs/z42c/` 同形）；② `Z42_HOME/programs/z42c/`；③ 由 `Z42_PORTABLE_VM` 反推 SDK 根 → `programs/z42c/`。
上溯不按固定层数：stdlib flat 在 `artifacts/` 下的深度属于 xtask 的布局，挪位置时编译器不必跟着改。

开发树排在 SDK 前，是因为 `Z42_LIBS` 是显式给的编译期依赖面，而两个 SDK 变量常是从外层继承来的：xtask 经 SDK
apphost 启动，`Z42_PORTABLE_VM` 传给它起的每个子进程。SDK 档在前时，开发树里的 driver / z42b 解析按名声明的编译器包
（`deploy = "sdk"` / `"shared"`、编译器单元测试）会落到**种子 SDK 里的上一版**，直到某次挪包 / 改命名空间才编不过。
SDK 安装态 `Z42_LIBS = <sdk>/libs`，上溯找不到开发树，① 落空。没有上述目录，或目录仅有 driver 主程序而没有
pipeline 组件时，追加 `ModuleSearch.Dirs()` 中实际包含 `z42c.pipeline.zpkg` 的目录。这样 program-only 入口可以
通过声明的 runtime probing 定位编译器组件；已有完整开发树或 SDK 编译器目录仍保持优先，不把任意运行时目录当作 SDK 库。

**可见性规则**（实现在 `z42c.pipeline/src/SdkLibs.z42`，driver 与 BuildSession 共用）：

| 工程 | SDK 库可见 | 机制 |
|---|---|---|
| `lib` / `exe` | 按名声明的（不写 path）+ 它们在 SDK 库内的传递闭包（沿 zpkg DEPS 段） | `SdkLibs.Plan` 算放行集；编译器目录追加到 `libsDirs` 末尾，**不放行的包名并入扫描 tier 的 `Hidden`**（`WsTier` 既有字段） |
| `plugin` | 全部 | 放行集 = 编译器目录里所有「基础解析域中没有」的包 |

几个不显然的点：

- **用 `Hidden`、不拼视图目录**：解析器以目录为单位扫 `*.zpkg`；按名过滤恰好是 `WsTier.Admits` 已有的能力。扫描用的 tier 是
  **另一个变量**（`SdkLibs.MergeTier` 复制一份），调用方手里的 `tier` 不动——它的 `!= null` 判断驱动 workspace 语义
  （成员判定 / 闭包代建 / packed / generated 落点），扫描过滤不该牵动那些。`DepIdentity` 吃的也是扫描 tier ⇒ 放行集变化
  自然失效缓存。
- **stdlib 副本**：`programs/z42c/` 里也有整套 stdlib；它们不进放行集（名字在基础解析域里已有），且编译器目录排在
  `libs/` 之后、按 basename 先到先得本就选不中 ⇒ `_bundleExeDeps` 不会把 stdlib 当私有依赖拷走。
- **放行的包也算「已声明」**：`SdkLibs.ExtendDeclared` 把它们并进 `DeclaredDeps` 白名单——DepIndex 只索引
  「stdlib（`z42.` 前缀）+ 声明依赖」，E0497 也按它放行；传递闭包里的包、插件工程免声明的包都是合法可达的。
- **exe 复制**：声明的 SDK 库从编译器目录解析到（不是 shipped `libs/`）⇒ 按既有规则判为私有、复制；传递闭包由
  `_bundleExeDeps` 既有的 DEPS 走查覆盖。
- **E0494 提示**：`using` 指向的命名空间若由某个**当前不可见**的 SDK 库提供，报错点名该库并给出 `"<包>" = "*"`。
  `SdkLibs.HiddenProviderOf` 只在报错路径调用；它直接到编译器目录里找（工程一个 SDK 库都没声明时，编译器目录根本
  不在解析域里——那正是最常见的「忘了声明」）。

> **为什么 z42c 自建不受影响**：z42c 各成员不按名声明 SDK 库（它们就是 SDK 库本身，靠 workspace 成员 dist 解析）⇒
> 放行集为空 ⇒ 不追加目录、tier 原样 ⇒ 自举 byte-identical（`test compiler` 的 gen1==gen2 守着）。

#### path 条目：z42c 代建那一个工程

`[plugins]` 的值与 `[dependencies]` 同为 `DepEntry`，但 path 的消费语义**刻意不同**（z42c 的代建在 `_resolvePluginZpkgs`，`PluginRefs.z42`；定位、校验与验头的判据在 z42c 与 z42b 共用的 `z42c.pipeline/src/PluginResolution.z42`）：

| | `[dependencies]` 的 path | `[plugins]` 的 path |
|---|---|---|
| 建什么 | 整个传递闭包（`PathDepPlan.Resolve`，post-order）| **只建那一个工程**（它的依赖由它自己那次 `_build` 解析）|
| 产物去向 | 并入消费方 `libsDirs`，可被普通代码引用 | **不并入任何 libsDirs**，只把单个 zpkg 路径交给 handler 引擎 |
| 校验 | 名字须与 `[project].name` 一致 | 同上，外加 `kind` 必须是 `"plugin"`（读头能力位判「是不是插件包」，按名也拦得住）|

🔴 **代建产物不进 libsDirs 是本机制的要害**：把它并进去就等于让编译期扩展对消费方的**运行期代码**可见，解析域隔离当场破掉。代建用消费方的 `isRelease` / `optSet`，但 **libsDirs 一律不继承**（传 `count = 0`），让插件工程走自己的 path 闭包 + `Z42_LIBS` + 编译器目录（`CompilerDomain.Dirs()`）。

**顺序依赖（易踩）**：handler 解析必须排在 `_handlerFingerprint` **之前**。指纹把 handler zpkg 的内容揉进每个源文件的 hash，是「改了 generator 但消费方源没变 ⇒ 也要重编」唯一的失效通道；path 条目若在指纹之后才代建，指纹看到的是「zpkg 不存在」⇒ 改扩展不触发重编，消费方**编出旧结果**且无人报错。两者吃同一份解析结果。

**双向校验**（zpkg 头记能力位，按名 / zpkg 条目在定位阶段即拦；path 条目在代建前拦）：

- `kind = "plugin"` 的工程出现在 `[dependencies]` → 拒绝（判在 path 闭包循环里，`Main.z42`）。它永不链入产物，写进依赖就是引用一个运行期不会到场的包。判定点继承闭包本身的边界：只在 **top-level build** 走，workspace 成员建带 `libsDirsOverride` ⇒ 跳过。
- 位全 0 的包出现在 `[plugins]` → 拒绝「不是插件包」。否则失败模式是「加载成功、发现 0 个 handler、什么都不做」的**静默空转**。

**自指防护**：path 指回消费方自身（`path = "."`）会无限递归——按规范化路径比对拦下。

### 依赖解析（跨包符号）

编译一个包前，`DepScan` 扫描扁平的 `Z42_LIBS` 目录（运行期所有可见 zpkg 汇聚于此），一次产出三样东西：

- **DependencyIndex** — 调用签名键表（静态键 `Cls.Method[$arity]`、实例键 `Method$arity`），供代码生成把跨包调用解析成全限定名；
- **nsMap** — 命名空间到 zpkg 文件名的映射。DEPS 段对查不到归属包的引用用它保守回落（规则见 [zpkg DEPS](../formats/zpkg.md#deps--依赖表)）；
- **TSIG 池** — 各依赖包导出的类型签名（`ExportedModuleZ`）。

类型检查阶段由 `ImportedSymbolLoader` 消费 TSIG 池：先按导出签名还原出类型骨架，再填入方法、字段与自由函数，最后合并 impl 块。

#### 包参与名字查找，与命名空间解耦

**候选包全体**进符号表：prelude ∪ stdlib（`z42.` 前缀）∪ 本包声明的依赖 ∪ 提供本包某个 `using` / 外围命名空间的包（未声明依赖时仍要它，好报 `E0497` 指路）。名字查找落到哪个包就用哪个包；**能不能用短名**另由命名空间规则判（`SymbolTable._resolveClass` 的外围链 → 全限定 → using → prelude，未命中即不可见），与包是否「激活」无关。于是：

- 全限定名不需要 `using`：`Std.Toml.TomlDocument` 在 FQN 视图里直接命中。
- `using` 只决定短名可见性，`W0607` 只按「本文件写出来的短名用到了它没有」判（`UsedNs`），不会再把「激活这个包的那条 using」误报成多余。

建表分两档，保证既有产物逐字节不变：**第 0 档** = prelude ∪ 提供 using / 外围 ns 的包（旧口径），**第 1 档** = 其余候选。Phase 1/2 先走第 0 档再走第 1 档，短名表的 first-wins 赢家与 arity-mangle 判定对第 0 档不受新增包影响；第 1 档的类只按全体候选判 arity-mangle。impl 合并（Phase 3）只认第 0 档——它改写被合并的导入类，等同 C# 扩展方法，必须 `using` 才生效。

短名同名跨命名空间时，短名表只留一份（first-wins），其余每一份都在 FQN 视图里建型并填好成员（`ClassesByFqn` / `InterfacesByFqn`）；歧义判据（`IsBareNameAmbiguous`、自由函数的 `AmbiguousFuncNameMsg`）只算本文件可见的命名空间。自由函数裸名若只在不可见命名空间里有，先让类体内同名方法绑定，都不是才按自由函数绑定并由文件级检查报 `E0436`。

#### 加载顺序确定性

扫描 `Z42_LIBS` 必须先按稳定键排序再迭代——**prelude 包在前、其余按 Ordinal 字母序**，注册采用 first-wins。原因是依赖索引对同一签名键只保留第一个登记者；若迭代顺序依赖文件系统或哈希容器，跨操作系统就会不一致，导致同一签名解析到不同包、进而 zbc 字节漂移——文件系统与哈希容器的迭代顺序都不保证字母序，必须显式排序。

### 包依赖的规划与调度

| 构建入口 | 依赖规划与执行 |
|---|---|
| 普通工程的本地 `path` 源码依赖 | `PathDepPlan.Resolve` 按规范化清单路径去重，检测环并产生前置包在前的顺序。依赖包按顺序构建，消费者从已完成的 dist 读取产物。 |
| 按名引用或 `path` 指向 `.zpkg` | 直接解析预构建产物。需要部署传递依赖时，从产物的 `DEPS` 段读取依赖。 |
| 无显式图的工作区 | 按规划顺序逐包构建。只有显式图能把“无直接依赖”作为包级并行的依据。 |
| `[workspace.build.graph]` | 规划目标及前置闭包，每个包只领取一次。前置包全部成功后该包才就绪，前置失败阻断下游。给定包级并行预算后，多个就绪包可同时构建。 |

例如 A 依赖 B 和 C，C 也依赖 B，B 一次构建后由 C 和 A 复用，顺序为 `B → C → A`。
若 A 依赖 B 和 C，而 B、C 只共享前置 D，则 D 完成后 B、C 可并行，A 等两者成功。

标准库用显式图限定每个包可见的前置产物，避免无关包进入依赖缓存身份。
`xtask build stdlib` 复用进程内依赖扫描缓存。文件缓存另外按源内容和可见依赖判断失效，
因此包被调度后仍可能复用部分或全部文件。无改动但启用行数 lint 的标准库包继续执行 lint 和打包。

### 工作区编译

规划在 `z42.project` 的 `WorkspacePlan`（不在编译器包里：z42b 刻意零编译器程序依赖，`z42c build --workspace`
与 z42b 在工作区根共用这一份）。先做**成员发现**：`members` 逐条展开（段内 `*` / `?` 通配；显式路径必须存在），
`exclude` 剔除，每个目录经 `ManifestLocator.FindIn` 认一份清单（WS005 / WS001 在这里拦）。随后按成员间依赖
（`[dependencies]` 里指向本工作区成员的条目，按名或 path 都算）做**拓扑排序**：按成员名 Ordinal 逐轮扫描，依赖已发射即发射，
叶子在前、结果确定。

- `Plan` / `PlanLayout`：全部成员（z42c 用）。
- `PlanDefault`：目标 = `default_members` 选中的成员（`SelectDefault`：条目按成员目录、再按包名匹配，不中抛 WS031；
  没写 / `[]` 全选），再并入目标在工作区内的传递依赖，计划里用 `Selected = false` 标出（要先建、不作目标）。
- `SingleDefault`：`run` / `publish` / `export` 在工作区上要恰好一个目标，否则抛并列出候选。

driver 拿到拓扑序后逐个调用单包编译（即[源代码编译流程](source-compile.md)），每个包编完由 `ZpkgBuilder` 组装进 dist。重复构建时，`IncrementalBuild` 的文件级探测可跳过未变动文件的类型检查与代码生成。

#### 跨成员依赖扫描 memo（F2）

工作区逐成员编译时，每个成员编译前都要 `DepScan` 一遍 `Z42_LIBS`：把里面**所有** zpkg（外部 stdlib + 已建成员）逐个 `ZpkgReader.Open` + `TsigReconcile.Rebuild`。同一个依赖包被 N 个成员各解一遍，是 O(N²) 的重复劳动——实测占工作区编译核心时间的约 60%，且每成员固定开销（与成员自身大小无关）。

`DepScanCache`（`z42c.pipeline/src/DepScanCache.z42`）把这两块**最贵的纯函数原语** memo 到进程级缓存：按绝对 path 缓存打开的 `ZpkgInfo` 与该包的 `Rebuild` 结果。`ScanDirs` 的算法、排序（prelude-first + Ordinal）、`declaredDeps` 过滤、self-exclude 全都不变——只把两处原语换成缓存查——因此**产物逐字节不变**（字节不动点天然成立）。合法性有两条：`Open` 是 zpkg 字节的纯函数；某包 `P` 的 TSIG 重建结果只依赖 `P` 自身与其祖先字段/方法，而拓扑序保证 `P` 被任何成员扫到时其依赖都已建、在类型世界里，故 `P` 的 TSIG 跨成员恒定（后续成员的世界只是超集，不改 `P` 的输出）。

**重建本身的复杂度**：memo 解决的是"同一包被 N 个成员重复重建"；
单次 `Rebuild` 内部若不加索引，有两处随 world 规模平方增长的扫描——每个类 `_locate` / 基链定位在**整个 world**（全部包 × 模块 × 类）
按名线性查找，每个祖先层再扫祖先模块**全部** SIGS 函数做 `StartsWith(类名 + ".")`。25 包 world 下单次 DepScan 三段实测
open 73 ms / sigs 140 ms / **tsig 939 ms**（`Z42C_TRACE_DEPSCAN=1` 打印）。`z42.package/src/TsigIndex.z42` 的两张索引消掉它们：
`ReconClassIndex`（类 FQ → (包, 模块, 类)，模块进入 `LazyReconWorld.Wp` 时登记；重名保留 (p,m,t) 字典序最小者，等价于原
p→m→t 升序 first-wins）与 `SigsClassIndex`（每 `ZpkgModuleSigs` 按"函数名最后一个 `.` 之前"分桶的函数链，桶内保持原下标序，
等价于原 `StartsWith` + "余名无 `.`" 过滤）。产物逐字节不变（自举不动点 + 全 stdlib 逐包 `cmp` 对账）。

z42c 的携带插件发现和按名依赖分类复用同一进程的包头解析结果。插件目录和显式制品路径的加载与
插件内容指纹仍按原流程读取。编译器重写主包前失效该输出及其词法路径别名，后续扫描即使遇到同大小、
同毫秒时间戳的文件也会重新打开。

缓存以绝对 path 查找，命中时核对文件大小与毫秒 mtime；任一变化都会重新读取，并清空
TSIG、SIGS、TYPE 和身份等派生缓存。文件元数据读取失败时，移除该路径的缓存条目并传播原始
I/O 异常；依赖消失或路径被目录替代不能继续提供旧符号。路径恢复后必须重新加载，即使大小和
mtime 恰好相同。大小与毫秒 mtime 都未变化的原地覆写仍无法检测，这是当前缓存的边界。

### 文件级失效闭包

`IncrementalBuild.Close` 先扫描一轮文件：token 命中已变名字即失效；只有声明面引用了本文件
定义名以外的已变名字，才继续传播本文件的定义名。若没有新增传播名字，这一轮即为闭包。
若全部文件已失效，也无需继续传播。

声明联合的文件把整份声明面的摘要加入本文件的名字指纹。分支顺序和载荷布局会影响调用约定，
同文件的函数或成员可把该布局传给未写出联合名的调用方。联合的载荷也可能取决于同文件的其他类型。
与这些名字无关的文件仍可复用缓存。

仍需传播时，按名字建立 token 使用边和外部声明面使用边的反向索引，以工作队列处理变化名字。
每个名字最多入队一次，每个文件最多传播一次；环不会导致无限循环。声明面命中与 token 命中
分别记录，二者到达顺序不影响结果。反向索引仅在本次闭包内存在，不写入缓存。

验证包括 `tests/incremental` 的扫描算法对拍，以及 `benches/invalidation_bench.z42` 的反向链
和稀疏依赖基准。基准的 `Main` 接收文件数、重复次数、`chain|sparse`，输出累计失效文件数；
同机比较两版 pipeline，保持 VM、基准字节码和其余依赖相同。

### 显式图的执行方式

`WorkspaceGraph` 解析完整成员图，`Bind` 保留清单已有依赖约束，默认目标投影包含其前置闭包。
`PackageTaskState` 克隆图并集中管理 pending/running/succeeded/failed/blocked；领取就绪节点时即标为运行，
不会因共享前置边或重复轮询再次领取。`PackageScheduler` 在父进程维护有界子进程集合，标准输出和错误写入
独立文件，完成后按节点顺序回放，避免管道缓冲阻塞。异常收尾负责终止并回收仍存活的子进程。

driver 与 builder 复用图、状态机和进程运行器，各自保留单包构建入口。无显式图仍走原串行路径；
不能把隐式顺序中的缺边当作并行机会。隔离进程避免共享 `DepScanCache`、`WorkspaceMemberDeps`、
`WsSiblings` 等过程状态，同时也失去跨成员 memo 复用，并引入启动成本；吞吐收益须以真实工作负载验证。

z42c 父进程将已规划的成员顺序、图边、dist 和 cache 路径写入本次构建的临时快照。
子进程用节点索引读取同一份计划，并校验工作区清单和目标成员清单的指纹。父进程在所有子进程退出后移除快照。

标准库构建、编译器构建及两代自举向 z42c 传入 `--workspace-in-process`。显式图仍约束构建顺序、
成员产物的所有权和依赖可见性。包级串行让成员复用同一进程的依赖扫描缓存，包内仍可使用文件级并行。
此模式拒绝加载编译器插件，因为模块加载器的状态由整个进程共享。没有成员声明编译器插件、命令行也没给
`--package-jobs` 时，`z42c build --workspace` 缺省就走进程内路径并打一行进度提示；判定并在
`_validateWorkspaceGraphBuild` 里，与前置校验同一趟读清单。显式给了 `--package-jobs <n>`（含 `1`）或图里
有编译器插件时使用隔离 worker，`n` 是包级并行度。

builder 将完整 `WorkspaceCompileDomain` 经 `Pipeline`、`CompileRequest` 传给 HostTarget：全成员身份包含
未选中成员，只有前置闭包可见。`WsTier.OwnedMembers` 将每个成员目录限定为该成员的主包，运行期并置的
依赖副本不能充当编译输入；SDK 同名旧包也不能补上缺失边。相同扫描域用于缓存身份和实际编译，前置成员
并入依赖契约白名单。没有此上下文的请求保留原 SDK 和成员发现行为。

父进程在启动前用 `OutputOwnership` 的临时物理目录标记检查重叠、别名和共享子树；探针在 worker 启动前清除。
worker 复用已成功前置成员的产物，绕过递归源码闭包和装配时的代建。主包 sidecar 采用编译结果返回路径，
没有 sidecar 时删除旧副本；依赖主包及配套 sidecar 从完成目录复制，不能把目录中偶然存在的旧包当作完成凭据。

### HostTarget 的增量边界

构建器经 `Z42cCompiler.Compile` 将 `CompileRequest.Incremental` 传入 `BuildOptions`。
请求和清单 `[build].incremental` 必须同时开启才读取缓存；AnalyzerChild 和带插件的构建保留全量路径。
HostTarget 的缓存位于清单解析出的 cache 目录下的 `host-target/`，不与 CLI 的 indexed/preserved 投影混用。
包级身份另含宿主/测试上下文、strip 与 lint 决策，依赖身份采用与实际解析相同的目录和可见性分档。

两入口共享文件级准备和写出引擎：验证源码、源清单、语义指纹及依赖后恢复 IR，同时恢复 UsedDepNs、
UsedNs 和 per-CU 警告。损坏 IR/meta 退回 fresh；全局 using 影响整个包，因此其指纹变化使全部文件重编，
包括没有声明名字的 imports-only 文件。普通文件仍按名字级失效闭包处理。
编译或产物写出失败时不发布新缓存；缓存写入失败只影响下次复用，不使本次成功编译失败。
首次建立缓存需要额外解析声明面和写盘，不能把无改动复用的收益当作所有构建的收益。

### 包级缓存身份（`depsId`）

增量探测有两级：**文件级**（每个源文件的哈希 + 名字级 surface）与**包级**。包级那一级就是
`depsId` —— 一个字符串，不符即整包当全量。它由 pipeline 的 `BuildCacheIdentity.Of` 拼出，随后交给
`IncrementalCompilation.Prepare`，并写进 `package.meta`。CLI 与 HostTarget 共享组成规则。

**它必须涵盖「一切影响产物的输入」**。CLI 仅在产物布局、插件和 lint 等守卫允许时，
才可在 `depsId` 相符且全部文件命中后沿用产物并早退；HostTarget 不走这条捷径，
缓存只替代文件级类型检查与代码生成，包级检查、lint 和产物写出仍执行。
所以漏一项的后果不是「慢一点」，而是两种静默错误：

| 漏的输入 | 后果 |
|---|---|
| 会进产物字节的（如 `[project].version` 进 zpkg META 段）| 改了、构建报成功、**产物里还是旧值** |
| 会发诊断的（如声明依赖名单驱动 E0497 与「依赖找不到」检查）| 本该判红的构建**静默成功**，因为那些检查位置在早退之后 |

当前组成（`|` 分段，便于人读；整体只作相等比较，不解析）：

| 段 | 内容 | 为什么在 |
|---|---|---|
| （无前缀） | `DepIdentity.Of(...)` = 本次扫描到的全部依赖 zpkg 的 basename + 身份（BLID，回落整文件 Murmur3），排除自身 | 依赖的 API 变了而本包源码没动 ⇒ 必须重编 |
| `\|opt<N>` | 解析后的优化集 | `[optimize]` 只改 toml 时 probe 全命中 ⇒ 旋钮「全量生效、增量被忽略」 |
| `\|syn:<name>=0\|1` | 被 toml **显式**改动过的 `[syntax]` 特性（默认 profile 不进，免得将来给 profile 加特性就作废所有人的缓存）| 同上 |
| `\|mf:<name>@<version>/<kind>/<entry>/<rel\|dbg>` | 清单自身的身份 | Name / Version / Entry 进 zpkg META；Kind 决定 FlagExe 与装配路径；profile 通常被 cache 目录的 `${profile}` 隔开，但 `cache_dir` 可以配成不含它的路径 |
| `\|dep:<name>`（每条一段）| `[dependencies]` 声明的依赖**名单**，按清单顺序 | 按名依赖删掉一条不改变 libsDirs 里 zpkg 的集合与内容 ⇒ `DepIdentity.Of` 不变 ⇒ DEPS 段陈旧 + E0497 被吞 |

**纪律：新增任何「会影响产物或诊断的 manifest / CLI 输入」时，扩这个键，不要在早退路径上
再打一个补偿补丁。** 历史上同一形状出现过四次：`[build] incremental`、`[optimize]`、
`[syntax]` 三次改为扩键；而 `[properties]` / `[profile.*.runtime]` 与 exe 依赖装配走的是补偿
补丁（`Main.z42` 早退分支里的 `_writeRuntimeConfigSidecar` / `_bundleExeDeps`）。补偿补丁
只能救**已知的那一个**产出物，扩键才是「缓存键涵盖全部输入」这条前置条件本身。

**过度失效是安全方向**：依赖名单按清单顺序折入，所以重排 `[dependencies]` 会多触发一次全量；
`DepIdentity` 同理不按 `declaredDeps` 过滤（`Z42_LIBS` 里任何包重建都让全部消费方失效）。
两处都是刻意的——漏失效产出错产物，过度失效只是慢。

HostTarget 的文件缓存可使用另一种依赖观测：没有编译期插件且消费者至少有八个源文件时，packed lib 的完整 SIGS 和 TYPE
经现有 zbc writer 重新规范化，再与包名、版本、类型位、命名空间和依赖文件名单合成身份。
它不是只取 public ABI：默认参数、泛型约束、属性、枚举值和结构布局等导入元数据都保留；
原字符串池编号、源路径、调试信息及函数体不属于这条导入路径的输入。
全部可见包和扫描顺序仍进入键，不按“上次实际调用了谁”缩小解析世界。
indexed 包、插件及携带插件的包、非空跨包 IMPL、未知段均使用完整身份，不能省略尚未建模的输入。
普通 CLI 构建的 packed 单产物也可用相同投影复用文件 IR，workspace 成员同样适用（成员只经导入面依赖上游）：
至少八个源文件、不带编译期插件、不带 `--fix`、非多 exe 目标的增量构建。
CLI 整包早退同时核对产物沿用判据和当前主产物字节，判据记在缓存目录的 `cli-product-deps.key`。lib 的产物只经导入面
依赖依赖项 ⇒ 与文件缓存同一个身份，上游只改方法体时不必为写出一字节不差的产物而重新装配；exe 的 dist 里带着
依赖的部署副本 ⇒ 完整依赖身份，依赖的可执行身份一变就重新装配并刷新部署的依赖。其余走完整身份的构建
（exe、未到文件数门槛、带插件）在完整身份变化时，即使文件 IR 全命中，也会重新执行包级检查、lint 和产物装配。
投影按 DepScanCache 相同的文件陈旧守卫 memo。
较小消费者保留完整依赖身份，避免规范化整个依赖世界的固定成本；源文件数跨过门槛时重新验证全部缓存。
HostTarget 缓存目录内的 `dependency-surface.key` 只缓存这个纯投影：完整依赖身份、编译器指纹、
格式 pin 和内容校验和同时匹配才复用；任何损坏或不匹配重新计算，写入失败不影响计算出的身份。
它不是编译成功的证明，源码/IR/meta 的校验与失效闭包仍独立执行。

门禁是 z42c.driver 的 CLI 夹具 `manifest-identity-cache-key`（`xtask test compiler`）：**两格判据**，① 改
`[project].version` ⇒ 产物字节必须变；② 加一条不存在的 `[dependencies]` ⇒ 构建必须判红。
②不是①换得来的 —— 把依赖名单从键里去掉，①照样绿。

导入面身份在 workspace 成员上的门禁是 CLI 夹具 `ws-member-surface-identity`：上游只改函数体 ⇒ 下游 lib 的文件 IR
全命中、产物原样沿用，下游 exe 重新装配且部署的上游副本跟上；上游新增声明（下游谁都没调用）⇒ 下游全部重编。
非 workspace 的路径依赖形态由 `dep-identity-cache-key` 守。

### 诊断也是缓存内容（`diag` 行，meta v7）

上表讲的是**失效**：什么变了要重编。还有一类缺陷与失效无关 —— 源码确实没变、不该重编，
但**警告仍然应该每次都打印**，因为缺陷还在代码里。若缓存不保存诊断，会是这样：

| 构建 | 缓存状态 | W0700 |
|---|---|---|
| ① 冷 | `cached: 0/1` | ✅ 打印 |
| ② 什么都不改 | `cached: 1/1` | ❌ 消失 |
| ③ 再来一次 | `cached: 1/1` | ❌ 消失 |

两个**独立**的静默器叠在一起，各自负责一种缓存形态：

| 形态 | 静默器 | 修法 |
|---|---|---|
| 整包全命中 | driver 在 `no changes; preserved` 处**早退**，压根不编译 ⇒ 无人呈现警告 | 早退前回放 `prep.Plan.Metas[*].Diags` |
| 部分命中 | `CompileCuTask.Run` 的 cached 分支把 `DiagMsgs` 置空，而无人回填 | `diag` 行入 meta（v7）+ `CachedNsMeta` 回填 |

⚠️ **这一条不该用「扩 depsId」来修**，与上面那四次正好相反：源码真的没变，强行让它失效
就是用一次全量重编去换几行终端输出。缺的不是**失效**，是**呈现** —— 早退路径必须回放它
手上已经有的东西。判断用哪种形状的问法是「重编一遍能得到新答案吗」：不能，就是呈现问题。

`diag` 行**只装 per-CU typecheck 那一层**诊断。快照点在 `PackageCompile` 里
`EnforceFileScopeAll`（E0436）与 `_runAnalyzers` **之前**取 —— 那两层每次构建都会重新发
（analyzer 跑在 AST 上，cached CU 的 AST 是在的），一并存进 meta 就会在命中时**重复打印**。
又因为 `ErrorCount > 0` 的编译**根本不写 cache**，存下来的实际只会是 warning；哪天这个前提
变了，回填处的「不回填 ErrorCount」也必须跟着改（否则命中会把错误降级成警告）。

门禁是 z42c.driver 的 CLI 夹具 `warnings-survive-cache`（`xtask test compiler`），**判据看 stderr 而不是产物字节** ——
这个缺陷不动产物一个字节，「对账全绿」与「警告一条看不见」可以同时成立。三格：冷构建
（阳性对照，修前也对）/ 全命中 / 部分命中。

**「每次都重发」那两层靠的是「一定会进 `PackageCompile`」——所以带 `[plugins]` 的工程不走
preserved 早退**（`fix-analyzer-diags-preserved`）。早退路径只能回放 meta 里有的东西，而 analyzer
诊断与 `[lints]` 决策（severity 覆盖 / `warnings_as_errors`）**刻意不进 meta**。修前两个症状：
什么都不改再构建一次，analyzer 警告消失；只改 `[lints]` 把规则升成 error，源码没动 ⇒ 全命中 ⇒
构建仍 exit 0。`[lints]` 也**不**进 `depsId`：它不改任何 CU 的产物，扩键会换来一次无谓的全量重编
（上面那条「呈现问题 ≠ 失效问题」）。这类工程全命中时的代价是多一次装配 + analyzer 遍历
（cached CU 不重做 typecheck）。门禁是 z42c.driver 的 CLI 夹具 `analyzer-diag-survives-cache`（`xtask test compiler`）：
冷构建报 / 全命中仍报 / 只改 `[lints]` 立即生效。

仅启用内置行数 lint 的 packed 库可以在全命中时复用产物。成功构建且文件诊断快照之后没有新增诊断时，
CLI 在 cache 目录记录校验结果，绑定编译器身份、依赖与编译选项、源码路径和内容摘要、lint 配置、
主包与符号侧车内容。上述输入和产物均匹配时，CLI 跳过 lint 与装配，沿用原有警告回放。
有后置诊断或校验失配时仍执行正常构建。第三方 analyzer 和 generator 仍逐次运行。

### 内容哈希记忆（`blake3-memo.key`）

归属收据、运行期选择记录和 indexed 主文件的 FILE 目录记的都是文件字节的 BLAKE3-128，而标准库的 BLAKE3 是纯脚本实现。
`z42.build` 的 `Blake3Memo` 以原生 Murmur3-128 为键记住算过的摘要：同一段字节一次构建里会被问到几次（部署的源、读回的
dist 副本、选择记录），无改动重建时又与上一次完全相同。CLI 使用缓存目录时把它落在 `blake3-memo.key`（带校验和，损坏即当
空记忆全部现算；只保留本次用到的条目，文件大小跟着部署闭包走），不使用缓存目录的构建只在进程内有效。
记忆只省重算、不改判据：发布前的读回校验（`RuntimeDeployment.Read`）不经它，一律现算。门禁是 `z42.build` 的单测
`tests/deployment`（`xtask test compiler`）：同一份输入带不带记忆，写出的收据与选择记录逐字节相同。


### 缓存条目的完整性（meta v8）

每个源文件的缓存是**一对**文件：`<rel>.zbc`（产物）+ `<rel>.meta`（「这份 zbc 对哪版源码有效」的证明）。
两层校验保证它们不会以半截或错配的形态被读回——**坏 = 按该文件 fresh 重建**，一致性不依赖写盘方式：

- **末行哨兵** `end <行数>`：截断/拷坏/磁盘满的 meta 整条作废（外部工具改坏也兜住；`Parse` 只核开头几行
  版本 pin 的旧缺陷即由它修复——半截 meta 的 token 列表不全不再被当成有效）。
- **zbc↔meta 配对**：meta 记 `zbchash`（zbc 内容的 Murmur3-128）；读回 cached zbc 时全量重算比对，对不上就
  走既有的 `[degrade/unreadable-cache]` 降级（该文件 fresh，**不**引入已变名字）。写入顺序固定为
  「全部 zbc → 全部 meta」，崩在中间只可能留下「新 zbc + 旧 meta」；若源码随后又改回旧内容，旧 meta 的
  SourceHash 会重新对上——没有这道配对就会命中一份由另一版源码编出来的 zbc。

zbc、meta、`package.meta` 的**写盘是普通写**（`File.Write*`）：缓存文件的崩溃一致性由上面两层校验兜底
（最坏 = 一次 fresh 重建，与 meta 被外部改坏同一处理路径），不值得为它付每文件一次的落盘屏障（tmp +
`F_BARRIERFSYNC` + rename 的原子写在逐文件缓存写出里是显著的 wall 开销）。这**不**适用于读端校验较弱的
缓存：`NsIndexCache`（条目数 + 指纹）与 doc `IndexCache`（仅 mtime/size，半截断行边界会漏条目）仍走
`File.Write*Atomic`——`Write*Atomic` 留给这类「半截 = 静默错误而非重建」的文件与用户可见的关键配置。

## 实现

| 关注点 | 关键文件 |
|--------|---------|
| 工程模型 | `z42.project/src/ManifestLoader.z42`、`ProjectManifest.z42`、`SourceDiscovery.z42`；`z42.package/src/PackageTypes.z42` |
| 清单键审计 | `z42.project/src/ManifestKeys.z42`；呈现：`z42c.pipeline/src/ManifestKnobs.z42`、`z42.project/src/WorkspacePlan.z42`、`z42c.driver/src/WorkspaceBuild.z42` |
| 包级缓存身份 | `z42c.pipeline/src/BuildCacheIdentity.z42`、`DepIdentity.z42`、`IncrementalCompilation.z42`、`CacheStore.z42` |
| 依赖扫描 | `z42c.pipeline/src/DepScan.z42`；跨成员 memo：`DepScanCache.z42`（F2） |
| 依赖索引 | `z42.package/src/DependencyIndex.z42` |
| 跨包符号加载（TSIG） | `z42c.symbols/src/Symbols/ImportedSymbolLoader.z42`；调和：`z42.package/src/TsigReconcile.z42` |
| 工作区规划 | `z42.project/src/WorkspacePlan.z42`（z42c driver 与 z42b 共用）；z42b 逐成员编排：`src/toolchain/builder/src/builder_workspace.z42`；增量：`IncrementalBuild.z42` |
| 产物组装 | `z42.package/src/ZpkgBuilder.z42`、`ZpkgWriter.z42` |
| 插件解析域 / `[plugins]` 解析 | 编译器目录 `z42c.pipeline/src/BuildSession.z42`（`CompilerDomain.Dirs`）；SDK 库可见性 `z42c.pipeline/src/SdkLibs.z42`；`[plugins]` 条目规划 / 验头与 `[dependencies]` 分流的判据 `z42c.pipeline/src/PluginResolution.z42`、携带的消费侧解析 `z42c.pipeline/src/PluginCarry.z42`（z42c 与 z42b 共用）；`z42c.driver/src/PluginRefs.z42`（`_resolvePluginZpkgs` 代建 / `_pluginFingerprint`）；`${compiler_libs}` 宏 `ExeDeps.z42`；接线在 `Main.z42` |
| handler 加载与执行 | `z42c.pipeline/src/AnalyzerLoader.z42`、`GeneratorLoader.z42`、`PackageCompile.z42` |

## 边界与限制

- **工作区成员**：仅支持 `members = ["*"]`；显式 path 与多 pattern 尚未实现。
- **扁平 `Z42_LIBS`**：所有 zpkg 同处一目录，不同包的同名短类名存在跨包解析串味风险——已由 using-scoped 解析（按 `using` 限定命名空间）根治。
- **TSIG 覆盖面**：`ImportedSymbolLoader` 当前覆盖方法、字段、自由函数；接口 / 委托 / 枚举、以及泛型实例化签名串的解析尚未纳入。

## Deferred

- 工作区显式 `members` 与多 pattern 匹配。
- `ImportedSymbolLoader` 的 `impl` 块合并、接口 / 委托 / 枚举支持。

显式工作区图的 builder worker 对 hook 的 `Inputs.Deps` 采用相同成员边界：图前置成员仅取其所属目录的主产物；
外部框架目录中与任何工作区成员同名的副本都排除。未选择成员的旧部署包不能借框架目录进入 hook 输入，
已完成前置成员的复制品也不能覆盖本轮主产物。


### 构建闭包与私有运行期闭包

源码 path 依赖仍完整代建以满足编译输入；代建名单不直接作为 exe 的部署根。
私有部署从 exe 的声明与实际 DEPS 出发，shared/sdk 边停止该分支的复制与递归。
若另一个私有路径需要同一个成员，它及其私有依赖仍会随产物部署；不同解析域指向同名不同包仍拒绝。
直接 Host 仅对运行期选中的源码成员继续装配预构建依赖，并与源码包一并记录复制归属。
移除最后一条私有路径后，复用 dist 会清理工具链拥有且内容未被修改的旧副本，保留用户文件。
这些规则描述构建产物；发布器对共享 dist 的策略传递仍是独立边界。
