# interop — 原生能力注册与调用桥接

## 职责

`mod.rs` 列出原生模块和原生类型的注册与查询入口。原生模块提供函数表；原生类型由 `ffi.rs` 接收 C 描述符，按方法签名转换参数后通过 libffi 调用。

## 功能索引

| 入口 | 职责 |
|---|---|
| `install.rs` | 装载事务：开库 → 校验描述符 → 注册 → 记入 loader 映像缓存（interop→loader 单向） |
| `providers.rs` | `NativeProvider`、事务式 `RegistryBuilder` 与不可变 `NativeRegistry`；统一生成 builtin 查询目录和执行表 |
| `module.rs`、`native_call.rs`、`native_value.rs` | 通用模块描述符校验、每 VM 实例、C 值复制及脚本回调 |
| `native_resources.rs` | 每 VM 的模块实例、native 类型与 pin buffer；worker 共享所属 VM 的状态 |
| `registry.rs` | 校验类型描述符、签名并构建 libffi 调用记录 |
| `registered_call.rs`、`dispatch.rs`、`marshal.rs` | 已注册类型方法的参数转换、调用和结果转换 |
| `ffi.rs`、`error.rs` | 原生 C 注册、查询与线程错误通道；函数及签名类型从 `interop` 导出，活动 VM 守卫由 `exec::VmGuard` 提供 |

## 基础用法

提供方提交名称和 `BuiltinDesc` 切片。`RegistryBuilder::register` 在修改前检查完整切片，空名称、重复提供方或同一提供方内重复函数名称均报错；失败不发布部分条目。`freeze` 产生不可变快照，`resolve(provider, name)` 只查询指定提供方。不同提供方允许同名导出；存在歧义的裸名不解析，避免按装配顺序覆盖。

独立 crate 提供版本化 C 模块描述符。核心 provider 描述归 corelib/builtin_registry.rs，由 vm 装配层调用 providers.rs 的通用注册器冻结目录，不预登记 compression 或 REPL。首次限定模块调用经 loader 解析已登记的模块入口或从动态库查找统一入口 `z42_<short>_module`，interop 校验 ABI 与请求模块名后登记，并按需创建每 VM 状态。纯查询和未使用的库不触发装入、描述入口或实例创建。lib.rs 组合根仅保存已链接入口指针；静态/共享登记与运行时动态库共用同一自注册入口，不需要 Core 先链接声明版独立 crate。metadata 的 BuiltinCatalog 保存核心名称/ID/折叠事实，ID 不跨进程持久化。

同一链接映像内，Rust 原生方法的 C 适配层捕获 panic 后，把方法名与失败信息转发到当前线程的 Tier 1 错误槽，C 调用者通过 `z42_type_last_error()` 读取。CLI 的 Rust panic 报告和操作系统致命信号报告见[诊断机制](../../../../docs/internals/src/runtime/diagnostics.md)。

Tier 1 外部类型仍按 `(module, name)` 在每 VM 注册。`interop::load_library` 装入库并在指定 VM 上调用注册入口；PAL 负责操作系统原语。

## 如何测试验证

在 `src/runtime/` 运行 `cargo test -p z42 --lib interop::`，完整验证运行 `./xtask test`。

## 关联文档

- [原生提供方与扩展](../../../../docs/internals/src/runtime/native-extensions.md)
- [原生 ABI](../../../../docs/internals/src/runtime/native-abi.md)

## 核心文件

`providers.rs` 管理内置函数提供方快照，`native_resources.rs` 管理每 VM 的外部类型与 buffer。脚本类型身份归 metadata，动态库代码寿命归 loader。

## 当前边界

脚本声明有 `lib` 时保留库限定信息：`CallNative` 的空类型名调用模块函数，非空类型名调用外部类型方法。限定查询只访问指定提供方，缺失时抛 `MissingSymbolException`，不回落其他模块的同名函数。模块函数在 interp/JIT 均可用，无需 libffi。通用模块通过 `HostApi.invoke_script` 同步调用脚本。
