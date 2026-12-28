# z42-compression

## 职责

crate 类型：独立运行时库。算法和独立 C API 可脱离 VM 使用；VM 通过 native/interop 接入，由 loader 提供代码，不使用 components 的 VM 组件工厂。

拥有压缩脚本接口、模块注册描述符和算法实现，使用通用 C ABI 与运行时交互，不依赖运行时 crate。

## 功能索引

`registration.rs` 从同一份签名生成接口声明和实现描述符，导出 `z42_compression_module`；`c_api.rs` 保留独立 C API；`compression.rs` 实现算法与流式句柄。

脚本入口 `__decompress_bounded` 对 gzip 和 Brotli 解码器最多读取上限加一个字节，恰好达到上限时仍检查流末尾。超过上限时丢弃结果并报告 `DecompressionLimitException`。此限制针对输出长度，解码器工作内存、输入和流式句柄独立计算。

## 基础用法

`backend` feature 启用完整算法，默认开启。关闭时仅提供不可调用的显式接口声明；动态 Core 不依赖该声明 crate，也不预登记 compression。脚本首次调用 compression 模块时，经 loader 找到其自描述入口，由 interop 校验并登记；未使用时不探测、装入、调用描述入口或创建状态。已登记静态/共享入口先于 OS 动态加载；模块入口 `z42_compression_module` 与描述符在两种链接方式中完全一致。

## 如何测试验证

在 src/runtime 运行 `cargo test -p z42-compression`；仓库根运行 `xtask test stdlib z42.compression` 和完整 `xtask test`。构建 browser-wasm 时，zstd-sys 通过支持 wasm32 的 clang 和 llvm-ar 编译 libzstd，使用内置的 libc 适配层。

## 关联文档

[压缩模块](../../../../docs/internals/src/runtime/native-ext-loader.md) · [原生模块机制](../../../../docs/internals/src/runtime/native-extensions.md)

## 核心文件

`src/registration.rs` 是脚本描述符的唯一来源；`src/compression_tests.rs` 验证算法与传统 C API。C 值由接收方复制，流式句柄由算法后端释放。

链接组合所需的模块入口 `z42_compression_module` 声明位于 `include/z42_compression.h`，由 native 统一头聚合；普通宿主无需额外包含模块头。
