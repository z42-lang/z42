# 并发与异步（AsyncRuntime2）

> 代码：`src/runtime/src/exec/task_sched/`、`src/runtime/src/exec/io_reactor.rs`、`src/runtime/src/pal/io.rs`、`src/runtime/src/corelib/core/task.rs`、`src/runtime/src/threads/`、`src/runtime/src/exec/async_cont.rs`、`src/runtime/src/object/continuation.rs`、`src/runtime/src/corelib/core/threading.rs`、`src/runtime/src/corelib/core/monitor.rs`、`src/libraries/z42.core/src/Threading/`、`src/libraries/z42.threading/`
> 相关：[VM 总体架构](vm-architecture.md) · [JIT 后端](jit-design.md) · [同步原语](sync-primitives.md) · [GC 子系统](gc.md) · [逃逸分析](escape-analysis.md)

z42 的并发分两层：**OS 线程 + 同步内存锁 / 无锁原子**，以及面向高并发 I/O 的 **`AsyncRuntime2` 无染色并发机制**（运行时在任意调用点按需捕获 `Continuation` 堆链、统一物理调用 ABI `0=ok / 1=throw / 2=suspend`、`scope`/`spawn` 结构化并发语法、M:N Work-Stealing 调度器、PAL 非阻塞 Reactor 与任务树取消）。

---

JIT 与解释器的挂起捕获支持无染色直接调用点（`Suspension::DirectCall`）：任何 `Call`、`VCall`、`CallIndirect` 或可挂起 `Builtin` 返回 `JIT_STATUS_SUSPEND = 2` 时，冷路径按需溢出提升寄存器并调用 `capture_suspend` / `async_cont::capture_frame` 捕获当前帧；热路径不引入额外分支（复用既有 `brif rc != 0` 异常冷路径检查）。Cranelift 后端为含潜在挂起点的函数生成原生 `resume_entry` 跳转表，恢复时直接写回活跃寄存器并在对应挂起点继续执行机器码；无 JIT 编译产物时回退至基线解释器恢复。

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

普通函数可以调用需要等待的操作。就绪时直接返回，需要挂起时才保存活跃值。派生任务、并发执行、等待结果是三个独立动作。调度器负责恢复，作用域负责收尾，取消和超时参与同一等待槽的仲裁。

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
    participant Caller as 调用方 A
    participant Mid as 中间层 B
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
2. **原生层不持 GC 值**：`Continuation` 是 `VarRegion` 上的普通托管块，由既有分代 GC `MarkRing` 追踪；Reactor、定时堆保存纯整数 `(TaskId, generation)` / `WakerId`，`Monitor` 等待队列保存非托管唤醒器的弱引用。若后续对 `Continuation` 做线程本地池化，仅限回收 `age == 0` 且未进记忆集的年轻块。
3. **局部循环恢复 `O(1)`**：链表方向为 `callee_cont.next = caller_cont`。内层循环反复挂起时，外层已捕获的 `Continuation` 静置堆上不重复退栈，仅在被调函数最终返回 `0` 或 `1` 时才顺 `next` 恢复外层帧。
4. **存活位图由 VM/JIT 按 CFG 惰性派生**：挂起点存活寄存器位图**不写入 `.zbc`**，由 VM/JIT 在函数首次挂起或编译时从已解码的 IR 基本块 CFG 做反向活跃分析计算并缓存于 `Function`，保证单一真相源并避免位图与指令流漂移；泛型方法在恢复后消费方法级型参 `T` 时，`Continuation` 一并保存 `method_type_args`。

#### 跨挂起点内存安全与优化管线契约

物理帧弹出时会截断帧局部 arena。优化器在内联等改写完成后构建反向调用图，从可能挂起的内建函数、虚调用、间接调用和未知调用向调用者传播。只有同名实现均已证明安全的函数可进入 `NoSuspendTable`。带回调的库函数也遵循此规则。

逃逸分析及循环分配复用共享此表。若对象跨挂起点存活，逃逸分析禁止将它分配在栈上。循环跨越挂起点时禁止复用分配槽。循环不变量外提仅对已证明可投机执行的直接调用放宽调用屏障。
- **值类型 `struct` 与 `finally` 保活**：跨挂起点存活的 `Value::StructRef` 在捕获时装箱为 `BoxedStruct` 存入 `Continuation`，恢复进新帧时拷回新帧 `struct_arena` 以维持局部值原地修改语义。恢复前记录结构体槽的起点，恢复失败、返回或再次挂起时回收这批临时槽。直接返回的临时值先装箱，调用方已有的槽保持原有归属。恢复时交付的异常对象在首个安全点前固定为根，直至写入捕获寄存器或向外传播。`try`/`catch`/`finally` 均允许挂起（编译器合成的 `catch_finally` 已将待重抛异常存入普通帧寄存器 `allReg`，随活跃寄存器自动保活）。
续体共享挂起点的寄存器布局、函数名与文件名。载体缓存最近使用的一组短泛型实参名，续体持有独立的强引用。缓存没有托管指针，替换缓存不会改变已捕获帧。

---

### 透明挂起与并发入口

语言规则见[并发与任务作用域](https://z42-lang.github.io/z42/reference/language/async.html)。调用普通函数仍在同一执行链上，只有 `spawn` 或显式派生 API 创建子任务。`scope` 关闭时等待子任务收敛。同步回调与宿主入口各自处理不能直接向上传播的挂起状态。


### 结构化并发、组合子与取消树

调度器的任务表和等待状态由 `TaskRuntime` 私有持有，诊断只读取快照。`task_object` 集中处理托管字段，驱动层通过 [`PersistentRoot`](native-gc-contract.md) 接管已出队的任务环境和续体的根。等待槽移除后，`wait` 立即将目标根交给 `RetiredWait`，由它保活到结果交付或错误退栈结束。重复移除不会再次接管根。`scope` 负责作用域成员与取消关系，`wait` 负责登记等待与仲裁。批量等待直接遍历数组，字段槽只在一次遍历内按类型描述符身份复用。

`ambient` 只借用 `ThreadExecState` 来处理截止时间、取消绑定与作用域继承。任务局部值的读写额外借用堆。等待入口共用 `wait_context`，在一个任务分片内读取取消节点与截止时间。屏蔽取消时仍保留等待者身份，根执行使用载体线程的绑定。

`ScopeRegistry` 独占作用域记录，负责子任务登记、关闭、故障计数和最后一个子任务的汇合判定。它在分片锁内决定需要取消的节点和需要唤醒的等待槽，再由调度器在锁外执行。等待槽发布后再次检查子任务是否已经全部结束，覆盖最后一个子任务先于等待槽完成的情况。故障结算和收集只借用堆，作用域已移除时立即释放迟到故障的根。

调度量子遇到 VM 内部错误时，驱动层保留原始报告，先标记 VM 致命错误，再发布任务失败终态并唤醒等待者。作用域不会收到可捕获的托管异常。

#### 调度启动与两档并发形态

调度器每 32 次取任务优先检查一次共享队列，并在错开的轮次检查最早的本地就绪项。连续的本地交接因此仍会给其他任务执行机会。

`Task.Yield()` 主动让出。`Task.YieldIfNeeded()` 每 32 个显式检查点探测一次载体和共享队列，仅有竞争时让出。检查点应放在允许挂起的位置。取消检查独立执行。


#### 四象限对称组合子与异常接管

| 组合子 | 全部（All） | 任一（Any） |
|---|---|---|
| **求成功值**（失败抛错） | `WhenAll`：全成功返 `(A, B)`（2..8 元组）/ `T[]` / `void`；一败即抛首错 | `WhenAny`：首个成功返 `T` / `void`；全败抛 `AggregateException` |
| **等完成态**（仅接句柄，不抛错） | `WhenAllSettled`：全部完成后返 `void` | `WhenAnySettled`：任一完成后返 `void`（异构探测） |

- **空数组边界**：`WhenAll([])` / `WhenAllSettled([])` / `WhenEach([])` 立即同步返回空结果；`WhenAny([])` / `WhenAnySettled([])` 立即抛 `ArgumentException`，避免永久挂起。
- `Task.Wait()`、`Result()`、`ResultOr()` 及异常读取按各自契约接管异常。等待终态本身不重抛子任务异常。

`WaitGroup` 共用数组验证、完成序号快照、订阅、取消和退订。快速路径直接遍历托管数组。需要挂起时才保存稳定 ID 和目标根。登记期间计数器持有一个额外计数，避免最后一个已完成任务提前结束登记。

`WhenEach` 对输入做一次快照，每个枚举器有独立的完成队列。创建时按完成序号和输入下标排序已经完成的部分，重复句柄保留所有位置。后续发布在任务分片内按序追加，分片锁外唤醒消费者。只有带流订阅的任务需要串行化分配序号与入队。任务仅持队列弱引用，丢弃枚举器后无需等待生产者完成才能回收队列。

#### 任务树取消、`TaskLocal<T>` 与多路复用

- **异常分离**：`z42.core` 新增 `Std.OperationCanceledException : Exception`；既有 `Std.TimeoutException : Exception` 保持独立继承链（防止 `ProcessTimeoutException` 被误捕为任务取消）。
- **分层取消树**：每个任务持 `CancelNode`，父取消自动向下级联，`task.Cancel()` 仅取消该任务子树（且被主动取消的子任务在 `Scope` 出口不计为未处理错误）。`using var _ = Task.Timeout(ms);` 仅在任务上下文压栈 `i64` 单调截止时间戳（快路径零堆分配，挂起进 Reactor 时才登记定时堆，到期抛 `TimeoutException`）。外部事件通过 `CancellationSource` 配合 `using var _ = Cancellation.Bind(src);` 接入并在离开作用域时自动解绑。
- **原子单赢家仲裁**：每个挂起等待槽以 `AtomicU8`（`Waiting / IoReady / Canceled`）做单赢家 CAS，物理杜绝 I/O 就绪与取消并发到达时的双重恢复（Double-Resume）。
- **跨线程上下文与通道复用**：`TaskLocal<T>`（`Value` 与 `using var _ = local.With(v);`）提供随任务迁移、子任务写时复制继承的上下文存储（未用时零开销）；`Selector` 提供循环内零闭包、零分配且支持 `break`/`return` 的多 `Channel` 与超时复用。

---

### 调度器、PAL Reactor、反射与可观测性

- **M:N 调度器、PAL Reactor 与阻塞池**：
  - `WorkerPool` 维护工作线程和可窃取的双端队列。载体在量子边界批量发布本地就绪任务，跳过已结束的条目。
  - 网络就绪由 PAL Reactor 驱动。定时器使用带索引的最小堆，按单调截止时间和登记序号排序，取消通过槽位和代数校验后移除。
  - `BlockingPool`（上限由 `Z42_BLOCKING_MAX_THREADS` 控制）负责 `Task.RunBlocking`、文件流、DNS 与 TLS 阻塞卸载。
  - `Monitor` 的持有者身份扩展为 `ExecOwner`（`OsThread | Task`），使 `Channel<T>`、`Semaphore` 与 `Selector` 在 OS 线程和异步任务间双向互通。
- 宿主可用 `z42_host_poll(vm, budget)` 按预算驱动任务。
- **可观测性**：`exception.rs` 的 `populate_stack_trace` 在活跃帧之后沿当前任务的 `Continuation.next` 链拼接完整异步栈，跨子任务重抛时追加分隔行与父任务栈；采样 Profiler 遍历 `Continuation` 链输出不断裂火焰图；`RuntimeCounters` 统计 `async_suspensions`、`tasks_spawned`、`work_steals` 与 `carrier_compensations`，`Z42_TASK_DUMP` 导出在途挂起任务。

---

### 标准库边界

核心任务、通道、选择器、取消和同步原语位于 `z42.core`。高阶并行工具和定时器位于 `z42.threading`。阻塞操作可经 `Task.RunBlocking` 卸载。

---

## 问题与后续

调度任务、手动 Promise 和 `RunBlocking` 共用终态发布流程。只有取得完成权的一方能写入载荷、发布状态、交付等待者和释放持久根。
手动 Promise 按完整整数检查完成模式，非法值不能抢占完成权。工作线程抛出的托管异常保留原对象。
工作线程不能异步挂起，发生挂起时先撤销等待，再尝试构造 `InvalidOperationException`。
若构造失败或 VM 已有致命错误，保留首个致命诊断并将任务置为失败，避免任务永久等待。正常调度的挂起仍由续体处理。

`TaskRuntime` 结合载体线程本地就绪队列（LIFO `local_runnext` + FIFO 本地队列）、跨线程 Work-Stealing 窃取队列与全局溢出队列完成多核调度；量子结束时按批次向可窃取队列发布剩余本地任务并跳过已终止或已取消条目。`ReadyQueue` 在锁下复查等待条件并进入条件变量等待，任务或等待槽的发布方先释放分片锁再唤醒驱动，避免检查到休眠之间漏通知。`Task.RunBlocking` 投递至弹性 `BlockingPool` 复用工作线程，并在托管回调退栈后保持活动堆供结果装箱使用。

定时队列和回调目标属于同一调度器。等待、延时、选择器与 `CancelAfter` 入口从同一份 `Arc<TaskRuntime>` 借用队列，调用方不能另传回调目标。定时驱动只依赖 `TimerTarget`，首次启动后台线程时保存目标的弱引用。后台线程和同步轮询均在队列锁内按截止时间、登记序号取出到期批次，释放锁后再交付。调度器关闭时清空队列，唤醒工作线程并拒绝新登记。

`Thread` 与 `Task.RunBlocking` 的工作线程共享父线程的 VM 堆。启动方在闭包仍可达时生成一次冻结环境快照，用独立于 ABI 调用帧的持久根保活。工作线程注册后经根句柄读取快照，零捕获函数不传环境。线程启动失败、异常退出和正常返回都由守卫释放根。

通道按等待条件区分读者和写者。入队通知读者，出队通知写者，关闭时通知双方。会合通道的发送者还需等待消费确认，接收时广播，发送者超时或取消并重新持锁后仅撤回尚未消费的值。

`Selector` 快照用高位区分发送分支，低 63 位记录通知纪元。先探测，再登记会合接收意向并读取纪元，再次尝试认领，最后按原纪元订阅。无变化的探测只释放锁。同方向观察者仍需广播，因为被唤醒的选择器可以认领其他分支。

会合发送在第二次探测时，从等待接收者中扣除同一选择器在该通道登记的全部接收分支。只有其他接收者才能与发送分支配对。若无人可接，通道记下通知需求。下一位普通接收者在持锁登记后、释放锁等待前发出通知，覆盖选择器复查到订阅之间的空隙。该标记不持有选择器引用，若选择器已超时或选中其他分支，下一次接收至多多发一次通知。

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
- **当前 workaround**：在长循环内调用 `Task.YieldIfNeeded()` 或 `Task.Yield()`，需要取消时另行调用 `Cancellation.ThrowIfRequested()`。

#### async-future-io-uring-completion: Linux `io_uring` 完成式文件与网络后端

- **来源**：并发与异步架构设计审定
- **触发原因**：M3 首期 Unix 统一采用就绪式 `kqueue` / `epoll` 模型即可覆盖跨平台非阻塞网络，`io_uring` 属于完成式缓冲区所有权模型，需单独适配缓冲借用生命周期
- **前置依赖**：`pal/io.rs` 就绪式 Reactor（M3）稳定运行并建立高并发网络/磁盘基准基线
- **触发条件**：Linux 服务端高吞吐基准证明 `epoll` 系统调用或阻塞池文件 I/O 成为瓶颈时扩展 `pal/sys/unix.rs` 后端
- **当前 workaround**：Linux 网络走 `epoll`，大文件流走 `FileStream` 阻塞卸载池
