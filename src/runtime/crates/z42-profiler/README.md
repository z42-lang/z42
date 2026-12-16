# z42-profiler

## 职责

crate 类型：纯 C ABI VM component（仅依赖 Tier 0 `z42-abi`，生产代码零 `z42` Core 与零外部 crate 依赖）。VM 经内部 `components::api` 按需装配并通过 `ProfilerApi` v4 纯 C ABI 能力表接入；可选性不改变其 VM 能力组件身份。

独立 CPU 采样与堆分析组件，拥有采样线程、栈聚合、堆摘要、V8 快照构建/序列化和保留图算法。Core 侧 `components/profiler_cabi.rs` 负责在暂停期内遍历 `PausedHeap` 与线程帧栈，并将节点/边/根/栈名通过纯 C ABI 喂给本组件。

断点、异常栈与 CPU 采样在执行线程上按挂起深度拼回异步父帧。采样按当前任务 ID 增加 `[task N]` 外层标签，线程入口保持原有格式。采样与停点都不把托管对象引用交给工具。

## 功能索引

| 入口 | 职责 |
|---|---|
| `src/profiler/component.rs` | 静态和动态共用的纯 C ABI 组件工厂（`CABI_COMPONENT_BUILD_ID` + `ProfilerApi` v4） |
| `src/profiler/cpu.rs` | CPU 采样器、栈聚合及 folded / trace 输出 |
| `src/profiler/heap/` | 堆摘要、V8 图构建器与流式序列化、反向保留图算法 |

独立实现仅通过 `z42-abi::component` 使用描述符与纯 C ABI 能力表（由 `CABI_COMPONENT_BUILD_ID` + `InterfaceSpec` 版本与尺寸校验），不依赖 `z42` Core 或共享核心 Rust 布局。

## 基础用法

宿主仅依赖 `z42::host`。动态包按需发现本组件；静态宿主链接本库并登记 `PROFILER_COMPONENT` 与 `z42_profiler_init`。未使用分析功能时不创建实现状态；开启 CPU 采样时执行前装配，堆分析首次调用时装配。缺库、禁用或接口版本不匹配均报错。

默认浏览器 WASM 不链接本库；需要堆分析时链接同批发布的 `libz42_profiler.a` 并登记工厂。浏览器目标不支持定时线程 CPU 采样。

## 如何测试验证

在 `src/runtime` 运行 `cargo test -p z42-profiler`。完整检查运行 `./xtask test`、`./xtask package sdk --verify` 与真实静态/动态 runtime 包验证。

## 关联文档

- [组件机制](../../../../docs/internals/src/runtime/componentized-runtime.md)
- [宿主门面](../../src/host/README.md)
- [采样与诊断](../../../../docs/internals/src/runtime/diagnostics.md)
