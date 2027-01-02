# Summary

[前言 · 系统总览](README.md)

---

# 系统与设计决策

- [设计哲学](philosophy.md)
- [语言特性的决策台账](features.md)

# 编译器

- [概览](compiler/README.md)
- [架构总览](compiler/architecture.md)
- [源代码编译流程](compiler/source-compile.md)

# 编译器 · 前端与绑定

- [语法开关与解析规则表](compiler/syntax-customization.md)
- [Binder 层次](compiler/binder-hierarchy.md)
- [名称绑定、作用域与符号冲突](compiler/name-binding.md)
- [调用绑定、重载与派发键](compiler/call-binding.md)
- [访问权限强制](compiler/access-control.md)
- [构造器继承与隐式 base()](compiler/ctor-inheritance.md)
- [类型转换的实现](compiler/conversions.md)
- [Attribute 的编译期管线](compiler/attribute-pipeline.md)
- [泛型的实现](compiler/generics.md)
  - [泛型类型实参推断](compiler/generic-inference.md)
  - [泛型约束的解析与校验](compiler/constraint-checking.md)
  - [泛型体特化与实例布局](compiler/generic-specialization.md)
- [从绑定树到 IR 的降级规则](compiler/ir-lowering.md)
- [错误码体系：分段与新增流程](compiler/error-codes.md)

# 编译器 · 工程、跨包与增量

- [工程模型、依赖解析与工作区编译](compiler/project-model.md)
  - [跨包符号导入](compiler/imported-symbols.md)
  - [编译器缓存身份](compiler/compiler-fingerprint.md)

# 编译器 · 自举与扩展

- [内建扩展、生成器与分析器](compiler/compiler-extensions.md)
- [自举与种子](compiler/self-hosting.md)
- [扩展语言与 IR](compiler/extending-language.md)

# 编译器 · 后续设计

- [元编程 / 宏：quote·splice·derive](compiler/metaprogramming.md)
- [脚本化 charter](compiler/scripting-charter.md)

# 运行时 · 架构与宿主

- [概览](runtime/README.md)
- [VM 总体架构](runtime/vm-architecture.md)
- [组件化运行时](runtime/componentized-runtime.md)
  - [运行时模块边界](runtime/module-boundaries.md)
- [嵌入宿主](runtime/embedding.md)

# 运行时 · 执行

- [执行模型](runtime/execution-model.md)
- [解释器 / JIT 标量语义单一真相源](runtime/interp-jit-semantics.md)
- [方法派发、JIT 桥接与内建调用](runtime/dispatch-and-jit-bridge.md)
- [JIT 惰性逐函数编译](runtime/jit.md)
  - [JIT 后端（Cranelift）](runtime/jit-design.md)
  - [JIT 分层与 OSR](runtime/jit-tiering.md)
  - [JIT 内联与操作快路径](runtime/jit-inlining.md)
  - [JIT 寄存器访问与标量驻留](runtime/jit-registers.md)
- [AOT 离线编译与运行时装载](runtime/aot.md)
- [优化管线](runtime/optimization-pipeline.md)
  - [逃逸分析与栈上分配](runtime/escape-analysis.md)
  - [超级指令融合](runtime/superinstr-fusion.md)
  - [内联缓存（PIC）：一条 entry 一个原子量](runtime/inline-cache-publication.md)
- [加载期可用性折叠](runtime/availability-folding.md)

# 运行时 · 内存与 GC

- [GC 子系统与 safepoint 协议](runtime/gc.md)
  - [GC 堆布局、分配与引用](runtime/gc-heap.md)
  - [GC 写屏障与记忆集](runtime/gc-barriers.md)
  - [GC 验证与停顿诊断](runtime/gc-verification.md)
  - [增量 major：SATB 屏障](runtime/gc-incremental-major.md)
  - [GC TLAB：线程本地分配](runtime/gc-tlab.md)
  - [GC 调参与诊断旋钮](runtime/gc-tuning.md)
  - [分代 GC 触发策略、记忆集与闸门设计](runtime/gc-generational-policy.md)
  - [GC 句柄表（Std.GCHandle）](runtime/gc-handle.md)
  - [堆保留诊断（whyRetained）](runtime/heap-diagnostics.md)
- [原生代码与 GC 的协作约定](runtime/native-gc-contract.md)

# 运行时 · 对象与类型

- [对象与值的表示 ABI](runtime/object-abi.md)
  - [对象协议的派发](runtime/object-protocol-dispatch.md)
- [struct 值语义](runtime/struct-value-semantics.md)
- [委托与事件的实现](runtime/delegates-events.md)
- [反射 Type 身份](runtime/reflection-type-identity.md)
- [静态构造函数的按类型初始化](runtime/static-ctor-init.md)
- [缺符号不再静默](runtime/missing-symbol.md)

# 运行时 · 加载与配置

- [LazyLoader：zpkg 依赖懒加载与命名空间解析](runtime/lazy-loader.md)
- [包装配与程序集身份](runtime/merge-retirement.md)
- [程序集加载流程与 AssemblyLoadContext](runtime/load-context.md)
- [运行时设置的实现](runtime/runtime-settings.md)

# 运行时 · 并发

- [同步原语](runtime/sync-primitives.md)
- [并发与异步执行](runtime/concurrency.md)
- [socket：Close 打断阻塞调用](runtime/accept-interruptible.md)

# 运行时 · 原生互操作

- [native ABI（三层架构与注册/调用路径）](runtime/native-abi.md)
  - [原生模块注册与调用](runtime/native-extensions.md)
    - [Compression 原生模块](runtime/native-ext-loader.md)
  - [Native 库的布局与解析](runtime/native-libraries.md)

# 运行时 · 平台

- [PAL 平台抽象层](runtime/pal.md)
- [跨平台](runtime/cross-platform.md)
  - [平台识别的脚本表面（Std.Platform）](runtime/stdlib-platform.md)

# 运行时 · 诊断

- [诊断与性能分析](runtime/diagnostics.md)

# 运行时 · 后续设计

- [引擎内分层、deopt 与代码回收](runtime/tiered-execution.md)
- [hot-reload](runtime/hot-reload.md)
- [safepoint 泛化](runtime/safepoint-design.md)
- [IR intrinsic 特化](runtime/ir-specialization-design.md)
- [诊断事件模型](runtime/diagnostics-design.md)
- [加载上下文设计、依赖绑定与卸载](runtime/load-context-design.md)
- [程序集绑定与调用设计](runtime/load-context-binding.md)

# 产物格式

- [概览](formats/README.md)
- [zbc 字节码格式](formats/zbc.md)
- [zpkg 包格式](formats/zpkg.md)
- [IR 指令集](formats/ir.md)

# 标准库

- [概览](stdlib/README.md)
- [三层架构](stdlib/architecture.md)
- [包划分与 interop 归属](stdlib/organization.md)
- [API 准则](stdlib/api-guidelines.md)
- [JSON serde 的反射底座](stdlib/json-serde.md)

# 工具链

- [概览](toolchain/README.md)

# 工具链 · 构建与分发

- [z42b 构建编排器](toolchain/z42b.md)
- [launcher（`z42` 命令的分派层）](toolchain/launcher.md)
- [部署形态模型](toolchain/deployment-model.md)
- [`z42 export` 的工程生成](toolchain/export.md)
- [平台 export 与 publish 的动词模型](toolchain/platform-export.md)
- [workload 分发](toolchain/workload-distribution.md)
- [平台嵌入契约（跨平台 facade）](toolchain/platform-contract.md)

# 工具链 · 交互

- [REPL](toolchain/repl.md)
- [编辑器集成](toolchain/editor-integration.md)
- [文档索引与 `z42 doc`](toolchain/doc.md)

# 测试体系

- [概览](testing/README.md)
- [测试框架与 runner](testing/framework.md)
- [跨平台测试](testing/cross-platform.md)
- [嵌入式 app 运行](testing/embedded-app-run.md)
- [执行 profile 矩阵](testing/exec-profile-matrix.md)

# 开发基础设施

- [概览](devinfra/README.md)

# 开发基础设施 · 上手

- [开发环境准备](devinfra/dev-setup.md)
- [xtask（自举 dev CLI）](devinfra/xtask.md)
- [本仓命名与目录约定](devinfra/repo-conventions.md)

# 开发基础设施 · 构建

- [构建编排](devinfra/build.md)
- [平台构建](devinfra/build-platforms.md)
- [产物目录布局](devinfra/artifacts-layout.md)

# 开发基础设施 · 测试与门禁

- [怎么跑测试](devinfra/testing.md)
- [测试用例组织规范](devinfra/test-layout.md)
- [学习手册示例与会话脚本](devinfra/learn-examples.md)
- [声明式夹具（expect.toml）](devinfra/fixture-harness.md)
- [GREEN gate](devinfra/test-gate.md)
- [测试流水线（两层模型）](devinfra/test-pipeline.md)
- [性能基准与回归门禁](devinfra/benchmarking.md)
- [CI 拓扑](devinfra/ci.md)
- [按改动规划流程](devinfra/flows.md)
- [格式 bump 期的本地验证](devinfra/format-bump.md)

# 开发基础设施 · 发布

- [打包引擎](devinfra/packaging.md)
- [发版流程](devinfra/release.md)

# 开发基础设施 · 排查

- [调试手法](devinfra/debugging.md)
