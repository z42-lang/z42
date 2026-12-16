# 并发与异步（AsyncRuntime2）

> 代码：`src/runtime/src/exec/task_sched/`、`src/runtime/src/corelib/core/task.rs`、`src/runtime/src/threads/`、`src/runtime/src/exec/async_cont.rs`、`src/runtime/src/object/continuation.rs`、`src/runtime/src/corelib/core/threading.rs`、`src/runtime/src/corelib/core/monitor.rs`、`src/libraries/z42.threading/`
> 相关：[VM 总体架构](vm-architecture.md) · [JIT 后端](jit-design.md) · [同步原语](sync-primitives.md) · [GC 子系统](gc.md) · [逃逸分析](escape-analysis.md)
> 状态：M0、M1 已落地。M2 已接入本地任务调度、结构化作用域与取消。计划在 M3 接入多核调度与非阻塞 Reactor。

z42 的并发分两层：已落地的 **OS 线程 + 托管同步原语**，以及面向高并发 I/O 的 **改良版 `AsyncRuntime2` 异步机制**（运行时按需捕获 `Continuation` 堆链、同物理调用 ABI、显式 `async`/`await`/`sync`、结构化并发与任务树取消）。

---

JIT 的挂起捕获统一由 Core 的 `DispatchService::call_builtin`（`src/runtime/src/exec/services/dispatch.rs`）完成，在 `__async_suspend` / `__await_task` 挂起时调用共享 `async_cont::capture_frame` 并向 `z42-jit` 返回 `ComponentStatus::SUSPENDED`（对应机器码 `JIT_STATUS_SUSPEND = 2`）。共享捕获逻辑不依赖 JIT 帧类型，恢复仍经基线引擎执行。

### 跨线程等待与调度公平性

每个 VM 在移除 Join 句柄之前，用 OS 线程 ID 检查等待链。发现直接或间接环时抛出 `ThreadException`，保留被等待方的句柄。登记成功后先释放锁，再进入 GC 可扫描的阻塞区。等待边由 RAII 守卫移除。此检查只覆盖 Join，不能发现混合锁与 Channel 产生的死锁。

每个载体线程每 32 次取任务会优先查询一次共享队列，避免反复 Yield 的本地任务饿死来自其他线程的完成通知。两条队列内部仍按 FIFO 取出。这个间隔按取任务次数计算，无法抢占未让出的运行中任务。

### 同步回调的退出与清理

普通调用可以把挂起交给调用方，显式同步桥接可以驱动续体直至完成。对象构造指令、反射的无参激活、特性工厂和字符串化回调没有这样的交接点。它们遇到挂起时必须拒绝本次操作，不能发布尚未构造完成的对象或覆盖结果槽。用户抛出的异常仍保留原始值。

拒绝挂起时，当前线程取走未交接的续体链，同时清除 JIT 所读的挂起标志。若链头带有等待槽，调度器撤销任务和取消订阅，释放等待目标的持久根。捕获帧时若结构体装箱失败，也由仍持有链头的捕获方完成清理。已经正常交给调度器的续体继续按原有协议恢复。

### 入口恢复与退出

宿主入口、线程入口、反射静态调用和原生模块回调使用共享的同步完成逻辑。调用前检查 VM 是否还能执行，调用或恢复后优先传播首次致命报告。若恢复前 VM 已终止，先丢弃尚未交接的挂起链并撤销等待。普通托管异常保持原值，由调用方决定如何处理。需要向外传递挂起的异步调用仍由调用帧捕获续体。

根续体等待期间，调度器负责保留等待目标。若挂起标记后没有调用帧，或执行其他任务时发生致命错误，调度器撤销等待登记并释放目标根。普通任务遇到无调用帧的挂起标记时也执行相同清理。

入口帧退出后，返回对象或未捕获的异常仍可能在分离任务收尾期间被访问。入口将它们保留到收尾和异常格式化结束。收尾期间一旦发生致命错误，调度器停止执行后续任务，恢复原任务标识，由入口报告致命错误。

## 问题与目标

传统编译期状态机异步模型（如早期 C# `async Task<T>`）存在八类结构性痛点：函数染色迫使同一逻辑维护同步与异步两套实现、`Task<T>` 与 `ValueTask<T>` 二分及堆分配、`SynchronizationContext` 隐式捕获死锁与 `ConfigureAwait(false)` 噪音、游离任务与 `async void` 异常丢失、阻塞占死线程池、`IDisposable`/`IEnumerable` 与高阶函数双协议分裂、`CancellationToken` 参数传染、以及 `MoveNext` 状态机膨胀与异常断栈。

z42 异步机制的设计目标与硬约束：

| 目标 | 判据与约束 |
|---|---|
| **同步快路径零额外开销** | 不挂起时（内存流、缓存命中、内核缓冲已就绪、无争用锁）不分配 `Task` 或 `Continuation`；JIT 快路径复用既有异常分支 `brif v != 0`，同 runner A/B 基准相对纯同步调用无显著回退 |
| **消除同步/异步双份业务代码** | 单份源码编出单份字节码，通过同 ABI 效应收窄覆写（`sync <: async`）、高阶透传收窄与 `sync` 桥接同时服务同步与异步调用方 |
| **遵守 VM 与 GC 核心不变量** | 原生层不持有任何 GC 值；`FrameStack` 与 `reg_pool` 保持载体线程本地独占；分代写屏障与栈分配生命期严格内存安全 |
| **结构化并发与零参数取消** | 并发任务受词法作用域围栏约束，杜绝无主孤儿任务；超时与取消沿任务树隐式传播，不污染业务函数签名 |
| **全执行档位一致** | Interp、Cranelift JIT、规划中的 AOT 与 `wasm32` 宿主步进共享同一套挂起恢复语义 |

---

## 设计与实现

### 当前已落地的并发底座

运行时已具备跨线程共享堆与协作式停顿地基，异步机制直接建于其上：

- **`VmCore` / `VmContext` 分离**：`Arc<VmCore>` 持有共享 `Heap`、身份表与静态字段；每条 OS 线程独占固定地址的 `VmContext`（`FrameStack`、`reg_pool`、帧局部 arena、TLAB 与 safepoint 计数器）。`Heap`、`VmCore`、`Value` 与对象句柄均满足 `Send + Sync`。
- **真线程与托管同步原语**：`Std.Threading.Thread` 映射 OS 线程；`Mutex<T>`、`RwLock<T>`、`Channel<T>`、`Timer` 全部用 `.z42` 实现，托管值存放在普通对象字段上由 GC 追踪，原生层仅提供不含 `Value` 的 `Monitor`（见[同步原语](sync-primitives.md)）。
- **两段式阻塞 Builtin ABI**：`src/runtime/src/exec/call/builtin_abi/` 的 `Blocking::new(..).then(..)` 已将网络与同步 builtin 拆为「未 park 取句柄 → `Send + 'static` 无 GC 等待 → 恢复后物化托管结果」，可直接对接异步挂起与阻塞卸载池。
- **Safepoint 停顿协议**：Interp 与 JIT 在函数入口、循环回边与调用返回处均已插桩节流计数器（见 [GC 子系统](gc.md)）。

---

### 底层执行模型：同 ABI 按需续体（AsyncRuntime2）

#### 统一调用约定

编译器**不生成状态机合成类，也不对函数做同步/异步双倍编译**。所有函数沿用 [JIT 后端](jit-design.md) 同一物理签名：

```rust
pub type JitFn = unsafe extern "C" fn(frame: *mut JitFrame, ctx: *const VmContext) -> u8;
// 0 = 同步完成（返回值在 frame.ret）
// 1 = 抛出异常（异常在 ctx.pending_exception）
// 2 = 发生挂起（Continuation 链头在 ctx.async_cont）
```

```mermaid
sequenceDiagram
    participant Caller as 调用方 A (async)
    participant Mid as 中间层 B (async)
    participant Leaf as 叶子 I/O 原语
    participant Heap as TLAB / VarRegion

    Note over Caller,Leaf: 快路径（未阻塞）
    Caller->>Mid: 普通调用
    Mid->>Leaf: try_io() 就绪
    Leaf-->>Mid: 返回 0 (结果在 ret)
    Mid-->>Caller: 返回 0（零堆分配、零新增快路径指令）

    Note over Caller,Leaf: 挂起慢路径（遇 WouldBlock / 争用 / 延时）
    Caller->>Mid: 普通调用
    Mid->>Leaf: try_io() -> WouldBlock
    Leaf->>Heap: 分配根 Cont_Leaf，向 Reactor 登记整数 WakerId
    Leaf-->>Mid: 返回 2
    Mid->>Heap: 分配 Cont_Mid（仅存存活寄存器 + resume_site），令 Cont_Leaf.next = Cont_Mid
    Mid-->>Caller: 弹出 VmFrame、归还 reg_pool，返回 2
    Caller->>Heap: 分配 Cont_Caller，令 Cont_Mid.next = Cont_Caller
    Caller-->>Caller: 弹出 VmFrame；载体线程栈深归零，切换执行下一就绪任务
```

关键不变量：

1. **`FrameStack` 免锁协议不变**：挂起展开完毕后，物理帧全部弹出、寄存器数组当场归还当前线程 `reg_pool`，`FrameStack` 始终留在载体线程本地且切换任务时深度为 0。
2. **原生层不持 GC 值**：`Continuation` 是 `VarRegion` 上的普通托管块，由既有分代 GC `MarkRing` 追踪；Reactor、时间轮保存纯整数 `(TaskId, generation)` / `WakerId`，`Monitor` 等待队列保存非托管唤醒器的弱引用。若后续对 `Continuation` 做线程本地池化，仅限回收 `age == 0` 且未进记忆集的年轻块。
3. **局部循环恢复 `O(1)`**：链表方向为 `callee_cont.next = caller_cont`。内层循环反复 `await` 挂起时，外层已捕获的 `Continuation` 静置堆上不重复退栈，仅在被调函数最终返回 `0` 或 `1` 时才顺 `next` 恢复外层帧。
4. **存活位图由 VM/JIT 按 CFG 惰性派生**：挂起点存活寄存器位图**不写入 `.zbc`**，由 VM/JIT 在函数首次挂起或编译时从已解码的 IR 基本块 CFG 做反向活跃分析计算并缓存于 `Function`，保证单一真相源并避免位图与指令流漂移；泛型 `async` 方法在 `await` 后消费方法级型参 `T` 时，`Continuation` 一并保存 `method_type_args`。

#### 跨挂起点内存安全与优化管线契约

物理帧弹出时会截断帧局部 arena，编译器与优化管线须共同维护四条边界：

- **显式 IR 挂起屏障**：IR 以显式挂起指令标记每个 `await` 位点（覆盖静态调用、`VCall` 与 `CallIndirect`）：
  - `IrEscapeAnalysis`：在任一可挂起位点之后仍存活的寄存器一律判逃逸，走堆分配，不标 `StackAlloc`（不跨 `await` 的临时分配照常栈分配）；
  - `IrLoopAllocReuse`：跨越挂起位点的循环分配禁止槽位复用；
  - `IrLicm` / `IrPureFunctionTable`：挂起位点视为效应屏障，禁止跨位点外提可变读；
  - `IrInline`：允许将同步函数或 `async` 函数内联入 `async` 函数，允许将已静态收窄为同步的透传调用内联入同步函数；**禁止**将含真实挂起点的 `async` 函数内联入非 `async` 函数，以保留 `sync` 桥接帧边界。
- **禁止跨帧地址**：`async` 方法禁止声明 `ref` / `out` 形参；`ref` 局部变量、`LoadLocalAddr` 取址结果及 `pinned` 块内禁止跨越或包含 `await`。
- **值类型 `struct` 与 `finally` 保活**：跨 `await` 存活的 `Value::StructRef` 在捕获时装箱为 `BoxedStruct` 存入 `Continuation`，恢复进新帧时拷回新帧 `struct_arena` 以维持局部值原地修改语义。恢复前记录结构体槽的起点，恢复失败、返回或再次挂起时回收这批临时槽。直接返回的临时值先装箱，调用方已有的槽保持原有归属。恢复时交付的异常对象在首个安全点前固定为根，直至写入捕获寄存器或向外传播。`try`/`catch`/`finally` 均允许 `await`（编译器合成的 `catch_finally` 已将待重抛异常存入普通帧寄存器 `allReg`，随活跃寄存器自动保活）。
- **跨包元数据通道**：类级 `$MustDispose`、方法级 `$Async` / `$PassthroughAsync`、形参与返回委托级 `$AsyncDelegate` 复用 `.zpkg` `SIGS` 段既有的 `attr-ref` 哨兵通道（与 `$ByRef`、`$Deprecated` 同路），不破坏自举种子构造器 ABI。

---

### 语言规则与双份函数消除

#### 核心动作与约束

异步方法返回类型直接写结果类型 `T`（`public async User LoadUser(Stream s)`），**不存在 `Task<T>` 返回包装，也不存在 `ValueTask<T>` 或 `SynchronizationContext`**。`Task` / `Task<T>` 仅表示已分叉运行中的并发任务句柄。

| 构造 | 适用上下文 | 语义与编译期检查 |
|---|---|---|
| `await expr` | `async` 函数与 REPL 顶层 | 等待异步调用或 `Task` 句柄；对已静态收窄为同步的表达式写 `await` 发冗余警告 |
| `sync expr` / `Task.BlockOn(...)` | 仅非 `async` 函数 | 同步桥接入口（在 `async` 函数内写 `sync` 报编译错误）；`sync expr` 为上下文前缀操作符，无闭包分配，快路径返回 `0` 时不 park 线程直取结果 |
| `s.Spawn(expr)` | `TaskScope` 作用域内 | 启动并发子任务，支持直传单次异步调用（无闭包分配，实参在父帧即时求值）与多语句块 `async` lambda |

- **必消费规则**：`async void` 仅表示「异步且无返回值」，绝非 C# 式的无主后台触发。任何 `async` 调用（含 `async void`）若未被 `await`、`sync` 或并发组合入口消费，一律报编译错误。
- **重载与多播禁令**：`async` 不参与重载签名区分（同参同名同步与 `async` 方法报重复定义错误）；`event` 与多播委托保持纯同步，禁止对 `async` 委托做 `+` / `+=` 多播组合（异步事件流走 `Channel<T>`）。
- **泛型重载统一前置筛选**：`OverloadBinder` 在候选适用性阶段前置方法级型参统一可行性核查，统一冲突则排除该泛型候选，确保异构 `Task` 实参能正确回落至非泛型 `Task` 基类重载。

#### 消除「同步/异步两套实现」的机制

1. **同 ABI 单调效应收窄覆写（`sync <: async`）**：子类可用普通同步 `override` 零包装覆写基类或接口的 `async` 方法（如 `MemoryStream.Read` 覆写 `Stream.Read`）。**收窄单调不可逆**：一旦某层覆写为同步，其所有子类必须保持同步。持 `MemoryStream` 静态类型时在同步函数内直调；持 `Stream` 抽象类型时单份 `async` 解析器同时服务内存流（零分配同步快路径）与网络流（阻塞时挂起）。
2. **高阶函数显式 `async` + 透传收窄**：委托类型带效应位并满足 `Func<T, U> <: async Func<T, U>`。高阶方法显式标 `async`（如 `public async List<U> Map<U>(async Func<T, U> mapper)`），仅编译一份字节码；对 `non-virtual` / `sealed` / `static`（或受单调约束）且仅 `await` 委托形参的方法记录 `$PassthroughAsync`，当传入的全部 `async` 委托实参均为静态同步时，调用点自动收窄为同步。
3. **协议兼容与形状匹配**：`Std.IDisposable` 与 `Std.Collections.IEnumerable<T>` / `IEnumerator<T>` **保持同步**以保障既有代码零破坏；`using` 与 `foreach` 在 `async` 函数内通过形状匹配识别 `public async void Dispose()` 与 `public async bool MoveNext()` 并自动插入 `await`（不引入 `IAsyncDisposable` / `IAsyncEnumerable` 或 `await using` / `await foreach`）。对含 `Cancel()` 的异步作用域守卫（如 `TaskScope`），编译器在 `using` 合成的异常捕获分支 `catchAllL` 中显式先发 `r.Cancel()` 再发 `await r.Dispose()`，且正常与异常两条释放路径均自动包裹取消屏蔽。

---

### 结构化并发、组合子与取消树

调度器的任务表和等待状态由 `TaskRuntime` 私有持有，诊断只读取快照。`task_object` 集中处理托管字段，驱动层通过 [`PersistentRoot`](native-gc-contract.md) 接管已出队的任务环境和续体的根。等待槽移除后，`wait` 立即将目标根交给 `RetiredWait`，由它保活到结果交付或错误退栈结束。重复移除不会再次接管根。`scope` 负责作用域成员与取消关系，`wait` 负责登记等待与仲裁。批量等待直接遍历数组，字段槽只在一次遍历内按类型描述符身份复用。

`ambient` 只借用 `ThreadExecState` 来处理截止时间、取消绑定与作用域继承。任务局部值的读写额外借用堆。五种等待入口共用 `wait_context`，在一个任务分片内读取取消节点与截止时间。屏蔽取消时仍保留等待者身份，根执行使用载体线程的绑定。

`ScopeRegistry` 独占作用域记录，负责子任务登记、关闭、故障计数和最后一个子任务的汇合判定。它在分片锁内决定需要取消的节点和需要唤醒的等待槽，再由调度器在锁外执行。等待槽发布后再次检查子任务是否已经全部结束，覆盖最后一个子任务先于等待槽完成的情况。故障结算和收集只借用堆，作用域已移除时立即释放迟到故障的根。

调度量子遇到 VM 内部错误时，驱动层保留原始报告，先标记 VM 致命错误，再发布任务失败终态并唤醒等待者。作用域不会收到可捕获的托管异常。

#### 调度启动与两档并发形态

- **Queued Start**：`Spawn` 将子任务（含独立 `CancelNode`、实参值与父任务 `TaskLocal` 写时复制快照）推入当前 worker 的线程本地无锁工作窃取队列，保证多核真并行、不卡 `Accept` 循环，且使 `VmContext.current_task` **严格非嵌套**（仅在调度器顶层循环切换）。
- **两档并发与临时任务寿命规则**：
  - **动态作用域**：`using var s = Task.Scope();`（一败即停 Fail-Fast）与 `using var s = Task.Supervise();`（互不取消，出口将未被显式接管的异常聚合为 `AggregateException`）。`TaskScope` 与同步 `ScopeGuard` 均标内建 `[MustDispose]`，编译期强制声明在 `using` 语句中且禁止逃逸至字段或返回值。
  - **表达式级临时任务**：仅在**被 `await` 消费的调用参数位**允许将未 `await` 的异步调用直传给 `Task` / `Task<T>` 形参（禁止用于非 `await` 调用及 `Settled` / `WhenEach`）。`await Task.WhenAll(A(), B())` 降级包裹 `Task.Scope()`；`await Task.WhenAny(A(), B())` 降级包裹 `Task.Supervise()` 加 `finally { __s.Cancel(); }`（单分支快速失败不误杀健康备节点，完整表达式结束时自动取消并收尾未完分支）。组合子自身绝不越权取消外部传入的 `Task` 句柄。

#### 四象限对称组合子与异常接管

| 组合子 | 全部（All） | 任一（Any） |
|---|---|---|
| **求成功值**（失败抛错） | `WhenAll`：全成功返 `(A, B)`（2..8 元组）/ `T[]` / `void`；一败即抛首错 | `WhenAny`：首个成功返 `T` / `void`；全败抛 `AggregateException` |
| **等完成态**（仅接句柄，不抛错） | `WhenAllSettled`：全部完成后返 `void` | `WhenAnySettled`：任一完成后返 `void`（异构探测） |

- **空数组边界**：`WhenAll([])` / `WhenAllSettled([])` / `WhenEach([])` 立即同步返回空结果；`WhenAny([])` / `WhenAnySettled([])` 立即抛 `ArgumentException`，避免永久挂起。
- **异常接管（Observed）唯一判据**：仅 `await t`（含 `sync t` / `BlockOn(t)`）、读取 `t.Exception`、或调用 `await t.ResultOr(fallback)`（子任务自身失败返 `fallback`，外层超时/取消仍穿透外抛）标记该任务异常已接管；纯状态属性 `IsCompleted*` / `IsFaulted` 无副作用。`Scope` 清理阶段兄弟任务额外抛出的非取消异常经运行时诊断钩子记录计数。

#### 任务树取消、`TaskLocal<T>` 与多路复用

- **异常分离**：`z42.core` 新增 `Std.OperationCanceledException : Exception`；既有 `Std.TimeoutException : Exception` 保持独立继承链（防止 `ProcessTimeoutException` 被误捕为任务取消）。
- **分层取消树**：每个任务持 `CancelNode`，父取消自动向下级联，`task.Cancel()` 仅取消该任务子树（且被主动取消的子任务在 `Scope` 出口不计为未处理错误）。`using var _ = Task.Timeout(ms);` 仅在任务上下文压栈 `i64` 单调截止时间戳（快路径零堆分配，挂起进 Reactor 时才登记时间轮，到期抛 `TimeoutException`）。外部事件通过 `CancellationSource` 配合 `using var _ = Cancellation.Bind(src);` 接入并在离开作用域时自动解绑。
- **原子单赢家仲裁**：每个挂起等待槽以 `AtomicU8`（`Waiting / IoReady / Canceled`）做单赢家 CAS，物理杜绝 I/O 就绪与取消并发到达时的双重恢复（Double-Resume）。
- **跨线程上下文与通道复用**：`TaskLocal<T>`（`Value` 与 `using var _ = local.With(v);`）提供随任务迁移、子任务写时复制继承的上下文存储（未用时零开销）；`Selector` 提供循环内零闭包、零分配且支持 `break`/`return` 的多 `Channel` 与超时复用。

---

### 调度器、PAL Reactor、反射与可观测性

- **PAL Reactor 与阻塞池**：在 `src/runtime/src/pal/` 新增 `pal/io.rs`（`sys/unix` 封装 `kqueue`/`epoll`，`sys/windows` 封装 `IOCP`，`sys/wasm` 对接宿主回调），非阻塞 TCP/UDP/TLS 与单调时间轮统一接入；CPU 重活与同步阻塞调用经 `Task.RunBlocking` 投递独立阻塞线程池；若异步 worker 线程因嵌套同步函数进入 `sync` 阻塞，调度器自动唤醒补偿 worker。`Monitor` 的持有者身份从 `ThreadId` 扩展为 `ExecOwner`（`OsThread | Task`），使 `Mutex<T>` / `RwLock<T>` / `Channel<T>` 在 OS 线程与异步任务间双向互通。
- **宿主 C ABI、REPL 与反射**：`z42_host_invoke` 调 `async` 入口默认 `block_on` 兼容既有宿主，新增非阻塞 `z42_host_poll(vm, budget)` 服务游戏主循环与 `wasm32`；REPL 顶层支持直写 `await`；`MethodInfo` 新增 `IsAsync` 与 `InvokeAsync`（同步 `Invoke` 自动 `BlockOn` 解包），`z42.harness` 支持 `[Test] async void`。
- **可观测性**：`exception.rs` 的 `populate_stack_trace` 在活跃帧之后沿当前任务的 `Continuation.next` 链拼接完整异步栈，跨子任务重抛时追加分隔行与父任务栈；采样 Profiler 同步遍历 `Continuation` 链输出不断裂火焰图；`RuntimeCounters` 统计 `async_suspensions`、`tasks_spawned`、`carrier_compensations`，`Z42_TASK_DUMP` 导出在途挂起任务。

---

### 标准库边界与分阶段路线

- **保持同步**：`Std.IDisposable`、`IEnumerable<T>` / `IEnumerator<T>`、`Stream.Close`/`Dispose`（TLS 优雅关闭改显式 `await tls.Shutdown()`）、`z42.core` 的 `File.*` 静态一次性 Vfs 辅助、`MemoryStream` / `StringReader` / `StringWriter`（单调收窄覆写）、`event` 与多播委托、非阻塞 `Try*` 方法。
- **升级为 `async`**：`Stream.Read`/`Write`/`Flush`、`StreamReader`、`BinaryReader`、`JsonValue.ParseStream`、`z42.net` 全系网络 I/O、`Mutex`/`RwLock`/`Channel` 的等待型方法。

| 阶段 | 范围 |
|---|---|
| **M0** | `Std.OperationCanceledException`、`AggregateException(Exception[])`、`Stream : IDisposable`、内建 `[MustDispose]` 编译期检查与 `$MustDispose` 跨包哨兵 |
| **M1** | `async`/`await`/`sync` 前端绑定、单调收窄与透传收窄、泛型重载前置统一、`using`/`foreach` 异步形状、优化管线挂起屏障、CFG 惰性存活位图、Interp/JIT `status = 2` + `Continuation` 捕获恢复、异步 `StackTrace`、`MethodInfo.InvokeAsync`、REPL 顶层 `await` |
| **M2** | `Task` / `Task<T>` / `TaskScope` / `ScopeGuard` / `TaskLocal<T>` / `TaskPromise<T>` / `TaskEachSequence<T>`、四象限组合子与临时任务降级、Queued Start 本地队列、`CancelNode` 树与 `Task.Timeout`、Task-aware `Monitor`、`Selector`、`[Test] async` |
| **M3** | `pal/io.rs` Reactor、非阻塞网络与时间轮、Work-Stealing 多核池、`RunBlocking` 卸载池、`sync` 补偿线程、`z42_host_poll`、异步火焰图与 `Z42_TASK_DUMP` |
| **M4** | `z42.io` / `z42.net` / `z42.threading` 签名升级与三本书参考/学习文档同步 |

---

## 问题与后续

调度任务、手动 Promise 和 `RunBlocking` 共用终态发布流程。只有取得完成权的一方能写入载荷、发布状态、交付等待者和释放持久根。
手动 Promise 按完整整数检查完成模式，非法值不能抢占完成权。工作线程抛出的托管异常保留原对象。
工作线程不能异步挂起，发生挂起时先撤销等待，再尝试构造 `InvalidOperationException`。
若构造失败或 VM 已有致命错误，保留首个致命诊断并将任务置为失败，避免任务永久等待。正常调度的挂起仍由续体处理。

M2 的 `TaskRuntime` 使用载体本地就绪队列启动子任务，使用共享队列接收跨线程唤醒。两队列各自先进先出，本地优先。`ReadyQueue` 在共享队列锁下复查等待条件并进入条件变量等待。任务或等待槽的发布方先释放分片锁，再经共享队列锁同步并通知驱动，避免检查到休眠之间漏掉通知。任务先写托管结果或异常，再发布终态并唤醒等待者。`RunBlocking` 目前每次调用创建一条 OS 工作线程，并在托管回调退栈后保持活动堆，供结果装箱使用。M3 将接入独立阻塞线程池。

定时队列和回调目标属于同一调度器。等待、延时、选择器与 `CancelAfter` 入口从同一份 `Arc<TaskRuntime>` 借用队列，调用方不能另传回调目标。定时驱动只依赖 `TimerTarget`，首次启动后台线程时保存目标的弱引用。后台线程和同步轮询均在队列锁内按截止时间、登记序号取出到期批次，释放锁后再交付。调度器关闭时清空队列，唤醒工作线程并拒绝新登记。

`Thread` 与 `Task.RunBlocking` 的工作线程共享父线程的 VM 堆。启动方在闭包仍可达时生成一次冻结环境快照，用独立于 ABI 调用帧的持久根保活。工作线程注册后经根句柄读取快照，零捕获函数不传环境。线程启动失败、异常退出和正常返回都由守卫释放根。

`Selector` 先读取各分支的通知纪元，再尝试认领并按原纪元订阅。通道的无状态变化探测只释放锁，避免选择器自己的探测使纪元失效并阻碍调度器运行待执行的生产者。普通通道、互斥锁和读写锁的阻塞方法仍使用 OS 等待，异步签名升级归 M4。

`WaitRegistry` 管理等待槽的登记、挂起、唤醒与移除。先唤醒时，执行驱动在退栈后将任务放回本地队列。先挂起时，只有胜出的通知方将任务放入全局队列。根驱动在分片锁内检查等待结果。已完成或已移除的槽均视为就绪，根任务无需进入共享队列。通知、入队和解除其他表的订阅均在释放分片锁后执行。

任务在发布终态时取得单调完成序号。`WhenEach` 按该序号选择最早完成的候选，`WhenAny` 选择最早成功的候选，`WhenAll` 重抛最早失败或取消的候选异常。多个生产者的唤醒通知可乱序到达。等待槽退出时从其他候选解除订阅。

只读查询在扫描前固定完成序号上限，逐项校验任务并选择上限内最早的候选。重复任务保留第一个位置，即使已找到最早序号，仍校验余下元素。需要挂起的批量任务等待保留稳定的 ID 列表，供唤醒仲裁和退订使用。`Selector` 逐对读取监视器和纪元，数组借用在挂起前结束。等待槽持有唤醒器，监视器队列只保存弱引用。提前返回、取消或超时清理等待槽后，无须等到下一次信号才释放唤醒器。监视器在扩容前回收失效项，发信时在锁外升级弱引用，已在途的通知仍由等待槽单赢家仲裁。

普通任务与 Promise 通过 `TaskRegistry` 共用终态发布协议。完成方先在分片锁内取得唯一结算权，释放锁后写入托管字段，再在同一分片锁内发布终态、分配完成序号并取走等待者和任务根。未发布就退出时，守卫归还结算权。订阅与终态发布使用同一把锁，发布前登记的等待者由完成方通知，发布后到达的订阅者自行处理已完成状态。作用域仍需查询异常观察标记时，托管句柄的回收只做标记，等作用域收集异常后才移除任务记录。

任务记录的写入由 `TaskRegistry` 封装。快速探测只在任务已结束时标记异常已观察。驱动挂起任务时先移交续体根，再登记停放。若任务记录已经移除，驱动在分片锁外释放续体根并撤销等待槽。

异步等待的立即返回路径和恢复路径共用终态读取与异常堆栈拼接。同步等待和根驱动在每轮调度前检查 VM 的致命状态，包括从空闲等待醒来时。若其他工作线程已报告致命错误，驱动保留首份诊断，停止分派并释放根驱动仍持有的等待槽。立即返回路径也在观察目标任务之前检查该状态。

由调度器或阻塞工作线程驱动的任务进入终态后释放执行期 GC 根。手动 Promise 的生产者与正在等待结果的调用持有托管句柄。句柄回收后，调度器释放任务记录，尚未收敛的作用域可以继续读取异常接管标记，直到作用域退出。线程共享 GC 堆与静态字段，程序员通过 `Mutex<T>`、`RwLock<T>` 和 `Channel<T>` 管理数据竞争。

作用域收集子任务异常时，收集方接管原有的异常根，按结算顺序把未观察的异常写入结果数组。数组构造完成或收集提前退出时，收集方统一释放这些根。移除作用域后才到达的异常仍由结算方直接释放。

`Task.Cancel()` 从任务创建时的取消树根节点传播。`Cancellation.Bind` 为当前代码建立关联外部令牌的活动节点，任务本身仍可取消在绑定前派生的后代。

调度器运行任务时从任务记录读取活动取消节点和截止时间。根调用在载体上保存自己的取消节点与截止时间。分离任务从独立的取消根开始，初始截止时间为空。

派生任务挂起时随 continuation 保存取消屏蔽状态。恢复等待结果前，调度器先恢复该状态，退出任务时还原载体原有的状态。

### 取消节点的所有权和回收

`CancellationRegistry` 独占取消节点和父子链接。调度器先发布子节点，再在父节点的分片锁内尝试建立链接。若父节点已取消，调度器在释放该锁后立即取消子树。传播时每次只锁一个节点分片，首次置位时取走等待槽和回调 ID。同一节点的回调按注册逆序排列，关联多个父节点也只交付一次。

`TaskRuntime` 在分片锁外接收级联结果，先把回调 ID 加入待分发队列，释放队列锁后再逐个争抢等待槽，最后复查可回收的叶节点。若定时器或任务完成已赢得等待槽，迟到的取消不会覆盖结果。此时新绑定的等待或回调也能观察到取消状态，无需等待先前的唤醒完成。

一个任务已经完成，保存它的 `Cancellation.CurrentToken` 的调用方仍可观察父作用域稍后发出的取消，并可用该令牌建立新的绑定。因此 `owner_released` 只表示原所有者退出。`cancel.rs` 的 `reclaimable` 还要求没有导出令牌、子链接、等待槽和待触发回调。

| 持有关系 | 解除时机与保留条件 |
|---|---|
| 任务、作用域、绑定 | 任务终态、派生失败、作用域收敛或绑定退出时释放所有权。绑定退出先移除原父节点和外部来源的链接 |
| 子链接 | 叶节点回收时从主父节点摘除，沿主链向上尝试回收。外部绑定的第二条边在解绑时单独摘除 |
| 等待槽 | 等待清理时解绑，取消级联也可先取走等待槽。超时与取消通过同一个单赢家仲裁决定恢复原因 |
| 回调 | 注销或取消级联取走回调 ID 后解除。已排队的回调由待分发队列接管 |
| 定时器 | `CancelAfter` 保存节点 ID，超时等待保存槽 ID。两者均不直接持有节点对象。迟到的事件不得命中新对象 |
| 独立取消源与其令牌 | `CancellationSource` 和所有 `source.Token` 副本共享一个托管句柄。最后一个引用不可达后，由 GC 回调释放根节点所有权。已有绑定仍由子链接保护，解绑时重新检查回收条件 |
| 任务的当前令牌 | 每次在有效节点上读取 `Cancellation.CurrentToken`，增加一个导出计数并创建一个托管句柄。值复制共享句柄。最后一个副本不可达并完成 GC 清理后，减少一次计数并检查节点是否可以回收 |

`__cancel_source_owned` 和 `__cancel_current_handle` 用专用的单元素数组保存节点 ID。前者释放独立源的所有权，后者只解除本次读取产生的保留。没有当前节点时直接返回空句柄。GC 回调使用调度器弱引用，不触发取消，也不运行用户回调。运行时、核心库、线程库与使用令牌的程序应配套重建。

同一任务的两次读取可以有不同的存活时间。先回收一个句柄时，另一个仍能观察父作用域的取消。若最后一个句柄先于任务消失，任务所有权仍保留节点。若最后一个句柄在绑定期间消失，子链接仍会阻止提前回收，解绑后再检查。只需查询当前取消或超时状态时使用 `Cancellation.IsRequested`，避免创建快照。

`gc_current_token_lifetime.z42` 验证子任务完成后通过数组保留令牌、跨 GC 观察父取消并重新绑定。`cancel_tests.rs` 覆盖逐批释放、跨线程绑定、等待槽和回调。退出统计的节点数不包含散列表容量和托管句柄字节数。

### Deferred

#### async-future-send-sync: 类型层跨任务数据竞争检查（`Send` / `Sync`）

- **来源**：并发与异步架构设计审定
- **触发原因**：z42 始终使用 GC 且不引入所有权与借用生命周期，单独引入 `Send` / `Sync` 与强制 move 捕获会与现行闭包值快照共享对象模型冲突，投入产出比低
- **前置依赖**：异步调度器（M1–M4）稳定落地，且出现明确的类型层可变共享隔离方案
- **触发条件**：生产并发代码出现高频共享状态误用、现有 `Mutex<T>` / `Channel<T>` 惯用法不足以防护时重新评估
- **当前 workaround**：跨任务共享可变状态经 `Mutex<T>` / `RwLock<T>` 封装，或经 `Channel<T>` 传递消息

#### async-future-timeslice-preemption: 基于 Safepoint 的协作式时间片抢占

- **来源**：并发与异步架构设计审定
- **触发原因**：在任意循环回边抢占挂起要求 JIT 为所有热循环回边生成通用反优化（deopt）恢复点，复杂度高，而纯 CPU 长循环本应走 `Task.RunBlocking`
- **前置依赖**：M3 多核 Work-Stealing 调度器与 `RuntimeCounters` 上线
- **触发条件**：混合负载实测表明 `RunBlocking` 与饥饿补偿线程仍不足以隔离长耗时计算循环时引入
- **当前 workaround**：CPU 密集计算使用 `Task.RunBlocking` 卸载，或在长循环内调用 `await Task.Yield()` / `Cancellation.ThrowIfRequested()`

#### async-future-io-uring-completion: Linux `io_uring` 完成式文件与网络后端

- **来源**：并发与异步架构设计审定
- **触发原因**：M3 首期 Unix 统一采用就绪式 `kqueue` / `epoll` 模型即可覆盖跨平台非阻塞网络，`io_uring` 属于完成式缓冲区所有权模型，需单独适配缓冲借用生命周期
- **前置依赖**：`pal/io.rs` 就绪式 Reactor（M3）稳定运行并建立高并发网络/磁盘基准基线
- **触发条件**：Linux 服务端高吞吐基准证明 `epoll` 系统调用或阻塞池文件 I/O 成为瓶颈时扩展 `pal/sys/unix.rs` 后端
- **当前 workaround**：Linux 网络走 `epoll`，大文件流走 `FileStream` 阻塞卸载池
