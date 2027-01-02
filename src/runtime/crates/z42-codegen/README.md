# z42-codegen

`z42-jit` 与 `z42-aot` 共用的 Tier 0 原生执行支撑与 Cranelift 翻译层。与 `z42` Core 完全解耦，仅依赖 `z42-abi`、`z42-rs`（`engine`）与可选的 Cranelift 编译后端。

## 职责

- **原生帧与引擎协议**：提供 `NativeFrame` 激活帧构造（`JitFrame` / `SlabGuard`）、`FnEntry` / `ResumeEntry`、`ServiceBundle` 以及 `NativeEngineRuntime` 抽象，允许同一进程中 `z42-jit` 与 `z42-aot` 独立挂载各自引擎槽位并协同运行。
- **共享运行时 Helper 表**：实现全部 103 个 `extern "C"` 原生运行时辅助函数，既支持 `JITBuilder` 符号直绑，也支持离线 AOT `.o` 产物的固定槽位指针表绑定。
- **Cranelift 统一翻译器**（`feature = "cranelift"`）：把扁平 `IrFunction` 翻译为原生机器码（`Normal`、`Osr`、`AsyncResume`），支持 `JITModule` 在线编译与 `ObjectModule` 零外部未定义符号 PIC `.o` 离线编译。

## 功能索引

| 模块 | 说明 |
|------|------|
| `engine.rs` | `NativeEngineRuntime` trait（统一 `JitRuntime` 与 `AotRuntime` 的 helper 回调契约） |
| `services.rs` | Core 6 张无状态领域 `*Service` 虚表快照与 `VmLayout` 偏移绑定校验 |
| `frame.rs` | `JitFrame` 栈内/寄存器池分配、`enter_compiled` / `enter_compiled_resume` 帧进出协议 |
| `ref_args.rs` | 带 `ref` 实参调用的冷路径 `CopyIn` / `WriteBack` 与直接挂起回写跟踪 |
| `ic.rs` | 内联调用与类型检查 IC 数据结构及 `IcArena` 生命周期容器 |
| `helpers/` | 103 个泛型单态化 `extern "C"` 原生 helper、符号名顺序表与 AOT 函数指针数组构造 |
| `imports.rs` | Cranelift helper 签名声明（JIT `Linkage::Import` 与 AOT `Linkage::Local` 跳板生成） |
| `rodata.rs` | 离线 AOT `.rodata` 常量池去重器与 `RodataEmitter` 抽象 |
| `translate/` | `IrFunction` → Cranelift IR 全指令集翻译、2C 标量提升、循环外提与 BCE |

## 基础用法

- 运行时引擎侧（无 Cranelift 依赖，适用于 iOS 真机等无 JIT 目标）：默认 `default-features = false` 链接 `z42-codegen`，实现 `NativeEngineRuntime` 并调用 `helpers::helper_table::<MyRuntime>(&services)`。
- 编译侧（JIT 或桌面宿主离线 AOT 编译器）：开启 `features = ["cranelift"]`（跨架构离线编译开启 `cross-arch`），调用 `translate::translate_function` 生成机器码。

## 如何测试验证

```bash
(cd src/runtime && cargo test -p z42-codegen --features cross-arch)
```

## 关联文档

- [AOT 编译管线](../../../../docs/internals/src/runtime/aot.md)
- [JIT 编译器设计](../../../../docs/internals/src/runtime/jit-design.md)
- [组件化运行时](../../../../docs/internals/src/runtime/componentized-runtime.md)

## 核心文件

- `Cargo.toml` — Tier 0 依赖声明与 `cranelift` / `cross-arch` feature 门控
- `src/lib.rs` — 模块导出边界
- `src/helpers/mod.rs` — 103 个原生运行时 helper 注册顺序契约
- `src/imports.rs` — JIT 外部符号导入与 AOT 本地指针表跳板发射器
- `src/translate/mod.rs` — Cranelift 函数翻译入口
