# z42c.driver

## 职责
CLI 入口（声明式命令路由）。唯一 **exe** 子包，对外别名 = 用户 `z42c` 命令。命令树基于 `Std.Cli.Command` 定义：`build [<目标>]`（产 `.zpkg`，含文件级增量 + 运行配置侧车 + `[profile.*.runtime]` 旋钮校验）、`build --workspace`（多包拓扑序）、`emit-zbc` / `emit-zbc-batch`（单文件 / 批量编裸 `.zbc`，供编译器与测试工具使用）、`dump <keywords|tokens|ast|doc|bound|ir>`（编译阶段转储）。编译实现在 `z42c.pipeline` / `z42c.emission` / `z42c.semantics`，本包只做命令路由、构建编排与 dist 装配。

## 功能索引

从 [命令入口](src/Commands/) 进入 [构建编排](src/Build/BuildRun.z42)。依赖解析、插件准备和诊断分别在 [Dependencies](src/Dependencies/)、[Plugins](src/Plugins/) 和 [Diagnostics](src/Diagnostics/) 中。

入口 `Z42.Driver.Main`（auto-detected exe 入口）。

| 命令 | 说明 |
|------|------|
| `z42c dump <keywords\|tokens\|ast\|doc\|bound\|ir> [<file>]` | 前端与 IR 编译阶段转储（`dump ir` 支持 `--opt-all`） |
| `z42c emit-zbc <file.z42> <out.zbc> [--opt-all]` | 单文件编译为裸 `.zbc` |
| `z42c emit-zbc-batch <manifest>` | 共享一次 `Z42_LIBS` 扫描的批量单文件 `.zbc` 编译 |
| `z42c build [<目标>] [--release] [--packed] [--no-incremental] [-o\|--output\|--output-dir <d>] [--libs-dir <d>] [--syntax <k>=<v>] [--jobs <n>] [--opt <name>] [--no-opt <name>] [--fix] [-q]` | 编工程；目标可以是目录或清单文件，省略时从当前目录向上定位；`[project].pack` 决议 packed/indexed（debug 默认 indexed——散装 zbc + FILE 主文件；`pack=false ∧ --release` 报错） |
| `z42c build --workspace [--output-dir <d>]` | 按拓扑序构建全部 workspace 成员；显式图没有编译器插件且未给 `--package-jobs` 时在本进程内逐包构建，否则起隔离 worker（`--package-jobs <n>`） |

完整选项见 `z42c --help`、`z42c build --help` 与 [cli-z42c-z42b.md](../../../docs/reference/src/toolchain/cli-z42c-z42b.md)。

## 增量编译（文件级）
`build` 按源哈希、声明指纹与名字引用决定初步失效范围。包级推导可能改变调用方必须遵守的挂起契约，编译器会在发射前核对上下文。缓存目录默认为 `${output_dir}/.cache`，保存各文件的 IR、元数据和包级源清单。`--no-incremental` 强制全量，`Z42_INCR_DEBUG=1` 输出失效原因。

`no changes; preserved` 表示整包可沿用。仅文件 IR 全命中时，仍可能需要执行包检查或补写 indexed 载荷。

`_build` 遇本地 path 依赖（`DepEntry.Path` 非空）时，先经 `z42.project` 的 `PathDepPlan.Resolve`（`PathDepBuild.z42`）建叶子在前的传递闭包 → 逐成员现建 + 累积 libsDirs，`_bundleExeDeps` 再把私有 path 依赖 zpkg colocate 进消费方 dist（真-stdlib 走 Z42_LIBS 不复制）。

## 基础用法
SDK 安装后 `z42c` 直接可用；dev 树下经 VM 运行 driver zpkg：
```bash
z42vm <programs/z42c>/z42c.driver.zpkg -- emit-zbc <file.z42> <out.zbc>
z42vm <out.zbc> Main        # 执行产物
```
跨包 dep 解析读 `Z42_LIBS`。通常无需手动设置：z42vm 把它解析出的 libs 目录（`<binary>/../libs` SDK 布局 / dev flat view）回写进 `$Z42_LIBS`（见 vm-architecture.md「VM 启动流程」的 `libs_env_to_publish`）。仅当 libs 不在 VM 默认搜索路径时才显式 `Z42_LIBS=<flat>`——此时**必须是单个**目录含全部依赖（见 self-hosting.md 的 Z42_LIBS 单目录陷阱）。

## 如何测试验证
```bash
./xtask test compiler       # z42c 自举不动点 + [Test] 单元 + e2e（含 tests/fixtures/cli 的命令行夹具）
./xtask test compiler incremental    # 增量 == 全量 逐字节对账 + 计时（增量编译的硬验收）
```

## 关联文档
- 增量编译 / 项目模型：[z42-toml.md](../../../docs/reference/src/toolchain/z42-toml.md)、[project-model.md](../../../docs/internals/src/compiler/project-model.md)
- 自举：[self-hosting.md](../../../docs/internals/src/compiler/self-hosting.md)

## 核心文件
| 文件 | 职责 |
|------|------|
| `src/Main.z42` | `void Main()`：拦截内部 `--package-worker` 协议与 `-V`/`--version`，将命令路由交由声明式 `DriverCommand.Invoke(argv)` |
| `src/Commands/DriverCommand.z42` | 顶层 `DriverCommand` 与 `DumpCommand` 子命令树（`keywords` / `tokens` / `ast` / `doc` / `bound` / `ir`） |
| `src/Commands/BuildCommand.z42` | `BuildCommand`（`z42c build`）：声明式选项与目标参数绑定、`ManifestLocator` 定位，分派至单工程 `_buildWithLayout` 或 `_buildWorkspace` |
| `src/Commands/SingleFileCommand.z42` | `EmitZbcCommand`（`z42c emit-zbc`）与 `EmitZbcBatchCommand`（`z42c emit-zbc-batch`），以及与 `dump ir` 共用的单文件编译管线 |
| `src/Workspace/WorkspaceBuild.z42` | workspace 构建编排（`_buildWorkspace*` / `_findWorkspaceToml`）：按 `[workspace.build].output_dir` 展开成员布局，成员产物落各自 dist，兄弟解析扫全成员 dist + Z42_LIBS |
| `src/Workspace/WorkspaceWorker.z42` / `src/Workspace/WorkspaceWorkerPlan.z42` | 显式图 worker 启动、输出回放、已规划成员与依赖边的临时快照 |
| `src/Dependencies/ExeDeps.z42` | exe 产物的兄弟包依赖 bundling（`_bundleExeDeps`）：非框架依赖的已构建 zpkg（+ `.zsym`）复制进 exe dist |
| `src/Build/BuildCache.z42` | CLI 缓存路径与日志；委托 pipeline 的共享持久化实现 |
| `src/Diagnostics/BuildLog.z42` | 进度行开关（`--quiet` 抑制 `cached:` / `wrote ->` / `cache ->`；诊断不受影响）|
| `src/Dependencies/PathDepBuild.z42` | path 依赖闭包代建（`_buildPathDepClosure`）：`PathDepPlan.Resolve` 叶子在前的闭包 → 逐个 `_build` + 累积 libsDirs，结果经 `PathClosureOut` 回给调用方 |
| `src/Packaging/IndexedDist.z42` | indexed dist 投影：散装 zbc 原样落盘（字节相等不触碰→最小 patch）+ FILE 主文件 + 孤儿清理 |
| `src/Packaging/PackageReplay.z42` | 核对实际 lint 配置、源码、依赖与产物，确认文件快照可以完整回放诊断 |
| `src/Build/BuildPaths.z42` | pack 模式守卫（`_distModeMatches`：packed↔indexed 切换使 preserved 失效）+ handler 指纹 + 可复现 build_id；dist/cache 目录解析在 z42.project `BuildLayout` |
| `src/Deployment/RuntimeConfigSidecar.z42` | exe 部署收尾与 `dist/<name>.runtimeconfig.toml` 侧车委派（实际写出由 `z42c.pipeline` 的 `RuntimeConfigSidecar` 承载）|
| `../z42c.pipeline/src/Incremental/IncrementalCompilation.z42` | 验证并恢复文件级缓存。同目录的 `IncrementalCacheWriter.z42` 统一写 IR/meta。driver 保留 dist 布局与呈现策略 |
| `../z42c.pipeline/src/Incremental/SurfaceHash.z42` | 计算名字级声明面指纹，保留会特化到消费方的泛型体 |
| `tests/fixtures/cli/` | `z42c` 命令行与构建行为夹具：每个子目录一个最小工程（或 workspace / 几个互相依赖的工程）+ `expect.toml`（单步或 `[[step]]` 多步：构建 / 跑产物 / 拷贝；断言退出码、输出、产物有无与字节对照），由 `xtask test compiler` 跑（格式见该目录 README） |

## 依赖关系
`z42c.syntax` / `z42c.semantics` / `z42c.emission` / `z42c.optimization` / `z42c.core` / `z42c.pipeline`（编译实现）、`z42.package`（IR + zbc/zpkg 读写）、`z42.project`（清单模型）、`z42.io`、`z42.toml`（运行配置侧车序列化）、`z42.text`（旋钮名最近邻建议）、`z42.crypto`（indexed 散装 zbc 内容 hash）。
