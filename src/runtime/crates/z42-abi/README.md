# z42-abi

## 职责

crate 类型：直接编译引用的配套协议模块。它提供 VM/native 边界的共享词汇，不拥有组件实例或代码装载行为。

z42 Tier 1 native interop ABI 的 Rust 镜像。是 [`z42_abi.h`](../../include/z42_abi.h) 在 Rust 侧的权威等价定义；任何 Rust 代码（VM、Tier 2 高层 API、用户 native 库）都从这里引用 ABI 类型与函数签名。

`no_std`，无依赖；可在任意 Rust 上下文使用。

## 功能索引

- 类型 ABI（`src/lib.rs`）：`Z42TypeDescriptor_v1`、`Z42MethodDesc`、`Z42FieldDesc`、`Z42TraitImpl`、`Z42Value`、`Z42Args`、`Z42TypeRef`、`Z42Error`、`Z42_ABI_VERSION` 与 `z42_register_type` / `z42_resolve_type` / `z42_last_error`
- 原生模块 ABI（`src/module.rs`）：`Module`、`Function`、`HostApi`、`Call`、`Value`、`ModuleEntry`（镜像 `include/z42_native.h`）
- 组件协议 ABI（`src/component.rs`）：`ComponentDescriptor`、`ComponentId`、`InterfaceId`、`ComponentStatus`、`ApiHeader`、`CABI_COMPONENT_BUILD_ID`、`RuntimeApi`、`ExecutionApi`、`ProfilerApi`、`DebuggerApi`、`JitCompilerApi`（纯 C ABI 剖析器、调试器与 JIT 编译器能力表；由 Core 与 Tier 2 组件共用）
- JIT 布局与 IR ABI（`src/jit.rs`、`src/jit_ir.rs`）：`JitVmLayout`、`JitSymbol`、`JitSymbolSpan`、`JitPackedArrayMode`、`JIT_GET_BOOL_ERR`、`tparam_prim_word`、`JitFunctionIr`、`JitBlock`、`JitInsn`、`JitTerminator`（Core 向 `z42-jit` 传递内存偏移、掩码、运行期辅助表与预解析 IR）

## 实现位置

C 协议头 `z42_abi.h`、`z42_native.h` 位于 `runtime/include/`，与 Rust 镜像同仓维护；发布时展开为平铺头文件。

本 crate 只声明 `#[repr(C)]` 协议布局与 `extern "C"` 签名；函数实现与组件管理在 VM 主 crate `z42`（见 [`src/interop/README.md`](../../src/interop/README.md) 与 [`src/components/README.md`](../../src/components/README.md)）。

## 依赖关系

无依赖（`no_std`）；被 `z42-rs`、`z42`（VM 主 crate）及独立原生模块 / Tier 2 组件引用。

## ABI 演进规则

参见头文件注释 + `docs/reference/src/embedding/native-interop.md` §3.3：

- `abi_version` 永远在偏移 0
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
| `src/lib.rs` | `#[repr(C)]` 镜像 Tier 1 类型 ABI；`extern "C"` 声明 `z42_*` 函数 |
| `src/module.rs` | Tier 3 独立原生模块自注册协议（镜像 `z42_native.h`） |
| `src/component.rs` | Tier 2 组件协议描述符与能力表（`ComponentDescriptor`、`RuntimeApi`、`ExecutionApi`、`ProfilerApi`、`DebuggerApi`、`JitCompilerApi`） |
| `src/jit.rs` | JIT 翻译器内存布局常量与辅助符号描述符（`JitVmLayout`、`JitSymbol`、`JitSymbolSpan`） |
| `src/jit_ir.rs` | 纯 `#[repr(C)]` JIT 函数 IR 描述符（`JitFunctionIr`、`JitBlock`、`JitInsn`、`JitTerminator`） |
| `tests/abi_layout_tests.rs` | 验证 `offset_of!` / `size_of` / 旗标常量未漂移 |

`z42_native.h` 同时声明 loader 所有的静态/共享链接登记函数；其返回模块状态，不依赖 host 会话或错误槽。
