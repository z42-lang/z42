# z42-interp

## 职责

独立 Tier 2 纯 C ABI 基线字节码解释器组件，仅依赖 `z42-abi` 与 `z42-rs`（`default-features = false, features = ["engine"]`，零 `z42` Core 或 `z42-zpkg` 依赖）。通过单入口 `z42_interp_init` 暴露 `BaselineEngineApi`，在装配时向 Core 查询 6 张无状态域服务表（`FrameService` / `ObjectService` / `ArrayService` / `StructService` / `DispatchService` / `CodegenService`），并直接共享 `z42_rs::engine::scalar` 与共享扁平 IR（`IrFunction` / `IrInsn`）。

普通运行、JIT 回落、OSR / 分层升级、断点调试与异步续体恢复共享同一套执行引擎，支持所有平台（桌面动态/静态、Android、iOS、iOS Sim、browser-wasm）。

## 功能索引

- [src/lib.rs](src/lib.rs) 与 [src/component.rs](src/component.rs)：导出 `z42_interp_init`，提供 `BaselineEngineApi`（`create_engine` / `destroy_engine` / `invoke` / `resume_frame` / `reclaim_plans`）。
- [src/fusion.rs](src/fusion.rs) 与 [src/scalar_return.rs](src/scalar_return.rs)：基于扁平 `IrFunction` 生成块尾融合计划（`CmpBr` / `AddBr`）、`GuardedAppend` / `GuardedIndexGet` / `GuardedHashLookup`、构造器直写字段计划 `receiver_store_plan` 与零建帧标量返回摘要，支持 `Z42_NO_FUSION` / `Z42_NO_TYPED_FUSION` / `Z42_FUSION_DEBUG`。
- [src/runtime/mod.rs](src/runtime/mod.rs) 与 [src/runtime/frame.rs](src/runtime/frame.rs)：`ServiceBundle`、`BaselineEngine`（每 VM 稠密 `ir_id` + 无锁分段计划快表）与 `InterpFrame`（小帧借用闭包锚定栈缓冲、宽帧从 Core 线程 `RegSlab` 连续租借 + GC 根帧同步 + 调试/MTA 守卫）。
- [src/exec/bytecode/](src/exec/bytecode/)（`op` / `analysis` / `prepare` / `lower` / `dispatch` / `call_ic` / `obj_new_ic` / `self_rec` / `cold`）与 [src/exec/fast_mem.rs](src/exec/fast_mem.rs) / [src/exec/fast_store.rs](src/exec/fast_store.rs) / [src/exec/fast_str.rs](src/exec/fast_str.rs) / [src/exec/fast_binprim.rs](src/exec/fast_binprim.rs)：全函数定宽 16B `BcOp` 扁平预解码（统一承载默认融合、`Z42_NO_TYPED_FUSION` 与 `Z42_NO_FUSION`）、唯一稳态单层 PC 分发循环、纯解释自递归高水位栈帧循环 `self_rec`、双 64 位对齐寄存器读写及基于 `VmLayout` 的数组/字段/静态成员/追加/哈希探测/位运算与二进制字节序原语内联快路径。
- [src/exec/mod.rs](src/exec/mod.rs) 与 [src/exec/instr/mod.rs](src/exec/instr/mod.rs)：完整 68-opcode 通用执行与精确回退、调试/异步中途恢复/计划回收后的冷路径 `execute_blocks::<DEBUG>`、`resume_entry`、`ref`/`out` 写回及异常处理。

在 `call_ic.rs` 中，虚调用的标量叶子路径和普通嵌套调用共用本次命中的执行计划。进入通用派发时重新执行检查，计划引用不跨安全点缓存。

- [src/exec/bytecode/profile.rs](src/exec/bytecode/profile.rs) 记录线程内各执行帧的相邻派发指令。构建解释器时加 `--features opcode-profile`，默认关闭。

## 如何测试验证

在 `src/runtime` 下运行以下命令：

```bash
cargo test --locked -p z42-interp
cargo tree --locked -p z42-interp --depth 1
```

## 关联文档

- [运行时 crate 索引](../README.md)
- [组件化运行时](../../../../docs/internals/src/runtime/componentized-runtime.md)
- [超级指令融合](../../../../docs/internals/src/runtime/superinstr-fusion.md)
