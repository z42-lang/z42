# z42.build

## 职责
z42 项目「编译 → 发布」管线的**框架库**（全 z42 实现）。编译/REPL 契约由 [`z42c.pipeline`](../z42c.pipeline) 提供。本库提供：固定的相位流程引擎、
传给各相位的 `IPipelineContext` 契约、以及 workload 与项目 `build/` 脚本继承扩展的
基类（`WorkloadBase` / `BuildHooks`）。

**不做**：平台相关实现 —— 那住在各 workload 的 `*.workload.zbin`
（见 `src/toolchain/workload/`），通过 `: WorkloadBase` 子类提供。

## 功能索引

[构建管线](src/BuildStages/)、[调度](src/Scheduling/) 和 [部署](src/Deployment/) 共享 [构建模型](src/Model/)。

- `BuildPipeline.Run(ctx)` —— 由编排器（`z42b`）/ driver 构造（注入 Compiler/Hooks/Workload）后调用
- `ICompiler` —— 编译抽象；默认直接构造编译器实现，也可显式替换（接口在 `z42c.pipeline`），Compile 相位 in-process 调用
- `WorkloadBase` / `BuildHooks` —— workload 与项目的继承扩展点
- `IPipelineContext` —— 相位与外界交互的唯一契约
- `DeploymentCopies.Validate()` —— 只读检查计划源文件内容及其他项目归属冲突；不创建输出目录，不替代 Apply 写入时的复检。
- `DeploymentCopies.AddRewrite()` —— 保存重写结果快照，按原始输入复检源文件，按新内容维护部署回执。
- `DeploymentCopies` —— 按路径、内容指纹及项目归属同步复制文件，保留外部修改和其他项目使用的文件；同一归属记录空间中不同项目的同路径内容冲突会在写入前拒绝
- `Blake3Memo` —— 以原生 Murmur3-128 为键记住文件字节的 BLAKE3-128（部署收据 / 选择记录 / indexed 主文件要的摘要）；可落进缓存目录（`blake3-memo.key`），读回校验不经它
- `PackageScheduler` / `PackageWorker` —— 显式图的有界隔离进程运行器与确定日志收尾

## 设计要点（三层继承链）
```
项目 build/        ──►  workload 平台实现       ──►  z42.build 基类
class iOSBuild         class iOSWorkload            class WorkloadBase
  : iOSWorkload          : WorkloadBase               (no-op 默认)
  override + base.X()     override 平台逻辑            扩展点契约
```
- 继承 / 重载 / hook 全归一到 `override` + `base.M(ctx)`（z42 原生 OOP，**不需反射**）。
- 编译器默认静态绑定；项目 hook 则由 builder 从声明的插件中加载并组合，见 [z42b](../../../docs/internals/src/toolchain/z42b.md)。
- **编译走 in-process 共享实现**（`ICompiler`）：Compile 头相位不 fork `z42c` 子进程，
  而是经 `BuildPipeline.Compiler` 在进程内调用 `Z42cCompiler`——与独立 `z42c.driver` CLI **同一份实现**。
  `ICompiler` 与实现均由 `z42c.pipeline` 提供；`z42.build → z42c.pipeline` 是静态依赖，
  pipeline 不反向依赖构建框架。宿主可显式替换 `BuildPipeline.Compiler`。

## 如何测试验证
单测工程是 `tests/deployment/`（`xtask test compiler` 逐成员跑带清单的 `tests/<unit>/`）。
`deployment_copies_tests.z42` 覆盖部署文件的归属、路径检查、失败重试及共享目录内的异内容覆盖冲突；
`runtime_deployment_tests.z42` 覆盖运行期选择记录的读回校验；`blake3_memo_tests.z42` 覆盖内容哈希记忆的复用、落盘与损坏处理。
`package_scheduler_tests.z42` 覆盖进程预算、共享节点一次执行、失败阻断和启动失败收尾；`ICompiler` 的实现由 `z42c.pipeline` 的测试覆盖。
`benches/deployment_verification_bench.z42` 是无改动部署校验的基准（带 / 不带 `Blake3Memo` 两条，`xtask bench stdlib`）。
```bash
./xtask build compiler        # 编译器域全部包（含本库）
./xtask test compiler         # z42c 自举不动点 + smoke
./xtask test stdlib z42.build  # 进程运行器回归
```

## 关联文档
- 设计 / 机制：[z42b.md](../../../docs/internals/src/toolchain/z42b.md)、[self-hosting.md](../../../docs/internals/src/compiler/self-hosting.md)
- 编排器：[`src/toolchain/builder/`](../../toolchain/builder/README.md)

## 待办
- `IPipelineContext` 的 Sign / Archive / Hash / ProbeVersion / Download 对应的原生 builtin（toolchain 侧 Rust 实现）；`PipelineContext` 的 Exec 与平台原语仍为 extern / stub

## 核心文件
| 文件 | 职责 |
|------|------|
| `src/Deployment/DeploymentCopies.z42` | 驱动与发布器共用的复制计划、原子记录与失效文件清理 |
| `src/Model/Blake3Memo.z42` | 文件字节的 BLAKE3-128 记忆（原生 Murmur3-128 为键）；`Open(cacheDir)` 落盘复用，`Ephemeral()` 只在进程内有效 |
| `src/BuildPipeline.z42` | 管线驱动 —— **流程**：八相位顺序，head（z42.build 拥有）+ tail（workload 拥有） |
| `src/BuildStages/WorkloadBase.z42` | 平台尾相位扩展点（Preflight/Configure/GenerateProject/NativeBuild/Package） |
| `src/BuildStages/BuildHooks.z42` | 平台无关头相位 hook 扩展点（Before/After × Compile/Trim/Assets）+ `ProvideNative`（专用窄相位：产本包私有 native 库） |
| `src/BuildStages/IPipelineContext.z42` | **相位上下文契约**：项目模型 + 能力受限 fs + exec + 日志 + 产物登记 + 平台原语 + preflight 原语 |
| `src/BuildStages/PipelineContext.z42` | `IPipelineContext` 的 SDK 实现（骨架）—— 受限 fs / exec / 平台原语 / 产物登记的落地点。编排器构造它注入 ctx。**归属本库** |
| `src/BuildStages/BuildLog.z42` | 构建进度输出去向开关（进程级，进度走 stderr 以保 `--format json` 的 stdout 纯净） |
| `src/Model/Models.z42` | 管线运行期记录（Target/Dirs/Inputs/Output/ExecResult；项目模型在 z42.project） |
| `src/Model/BuildKinds.z42` | 常量：TargetFamily / BuildMode / Phase（用 const，避开 enum） |

## 依赖关系
- 依赖 `z42.project`（项目清单模型 ProjectInfo / ProjectManifest / PlatformSet + typed 平台配置，path 依赖）、`z42.core`、`z42.io`、`z42.crypto`、`z42.encoding`、`z42.threading`
- **被依赖**：编排器 `z42b`（`src/toolchain/builder/`）与各 workload appbuilder。

本库静态依赖 `z42c.pipeline`，`BuildPipeline.Compiler` 默认构造 `Z42cCompiler`；属性仍接受自定义 `ICompiler`。契约与编译实现同包，pipeline 不依赖本库的编排实现。使用 build 框架的 hook / workload 也须装配编译器后端闭包。

`src/Deployment/RuntimeDeployment.z42` records complete per-application managed runtime selection separately from copy ownership, including empty and in-place sets.
