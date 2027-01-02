# z42-jit — 纯 C ABI Cranelift JIT 优化执行引擎组件

## 职责

crate 类型：component（纯 C ABI，Tier 2）。通过 `z42-abi` 的 `OptimizingEngineApi`（v1）为 `z42` Core 提供完整的 Cranelift JIT 优化执行引擎，并在桌面 SDK 宿主上通过 `feature = "aot-compiler"` 额外暴露无状态 `AotCompilerApi`；生产依赖仅包含 Tier 0（`z42-abi`、`z42-rs` `native-rt`）与目标门控的 `cranelift-*`，不依赖 `z42` Core 或 `z42-zpkg`。

本 crate 拥有全部 Cranelift IR 翻译器（`translate/`、`imports.rs`、`rodata.rs`）、每 VM JIT 运行时（`JitRuntime`、无锁分段函数槽位表 `SparseSegTable`、分层与 OSR 调度）、在线 `LazyCompiler`（`JITModule` + Linux 双映射紧凑代码页分配器 `code_slab.rs`）以及桌面 SDK 宿主离线 `aot_compiler.rs`（`cranelift-object`），并复用 `z42-rs`（`native-rt`）的原生帧、`ref_args`（带 `ref` 实参调用的 `CopyIn`/`WriteBack` 与直接挂起回退）、IC 描述符与 103 项单态化 `jit_*` helper。热路径纯标量语义直接内联执行 `z42_rs::engine::scalar`，堆/对象/数组/结构体/帧/派发等 VM 原语通过 `ServiceLocator` 获取的 6 张无状态 C ABI 域服务表调用 Core。

## 功能索引

同一 library target 产出 rlib 和 cdylib，仅导出一个 C 入口符号 `z42_jit_init`（`build_id = CABI_COMPONENT_BUILD_ID`）。静态宿主显式链接 rlib 并通过 `host` 登记；动态包通过 `host` 加载 `cdylib`，无需共享 Rust `libstd` 或同构建 `libz42` Rust ABI。

- `src/component.rs`：导出 `z42_jit_init`、`OptimizingEngineApi` 以及（`feature = "aot-compiler"` 时）无状态 `AotCompilerApi`。
- `src/runtime/`：每 VM `JitRuntime`（实现 `z42_rs::engine::native::NativeEngineRuntime`）、分段无锁槽位表 `SparseSegTable`、后台 Tier-2（`opt_level = "speed"`）优化编译线程 `Tier2Worker` 与 `ServiceBundle` 布局校验。
- `src/translate/` / `src/imports.rs` / `src/rodata.rs`：`IrFunction` → Cranelift IR 全指令集翻译、2C 标量提升、循环外提、BCE 与离线 `.rodata` 常量池去重。
- `src/compiler.rs` / `src/code_slab.rs` / `src/aot_compiler.rs`：按优化级别参数化的 `LazyCompiler`、Linux 双映射（`memfd_create` RW/RX）紧凑代码页分配器，以及桌面 SDK 宿主跨目标 `cranelift-object` 离线 AOT 编译器。

## 基础用法

静态宿主链接本库并登记 `z42_jit::component::z42_jit_init`；动态宿主在运行时加载 `libz42_jit.{so,dylib,dll}` 并经 `components::api` 绑定 `ExecutionRole::Optimizing`。仅 x86_64/aarch64（桌面、Android、iOS Simulator）编译 Cranelift。

## 如何测试验证

独立引擎与编译器单测：

```bash
cargo test --manifest-path src/runtime/Cargo.toml -p z42-jit
```

Linux 上可单独运行 `cargo test --manifest-path src/runtime/Cargo.toml -p z42-jit --lib observe_body_pages_across_compiler_drop -- --ignored --nocapture --test-threads=1`。
该测试记录普通函数与 OSR 入口的机器码长度，对两个编译器的代码所在页去重，并在依次销毁编译器后核对这些地址的可执行映射。
范围仅限代码覆盖的页，不能用来推算 RSS 或整个后端的预留空间。

端到端 JIT 执行、白盒回归测试与架构门禁位于 `src/runtime/tests/`（含 `engine_components_static.rs`、`engine_components.rs`、`architecture.rs`）；`tests/architecture.rs` 锁定本 crate 保持在 `CABI_BACKENDS` 中，禁止任何对 `z42` Core 的生产依赖。

## 关联文档

- [Runtime crate 依赖约定](../README.md#依赖关系)
- [组件化运行时](../../../../docs/internals/src/runtime/componentized-runtime.md)
- [宿主规范](../../src/host/README.md)

## 核心文件

`src/component.rs` 提供 `OptimizingEngineApi` 与宿主 `AotCompilerApi` 纯 C ABI 入口，`src/runtime/` 实现每 VM `JitRuntime` 与分层槽位表，`src/translate/` 承载 Cranelift 翻译器，`src/compiler.rs` 与 `src/aot_compiler.rs` 分别驱动在线 JIT 与离线 AOT 对象编译。
