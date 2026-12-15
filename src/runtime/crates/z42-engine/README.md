# z42-engine

## 职责

[src/lib.rs](src/lib.rs) 定义调用契约。宿主通过 Host 指定上下文、模块、函数、值、类型实参、结果和错误类型。Engine 接收借用的 CallArgs，包含值切片、寄存器索引或带接收者的寄存器索引。调用期间由宿主保证原始值存活。

## 功能索引

- [解释器](../z42-interp/src/engine.rs) 按参数形态选择激活方式，按原指令位置遍历基本块，发生异常或挂起时跳过块尾。回边提交操作数后再请求安全点和栈上替换。
- [恢复入口](../z42-interp/src/resume.rs) 通过宿主回调恢复活跃寄存器，区分正常返回和抛出。
- [JIT 客户端](../z42-jit-client/src/engine.rs) 请求安装和解析编译入口。只有解析未命中才转交基线引擎，保留原参数和方法类型实参。TierTarget 区分主调用点与回退入口，避免同一次调用重复计数。
- [Core](../../src/exec/engine.rs) 提供宿主类型，组件适配器提供具体服务。跨动态库只使用组件 C ABI。

## 如何测试验证

在 src/runtime 下运行 `cargo test --locked -p z42 --lib --no-default-features --features desktop-dynamic engine_contract`，用同一个测试宿主验证两种引擎。

## 关联文档

[运行时模块边界](../../../../docs/internals/src/runtime/module-boundaries.md)
