# z42-aot — 纯 C ABI AOT 执行引擎与离线目标文件编译组件

## 职责

crate 类型：component（纯 C ABI，Tier 2，`Z42_COMPONENT_ID_AOT`）。同时承担两项解耦职责：

- **运行时 AOT 加载与原生执行**（`feature = "aot"`，零 Cranelift 依赖）：通过 `AotEngineApi` 严格校验预编译镜像描述符（`magic`、ABI 版本、`VmLayout` 版本、目标架构/OS 与 128 位 BLAKE3 包内容摘要），一次性幂等绑定 103 项运行时 helper 函数表与 SATB 标记计数指针，并在零运行时代码生成的前提下直接调度原生机器码与 `AsyncResume` 恢复入口。
- **离线跨目标目标文件编译**（`feature = "compiler"`）：通过无状态 `AotCompilerApi` 复用 `z42-codegen` 的 Cranelift IR 翻译管线与 `cranelift-object`，为指定 RID 或目标三元组生成**零未定义外部符号**的可重定位 `.o` / `.obj` 目标文件。

生产依赖仅含 Tier 0（`z42-abi`、`z42-rs` `engine`、`z42-codegen`）与目标门控的 `cranelift-*`，对 `z42` Core 与 `z42-zpkg` 保持零生产依赖。

## 功能索引

| 功能 | 入口 / 文件 |
|---|---|
| 单一 C ABI 组件入口与接口分发表 | `src/component.rs`（`z42_aot_init`） |
| 镜像描述符严格校验、helper 表幂等绑定与每 VM 原生帧调度 | `src/runtime.rs`（`AotRuntime`、`AotEngineApi`） |
| `ObjectModule` 跨架构/OS `.o` / `.obj` 离线编译与描述符发射 | `src/offline.rs`（`compile_object`、`AotCompilerApi`） |

## 基础用法

- **静态宿主 / iOS 真机无编译器裁剪**：`--no-default-features --features aot` 链接 `z42-aot`，完全剥离 Cranelift 编译后端，经 `z42_aot::z42_aot_init` 暴露 `AotEngineApi`。
- **桌面宿主与离线编译**：默认启用 `features = ["aot", "compiler"]`，同时暴露 `AotEngineApi` 与 `AotCompilerApi`（支持 `state = null` 无状态查询）。

## 如何测试验证

```bash
cargo test --manifest-path src/runtime/Cargo.toml -p z42-aot
cargo test --manifest-path src/runtime/Cargo.toml -p z42-aot --no-default-features --features aot
cargo test --manifest-path src/runtime/Cargo.toml --test architecture
```

## 关联文档

- [AOT 离线编译与运行时执行](../../../../docs/internals/src/runtime/aot.md)
- [组件化运行时](../../../../docs/internals/src/runtime/componentized-runtime.md)
- [Runtime crate 依赖约定](../README.md#依赖关系)

## 核心文件

| 文件 | 职责 |
|---|---|
| `Cargo.toml` | Tier 2 纯 C ABI 依赖声明及 `aot` / `compiler` feature 门控 |
| `src/lib.rs` | 组件根导出（`z42_aot_init`） |
| `src/component.rs` | 单一 `#[unsafe(no_mangle)] z42_aot_init` 与 `query_interface` 实现 |
| `src/runtime.rs` | `AotRuntime` 描述符校验、一次性 helper 表写入与原生执行入口 |
| `src/offline.rs` | `ObjectModule` 离线函数翻译、`.rodata` 常量池与 `Z42AotImageDescriptor` 发射 |
