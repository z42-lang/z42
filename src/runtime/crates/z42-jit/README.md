# z42-jit — 纯 C ABI Cranelift JIT 编译器组件

## 职责

crate 类型：component（纯 C ABI，Tier 2）。通过 `z42-abi` 的 `JitCompilerApi`（v2，要求检查 `jit_as_cast_checked` 的返回状态，Core 与组件需配套更新）、`JitVmLayout`、`JitSymbolSpan` 与 `JitFunctionIr` 为 `z42` Core 提供按需 Cranelift 机器码编译服务；生产依赖仅包含 `z42-abi` 与目标门控的 `cranelift-*`，不依赖 `z42` Core 或 `z42-zpkg`。

运行时帧、helper、tier/OSR 调度与 IR 降级桥归属 Core `components::jit_rt`，本 crate 的 `client` 特性提供编译器句柄、分层阈值、入口发布和回退策略，仅需 `z42-abi`。独立构建的 `jit` 特性负责机器码生成。

## 功能索引

默认产出 rlib。在 src/runtime 下执行 `cargo z42-jit` 生成编译器 cdylib，仅导出一个 C 入口符号 `z42_jit_init`（`build_id = CABI_COMPONENT_BUILD_ID`）。静态宿主显式链接 rlib 并通过 `host` 登记；动态包通过 `host` 加载 `cdylib`，无需共享 Rust `libstd` 或同构建 `libz42` Rust ABI。

- `src/client/` 管理编译请求和入口，不依赖 Core。
- `src/component.rs`：导出 `z42_jit_init` 与 `JitCompilerApi`（`create` / `compile_function` / `destroy`）。
- `src/compiler.rs`：每 VM `LazyCompiler`，管理 `JITModule`、helper 符号绑定与函数/OSR 编译。
- `src/imports.rs`：将 Core 提供的 `JitSymbolSpan` 绑定进 `JITBuilder` 并声明 Cranelift 导入签名。
- `src/translate/`：消费 `z42_abi::jit_ir::JitFunctionIr` 与 `JitVmLayout` 的纯 Cranelift 翻译器。

## 基础用法

静态宿主链接本库并登记 `z42_jit::component::z42_jit_init`；动态宿主在运行时加载 `libz42_jit.{so,dylib,dll}` 并经 `components::api` 绑定 `ExecutionRole::Optimizing`。仅 x86_64/aarch64（桌面、Android、iOS Simulator）编译 Cranelift。

## 如何测试验证

独立编译器单测：

```bash
cargo test --manifest-path src/runtime/Cargo.toml -p z42-jit
```

Linux 上可单独运行 `cargo test --manifest-path src/runtime/Cargo.toml -p z42-jit --lib observe_body_pages_across_compiler_drop -- --ignored --nocapture --test-threads=1`。
该测试记录普通函数与 OSR 入口的机器码长度，对两个编译器的代码所在页去重，并在依次销毁编译器后核对这些地址的可执行映射。
范围仅限代码覆盖的页，不能用来推算 RSS 或整个后端的预留空间。

完整端到端 JIT 执行与白盒回归测试位于 Core `components::jit_rt::tests` 与 `tests/engine_components_static.rs`；架构门禁 `tests/architecture.rs` 锁定本 crate 保持在 `CABI_BACKENDS` 中，禁止任何对 `z42` Core 的生产依赖。

## 关联文档

- [Runtime crate 依赖约定](../README.md#依赖关系)
- [组件化运行时](../../../../docs/internals/src/runtime/componentized-runtime.md)
- [宿主规范](../../src/host/README.md)

## 核心文件

`src/component.rs` 提供 `JitCompilerApi` 纯 C ABI 入口，`src/compiler.rs` 与 `src/translate/` 实现 Cranelift 编译与 IR 翻译。
