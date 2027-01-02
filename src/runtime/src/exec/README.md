# exec/

## 职责

保存引擎共享的调用状态、栈读取和指令执行语义。标量运算从 object 的 Value 取值，遵循统一的算术、比较与转换规则。无上下文的值格式化和盒装值哈希直接消费 object/value 原语；ToString 协议执行和异常编排仍由执行层承接。

## 功能索引

| 入口 | 职责 |
|---|---|
| `exception.rs` | 异常对象构造、传播和栈迹捕获（含异步挂起父帧因果栈迹拼接）；JIT 在执行状态中交接异常，原生回调在本次调用帧中保护异常根 |
| `symbol_resolution.rs` | 解析穷尽后的缺符号/歧义/实参数错误裁决与托管异常，不归上下文状态模块 |
| `ops/object/static_defaults.rs` | 静态字段声明类型的零值与值类型物化，需要加载和 GC 的执行语义 |
| `stack_guard.rs` | 原生栈余量、致命标记与报告；两个后端共用 |
| `init.rs` | 类型与包初始化屏障、执行、parked 等待及异常构造 |
| `thread_state/` | `ThreadExecState` 的帧栈、寄存器区、arena、异常槽、异步续体交接根与 JIT 中立头；每线程独立 |
| `../tasks/` | 异步任务调度（`task_sched/`）、`io_reactor.rs` 与 `async_cont.rs` 已独立为顶层域 `src/tasks/` |
| `state.rs` | `ExecState` 组合每 VM 引擎注册表、builtin 目录与栈分配策略；对象协议由 Core 单独持有 |
| `native_call_services.rs` | native 调用与 owned pin 提供方契约；门面在创建 VM 前登记，worker 共享 |
| `active_vm.rs` | native-interop 回调的活动 VM TLS 与激活 guard；底帧与宿主重入共用，退出时恢复前一上下文 |
| `engine/` | Engine / ActiveTier 注册、`BaselineTier` / `OptimizingTier` / `AotTier` / `CompositeTier` 纯 C ABI 适配、调试挂钩、原生续体恢复与 OSR 交接；门面按五种运行模式（`full-interp`/`full-jit`/`full-aot`/`aot-jit`/`aot-interp`）装配，后端持有代码及激活；corelib 的反射、attribute 和线程回调也经此入口 |
| `ir_lower/` | 引擎中立的 IR 降级桥（在线 `IrFunction` + `CachedIrFunction` 与无 VM 离线站点 Cookie 降级 `offline.rs`），供 `z42-interp`、`z42-jit` 与离线 AOT 编译共享 |
| `services/` | Core 暴露给执行组件的 6 张纯 C ABI 域服务表（`FrameService` / `ObjectService` / `ArrayService` / `StructService` / `DispatchService` / `CodegenService`，含 AOT 奇数标记站点 Cookie 惰性解码器 `aot_sites.rs`）及进程常量 `VmLayout` |
| `ops/call.rs` / `ops/stringify.rs` | 冷 Call/FnRef 绑定及 ToString 协议执行，调用经已注册 Engine |
| `call/entry.rs` | 程序入口参数校验、GC 根保护、引擎派发与类型化调用失败 |
| `call/engine_guards.rs` | 栈底激活安装 VM / heap TLS，最后一帧退出恢复；支持嵌套宿主重入 |
| `call/`（经 exec 根再导出） | 共享帧记录和栈分配策略从 `exec` 根访问。帧栈和各类帧内 arena 由执行层封装 |
| `call/builtin_dispatch.rs` | 按 ID / 名称派发 builtin，按 `(provider, export)` 派发模块函数；共享计数、异常与 void 语义，门面提供 callable 表 |
| `call/builtin_abi/` | builtin 参数、返回值、阻塞调用协议及错误映射；corelib 与 interop 只提供实现 |
| `call/outcome.rs` / `call/forward.rs` / `call/type_param_env.rs` | 共享执行结果、Native 桩折叠和激活类型实参 |
| `ops/structs.rs` | struct 分配（`StructAlloc` 站点经 `StructTypeCell` 记住解析过的类型）、复制、装箱（`box_struct_slot` 从槽位直接写新盒子）、拆箱和符号化字段检查，两个后端仅保留帧适配 |
| `stack.rs` | 栈快照、栈迹格式与根遍历；沿用所属线程 / 暂停所属线程的读取约束 |
| `ops/vcall.rs` / `ops/obj_new.rs` / `ops/cast.rs` | 共享派发、构造与类型判定的加载/初始化/异常编排，纯事实查询来自 `metadata/dispatch` |
| `ops/references.rs` | ref 位置的读取与写回；解释器和 builtin ABI 共用，数组/字段委托 objops 屏障 |
| `ops/convert.rs` | 值级数值转换入口（委托 `z42-abi::scalar::convert_primitive`） |
| `ops/semantic_builtins.rs` | 编译器直接发射的 VM 语义内建（基元/struct 装箱、接口协变投影、导入 struct 适配、值类型等值/哈希及 `__async_suspend`/`__sync_await`/`__sync_task` 桥接） |
| `engine_parity_tests/` | 跨引擎白盒一致性测试（`baseline_tests.rs` 覆盖 `z42-interp` 基线路径，其余子模块覆盖 `z42-interp` / `z42-jit` 双引擎语义与分层对账） |

## 基础用法

执行消费者通过 `exec::invoke` 调用基线引擎，通过 `exec::invoke_mode` 按显式模式调用所属 VM 的引擎。`Engine`、`TierBackend` 和 `Initialization` 是共享执行契约。解释器和 JIT 通过 `components::bridge` 登记引擎和 tier，执行层持有注册表和后端代码租约。
两个后端通过 `current_tier(ctx)` 读取当前线程的 tier。JIT 安装后及栈底帧入口通过 `refresh_tier(ctx)` 刷新。`push_frame(ctx, frame)` 通过同一上下文压入帧并在栈底帧安装 VM 和堆的线程局部状态，`pop_frame` 在末帧退出时恢复。采样通过组件桥取得所属线程的帧名。崩溃报告只读取本线程的帧和其他线程发布的深度。

`Ref`、`PinnedView` 和 `StructRefHeap` 的描述符通过 `ThreadExecState` 的类型化方法创建、查询和校验。执行层在创建时发布 arena 长度，退栈时回收对应槽。GC 经执行层扫描临时值的根。

解释器通过执行状态分配栈对象，共享数组操作负责分配栈数组。执行层校验槽索引和创建帧号，封装访问与退栈回收。GC 通过执行层扫描对象引用字段和数组元素。

解释器和 JIT 通过共享执行操作分配、复制和访问帧内 struct。装箱从执行层取得快照，GC 通过执行层扫描 struct 的引用叶子。

两个引擎各自管理激活帧的寄存器缓冲，并通过 `AbiRegBuffer` 注册进 `FrameStack` 供 GC 根扫描与异常栈回溯读取。

解释器和 JIT helper 直接从 `z42_rs::engine::scalar` 调用共享纯标量原语；Core 的 `ops/convert.rs` 提供 `Value` 级转换桥接。异常对象的构造和传播由调用方处理。

JIT 通过 `ThreadExecState` 交接异常。原生回调在返回宿主前固定托管异常，由当前原生调用帧在消费或退出时释放根。

对象能力契约位于 `object/protocol.rs`；执行层借用 Core 已绑定的服务，保留托管调用、异常和文本物化。
堆字段、数组及 struct 写入和插入屏障由 object 根接口提供；exec 负责 IL 检查、缓存、类型解析和帧适配。struct 装箱传入已解析的 TypeDesc，快照与存储地址查询直接消费 object。

## 如何测试验证

仓库根运行 `./xtask test runtime` 与 `./xtask test e2e`。定向验证：

```bash
(cd src/runtime && cargo test --workspace exec::ops::convert:: -- --test-threads=1)
```

## 关联文档

共享语义和后端一致性见 [解释器与 JIT 语义](../../../../docs/internals/src/runtime/interp-jit-semantics.md)。

## 核心文件

`mod.rs` 汇总 call、stack 与 ops；`ops/convert.rs` 与同目录的 `convert_tests.rs` 保存转换桥接与测试；纯标量算术/比较/除余/位运算规则单一归属于 `crates/z42-abi/src/scalar.rs`。

栈分配开关由门面构造时提供的每 VM 策略决定。Rust 辅助函数 `exec::stack_alloc::stack_alloc_enabled` 与 `stats_enabled` 显式接收 `&VmContext`；worker 复用 Core 的策略，执行层不解析配置字符串。

`call/stack_alloc.rs` 的数组槽同时保存元素类型和解析后的存储模式。初始化与 `ops/object/array.rs` 的下标写入共用 `ArrayMode::stored_value`，保持栈数组和堆数组的整数读回结果一致。
