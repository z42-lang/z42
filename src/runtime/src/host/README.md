# host — 运行时宿主入口

## 职责

这里提供一次性应用运行、Rust 嵌入接口和 C ABI。Rust 和 C 共用进程级嵌入会话，每个加载的程序拥有独立的 VM。运行时的 `cli.rs` 负责命令行入口、参数与启动环境。VM 管理程序生命周期，加载器准备产物与依赖，执行层调用入口，诊断模块生成退出报告。

## 功能索引

| 功能 | 入口 |
|---|---|
| 一次性运行应用 | `z42_host_run_app` 或 `Host::run_app`。会话的文件回调提供入口包、依赖与配置 |
| Rust 嵌入 | `host::rust::{Host, HostConfig, HostError, MapResolver}` |
| C 嵌入 | [`z42_host.h`](../../include/z42_host.h) 声明会话、句柄、回调与状态码。宿主统一包含 [`z42.h`](../../include/z42.h) |
| 从 Rust 调用宿主 C 接口 | 函数、句柄和签名类型从 `z42::host` 导入，包括 `Z42WriteSinkFn`、`Z42HostStatus` 和 `Z42Error` |
| 直接加载并持有程序 | `host::{LoadOptions, LoadedProgram, execution_available}`。程序实现见 [`vm/program.rs`](../vm/program.rs) |
| 桌面源码调试 | `debug_wire` 经本机回环 `Z42/2` 文本协议向 `z42d` 暴露断点、单步、栈帧与任务快照，DAP JSON 适配完全由工具链承担 |
| 文件读取 | `host::{FileResolver, FileKind}`。loader 请求文件名与类型，C 入口适配 writer 与线程局部错误 |
| 崩溃报告 | `host::signal::install`（profiler 验证钩子保留在内部 `diagnostics` / `components::bridge`，不向宿主泄露 `&VmContext`） |

## 基础用法

一次性启动使用会话的 `FileResolver` 按逻辑名称准备应用，设置应用参数、调用入口并报告退出。
程序装配持有本次解析出的侧车配置，宿主按其线程栈尺寸启动 VM。
工作负载自行决定目录、系统资源或下载来源。CLI 解析文件路径和目录后直接通过 VM 的 `LoadedProgram` 启动。

`LoadedProgram::load_file` 通过 VFS 打开指定入口。Rust 宿主将托管依赖的文件来源交给 `LoadOptions.file_resolver`。
需要跨包依赖的嵌入程序使用带依赖清单的 packed ZPKG。

需要多次调用时，Rust 使用 `Host::new → load_zbc → resolve_entry → invoke`，由 `Host` 的 Drop 关闭会话。C 使用 `z42_host_initialize → z42_host_load_bytes → z42_host_resolve_entry → z42_host_invoke → z42_host_shutdown`。关闭使会话发出的句柄失效，重新初始化会建立新的会话。

静态宿主通过 [components](../components/README.md) 登记链接的组件工厂。分发头 `z42.h` 汇总宿主和其他模块的 C 声明。

## 如何测试验证

```bash
(cd src/runtime && cargo test --locked -p z42 --lib host:: -- --test-threads=1)
(cd src/runtime && cargo test --locked --no-default-features -p z42 --lib host:: -- --test-threads=1)
(cd src/runtime && cargo test --locked -p z42 --lib vm::program_tests:: -- --test-threads=1)
./xtask test
./xtask package sdk --verify
./xtask package runtime --linkage dynamic --profile debug --verify
```

宿主测试覆盖 ABI、会话生命周期、回调重入和一次性运行。VM 程序测试覆盖加载来源、入口执行和重复调用。

## 关联文档

- [嵌入 C ABI 契约](../../../../docs/reference/src/embedding/c-abi.md)
- [嵌入宿主实现](../../../../docs/internals/src/runtime/embedding.md)
- [桌面编辑器调试](../../../../docs/internals/src/toolchain/editor-integration.md#桌面调试)
- [运行时模块边界](../../../../docs/internals/src/runtime/module-boundaries.md)

## 核心文件

| 文件 | 职责 |
|---|---|
| [`mod.rs`](mod.rs) | 宿主根导出（含 `Z42HostStatus`）、VM 程序接口、文件回调、`install_vfs` 与 `signal` |
| [`rust.rs`](rust.rs) | 安全 Rust 宿主接口、类型化错误与内置包解析器 |
| [`ffi.rs`](ffi.rs) | C 导出函数、指针校验与不透明句柄 |
| [`c_error.rs`](c_error.rs) | 保存当前线程最近一次宿主错误 |
| [`c_config.rs`](c_config.rs) | C 配置布局、校验和回调适配 |
| [`session.rs`](session.rs) | 共享会话、句柄注册表和加载、解析、调用事务 |
| [`c_marshal.rs`](c_marshal.rs) | 宿主值与运行时值转换 |
| [`embedding_tests.rs`](embedding_tests.rs) | 嵌入接口、共享会话和一次性启动 |
