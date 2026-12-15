# Core 的执行服务绑定

`exec::Engine` 定义统一调用接口。这里将 VM 私有类型接到各后端的宿主接口，按 Cargo feature 分别启用。绑定不得调用另一个后端的实现，分层切换经 Core 注册的执行接口。

| 后端 | crate 的职责 | Core 提供的能力 |
| --- | --- | --- |
| `z42-interp` | 激活和基本块遍历、寄存器帧、引用写回、恢复时的别名和返回槽 | `baseline.rs` 适配参数，`frame` 借用线程寄存器池，`run` 和 `ops` 访问 VM 的值、元数据、异常和调试服务 |
| `z42-jit` 的 `client` 特性 | 原生帧、原生调用、辅助函数 ABI 与符号、编译器生命周期和槽发布、OSR 缓存 | `optimizing.rs` 适配执行接口，`state.rs` 提供函数索引和线程计数器，`helpers/registry.rs` 将 VM 操作绑定到 Rust 回调表 |

编译器由独立组件按需加载。Core 不依赖 Cranelift。解释器恢复时由 Core 固定对象，在帧注册完成之前不进入安全点。原生代码只能在 VM 持有对应编译器和组件期间调用。

白盒测试需要 VM 私有状态，随 Core 编译。通用帧、恢复、控制流和编译策略测试由后端 crate 自己运行。
