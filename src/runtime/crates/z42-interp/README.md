# z42-interp

## 职责

根据已解码的字节码和跳转目标，在加载期为解释器生成块尾融合计划，在执行期解码未融合的终结指令。默认只依赖 `z42-zpkg`，不持有 VM、堆、寄存器或线程状态。桌面动态库通过 [同一 crate 的可选 ABI 入口](src/component.rs) 驱动基本块循环，静态和移动端直接调用同一分派函数。帧访问仍在 [components/interp](../../src/components/interp/README.md)。

桌面组件通过可选的 `InterpreterSlices` 声明支持一次回调执行一组基本块。普通入口每次最多执行 64 块，调试会话和只提供 `InterpreterApi` 的组件仍一次执行一块。嵌套调用直接使用进程内循环。两种分派都只在恢复后的第一块使用指令偏移，回边仍逐次检查安全点和 OSR。

## 功能索引

启用 `driver` 时，[driver.rs](src/driver.rs) 管理组件回调、分批执行、单步与 panic 边界。只有 `dynamic` 提供动态组件入口。

- [src/control.rs](src/control.rs) 按终结指令选择跳转目标、返回寄存器或异常寄存器。条件读取和缺失标签解析由调用方提供。
- [src/control_tests.rs](src/control_tests.rs) 覆盖索引命中、目标形态不匹配、错误传播和寄存器保留。
- [src/lib.rs](src/lib.rs) 定义 `SuperInstr`、单块识别规则和按块排列的 `plan_tails`。无法解析跳转目标时保留空位，避免计划索引与基本块错位。
- [src/fusion_tests.rs](src/fusion_tests.rs) 覆盖比较与加法融合、无符号数、缺失类型和未解析的分支。
- 配置开关和诊断输出归加载器，链接后的函数持有计划，执行器决定是否使用融合路径。

## 如何测试验证

在 `src/runtime` 下运行以下命令。

```bash
cargo test --locked -p z42-interp --features dynamic
cargo z42-interp --profile release-dynamic
cargo tree --locked -p z42-interp --depth 1
```

## 关联文档

- [运行时 crate 索引](../README.md)
- [超级指令融合](../../../../docs/internals/src/runtime/superinstr-fusion.md)
