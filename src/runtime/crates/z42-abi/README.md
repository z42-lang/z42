# z42-abi

## 职责

crate 类型：直接编译引用的配套协议模块。它提供 VM/native 边界的共享词汇，不拥有组件实例或代码装载行为。

z42 Tier 1 native interop ABI 的 Rust 镜像。是 [`z42_abi.h`](../../include/z42_abi.h) 在 Rust 侧的权威等价定义；任何 Rust 代码（VM、Tier 2 高层 API、用户 native 库）都从这里引用 ABI 类型与函数签名。

`no_std`，无依赖；可在任意 Rust 上下文使用。

## 功能索引

- 类型 ABI（`src/lib.rs`）：`Z42TypeDescriptor`、`Z42MethodDesc`、`Z42FieldDesc`、`Z42TraitImpl`、`Z42Value`、`Z42Args`、`Z42TypeRef`、`Z42Error`、`Z42_ABI_VERSION` 与 `z42_type_register` / `z42_type_resolve` / `z42_type_last_error`
- 宿主嵌入 ABI（`src/host.rs`）：`Z42HostConfig`、`Z42HostStatus`、`Z42ExecMode`、`Z42FileRequest`、`Z42WriteSinkFn`、`Z42FileResolverFn`、`Z42BreakpointFn`、`Z42_FILE_{KIND,STATUS}_*`（镜像 `include/z42_host.h`）
- 原生模块 ABI（`src/module.rs`）：`Z42NativeModule`、`Z42NativeFunction`、`Z42NativeHostApi`、`Z42NativeCall`、`Z42NativeValue`、`Z42NativeModuleEntryFn`、`Z42NativeStatus`（镜像 `include/z42_native.h`）
- 组件协议 ABI（`src/component.rs`）：`ComponentDescriptor`、`ComponentId`、`InterfaceId`、`ComponentStatus`、`ApiHeader`、`CABI_COMPONENT_BUILD_ID`、`ServiceLocator`、`BaselineEngineApi`、`OptimizingEngineApi`、`ProfilerApi`、`DebuggerApi`（由 Core 与 Tier 2 组件共用）
- 共享基础类型与标量原语（`src/types.rs`、`src/scalar.rs`）：`AbiStr`、`AbiU32Span`、`AbiU16Span`、`AbiOpaqueSpan`、`AbiValue`（16B 内部寄存器值）、`AbiCallArgs`、`AbiExecOutcome`、统一句柄 `*Handle` 与 `no_std` 标量语义单一真相源
- 共享布局、平坦 IR 与域服务（`src/layout.rs`、`src/ir.rs`、`src/services/`）：`VmLayout`、`HelperSymbol`、`HelperSymbolSpan`、`PackedArrayMode`、`IrFunction`、`IrBlock`、`IrInsn`、`IrTerm` 及按域拆分的 7 张 Core → Engine 服务表（`VmInfoService`、`FrameService`、`ObjectService`、`ArrayService`、`StructService`、`DispatchService`、`CodegenService`）

## 实现位置

C 协议头 `z42_abi.h`、`z42_host.h`、`z42_native.h`、`z42_components.h` 位于 `runtime/include/`，与 Rust 镜像同仓维护；发布时展开为平铺头文件。

本 crate 只声明 `#[repr(C)]` 协议布局与 `extern "C"` 签名；函数实现与组件管理在 VM 主 crate `z42`（见 [`src/interop/README.md`](../../src/interop/README.md) 与 [`src/components/README.md`](../../src/components/README.md)）。

## 依赖关系

无依赖（`no_std`）；被 `z42-rs`、`z42`（VM 主 crate）及独立原生模块 / Tier 2 组件引用。

## ABI 演进规则

参见头文件注释 + `docs/reference/src/embedding/native-interop.md` §3.3：

- `abi_version` 永远在偏移 0，`struct_size` 紧随其后
- 新字段只追加，不重排
- 所有访问通过 `z42_*` 函数，不直接读写 struct 字段
- major 版本升级 = 显式 break（语义版本规则）

## 如何测试验证

在 `src/runtime/` 运行 `cargo test -p z42-abi`；完整覆盖运行仓库根 `./xtask test runtime`。

## 关联文档

- [原生 ABI](../../../../docs/internals/src/runtime/native-abi.md)
- [原生扩展契约](../../../../docs/reference/src/embedding/native-interop.md)

## 核心文件

| 文件 | 职责 |
|------|------|
| `src/lib.rs` | `#[repr(C)]` 镜像 Tier 1 类型 ABI；`extern "C"` 声明 `z42_type_*` 函数 |
| `src/host.rs` | 宿主嵌入 C ABI 类型、回调与状态码（镜像 `z42_host.h`） |
| `src/module.rs` | Tier 3 独立原生模块自注册协议（镜像 `z42_native.h`） |
| `src/types.rs` | 内部组件通用 `Abi*` 切片、16B `AbiValue`、调用参数/结果与统一句柄 |
| `src/component.rs` | Tier 2 组件协议描述符、`ServiceLocator` 与组件能力表（`BaselineEngineApi`、`OptimizingEngineApi`、`ProfilerApi`、`DebuggerApi`） |
| `src/services/` | Core 暴露给执行引擎的 7 张领域服务表（`VmInfoService`、`FrameService`、`ObjectService`、`ArrayService`、`StructService`、`DispatchService`、`CodegenService`） |
| `src/layout.rs` | 引擎共享 VM 内存布局描述符与辅助符号表（`VmLayout`、`HelperSymbol`、`HelperSymbolSpan`） |
| `src/ir.rs` | 引擎中立平坦 `#[repr(C)]` 字节码视图（`IrFunction`、`IrBlock`、`IrInsn`、`IrTerm`） |
| `src/scalar.rs` | Core / `z42-interp` / `z42-jit` 共享的 `no_std` 标量算术/比较/转换单一真相源 |
| `tests/abi_layout_tests.rs` | 验证 `offset_of!` / `size_of` / 旗标常量未漂移 |

`z42_native.h` 同时声明 loader 所有的静态/共享链接登记函数；其返回模块状态，不依赖 host 会话或错误槽。
