# z42-jit-client

## 职责

负责 JIT 客户端的调用计数、编译结果发布和编译器句柄生命周期。依赖 `z42-abi` 和 `z42-engine`。Core 按 VM 持有提供方的代码租约，实际生成机器码的组件是 `z42-jit`。纯解释器构建不需要客户端。

## 功能索引
n- [src/engine.rs](src/engine.rs) 通过宿主接口请求安装和解析，选择原生入口或基线回退，并控制分层计数和带引用回写的栈上替换限制。

- [src/lib.rs](src/lib.rs) 通过已验证的组件接口创建和释放句柄，检查编译结果、空指针与 OSR 块编号。
- [src/slot.rs](src/slot.rs) 按调用次数判断是否编译。每个槽只发布一次入口或拒绝结果，编译器忙时可继续尝试。

## 如何测试验证

在 `src/runtime` 执行 `cargo test --locked -p z42-jit-client`。用 `cargo tree --locked -p z42 --no-default-features --features interp-only -e normal` 核对纯解释器依赖。

## 关联文档

[组件目录](../README.md) · [编译器提供方](../z42-jit/README.md)
