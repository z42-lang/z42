# z42-jit — 纯 C ABI Cranelift JIT 编译器组件

## 职责

独立编译器通过 `z42-abi` 的 `JitCompilerApi`（v2）、`JitVmLayout`、`JitSymbolSpan` 与 `JitFunctionIr` 提供按需编译。启用 `jit` 时使用 Cranelift，编译器与 Core 需配套更新。

同一 crate 的 `client` 特性管理原生帧、入口调用、编译器句柄、分层阈值、OSR 缓存和回退策略。[指令转换](src/client/lowering.rs) 通过 Linkage 接口读取宿主元数据。客户端依赖 `z42-abi`、`z42-zpkg` 和 `anyhow`，不依赖 Core 或 Cranelift。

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

完整端到端 JIT 执行与白盒回归测试位于 Core `components::bindings::tests` 与 `tests/engine_components_static.rs`；架构门禁 `tests/architecture.rs` 锁定本 crate 保持在 `CABI_BACKENDS` 中，禁止任何对 `z42` Core 的生产依赖。

## 关联文档

- [Runtime crate 依赖约定](../README.md#依赖关系)
- [组件化运行时](../../../../docs/internals/src/runtime/componentized-runtime.md)
- [宿主规范](../../src/host/README.md)

## 核心文件

`src/component.rs` 提供 `JitCompilerApi` 纯 C ABI 入口，`src/compiler.rs` 与 `src/translate/` 实现 Cranelift 编译与 IR 翻译。
