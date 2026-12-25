# 构建编排（`xtask build`）

> 代码：`scripts/src/build/`（`stdlib.z42` / `compiler.z42` / `golden_assets.z42` / `runtime.z42` / `toolchain.z42`）、`scripts/src/test/compiler/bootstrap.z42`、`scripts/src/common/layout.z42`、`scripts/src/common/components.z42`、`scripts/src/common/process.z42`、`scripts/src/common/publish.z42`；`build runtime` 的组件图在 `scripts/src/common/runtime_{index,graph,build,static}.z42`
>
> 产物落在哪、哪个目录归谁，见[产物目录布局](artifacts-layout.md)；命令面见 `xtask build -h`。

`build` 命令族把「z42c 自建自己 → 自建的 z42c 编 stdlib → 产物汇成扁平视图」这条自举构建链
编排成可重复的步骤，另外还负责 golden 基线重生与跨版本自举边界检查。
**要改构建顺序、查一次构建为什么重编了那么多、或搞清楚不动点验证到底比的是什么，读这页。**

## 1. 约束与取舍

- **全链自举**：一切编译只经 z42c（warm 产物或 nightly 种子），无外部编译器介入。
- **委派给 SDK 工具**：通用编译、发布与测试能力下沉到 `z42b` / `z42c`（如工作区构建与批量 `.zbc` 编译），`xtask` 只做仓库级编排（见[三层委派原则](xtask.md)）。
- **自建即验证**：z42c 每次构建都在自己编自己，构建通过本身就是编译器冒烟测试。
- **产物可寻址**：一切落 `artifacts/build/`；stdlib 汇成单一扁平目录供 `Z42_LIBS` 指向。
- **warm / cold 两态等价**：有产物走 warm，fresh checkout 走 cold（下载种子），两态产出相同。

| 决策 | 选择 | 理由 |
|---|---|---|
| stdlib 由谁编 | 自建的 z42c，drop-in 替换种子产物 | 每次构建都是一轮自举验证；产物永远出自当前源码的编译器 |
| 扁平视图 | hard-link 汇聚到单目录，**无 namespace index** | VM 与嵌入宿主都直读 zpkg 的 `NSPC` section，索引是冗余状态 |
| golden 输出 | 重定向到 `artifacts/` 镜像；另把 z42.package 的 zbc 字节基线原地覆盖 | 仓库不积构建产物；字节基线是签入的，`git diff` 即格式漂移探针 |
| golden 编译并发 | 按 worker 分片调 `z42c --emit-zbc-batch`，`max(8, CpuCount())` 路 | 单 worker 复用一次 driver 启动与 stdlib 加载，批量编译分片内全部 case，大幅摊薄进程启动开销 |

## 2. 成员清单没有第二份副本

两个 workspace 的成员列表都**派生自各自 `z42.workspace.toml` 的 `default_members`**
（`scripts/src/common/components.z42` 的 `_compilerMembers` / `_stdlibList`），不存在手维护的重复清单：

| workspace | 成员 |
|---|---|
| `src/compiler/` | 整个编译器域：后端五包 `z42c.optimization` / `z42c.semantics` / `z42c.emission` / `z42c.pipeline` / `z42c.driver`（exe），可移植前端 `z42c.core` / `z42c.syntax`，`z42.package` / `z42.project` / `z42.build`，`z42.scripting` |
| `src/libraries/` | 只放用户 stdlib（`Std.*`）全部成员 |

编译器域各包之间经同 workspace 拓扑序 + 兄弟 dist 发现解析。「编译器有几个包」这个数是算出来的，
别在文档或代码里写死——以 `default_members` 为准。

产物路径同理不是硬编码：`scripts/src/common/layout.z42` 读 `[workspace.build].output_dir`
模板（正是 `WorkspacePlan.PlanLayout` 消费的那一份）再展开，改 toml 模板 xtask 自动跟上。

构建与打包共同读取 `scripts/src/common/packages_config.z42` 的组件注册表和 `scripts/src/common/components.z42` 的路径；
子进程工厂及已构建产物的发布调用也在 `common/`；RID / Cargo 路径和测试单元识别同样由共享模块提供，
命令族只负责各自的流程编排。

## 3. `build stdlib`：三阶段自举构建

```mermaid
graph TD
    S{warm 种子存在?<br/>z42c.driver.zpkg + stdlib dist} -->|否| C0[_ensureSeed：<br/>从 SDK-toolchain 布局<br/>暂存种子进 in-tree]
    S -->|是| G{代际相符?<br/>产物 zpkg minor<br/>== 本树写端 minor}
    G -->|否| D0[丢弃整代产物<br/>artifacts/build/compiler + libraries]
    D0 --> C0
    C0 --> P1
    G -->|是| P1[阶段一：种子 z42c 自建编译器后端<br/>z42c build --workspace]
    P1 --> P2[阶段二：直跑自建的自包含 driver<br/>编 src/libraries 全部成员<br/>Z42_LIBS = .stdlib-run 快照]
    P2 --> P3[阶段三：各成员 dist 被自建产物覆盖<br/>hard-link 汇成扁平视图]
    P3 --> OUT[artifacts/intermediate/libraries/flat/release/<br/>= Z42_LIBS]
```

阶段一用 `z42c build --workspace`：拓扑序编各成员，兄弟依赖由 workspace 内部解析。
阶段二**直接跑**这个 driver 编 stdlib——`Z42_LIBS` 指向 `artifacts/intermediate/compiler/stdlib-run/<profile>`
的快照，因为 stdlib 正在被重建，运行中的 driver 需要一份稳定的 `Std.*` 副本。
阶段三用 hard-link（零拷贝）把各成员 dist 汇聚成单目录。

收尾是 **release guard**（`_releaseGuard`）：各库的 `<lib>/<profile>/dist/` 与扁平视图里不得出现测试 / 基准的
合成包（`<lib>.test.<unit>.zpkg` / `<lib>.bench.<unit>.zpkg`）——它们只该在 `<lib>/<profile>/{tests,benches}/…`
下，生产目录里的东西会随 SDK 发给用户。某处 output_dir 漏改时这是唯一会响的地方，所以每次 `build stdlib` 都扫。

### warm 判据带代际校验（「在不在」不等于「能用」）

`_ensureSeed` 判断 in-tree 产物能不能当种子，**不能只看文件在不在**——还要看它是哪一代：
读 `z42c.driver.zpkg` 与 `z42.core.zpkg` 头里的 zpkg **格式 minor**（`'Z''P''K'0 | major:u16le
| minor:u16le`，见 `z42.package` 的 `ZpkgSections.Assemble`），与**本源码树写端**的
`ZpkgWriter.Minor` 比对；不等就丢弃 `artifacts/build/{compiler,libraries}` 整代产物、
退回冷启动重新供种，并打印一行说明。

- **期望版本从源码读、不用编进 xtask 的常量**（`_srcIntConst`）——xtask 自身可能是旧二进制，
  编进去的版本号会跟着一起旧，正好在最需要它的场合失效。
- **读不到那个常量就不判也不删**，退回旧行为：这道校验是防呆，不该自己变成新的故障源。
- 暂存用的 SDK 种子若落后一代，**只告警不失败**——「上一版 z42c 能编当前源」是
  [编译器自举](../compiler/self-hosting.md) 的纪律，落后一代未必不能用。

**为什么值得一道专门的校验**：错代产物的失败形态与「种子过期」毫无字面关系。实证：一棵树里躺着 zpkg 0.48 时代的 driver，那一代的静态初始化还走
`__static_init__`，而运行期已不再支持它 ⇒ 静态量
永不初始化，崩成 `ArrayGet: expected array, got Null @ PrimModel.SurfaceName`。
排查时极易误判成「main 有回归」——**而且「换棵 pristine 树验一遍」也分辨不出来，
因为那只控制了源码、没控制 `artifacts/`**。

`build compiler` 就是单独执行阶段一 + 成员 zpkg 完整性校验。

> **中间态跟着 owner 落 `artifacts/build/` 的镜像**：`stdlib-run` 快照、`selfhost-gen1` 等编译器自举工作区是
> 编译器 workspace 级的，落 `build/compiler/<name>`；测试类落各组件的 `tests/`（见[产物布局 §3](artifacts-layout.md)）。开发树的 `Z42_LIBS` 只是 stdlib flat，编译器包运行期经 `Z42_PROBING_PATHS`，见 [产物布局](artifacts-layout.md)。


### 供种不能让成员 dist 与缓存错代

冷启动供种把种子的编译器包拷进各成员 dist，**同时作废该成员的增量 cache、删掉配不上的 zsym**
（种子的 `programs/z42c/` 不带 zsym）。否则随后的 workspace 自建判「源没变」直接 preserved，
**种子那一代的产物就冒充了当前源的产物**：新拆出的包对着旧版兄弟编（如 emission 访问 semantics 里刚改成
public 的成员报 E0404），自举不动点 gen1≠gen2，加载时满屏 `build_id mismatch`——而第二轮又全好了，极难定位。

**只缺 flat 不算冷树**：flat 是 stdlib 成员 dist 汇聚出的视图（`clean intermediate` 会删它），driver 仍是本代时
只给 flat 铺种子 stdlib，编译器一个不碰；随后 `build stdlib` 按当前源重建并重新汇聚。

### driver 的自包含化与两处破环

`_ensureDriverSelfContained` 把非-driver 的编译器成员（zpkg 与 zsym **成对**），复制进 `z42c.driver` 的 dist。
于是下游一律跑**自包含 driver**（兄弟包从自身目录解析，`Z42_LIBS` 只需 stdlib），不用再拼 colocated 目录。
破环窗口里 flat 有当前源预建的 `z42c.core` / `z42c.syntax` 时用它们（见下表第二个环）；自建收尾**先清 flat 里的
预建、再做最后一次自包含**，最终 bundle 与成员 dist 是同一份产物。

两个环只在冷启动（fresh checkout / 新 CI runner）出现，处置都是「被依赖方先 fresh，再重试一遍」：

| 环 | 现象 | 破法 |
|---|---|---|
| z42c ⇄ `z42.package` | z42c 运行期依赖 stdlib 库 `z42.package`，而 `z42.package` 由 z42c 构建；冷树上 fresh z42c 只能拿种子自带的旧 IR 包解析 `Z42.Package.*`，运行期加载真 `z42.package` 时符号解析不到 | `_ensureBootstrapSelfDepLibs` 在 workspace build 之前先用种子 driver 把当前源的 `z42.package` 编进 build-libs（flat）；自建完成后 `_purgeBootstrapPrebuildsFromFlat` 把非 stdlib 的预建包清走，flat 回到「只有 stdlib」 |
| z42c ⇄ z42c（跨成员符号新增）| driver 打包的是**当时** dist 里的旧兄弟包，它遮蔽 fresh dist ⇒ 消费方成员首遍报 `no field` / `undefined type` | 首遍已按拓扑序把被依赖成员建 fresh ⇒ 用 fresh 兄弟重新自包含 driver 再跑一遍即收敛；真编译错重试照样失败 |

## 4. 不动点验证（`test compiler` 的核心）

gen1 = `build compiler`（`z42c build --workspace`）产的 canonical dist；
gen2 = **用 gen1 的 driver 再跑一遍同样的 `--workspace`**；**gen1 与 gen2 必须逐字节相等**。
不相等即编译器 self-host 有非确定性或语义 bug——「byte-identical 全自举」这个目标的日常守门员。

实现在 `_testSelfHostByteIdentical`（`scripts/src/test/compiler/selfhost.z42`）：

```
snapshot gen1: 拷 canonical dist 的每个 <member>.zpkg → artifacts/intermediate/compiler/selfhost-gen1
rebuild gen2:  gen1 的自包含 driver 跑 build --workspace（Z42_LIBS = stdlib 扁平视图）→ 覆盖 canonical dist
compare:       逐成员 _sectionsEqualIgnoreBlid(gen1, gen2)
```

两个关键点：

1. **gen1、gen2 必须走完全相同的构建路径**（都 `--workspace`）。若 gen2 走「逐包 `build <toml>` +
   胖扁平 `Z42_LIBS`」会与 gen1 分歧：单包胖-flat 构建从目录里拉入的依赖闭包更大、扫描顺序又非确定，
   于是 gen2 ≠ gen1 且逐次漂移。**不动点两代必须同路径**，否则测的是「两条不同构建是否巧合一致」，
   而不是「编译器能否复现自身」。这一条由 `_z42cWorkspaceBuild` 这个单一封装从注释纪律固化成代码。
2. **忽略 BLID**：zpkg 的 BLID 段保存 16 B 内容哈希。比对在 section 级别做，两个方向都跳过
   BLID，允许它缺失或内容不同；其余段的集合、长度和每个字节仍必须一致。
   `_selfcheckSelfHostSections` 随 `test compiler` 校验这一边界，避免构建标识差异误报或业务段差异漏报。

### z42c 的执行模式：默认 jit

xtask 驱动 z42c（`z42vm z42c.driver --mode <m>`）编 stdlib / 自建 z42c / golden 时的执行模式，
统一由 `_z42cMode()`（`scripts/src/common/publish.z42`）给出，**默认 `jit`**。

jit 之所以能当不动点的信任基线：`jit-fixpoint-check.yml`（手动触发，linux-x64 / linux-arm64 /
windows-x64 / macos-arm64 四平台）确认 z42c `--workspace` 编译在 **interp 与 jit 下产出逐字节一致**
（忽略 BLID）。既然 jit 输出 == interp 输出、而 interp 输出已是 fixpoint-stable，
则 gen1(jit) == gen2(jit) 同样成立——jit 只快不改字节。实测 jit 编译比 interp 快
1.67×（小包）～3.6×（大包如 `z42.core`）。

逃生舱：`Z42C_BUILD_MODE=interp`（格式-bump 窗口、确定性审计、调 codegen 时用），`=jit` 亦可显式指定。
CLI、cross-zpkg 和 multi-exe 夹具会频繁启动短进程，这些小工程默认在 release VM 上用 interp 执行 z42c，仍可通过 `Z42C_BUILD_MODE` 覆盖。
这只影响编译夹具的 driver，不改变产物的执行模式、自举不动点或 JIT 一致性检查。
另一个例外是 `xtask test compiler bootstrap`：它恒用 interp，因为要走上一版 nightly 种子最稳的解释路径，不随本默认变。

## 5. 增量编译：判据下沉到名字

单工程 `z42c build <toml>` 的判定与组装 SoT 是 **cache**（`<rel>.zbc` fullMode + `<rel>.meta` +
包级源清单；`[build].cache_dir`，默认 `${output_dir}/.cache`）。cache **不论是否增量都落盘**。
粒度是**文件级**：种子（hash / 条目缺失 / pin / 源清单不一致 → 全量）→ 失效传播 → 只重编失效闭包，
其余文件的 `IrModule` 经 `ZbcReader` 从 cache 读回（`.meta` 回填 zbc wire 不携带的 writer 残留：
块 label 原文、模块池原序）。部分命中仍需解析源码、重算全包 TSIG 和符号并组装产物，
但可以跳过未失效文件的类型检查和代码生成。整包命中且可以复用现有产物时，
driver 回放缓存中的警告，打印 `no changes; preserved` 并提前返回。

失效判据的粒度是**名字**，不是文件：

- 每个 cache 条目存「名字 → 该名字自己的**声明面**指纹」（meta 的 `nsurf` 行）+ 该文件声明面里的
  标识符去重集（`sident` 行）。计算指纹时，通常把方法、构造函数、计算属性 getter 和索引器的体
  折叠成 `{}`。**声明本身或所属类型带有类型参数时，保留体内的 token**。
  注释与空白不参与计算。实现见 `src/compiler/z42c.pipeline/src/Incremental/SurfaceHash.z42`。
- **失效**：`seedChanged` = 种子失效文件里「指纹变了 / 新增 / 删除」的名字；文件 i 失效 ⟺
  i 的标识符 token 集（含体内）碰到其中任一名字。
- **传播**：文件 i 失效后，**只有当它的声明面提到了「别人的」已变名字**，才把自己的全部定义名并入
  已变集继续传。

**为什么传播规则是这个形状**：

- 必需——`A: class Foo : Bar`，`Bar` 变了则 `Foo` 的布局/vtable 跟着变，用 `Foo` 的 C 必须重编；
  A 的源没动、`Foo` 的指纹反映不了这一点，靠这条规则接上。
- 若 A 只在被折叠的普通方法体中使用 `Bar`，修改 `Bar` 会让 A 重编，但不必继续传播到 A 的消费方。
- **必须排除「自己定义的名字」**——种子文件的声明面天然提到它刚改的名字，不排除的话种子第一轮就把
  自己全部成员名并进已变集，粒度当场退回文件级。

**哪些实现细节会影响消费方？** 内联（`IrInline`）只在同一 `IrModule` 内解析被调函数。
逃逸与纯度分析也只计算模块内的摘要，跨模块调用缺少摘要时保守处理。
`const` 字段的初值留在字段声明中。泛型特化则可能把函数体编入消费方的 IR。
即使签名不变，只改泛型体也必须使相关消费方失效，否则增量构建会继续执行旧逻辑。
具体例子见[泛型的增量失效不变式](../compiler/generics.md#由此而来的增量失效不变式)。

保守方向也是稳的：**漏**登记一种带体的声明形态，只会让那段 token 留在指纹里 → 该文件体一改照旧
波及（多编不错编）；**多**挖 token 才危险，故只按「AST 亲口给出的体起始 `{` 偏移 + token 层大括号
配平」挖。切片定界同理只认「上一个声明的收尾符」（`;` / `}` / `{` / 折叠体记号），因为
`ClassDecl.Span` 指向 `class` 关键字、**修饰符与 `[Attr]` 都在它之前**——按声明起点直接切会把
`public` 划给上一个名字，改可见性就归错人。

实测（xtask 自身工程，64 文件）：新增类型 / 新增自由函数 `cached: 63/64`；给某个类新增成员函数
`62/64`；改成员函数签名 / 改可见性 `56/64`；只改注释或只改函数体 `63/64`。

旋钮与验收：`--no-incremental` 强制全量；`Z42_INCR_DEBUG=1` 打印种子与传播链
（`[name-changed]` / `[name-removed]` / `[invalidated] … uses-changed-name X` / `[spread]`）；
硬验收是 `xtask test compiler incremental` 的暴力对账器——逐文件 touch、逐文件追加一个新自由函数、
dist 清空后全命中重装配三轮，每轮都要求增量 dist 与 `--no-incremental` 全量**逐字节相等**。
固定剧本的缓存行为（`[build] incremental` / `[optimize]` / `[syntax]` 旋钮生效、清单身份进缓存键、改泛型体失效消费方、警告活过缓存命中）
由 z42c.driver 的 CLI 夹具守（`src/compiler/z42c.driver/tests/fixtures/cli/`，`xtask test compiler`）。
**workspace / flat 构建（§3 的阶段一/二）不落 cache、不 probe**，gen1/gen2 字节对比路径零扰动。

### 5.x cached 文件的**诊断**重放边界（易错，务必读）

增量对账的判据是 **dist 字节**。但一个 cached 文件不只「少产一次字节」——
它还**没有跑 typecheck**，于是所有**以 typecheck 产物为输入的诊断**都要专门安排，
否则就是「增量绿、全量红」的假绿。

已知的两处：

- **E0436（文件级 `using` 强制）**：它的输入是 `cm.UsedDepNs`，而 cached 分支构造
  `CompiledModule` 时那个数组是**空的**（typecheck 产物，本轮没跑），真正的回填在
  `PackageCompile` 从 cache meta 补 —— 比检查原本所在的调用点（`IrDump` 的 per-file 并行体）**晚**。
  于是 cached 文件**永远不可能报 E0436**。检查因此放在回填之后
  （`IrDump.EnforceFileScopeAll`）。
- **cached 文件的 warning**：per-file 并行体在 cached 分支把 `DiagMsgs` 整体清空，诊断改由 cache meta 的
  `diag` 行回放（[project-model.md「诊断也是缓存内容」](../compiler/project-model.md)）。门禁是 z42c.driver 的
  CLI 夹具 `warnings-survive-cache`（冷构建 / 全命中 / 部分命中三格都要报）。

⚠️ **`xtask test compiler incremental` 照不到这一类**，三个独立原因：
① 三个变异算子（追加注释 / 追加自由函数 / 删 dist）都不改任何文件的 `using` 集合；
② 判据只比 dist 字节（`_incrBuild` 把 stdout/stderr 接到 `Stdio.Null()`，只取 exit code）——
而缺的恰恰是**诊断**，字节一模一样；③ 三份语料里根本没有 `global using`。
⇒ **变异算子的覆盖面决定了门禁能抓什么。** 候选后续 `incremental-gate-using-mutation`。

## 6. Rust 运行时测试的字节码样例

`xtask test runtime` 与 GREEN 的 Rust 单测共用 `scripts/src/test/runtime/runner.z42`。
先确认 Release 宿主的启动器和 Core 同目录，缺失则构建该配置。复用已有编译器和标准库，缺失时按工具链依赖顺序自举。
编译样例时显式指定同一目录的 Core，以解释模式运行 Release 版 z42c，不回退到 Debug 或其他目录。

xtask 在启动 Cargo 前编译原生互操作与嵌入两个样例，输出放入运行时测试目标目录。
源文件缺失、编译失败、没有生成有效长度的字节码都会中止测试。内容相同则保留旧文件时间，避免触发重复编译。
Cargo 通过 `z42-test-fixtures` 启用相关用例，`Z42_TEST_FIXTURE_DIR` 和 `Z42_EMBEDDING_TEST_LIBS` 分别指向样例与标准库。
普通 Rust 构建默认关闭该特性，`build.rs` 不依赖 z42c 或标准库产物。

## 7. strict-pin：改格式必须同 commit bump 且重生基线

z42c（writer）在每个 `.zbc` / `.zpkg` 头写版本常量；z42vm（reader，
`src/runtime/crates/z42-zpkg/src/reader/`）加载时**精确匹配 major + minor**，不匹配直接拒
（`zpkg minor 22 not supported (writer 0.23)`），**没有兼容回退**。推论三条：

- 改 wire 格式（新 opcode / section / 字段语义）→ **writer 与 reader 的版本常量必须同一 commit 一起
  bump**，否则 strict-pin 校验失败。完整同步清单见[格式 bump 清单](format-bump.md)。
- strict-pin 让所有旧 `.zbc` / `.zpkg` 立即失效——所以 bump 后必须 `xtask build test` 重生 golden
  基线，并重截 z42c 的 golden hex 单测（header 的 minor 字段会变）。
- `reader/reader_tests.rs::zpkg_version_constants_pinned` 钉住 reader 常量的当前值，防止 writer/reader
  单边漂移悄悄溜过（曾漏改一侧 → fresh 构建炸、cache 命中蒙混）。

## 8. golden 语料：一次遍历，四个消费者

golden 语料被 4 条命令消费。遍历只有一次——`_walkGoldenCorpus(root)`
（`scripts/src/common/golden.z42`）——产出中性的 `_GoldenEntry[]`，四个消费者各自 map 成
自己的记录类型。

**walk 本身不含准入策略**，只报「找到了什么 + 判断所需的事实」（类别、sidecar、artifacts 镜像位置、
目录里有没有 `[Test]`）。四个段按此顺序发射，段内类别/库排序 + 用例名排序（确定序）：

| 段 | 位置 |
|---|---|
| `tests-dir` | `src/tests/<cat>/<name>/source.z42` |
| `lib-dir` | `src/libraries/<lib>/tests/<name>/`（golden 或 `[Test]` dir-unit）|
| `tests-flat` | `src/tests/<cat>/<name>.z42` |
| `lib-file` | `src/libraries/<lib>/tests/<name>.z42`（stdlib `[Test]` 文件单元）|

**准入策略留在调用点**——四套集合本就有意不同，摆在调用点比藏进四份遍历里可读：

| 消费者 | 额外过滤 |
|---|---|
| `build test`（regen） | — |
| `test e2e`（VM golden） | `_isExcludedDirName`、镜像 `.zbc` 存在、`interp_only` |
| `package sdk --verify` | `_isTestRunnerSource`、`interp_only` |
| `test app desktop` / `test list` | `_isExcludedDirName` |

`src/tests/` 的每个类别都是可运行的语言 golden（[测试用例组织规范](test-layout.md)），runner 不需要按类别排除；
多包 / 多目标夹具、字节基线、性能场景都在各自 owner 的 `tests/fixtures/` 或 `src/benches/`，不在这次遍历里。
库测试目录里带 `[Test]` / `[Benchmark]` 的没有 `Main`，归 `test stdlib` 跑，四路都跳过。

> `test app desktop` / `test list` 的**发射顺序是 load-bearing 的**（分片切片与 `_sampleCorpus`
> 依赖「同 bucket 连续」，且 src/tests 桶内 dir 与 flat 两种模式按原始 basename **交错**排序），
> 所以它在共享 walk 之上做一次按桶重组，而不是单遍扫描。

### `build test`：golden 基线重生

拿上面的清单按 worker 分片（并发度 `max(8, CpuCount())`，`Z42_REGEN_JOBS` 可覆盖；
对少核机器——GitHub 标准 runner 4 核——保持 8，不冒进），每个 worker 调用一次 `z42c --emit-zbc-batch`
批量编译分片内全部 case（单次加载 driver 与 stdlib），输出一律写 artifacts 镜像。
全量 regen（不带 `--dir` / `--file`）另外把 `src/compiler/z42.package/tests/fixtures/zbc-format/*/source.zbc`
这组签入的字节基线**原地覆盖**（`_formatZbcFixtureCases`），好让 `git diff` 直接暴露格式漂移。工具链选择尊重 `Z42_HOME`，未设或布局不符时用 build-tree 的 z42c + stdlib + z42vm。

## 9. `test compiler bootstrap`：跨版本自举边界检查

`xtask test compiler bootstrap [rid]` 验证「上一个已发布 nightly 的 z42c 能否编译当前源」——
support-先行纪律的本地快门。

```mermaid
graph TD
    P[前置：解析 RID + 要求 gh 已登录] --> DL[gh release download nightly<br/>z42-sdk-nightly-RID 解包]
    DL --> V{nightly z42vm +<br/>programs/z42c/driver 存在?}
    V -->|否| E1[红：nightly 包缺种子]
    V -->|是| A["(A) nightly 轨<br/>nightly z42vm + z42c + stdlib<br/>先编 scripts/xtask.z42.toml，再拓扑序编当前 z42c 成员"]
    A --> B["(B) repo 轨 sanity<br/>仓库 z42vm + z42c + stdlib<br/>同样编一遍（未 build 则跳过）"]
    B --> J{判定 退出码 = A 及已运行的 B}
    J -->|绿| OK[无越界]
    J -->|A 红 B 绿| VIO[越界：当前源用了 nightly<br/>不具备的语法 / 格式 / API<br/>→ support 先行拆分或回退]
    J -->|A 红 B 红| SRC[源码本身编不过<br/>先修编译错误]
```

每轨由两段隔离编译组成，对应 `ci-bootstrap` 的真实顺序：

1. **`_bcRunXtask`（对齐 `ci-bootstrap` `[2/5]`）**：直接对着该轨 SDK 的 `libs/` 与 `programs/z42c/`（**不经过**当前源码的 `_ensureBootstrapSelfDepLibs` 预建）隔离编译 `z42.doc` 与 `scripts/xtask.z42.toml`（含合成插件 `xtask.hooks`）。因此 `scripts/` 提前使用尚未进入 nightly 的新语法，或提前调用当前分支刚加进 `Z42.Project` / `Z42.Build` / `Z42.Package` / `Z42.Syntax` 的新 API，都会在此直接报红。
2. **`_bcRunWorkspace`（对齐 `build compiler`）**：先执行 `_ensureBootstrapSelfDepLibs` 预建自依赖库，再走**拓扑序 + runlibs 累积**循环编译全部编译器成员（单包 `build <toml>` 只从 `Z42_LIBS` 解析依赖，后面的成员要能看到前面刚建的）：

```
runlibs = 拷(该轨 stdlib) → _ensureBootstrapSelfDepLibs 预建自依赖库
for m in members(拓扑序):
    <该轨 z42vm> <该轨 driver> --mode interp -- build <隔离清单(m)> \
        --release --no-incremental --output-dir <out/m>   Z42_LIBS=runlibs
    产物存在且非空 → 拷 <m>.zpkg 进 runlibs                # 累积：供后续成员解析
    否则 → 该轨 fail
```

**为什么不走一句 `build --workspace --output-dir <flat>`（更省拷贝）**：编译器成员有深度互依赖，
单一扁平输出目录破坏兄弟包的类型解析（实测两轨齐炸 `E0402: member access on non-class`）——
per-member `--output-dir` + runlibs 累积的隔离布局才能让每个成员看到正确的兄弟元数据；
且边界检查必须输出到隔离目录、不能污染 repo 的 canonical dist（故也不能借用生产
`build compiler` 的无 `--output-dir` 路径）。

种子取自 **SDK** nightly 的 `programs/z42c/`（runtime 包是纯嵌入包、不带 z42c）。
(A) 轨的 z42vm / driver / stdlib **全是 nightly 的**（旧解析器 + 旧格式 + 旧 stdlib 与 SDK 编译器库 API），所以
**语法轴、格式轴与 `xtask` / 非自依赖 stdlib API 轴的越界都会在此暴露**；(B) 轨换成仓库当前工具链验证第二代自建，失败同样计入退出码。工作目录 `artifacts/intermediate/compiler/bootstrap-check/`。

## 10. 边界与限制

- cold 路径本地不可完整验证（依赖下载），其 GREEN 判定以 CI 为准。
- `build stdlib` 总是整 workspace 构建，没有按库参数。
- `build test` 的并发度对少核机器固定为 8，不随 CPU 数向下自适应。
