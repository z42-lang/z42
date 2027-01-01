# z42-rs

## 职责

crate 类型：直接编译引用的配套 SDK 模块。供 VM 和独立 native 库使用，不是运行时 component，也不链接 VM 实现。

z42 统一的 Rust 内部接口与 native SDK 层，位于纯 C API crate [`z42-abi`](../z42-abi/README.md) 之上，不依赖 runtime crate。

通过 Cargo feature 分层按需启用：

- `no_std` 默认可用：`panic_hook`（`extern "C"` panic 转发钩子）
- `engine`（`no_std`）：内部 Tier 2 执行引擎协议、平坦 IR、`VmLayout`、标量/数组/索引快路径原语与 7 张域服务表（`z42_rs::engine::*`）
- `std`（默认启用）：原生模块辅助（`module`）与跨平台 socket 错误映射（`socket_error`）
- `types`（默认启用，依赖 `std` + 内嵌 proc-macro `macros/`）：面向用户的 `Z42Type` / `Z42Traceable` trait 与 `#[z42_rs::builtins]` / `#[z42_rs::methods]` 等宏重导出

## 功能索引

`use z42_rs::prelude::*;`：

| 名称 | 意图 |
|------|------|
| `Z42Type` | 用户类型必须实现 |
| `Z42Traceable` | 类型持有其他 GC 引用时实现（参与循环检测） |
| `Visitor` | trace 回调 |
| `Z42Args` / `Z42Value` / `Z42TypeRef` / `Z42Error` | 跨界数据类型 |
| `Descriptor` | `Z42TypeDescriptor` 的别名 |
| `builtins` / `methods` / `module` / `trait_impl` | 内嵌 `macros/` 提供的 proc-macro（同时在 crate 根重导出） |

## 待办

`#[derive(Z42Type)]` / `#[trait_impl]` / reverse-call 等高层能力待 source generator（C5）联动设计；主入口是 `#[z42::methods]` + `module!`，`Z42Type` trait 由宏自动 emit。

## 基础用法

```rust
use z42_rs::prelude::*;
use z42_rs as z42;

#[derive(Default)]
pub struct Counter { value: i64 }

#[z42::methods(module = "demo", name = "Counter")]
impl Counter {
    pub fn inc(&mut self) -> i64 { self.value += 1; self.value }
    pub fn get(&self) -> i64 { self.value }
}

z42::module! {
    name: "demo",
    types: [Counter],
}
```

## 依赖关系

- 上：VM 主 crate `z42`、`z42-interp` / `z42-jit`（仅 `default-features = false, features = ["engine"]`）、独立运行时库与用户 native 库
- 下：`z42-abi`（纯 C ABI 镜像）、内嵌 `macros/`（`feature = "types"` 时启用）

## 如何测试验证

```bash
(cd src/runtime && cargo check -p z42-rs --no-default-features --features engine && cargo test -p z42-rs)
```

## 关联文档

- [原生 ABI](../../../../docs/internals/src/runtime/native-abi.md)
- [原生扩展契约](../../../../docs/reference/src/embedding/native-interop.md)

## 核心文件

| 文件 | 职责 |
|------|------|
| `src/lib.rs` | crate 入口；按 `engine` / `std` / `types` feature 暴露模块、`prelude` 与宏重导出 |
| `src/engine/` | `no_std` 引擎内部协议：`ir`、`layout`、`reg_slab`、`seg_table`、`scalar`、`field_expr`、`append`、`index_get`、`guarded_*`、`services`（Core / `z42-interp` / `z42-jit` 共用） |
| `src/panic_hook.rs` | `no_std` 进程级 panic 转发钩子 |
| `src/module.rs` | 原生模块参数解包、错误上报与同步脚本回调辅助 |
| `src/socket_error.rs` | 跨平台 OS errno ↔ Winsock `SocketError` 码映射与超时/解析文案（Core 与 `z42-crypto` 共用） |
| `src/native_helpers.rs` | 宏生成代码用的运行期辅助（panic → 错误码 Z0905 等） |
| `src/types.rs` | `Z42Args` / `Z42Value` / `Z42TypeRef` / `Z42Error` / `Descriptor` 用户友好别名 |
| `src/traits.rs` | `Z42Type` / `Z42Traceable` / `Visitor` trait 骨架 |
| `macros/` | 内嵌构建期 proc-macro（`#[z42_rs::builtins]` / `#[z42_rs::methods]` / `module!` 等） |
| `tests/skeleton_tests.rs` | 验证用户能手写实现这些 trait（不依赖 macro） |
