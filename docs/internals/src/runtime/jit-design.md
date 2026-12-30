# JIT 后端（Cranelift）：结构与调用约定

> 相关：[惰性逐函数 JIT](jit.md)（编译时机、调用计数 tier-up、混合模式、OSR、原生快路径） · [解释器 / JIT 标量语义](interp-jit-semantics.md)
> 待办：编译在调用线程的编译锁内串行进行，尚无批量或后台编译

本页只讲 JIT 后端的骨架：入口、两块运行时数据结构、原生函数 ABI、指令怎么翻译、异常怎么走。

## 概述

启用 JIT 时，Cranelift 按需为函数生成机器码。普通调用按调用次数触发分层编译，
热循环可以在回边达到阈值后通过 OSR 转入原生码。未编译或不支持编译的函数仍可由解释器执行。

## 入口

Core 通过 `OptimizingEngineApi` 进入优化引擎。程序入口由 `invoke_entry` 执行，
普通调用通过 `try_invoke_tiered` 尝试使用已编译代码，循环回边通过 `try_osr` 尝试切换执行方式。
OSR 需要保留当前激活的寄存器和循环头位置。

## 运行时数据结构

每台 VM 的线程共享一份 `JitRuntime`。按函数标识索引的分段槽位表记录调用次数、已发布的入口和拒绝状态。
查找已编译入口无需获取编译锁。需要生成机器码时，调用线程串行访问 `LazyCompiler`。
同一函数可能有多个循环头，因此 OSR 入口同时按函数和循环头索引。

线程通过 `ThreadHandle` 标识当前执行上下文。引擎按 `VmLayout` 访问约定的布局，
无需共享 Core 内部 Rust 类型。并发发布与垃圾回收的约束见[线程安全](jit.md#线程安全)。

## 原生函数 ABI

```rust
type JitFn = unsafe extern "C" fn(frame: *mut NativeFrame, ctx: ThreadHandle) -> u8;
```

每次调用独立使用一个 `NativeFrame`。`regs` 描述寄存器缓冲区，`method_type_args` 保存方法类型实参。
正常返回时状态码为 0，有返回值时设置 `has_ret` 并写入 `ret`。异常沿调用链传播时返回 1。
状态码 2 表示挂起，状态码 4 表示不可捕获的内部错误。两者都要跳过托管异常处理器，
只有挂起路径可借助保存的续体恢复执行。

## 指令翻译（`translate/`）

- 每个 z42 基本块对应一个 Cranelift 块；`Br` / `BrCond` / `Ret` / `Throw` 译成原生跳转与返回。
  `Ret %r` 内联把返回值写进 `frame.ret` 并置 `frame.has_ret = 1`，不调 helper。
  `BrCond` 先调 `jit_get_bool`（返回 0 / 1，非 Bool 时返回 `JIT_GET_BOOL_ERR` 并挂异常）。
- 回边（后向 `Br`，以及有一个目标在后方的 `BrCond`）前内联 safepoint 快路（两次 load/store + 分支），慢路调 `jit_check_safepoint_slow`；函数序言内联栈深检查，越界调 `jit_stack_overflow`。
- 类型已知的整数 / 浮点标量运算、比较、转换、除余，以及部分字段读写，直接生成原生指令（寄存器缓存、loop-carried 驻留等见 [jit.md](jit.md)）。
- 需要运行时参与的操作通过 [helper 导入](dispatch-and-jit-bridge.md#jitee-helper-边界)完成，包括取局部变量 / 数组元素 / 对象字段地址（`LoadLocalAddr`、`LoadElemAddr`、`LoadFieldAddr`）及固定指针（`PinPtr` / `UnpinPtr`）。带 `ref` 实参的调用经 `call_entry` 的慢路径执行入口 `CopyIn` 与正常返回 / 异常展开时的 `WriteBack`，直接含异步挂起内建且接收 `ref` 实参的被调函数委托基线帧以保持续体恢复时的写回契约。
- Core 在准备优化 IR 时按函数检查支持范围；仅未接入原生翻译的冷门互操作指令（如 `CallNativeVtable`）触发 [逐函数降级](lazy-loader.md)。方法泛型、`ref` 参数与固定指针均不要求降级。

## 异常

异常值存在 `VmContext` 上（helper 用 `set_exception` 写入），不放线程本地变量。每个可能失败的 helper 调用后都检查返回值：

```
v = call jit_xxx(frame, ctx, …)
brif v, exc_block, next
```

`exc_block` 在编译期按异常表生成：

- 当前块不在任何 try 区间内 → `return 1`，向调用方传播；
- 在 try 区间内 → 先调 `jit_fatal_pending`（栈溢出等致命错误跳过所有 handler，直接传播），
  再按 catch 条目依次 `jit_match_catch_type` 比对类型，命中后取出异常值写进 catch 寄存器并跳转；
  通配 catch 直接进入；都不匹配 → `return 1`。

解释器和 JIT 共用抛出位置、堆栈、计数与观察者事件的记录逻辑。显式 `throw` 在查找处理器前报告一次
`ExceptionThrown`，跨帧传递同一个值时不重复报告。选中处理器后才报告 `ExceptionCaught`。
本帧显式抛出走 `jit_install_local_catch`，展开数为 0。指令或调用返回异常走 `jit_install_catch`，
与解释器一样记为 1。该值只描述当前捕获边，不累计整条调用链。没有订阅时不读取事件消息。

解释器和 JIT 共用 `exec::ops::exception::matches_typed_catch`。方法类型参数从当前调用帧读取，
类类型参数从接收者读取。含类型参数的捕获目标每次绑定后使用临时键，避免在不同实例间复用匹配结果。
方法泛型的类型化捕获本身不触发整函数回退。

## 实现入口

组件入口、编译器、翻译器和 helper 的位置见 [JIT 功能索引](https://github.com/z42-lang/z42/blob/main/src/runtime/crates/z42-jit/README.md)。

配置转换与安装边界见 [惰性逐函数 JIT · 配置输入](jit.md#配置输入)。

## Deferred

### runtime-jit-background-compilation: 批量或后台编译

Cranelift 编译在调用线程持编译锁执行。批量提交和后台调度需要先验证编译等待的成本，并明确
编译任务的包、Core 和机器码生命周期。发布路径需保留当前的失败回落和 GC 安全点语义。
当前未生成机器码的函数可以在解释器上执行。
