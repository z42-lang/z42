# 运行时

z42vm —— Rust 写的虚拟机：加载 `.zbin`、执行字节码、管理内存。

> 想知道**怎么调**运行时旋钮（`--set` / `Z42_GC_*`）→ [语言参考](https://z42-lang.github.io/z42/reference/)。
> 本部分只回答「怎么实现的、为什么这样、在哪改」。

代码在 `src/runtime/`（crate `z42`）；产物格式见[产物格式](../formats/index.md)。

## 从哪读起

1. [VM 总体架构](vm-architecture.md) —— 全景
2. [组件化运行时](componentized-runtime.md) —— 基线、JIT、可选组件和宿主如何装配
3. [执行模型](execution-model.md) —— 解释器与 JIT 的运行方式
4. [GC 子系统与 safepoint 协议](gc.md) —— 对象生命周期与线程协作

## 按主题

| 主题 | 页 |
|---|---|
| **执行** | [执行模型](execution-model.md) · [方法派发、JIT 桥接与内建调用](dispatch-and-jit-bridge.md) · [JIT 后端（Cranelift）](jit-design.md) · [JIT 惰性逐函数编译](jit.md) · [AOT 离线编译与运行时装载](aot.md) · [解释器/JIT 语义单一真相源](interp-jit-semantics.md) · [超级指令融合](superinstr-fusion.md) · [优化管线](optimization-pipeline.md) · [加载期可用性折叠](availability-folding.md) · [内联缓存（PIC）](inline-cache-publication.md) |
| **JIT 专题** | [分层与 OSR](jit-tiering.md) · [内联与操作快路径](jit-inlining.md) · [寄存器访问与标量驻留](jit-registers.md) |
| **内存与 GC** | [GC 子系统与 safepoint 协议](gc.md) · [GC 调参与诊断旋钮](gc-tuning.md) · [分代 GC 触发策略、记忆集与闸门设计](gc-generational-policy.md) · [TLAB 线程本地分配](gc-tlab.md) · [增量 major：SATB 屏障](gc-incremental-major.md) · [原生代码与 GC 的协作约定](native-gc-contract.md) · [逃逸分析与栈上分配](escape-analysis.md) · [堆保留诊断](heap-diagnostics.md) |
| **GC 专题** | [堆布局、分配与引用](gc-heap.md) · [写屏障与记忆集](gc-barriers.md) · [验证与停顿诊断](gc-verification.md) |
| **对象与类型** | [委托与事件的实现](delegates-events.md) · [struct 值语义](struct-value-semantics.md) · [反射 Type 身份](reflection-type-identity.md) · [静态构造函数初始化](static-ctor-init.md) · [缺符号不再静默](missing-symbol.md) · [对象协议的派发](object-protocol-dispatch.md) · [GC 句柄表](gc-handle.md) |
| **加载与配置** | [包装配与程序集身份](merge-retirement.md) · [LazyLoader 依赖懒加载](lazy-loader.md) · [加载上下文](load-context.md) · [运行时设置的实现](runtime-settings.md) |
| **并发** | [同步原语](sync-primitives.md) · [并发与 async](concurrency.md) |
| **原生互操作** | [native ABI](native-abi.md) · [原生模块注册与调用](native-extensions.md) · [Compression 原生模块](native-ext-loader.md) · [Native 库布局与解析](native-libraries.md) |
| **平台** | [PAL 平台抽象层](pal.md) · [跨平台](cross-platform.md) · [平台识别的脚本表面](stdlib-platform.md) · [嵌入宿主](embedding.md) · [socket：Close 打断阻塞调用](accept-interruptible.md) |
| **诊断** | [诊断与性能分析](diagnostics.md) |

## 后续设计

这些页说明目标机制及其实施边界。

[引擎内分层、deopt 与代码回收](tiered-execution.md) ·
[热重载](hot-reload.md) · [safepoint 泛化](safepoint-design.md) · [诊断事件模型](diagnostics-design.md) ·
[加载上下文强制清理](load-context-design.md) · [IR intrinsic 特化](ir-specialization-design.md)

## 依赖与参考实现

Rust 侧的第三方依赖与候选库。「状态」只标已采用的；其余是调研结论，引入前仍要评估并在 `Cargo.toml` 注明用途。

| 用途 | 推荐库 | 状态 | 说明 |
|------|--------|------|------|
| JIT / AOT 代码生成 | `cranelift-*`（`cranelift-jit` / `cranelift-object`） | ✅ 已用 | `z42-jit` 承担在线 JIT 与桌面 SDK 宿主离线 AOT 编译，`z42-aot` 为零 Cranelift 纯运行时 |
| 内容哈希 | `blake3` | ✅ 已用 | `.zbc` / `.zpkg` 内容摘要与 AOT 镜像一致性校验 |
| 解析辅助（调试格式） | `nom` 或 `winnow` | 调研 | 文本 IR（`.zasm`）解析 |
| GC（未来沙盒模式） | `gc-arena` | 调研 | arena 式 GC，可选引入 |
| 并发运行时 | `tokio` | 调研 | async VM task 调度 |
| 性能剖析 | `pprof-rs` | 调研 | 火焰图 |
| 文件监听 | `notify` | 调研 | 热更新文件系统事件，跨平台，支持 debounce |

动手实现某个子系统前先看的参考项目：

| 子系统 | 参考项目 |
|--------|---------|
| 解释器结构 | CPython（ceval.c）、wren、lua 5.4 |
| SSA / IR 设计 | LLVM IR、Cranelift CLIF、QBE |
| 类型推导 | OCaml 编译器、Hindley-Milner 论文实现 |
| JIT 流水线 | LuaJIT、V8 Maglev、JavaScriptCore |
| 模式匹配编译 | `rustc_mir_build`、MLton |
