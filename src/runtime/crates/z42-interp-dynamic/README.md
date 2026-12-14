# z42-interp-dynamic

## 职责

为桌面动态运行时提供解释器组件。独立的 cdylib 将工厂导出与 Core 链接的纯 Rust 执行计划隔离，普通 Core 与调试 Core 共用一份组件。静态和移动端构建直接链接同一分派算法。

## 功能索引

- [src/component.rs](src/component.rs) 提供 `z42_interp_init`、版本检查、同步基本块分派和续体偏移回归测试。
- [分派算法](../z42-interp/src/lib.rs) 控制程序计数器。Core 通过同步回调访问帧、执行块内指令并保存结果。组件不留存帧或 GC 根。

## 如何测试验证

在 `src/runtime` 运行 `cargo test --locked -p z42-interp-dynamic --lib` 和 `cargo z42-dynamic --profile release-dynamic`。桌面包的解释和 JIT 两种模式都需要此动态库。

## 关联文档

- [运行时组件装配](../../../../docs/internals/src/runtime/componentized-runtime.md)
- [运行时 crate 索引](../README.md)
