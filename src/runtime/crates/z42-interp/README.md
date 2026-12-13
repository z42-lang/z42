# z42-interp

## 职责

根据已解码的字节码和跳转目标，在加载期为解释器生成块尾融合计划。仅依赖 `z42-zpkg`，不持有 VM、堆、寄存器或线程状态。运行时直接链接此 crate，解释循环和帧访问仍在 [exec/interp](../../src/exec/interp/README.md)。

## 功能索引

- [src/lib.rs](src/lib.rs) 定义 `SuperInstr`、单块识别规则和按块排列的 `plan_tails`。无法解析跳转目标时保留空位，避免计划索引与基本块错位。
- [src/fusion_tests.rs](src/fusion_tests.rs) 覆盖比较与加法融合、无符号数、缺失类型和未解析的分支。
- 配置开关和诊断输出归加载器，链接后的函数持有计划，执行器决定是否使用融合路径。

## 如何测试验证

在 `src/runtime` 下运行以下命令。

```bash
cargo test --locked -p z42-interp
cargo tree --locked -p z42-interp --depth 1
```

## 关联文档

- [运行时 crate 索引](../README.md)
- [超级指令融合](../../../../docs/internals/src/runtime/superinstr-fusion.md)
