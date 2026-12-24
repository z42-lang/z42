# z42c.pipeline

## 职责
编译管线编排（单文件 + 包级 Lexer→Parser→Sem→IR→Emit）+ 依赖扫描 + workspace 构建 + 文件级增量。编译器后端的编排层，向下调 `z42c.emission` 编译（包编译入口 `PackageCompilation`）、`z42.package` 产 zpkg。

`Session/PackageOutput` 按编译并行度为写包器提供模块调度。单线程或单模块直接使用串行写端。

[Z42cCompiler](src/Z42cCompiler.z42) 和 [Z42cReplCompiler](src/Z42cReplCompiler.z42) 分别实现常规编译与交互编译接口。`Session` 编排请求和单包编译，`Dependency` 扫描依赖并解析可见域，`Incremental` 处理失效和缓存，`Plugins` 负责插件决议与前置处理，`Diagnostics` 汇总检查与报告，`Packaging` 生成产物及旁文件。宿主共享接口保留在 `Contracts`。

## 功能索引

[CompileContracts](src/Session/CompileContracts.z42) 定义会话输入和产物。[PackageCompile](src/Session/PackageCompile.z42) 组织依赖解析、缓存恢复、诊断和打包。

编译契约、实现和增量缓存（`CacheStore`、`CacheMeta`）统一使用 `Z42.Pipeline`。构建框架和 hooks 使用 `z42.build` 的 `Z42.Build`。

| 功能 | 入口 |
|------|------|
| 对外编译入口（`ICompiler` 实现） | `Z42cCompiler` |
| REPL 增量编译（`IReplCompiler` 实现） | `Z42cReplCompiler` |
| 清单驱动的一次包编译 | `BuildSession` / `BuildOptions` |
| 单包编译编排 | `PackageCompile.Compile` |
| 内建 `using` 规则（W0607 / W0608）的 `[lints]` 调级 | `UsingLintGate.Check` |
| 依赖扫描 / 跨包类型世界 | `DepScan.ScanDirs` / `ScanDirsLazy` |
| 文件级增量 probe / 失效闭包 | `IncrementalBuild.ProbeFiles` / `Close` |

## 如何测试验证

```bash
./xtask test compiler                 # tests/<unit>/（各带 *.z42.toml）的 [Test] 单元，全部 PASS 即通过
./xtask test e2e --dir cross-zpkg     # tests/fixtures/cross-zpkg/：多包编译与链接夹具
./xtask test e2e --dir multi-exe      # tests/fixtures/multi-exe/：一工程产多个 exe 的夹具
```

`tests/fixtures/` 放 harness 驱动的夹具工程，不是 `[Test]` 单元；约定见
[测试用例组织规范](../../../docs/internals/src/devinfra/test-layout.md)。

多文件发射基准 `benches/z42c.pipeline.bench.union-package.z42.toml` 对比 32 个文件中存在和不存在 union 的包编译，固定单线程，校验每个文件都产生了函数。

完整 HostTarget 请求基准：`benches/z42c.pipeline.bench.host-session.z42.toml`，规范产物为 `artifacts/build/compiler/z42c.pipeline/<profile>/benches/host-session/`。六个 `[Benchmark]` 覆盖内建 `[Forward]` 重生成、8 文件 debug/release 无改动、两个文件中 64 对 partial 碎片全命中、1 文件小控制和显式关闭增量的完整请求；夹具与初建不计入 Bencher，计时后核对产物并清理。它不含 VM 启动和 workspace 编排，也不代表首次建立缓存的代价。

运行 host-session 基准程序时传入 `lifetime` 可连续执行 101 轮编辑和撤销，传入 `stages` 可在原有八列后追加纳秒级耗时。依赖解析总耗时已包含成员查询、目录扫描、导入准备和符号导入。字段定义见[按阶段定位宿主编译耗时](../../../docs/internals/src/compiler/source-compile.md#按阶段定位宿主编译耗时)。

依赖函数体修改的完整请求基准：`benches/z42c.pipeline.bench.dependency-edit.z42.toml`，规范产物为 `artifacts/build/compiler/z42c.pipeline/<profile>/benches/dependency-edit/`。每次修改并编译提供包，再编译 8 文件消费者或 1 文件小控制；初建在计时外，计时后核验消费者产物未变。

HostTarget、依赖函数体修改和缓存 IR 恢复基准都使用 runner 提供的 `Bencher`，每个样本计时一次被测请求。直接运行各基准项目时预热 2 次、采样 8 次。

闭包性能载体：`benches/z42c.pipeline.bench.invalidation.z42.toml`（exe），运行参数为文件数、重复次数、`chain|sparse`；输出累计失效文件数。`[Benchmark]` 入口为 `bench_reverse_chain_256`。

## 关联文档
- 设计 / 机制：[self-hosting.md](../../../docs/internals/src/compiler/self-hosting.md)、[compiler-fingerprint.md](../../../docs/internals/src/compiler/compiler-fingerprint.md)、[project-model.md](../../../docs/internals/src/compiler/project-model.md)

## 核心文件
### 编译入口与会话
| 文件 | 职责 |
|------|------|
| `src/Contracts/` | `Z42.Pipeline` 下的编译与 REPL 接口、请求和结果，独立于构建框架 |
| `src/Z42cCompiler.z42` | `z42c.pipeline` `ICompiler` 实现——对外编译入口。BuildSession 的薄封装（`HostTarget`）；`req.Manifest` 必填 |
| `src/Z42cReplCompiler.z42` | `IReplCompiler` 实现：REPL 增量编译路径（累积声明 + 惰性符号世界）|
| `src/Session/SourceReader.z42` | CLI 与 BuildSession 共用的源读取、插件指纹混合和源哈希；调用方显式传入并行度 |
| `src/Session/BuildSession.z42` | 清单驱动的**一次包编译**：`BuildOptions`（清单 / 源根 / `BuildRole` / 解析域 / 产物路径）→ 旋钮决议 → 源发现 → `HostPluginPlan.Prepare` → `PackageCompile.Compile` → 写 packed + `.zsym`。**从不打印**，消息经 `IBuildReporter`（`CollectingReporter` 收集型实现）。目前由 z42b（`HostTarget`）使用；driver 共用其中的 `ManifestKnobs` / `ManifestChecks` / `PluginResolution` / `PluginCarry` / `SdkLibs.PlanForProject` 与 `CompilerDomain`，其余步骤仍在 driver 的 `BuildRun.z42`。同文件含 `CompilerDomain`（编译器域解析域）|
| `src/Plugins/HostPluginPlan.z42` | 宿主按清单条目、直接依赖、依赖携带的顺序收集编译期插件。清单条目由 `PluginResolution` 规划和验头，插件工程用独立的 `AnalyzerChild` 子会话代建。仅带 hook 的依赖从运行时依赖中移除，不传给编译器。仅携带 analyzer 时保留文件级 IR 缓存。|
| `src/Diagnostics/ConsoleReporter.z42` | `IBuildReporter` 的 stderr 呈现实现：构建级错误 / 告警带调用方给定的前缀，诊断与进度原样输出。供没有会话调用方的入口使用（如 `PluginCarry` 的 CLI 重载）|
| `src/Session/PackageCompile.z42` | 单包编译核心的**顺序骨架**：② 依赖解析 → ③④ 前置线 → ⑤ 包级编译 → ⑥⑦ 诊断收口 + 错误门 → ⑧ 组装（编号同 source-compile.md）|
| `src/Plugins/FrontLine.z42` | **前置线**：③ generator（`z42c.plugin`（generator 面），含内建 `[Forward]`）→ ④ analyzer（`z42c.plugin`（analyzer 面））；产出生成内容指纹、union CU + 暂存诊断（`FrontLineResult`，`HasErrors()` ⇒ 主编译线跳过代码生成）|
| `src/Packaging/CtorKnownFixup.z42` | 整包装配后的 `ObjNew.CtorKnown` 置位（区分「零构造器类」与「构造器名解析不到」）|
| `src/Diagnostics/UsingLintGate.z42` | **多余 / 重复 `using`（W0607 / W0608）的 `[lints]` 决策与报告点**：紧跟 `EnforceFileScopeAll`（E0436）之后，对整包编译与 cached 回填后的 `CompiledModule.UsedNs` 判；逐文件那半调 `z42c.semantics` 的 `UsingLint`、全包 `global using` 那半调 `z42c.emission` 的 `GlobalUsingLint`，级别由 `LintConfig` 按诊断码定（默认 warning）|
| `src/Session/ManifestKnobs.z42` | `[optimize]` / `[syntax]` / `[lints]` / pack / strip 决议为 `KnobResult`（错误行收集、不打印）。**唯一实现**：driver 与 BuildSession 共用 |
| `src/Diagnostics/ManifestChecks.z42` | 清单级校验，编译之前跑：旧形状的 `[profile.<n>]`（致命）/ 未知的运行时旋钮名（警告 + 最近邻建议）、非法的 `deploy` 声明（致命）、声明了标准库包（W0610）。诊断经 `IBuildReporter`。**唯一实现**：driver 与 BuildSession 共用 |
| `src/Plugins/PluginResolution.z42` | 插件解析的判据：`[plugins]` 条目的规划（`PlanEntries`：定位清单、拒自指、须是 kind = plugin 且名字一致）与收尾（`CollectEntries`：验头、只收编译器侧能力位），中间的代建留在各宿主（driver 走整条 `z42c build`，BuildSession 走 `AnalyzerChild` 子会话）；`[dependencies]` 插件分流（`TryRouteDeps`：依赖目录命中插件包即污染报错、插件目录按名、`.zpkg` path 直连，候选包读不出来即报错）。诊断经 `IBuildReporter`。**唯一实现**：driver、BuildSession 与 z42b 的 hook 加载共用 |
| `src/Plugins/PluginCarry.z42` | 携带的两侧：引用侧 `Resolve`（lib 的 `[plugins.export]` → PLGS 段条目，名 + 精确版本；release 验产物）；消费侧 `CollectCarried`（沿依赖闭包 BFS 读各 lib 的 PLGS → 插件 zpkg：声明闭包是硬承诺——缺件、读不出来、包名或版本不符都报错点名携带方，ambient 标准库尽力而为；输出名 / 路径 / 能力位平行数组）。driver 与 `BuildSession` 取编译器侧位、z42b hook 加载取 hook 位，解析只有这一份。`IsToolchainProject` 是各入口共用的自举域守卫 |
| `src/Dependency/SdkLibs.z42` | **SDK 库的可见性**：`Plan` 算放行集（exe / lib = 按名声明的 SDK 库 + DEPS 传递闭包；plugin = 编译器目录里的全部包，已在基础解析域里的不重复挂目录、仍进放行集），不放行的经 `MergeTier` 并入扫描 tier 的 `Hidden`；`ExtendDeclared` 把放行集并进声明白名单；`HiddenProviderOf` 给 E0494 点名未声明的 SDK 库。driver 与 BuildSession 共用；放行集为空 ⇒ 什么都不动 |
| `src/Packaging/GeneratedSources.z42` | generator 产出源码落盘（按规范化目录段拒绝 `src` 及子目录，默认源码规则允许同级 `src-gen`。自定义扫描仍保守限制同前缀目录。单工程支持 `--output-dir` 覆盖）。**唯一实现**：driver 与 BuildSession 共用 |
| `src/Packaging/RuntimeConfigSidecar.z42` | `<distDir>/<name>.runtimeconfig.toml` 侧车生成（`[runtime]` + `[properties]` + `deploy = "sdk"` probing、清理旧生成文件、保护用户手写文件）。**唯一实现**：driver 与 z42b 共用 |
| `src/Packaging/ZpkgDeps.z42` | 按模块引用计算包依赖与符号归属。参见[写出依赖声明](../../../docs/internals/src/compiler/imported-symbols.md#写出依赖声明) |

### 依赖扫描
| 文件 | 职责 |
|------|------|
| `src/Dependency/DepScan.z42` | **扫描编排 hub**：公开扫描 API（`ScanDirs`/`ScanDirsLazy`/`ExtendWithPackage`/`EnsurePackageLoaded`/`ReconcileCandidatesInNs`）+ 共享叶子辅助。DependencyIndex / nsMap / 跨包类型世界（prelude-first + Ordinal 排序）；`ScanDirsLazy` 为 REPL 惰性路径——`LazyReconWorld` 按包懒填、基类链按 ns 路由只解析引用闭包。`ScanDirs` 的 `ZpkgReader.Open` + `TsigReconcile.Rebuild` 经 `DepScanCache` memo。`Z42C_TRACE_DEPSCAN=1` 把 open / sigs / tsig 三段耗时打到 stderr |
| `src/Dependency/DepScanTypes.z42` | 产物数据类：`DepScanResult`（Index/nsMap/Exported/惰性 world/惰性 libOpened/类型→ns 索引）+ `NsIndexEntry`。纯数据无逻辑 |
| `src/Dependency/NsIndexCache.z42` | ns 索引 sidecar 缓存：落盘缓存「每包→命名空间/类型」，命中免 open-all。指纹 + 读/写索引 + 从索引建 scan + 类型→ns 提取/回填 |
| `src/Dependency/ZpkgPathSort.z42` | zpkg 路径确定性枚举 + 排序：多目录合并 + prelude-first + Ordinal 排序 + 同名去重（`_dedupByBasename`）+ DepIndex 准入（`_allowedForIndex`）|
| `src/Dependency/DepReconcile.z42` | 惰性包加载 + 候选 reconcile 辅助：`_loadOpenedPackage`（按需 Rebuild + DepIndex 并入 scan）+ completer 候选类型追加 |
| `src/Dependency/DepScanCache.z42` | 进程级 zpkg memo：按 path 缓存打开的 `ZpkgInfo` + 该包 `TsigReconcile.Rebuild` 结果，把 workspace 逐成员重复解同一 zpkg 的 O(N²) 降成 O(N)；每次命中校验 size/mtime，元数据读取失败时移除条目并传播 I/O 错误 |
| `src/Dependency/WsTier.z42` | 依赖解析分档：workspace per-member 布局下，成员 dist 档与外部档（`Z42_LIBS`）分开解析，成员 dist 里 colocate 的载荷副本不作解析源 |

### workspace 与增量
| 文件 | 职责 |
|------|------|
| `src/Incremental/BuildSessionIncremental.z42` | HostTarget 的请求/清单增量策略、独立 `host-target` 缓存身份与生命周期；带插件及 AnalyzerChild 保持全量，命中也执行包检查、lint 和产物写出 |
| `src/Incremental/IncrementalCompilation.z42` | CLI/HostTarget 共用的解析、名字失效闭包、IR 校验与恢复；`IncrementalModels.z42` 承载状态，`IncrementalTasks.z42` 承载独立文件任务 |
| `src/Incremental/SurfaceHash.z42` | 名字级声明面与全局 using 上下文指纹；全局上下文变化使整包重编 |
| `src/Incremental/PackageReuse.z42` | 全包推导结束后比对挂起、透传和生成结果，更新实际复用计划 |
| `src/Dependency/RuntimeDependencies.z42` | CLI 与宿主共用运行期依赖校验。过滤工具链插件，再按声明顺序与 SDK 放行范围生成列表 |
| `src/Incremental/IncrementalMetadata.z42` | 缓存 UsedDepNs、UsedNs 和 per-CU 警告投影，避免命中后丢失诊断观测 |
| `src/Incremental/IncrementalCacheWriter.z42` | 两入口共享 IR/meta/源清单持久化，先 IR 后 meta；失败非致命 |
| `src/Incremental/BuildCacheIdentity.z42` | 两入口共享依赖、opt、syntax 与清单身份；HostTarget 另附角色和 lint 决策 |
| `src/Incremental/IncrementalBuild.z42` | 文件级增量 probe：`ProbeFiles` 种子（hash / 条目·pin / 包级源清单）+ `Close` **名字级**失效闭包（一轮扫描，无新增传播即结束；否则反向索引 + 工作队列）（已变名字集 → token 命中即失效 → 只有「声明面提到别人的已变名字」才继续传播）；`Z42_INCR_DEBUG` 打 `[name-changed]` / `[invalidated]` / `[spread]`；单测见 `tests/incremental/` |
| `src/Incremental/InvalidationQueue.z42` | 闭包传播的反向索引与工作队列；只在一轮扫描仍有新增传播时分配 |
| `src/Incremental/CacheStore.z42` | 增量缓存落盘（`z42.io`/`z42.encoding`）；条目 meta = 源 hash + **名字级声明面指纹 `nsurf`** + 声明面标识符 `sident` + ns/useddep/token + writer 残留 |
| `src/Incremental/DepIdentity.z42` | 同一确定性可见依赖集合的完整身份与导入投影身份；CLI 的 exe 产物（dist 带依赖副本）与未到文件数门槛的构建用 BLID/整文件键，HostTarget 文件 IR、达门槛的 CLI 文件缓存与 lib 产物用严格投影，均排除自身 |
| `src/Incremental/DependencySurfaceIdentity.z42` | 无插件且至少 8 源文件的 HostTarget / CLI 依赖观测投影：规范化完整 SIGS/TYPE、命名空间与包元数据，函数体变化不作废消费方 IR；插件、indexed、非空 IMPL 和未知段保留完整身份 |
| `src/Incremental/DependencySurfaceCache.z42` | 投影的持久化 memo，受完整依赖身份、编译器/格式 pin 和校验和守卫；损坏重算，不能替代 IR/诊断验证 |
| `src/Incremental/CompilerFingerprint.z42` | 增量缓存使用的编译器内容身份。详见 [compiler-fingerprint.md](../../../docs/internals/src/compiler/compiler-fingerprint.md) |

## 依赖关系
`z42c.core`、`z42c.syntax`、`z42c.semantics`、`z42c.emission`（`IrDump` / `CompiledModule`）、`z42c.optimization`（`Opt` 开关解析）、`z42.package`、`z42.project`、`z42.io` + `z42.encoding`（CacheStore）。stdlib 自动可用。

## 缓存恢复与基准

源清单通过校验后，逐文件缓存元数据按同一 jobs 预算读取。各线程只写自己的结果槽，失效判定和诊断按源文件顺序处理。

缓存 IR 恢复先按现有文件 jobs 预算并行读取、校验 zbc/meta 配对并解码；Join 后按源序回填残留、处理降级与失效闭包。它不改变全命中时的诊断执行策略。`benches/z42c.pipeline.bench.cached-read.z42.toml` 覆盖 8/64 文件、jobs 1/4 的完整 Prepare 请求（真实缓存 setup 与字节检查在计时外）。

同一基准传入 `deps` 可单独复测依赖缓存。将 `Z42_LIBS` 指向含 `z42.core.zpkg` 的库目录。
每组预先打开 8、64 或 256 个不同路径的包。预热 5 轮后输出 30 行 CSV，`invalidate_ns` 为 16 次无关输出失效检查的单次均值，
`scan_ns` 为遍历所有路径并通过 `DepScanCache.Get` 校验缓存身份的总耗时。两者均以纳秒计，均不含首次解码。

`benches/cached_read/` 是默认发现器的一个目录单元：共享夹具和四个基准一起编译，夹具文件不单独作为基准执行。

`tests/incremental/cached_dependency_tests.z42` 用真实整包声明与缓存覆盖 A→B→C 的 API 失效传播、错误诊断和四类缓存损坏，按正反源序、jobs 1/2/4 与全新编译的模块字节对账。缺失 zbc 使条目整体作废并保守传播；哈希、解码或残留失败保留已知声明面，未改动的依赖方仍可命中；测试和基准的临时目录由调用方在夹具构造前持有，构造失败也会清理。
