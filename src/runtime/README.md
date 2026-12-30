# z42 Runtime — Rust VM

## 职责

Tier 1 核心运行时（`z42` / `libz42`）与 Rust workspace 组合根，执行 `.zbc` / `.zpkg` 编译产物；提供共享执行语义、域服务表、分代/增量 GC、宿主 C/Rust 嵌入 API 与平台抽象层（PAL），并按需装配纯 C ABI 外部组件（基线解释器 `z42-interp`、Cranelift JIT `z42-jit`、预编译原生引擎与离线编译器 `z42-aot`、采样器 `z42-profiler`、调试器 `z42-debugger`；生产运行时不链接任何具体执行或观测组件）。不含编译器（`src/compiler/`）与标准库（`src/libraries/`）。

四层制品分级（Tier 0–4）、可见性契约（L1–L4）与跨平台链接模型统一见[组件化运行时](../../docs/internals/src/runtime/componentized-runtime.md)与[运行时模块边界](../../docs/internals/src/runtime/module-boundaries.md)。

## 功能索引

| 能力域 | 入口 / 子目录 |
|---|---|
| 进程启动与 CLI | `src/main.rs`（唯一 `z42vm` 动态加载入口）、`src/cli.rs`（Core `cli` feature 私有入口 `z42_main_v1`，含 `--mode interp\|jit\|aot` 与 `--compile-aot`） |
| VM 组合根与宿主嵌入 | `src/lib.rs`、[`src/vm/`](src/vm/README.md)（含 `aot_compile.rs`）、[`src/host/`](src/host/README.md)、[`include/`](include/README.md)（C ABI 聚合头 `z42.h`） |
| 组件门面与独立 crate | [`src/components/`](src/components/README.md)、[`crates/`](crates/README.md)（纯 C ABI 组件 `z42-interp` / `z42-jit` / `z42-aot` / `z42-profiler` / `z42-debugger`；配套 `z42-zpkg` / `z42-abi` / `z42-rs`（含内嵌 `macros/`） / `z42-codegen`；独立原生库 `z42-compression` / `z42-crypto` / `z42-repl`） |
| 共享执行、对象、元数据与加载 | [`src/exec/`](src/exec/README.md)（`ir_lower/`、`services/`、`ops/`、`call/`）、[`src/object/`](src/object/README.md)、[`src/metadata/`](src/metadata/README.md)、[`src/loader/`](src/loader/README.md) |
| GC、线程、任务、原生互操作与核心内置 | [`src/gc/`](src/gc/README.md)、[`src/threads/`](src/threads/README.md)、[`src/tasks/`](src/tasks/README.md)、[`src/interop/`](src/interop/README.md)、[`src/corelib/`](src/corelib/README.md) |
| 运行时配置、诊断与 PAL | [`src/config/`](src/config/README.md)、[`src/diagnostics/`](src/diagnostics/README.md)、[`src/pal/`](src/pal/README.md) |
| 架构不变量门禁 | `tests/architecture.rs`（根目录布局、静态分层禁止边、禁 `pub use *`、C ABI ↔ `.h` 1:1 对账） |

## 基础用法

```bash
xtask build runtime --rid host                       # 按 runtime.toml 构建宿主平台嵌入库
xtask build runtime                                  # 构建 z42vm + libz42 + 独立后端组件（release）
(cd src/runtime && cargo build --no-default-features --features interp-only)  # 仅解释器构建
```

Cargo features（默认桌面集 `cli, interp, jit, aot-compiler, native-interop, net, repl`）与平台预设（`wasm` / `ios` / `android`）详见[开发环境 · VM 的 cargo feature](../../docs/internals/src/devinfra/dev-setup.md#3-vm-的-cargo-feature)。

## 如何测试验证

```bash
(cd src/runtime && cargo test --workspace)           # 默认 Rust 测试，不含需要 z42c 预编译样例的用例
(cd src/runtime && cargo test --test architecture)   # 目录布局、分层禁止边与 C ABI 架构检查
xtask test runtime                                   # 完整 Rust 测试，含 AOT 多包端到端、原生互操作及嵌入样例
xtask test e2e                                       # VM golden 端到端（interp + jit）
```

> 在仓库根直接调 Cargo 时须带 `--config src/runtime/.cargo/config.toml`（或在 `src/runtime/` 目录内执行），否则产物不会落入 `artifacts/build/runtime/`。

## 关联文档

- 用法与规则（参考手册）：[嵌入宿主](../../docs/reference/src/embedding/README.md) · [运行时设置](../../docs/reference/src/toolchain/runtime-settings.md)
- 设计 / 机制（实现内幕）：[运行时概览](../../docs/internals/src/runtime/README.md) · [VM 总体架构](../../docs/internals/src/runtime/vm-architecture.md) · [组件化运行时](../../docs/internals/src/runtime/componentized-runtime.md) · [AOT 离线编译与运行时装载](../../docs/internals/src/runtime/aot.md) · [运行时模块边界](../../docs/internals/src/runtime/module-boundaries.md) · [产物格式](../../docs/internals/src/formats/README.md) · [打包机制](../../docs/internals/src/devinfra/packaging.md)

## 核心文件

| 路径 | 职责 |
|---|---|
| `Cargo.toml` / `.cargo/config.toml` | Rust workspace 定义、features 与统一构建输出配置 |
| [`src/README.md`](src/README.md) | Core `src/` 下各领域子目录的顶层职责边界 |
| [`crates/README.md`](crates/README.md) | Rust workspace 独立子 crate 清单与分级说明 |
| [`include/README.md`](include/README.md) | C ABI 头文件与聚合发布入口（`z42.h`） |
| `src/host/ffi.rs` | C 宿主 ABI 入口（含 `wasm32` + `static-embedding` 的 `z42_web_*` 适配入口） |
| `build.rs` | 配置 Rust 目标和 C 互操作测试库；`xtask test runtime` 在 Cargo 前用同一 Release 宿主编译 AOT、原生互操作与嵌入样例 |
| `tests/` / [`benches/README.md`](benches/README.md) | 跨模块集成测试（含 `architecture.rs`、`aot_e2e.rs`、`zbc_compat.rs`、`native_interop_e2e.rs`）与原生基准 |
