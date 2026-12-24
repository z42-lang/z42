# 同步原语：值在堆上，原生层只留 Monitor

> 代码：`src/runtime/src/corelib/core/monitor.rs`（原生底座）、
> `src/libraries/z42.core/src/Threading/{Mutex,RwLock,Channel}.z42`（z42 实现）、
> `src/libraries/z42.core/src/Threading/Monitor.z42`（`Monitor` 声明）。

## 为什么

`Std.Threading.Mutex<T>` / `RwLock<T>` / `Channel<T>` 若把值存在 **Rust 侧容器**里——
`parking_lot::Mutex<Value>` / `parking_lot::RwLock<Value>` / `std::sync::mpsc` 队列，按槽位 id
登记在 `VmCore` 的 registry——GC 的外部根扫描器（`threads/roots.rs`）只扫
static 字段、各线程帧寄存器和几个 arena，**看不见这些容器**。

就会出问题：一个值一旦**只被原语持有**，下一次回收就会被收掉。单线程即可确定性复现——往 `Channel<Box>`
发几个对象、分配一批垃圾、`GC.ForceCollect()`、再收回来：

| 读到的是 | 结果（release / debug 相同） |
|---|---|
| 对象 | `panic: ObjRef::borrow: generation mismatch — use-after-finalize` |
| 数组 | `panic: ArrRef::borrow: generation mismatch — use-after-finalize` |

这正是多线程代码里「本该有值处读到 `Null`」（`VCall: expected object, got Null`、`BrCond expects bool, got Null`）
的一类成因：一旦 `Channel<T>` 在工作线程或任务间移交对象，队列里等待的托管对象就会处在无根状态。

同类问题还有 `Thread.Start` 捕获的环境在 spawn 窗口里没有根（#617）。两者形状相同——
**原生代码持有 `Value`，却不在根集里**。

### Timer 共享调度

Timer 的每 VM 静态调度器用托管 `Timer[]` 二叉最小堆保存截止时间与反向索引，取消时删除节点并清槽。
截止时间拆为单调毫秒与纳秒余数，等待剩余量向上取整而不额外延迟整毫秒；长延时保留剩余量，
使用每日检查点，避免将长毫秒延时乘成纳秒或绝对截止相加溢出。
共享协调线程仅执行等待和分派，堆顶变化或取消经同一个 Monitor 的 Exit 唤醒 WaitFor。

闲置回调工作线程通过链表复用，不足时按需创建，不设置会阻断回调互等的固定数量上限。
每个 Timer 的 Completion Monitor 排除回调重叠；用户回调在独立内层方法中执行，返回后其局部根先退栈，
再清除 Assigned 和回调引用、通知等待者。周期任务从完成时起重新计时，回调异常按原规则记录日志并继续。

Stop 在全局锁内取消并及时清除未执行回调。StopAndJoin 先停止，再获取并释放 Completion 检测自身回调重入，
然后在全局锁上等 Assigned 清除；不能持有 Completion 等待尚未进入回调的 worker，以免锁倒置。
重复 Join 和自身 Join 继续报告 ThreadException；后台日志失败保存消息并停止该 Timer，Join 后清消息。

worker 空闲100ms后退出，无任务时立即退出；协调线程在全局锁外回收已退出 worker。
所有堆/任务清空后协调线程退出并释放大堆数组，最多保留一个已结束协调线程句柄，下一次 Start 回收；
该协调线程宣布结束后不再访问全局锁，因此下一次 Start 可安全等待其原生帧退出。不存在永久等待而保活 VM 的线程。
创建协调线程失败在 Start 同步抛出；到期创建 worker 失败则保留任务、50ms退避重试，可取消，连续失败只记录一次。
原生层仍只有 Thread 与 Monitor 通用原语，不持有 Timer、回调或工作队列。

## 为什么不「存入时 pin 一下」

原生槽位**从不回收**（registry 只增不减）。存入时 `pin_root`、取出时 unpin，确实能保住值，
但被丢弃的 `Mutex` 里的当前值会随槽位**永久泄漏**——把一个 use-after-free 换成一个内存泄漏。
正确的生命周期是：**原语对象可达，值就可达；原语对象不可达，值就不该因它而存活。**

## 不变量

> **原生层不持有任何 GC 值。**

值是 z42 对象的普通字段——`Mutex`/`RwLock` 的 `_value`、`Channel` 的环形缓冲区 `_buf`。
GC 按常规对象图追踪它们、按常规写屏障记录写入、随拥有者一起回收。原生层只提供同步，
而同步只需要一个原语：**Monitor**。

```
z42 Mutex<T>   { object _mon; T _value }
z42 RwLock<T>  { object _mon; T _value; object _state; bool _writing }
z42 Channel<T> { object _mon; T[] _buf; int _head; int _count; int _cap; bool _closed; … }
                   │           └─ 普通字段：GC 追踪、写屏障、随对象回收
                   ▼
句柄对象（合成 TypeDesc `Std.Threading.MonitorHandle`，无字段）
  NativeData::Monitor(Arc<Monitor>)
                   ▼
Monitor { state: Mutex<{ owner, entry_waiters, signal_waiters }>, entry_cv, signal_cv }
  └─ 不含任何 Value
```

**句柄生命周期**：`Arc<Monitor>` 挂在句柄对象的 `NativeData` 上，不进任何 registry。对象被清扫时
只打墓碑；`NativeData` 在该槽位被**复用时**随旧条目 drop。延迟释放无害——Monitor 不含 GC 值，
只是几十字节的 Rust 内存；正在阻塞的线程持有自己克隆的 `Arc`，不依赖句柄存活。GC 目录因此零改动。

## Monitor

原生状态及其所有权转换（取得、释放、等信号后重新持有）由 `object/monitor.rs` 的 `Monitor` 持有，只涉及线程身份、等待计数、互斥锁和条件变量。
`corelib/core/monitor.rs` 把这些转换包成可 park 的阻塞操作、映射托管异常，并接上争用探针与 builtin；对象载荷和回收器直接引用对象层类型。

`Mutex<T>` 的 `Lock`、`Read<TResult>` 和 `Update<TResult>` 共用同一个 Monitor，均为排他访问。
`Read` 将回调结果直接返回，不替换 `_value`；`Update` 的回调返回 `(T, TResult)`，正常返回后
将 `Item1` 写回 `_value` 并向调用者返回 `Item2`。调用者无需通过临时数组带出锁内结果，
实现也不依赖闭包捕获写回或 ref local。状态、元组及返回值继续由普通托管字段和执行帧追踪。

三个入口均用 `try/finally` 释放锁。回调抛异常时不执行状态字段写回；引用类型的内部修改
不属于可回滚事务。`Read` 不保证对象内部不可变，也不提供多个读者并发的读写锁语义。

| 操作 | 语义 |
|---|---|
| `Enter` | 阻塞直到持有。**同线程重入报错**（可 catch），不是死锁 |
| `TryEnter` | 不阻塞；被任何线程（含本线程）持有即返回 false |
| `Exit` | 释放；非持有者调用报错 |
| `Wait` | 原子地「释放 → 等一次 `Exit` 的信号 → 重新持有」。**允许伪唤醒** |

调用方永远写成：

```z42
Monitor.Enter(m);
try {
    while (!条件) { Monitor.Wait(m); }
    …
} finally { Monitor.Exit(m); }
```

「释放持有」与「开始等待」在同一次内部锁持有内完成；想改条件的一方必须先拿到内部锁再 `Exit`，
所以不会丢唤醒。

### 两个条件变量

`entry_cv` 挂「等进入」的线程，`signal_cv` 挂「在 `Wait` 里等信号」的线程：

- `Exit`：唤醒**一个**进入者，**广播**所有等信号者；
- `Wait` 释放持有时：**只唤醒进入者**。

若共用一个条件变量，两个同时在 `Wait` 的线程（比如两个消费者等同一个空队列）会在各自释放持有时
互相唤醒 → 醒来条件仍不满足 → 再 `Wait` → 再唤醒对方……无限空转。单测
`two_waiters_do_not_spin_against_each_other` 专门盯这一点（单条件变量写法下，100ms 安静期内实测空转 4 万余次）。

两个计数（`entry_waiters` / `signal_waiters`）让无人等待时 `Exit` 不发任何唤醒。

### 阻塞、safepoint 与内部锁的顺序

这是整个实现里最容易写错的地方。Monitor 的「持有」是 z42 层语义（`owner` 字段）；内部的
`parking_lot::Mutex<State>` 只在 O(1) 临界区里被持有。三条铁律：

1. **阻塞必须处于 park 之内。** 否则另一线程发起 GC 时要等「全世界停下」，
   而阻塞中的线程永远到不了字节码 safepoint ⇒ 死锁（#598 / #600 / #606 同一判据）。
   `__monitor_*` 是 builtin ABI v2 的类型化 builtin：`enter` / `wait` 的不阻塞部分（重入 / 持有检查、
   快路径、自旋）在 builtin 里 unpark 做完，真正要等时返回 `Blocking::new(move || …)`——闭包只握
   `Arc<Monitor>` 与 `ThreadId`（`Send + 'static`），由 ABI 在 park 状态下运行，结构上碰不到堆、不可能分配。
2. **离开 park 之前必须先释放内部锁。** `NativeParkGuard` 退出时若 GC 正在 STW，要等它结束。
   假如此时还攥着内部锁：

   ```mermaid
   sequenceDiagram
       participant A as 线程 A（刚被唤醒）
       participant GC as GC（STW 中）
       participant B as 线程 B（在 Exit 里）
       A->>A: 持有内部锁，退出 park
       A->>GC: 等 STW 结束
       B->>A: 抢内部锁（未 park、不在 safepoint）
       GC->>B: 等 B 停下
       Note over A,B: A 等 GC，GC 等 B，B 等 A —— 死锁
   ```

   结构上保证：内部锁守卫是闭包里的局部量，闭包返回时已 drop；ABI 在闭包返回之后才退出 park。
3. **阻塞前先把 `Arc<Monitor>` 从句柄对象里克隆出来，并释放对象借用。** 带着对象借用阻塞，
   会挡住 GC 对该对象的处理。

```rust
fn begin_enter(self: &Arc<Self>, ctx) -> Result<Blocking<()>, BuiltinError> {
    { // 快路径：不 park —— park 的进出要拿全局 phase 锁并 notify_all
        let mut st = self.state.lock();
        if st.owner == Some(me) { return Err(LockRecursionException) }
        if st.owner.is_none() { st.owner = Some(me); return Ok(Blocking::ready(())) }
    }
    for _ in 0..SPIN_ROUNDS { /* 自旋重试，拿到 → Blocking::ready */ }
    let m = Arc::clone(self);
    Ok(Blocking::new(move || {                 // ABI 在 park 状态下运行
        let mut st = m.state.lock();           // 闭包返回前 drop，先于退出 park
        st.entry_waiters += 1;
        while st.owner.is_some() { m.entry_cv.wait(&mut st); }
        st.entry_waiters -= 1;
        st.owner = Some(me);
        Ok(())
    }))
}
```

`wait` 整段是一个 park 运行的闭包：一次拿内部锁完成「查持有 → 释放 → 等信号 → 重新持有」
（非持有者的 `SynchronizationLockException` 是纯 Rust 数据，在 park 中构造无妨；先 unpark 单独查一次持有
会让争用的 Channel 每次 `Wait` 多一次内部锁往返）。

`Monitor.WaitFor(m, timeoutMs)` 共用同一释放/重新持有协议，以非负毫秒时长等待信号。
超时返回 `false`；通知或伪唤醒返回 `true`，两者都不证明应用条件成立，调用方须按单调截止时间循环检查。
0 表示释放并重新获取后返回 `false`；负数抛 `ArgumentOutOfRangeException`，无限等待仍用 `Wait`。
超时只限制信号等待，重新持有仍可阻塞，整个过程均在 park 内。原生闭包只保存 `Duration` 和原生身份，
时长不缩窄为32位；`Exit` 提前通知等待者，新增更早截止任务或取消任务无需等待轮询周期。
wasm 目标明确抛 `NotSupportedException`，不调用宿主时钟或模拟阻塞成功。

误用的异常按 .NET：同线程重入 → `Std.Threading.LockRecursionException`；非持有者 `Exit` / `Wait` →
`Std.Threading.SynchronizationLockException`（.NET `Monitor.Exit` 的原文）；句柄不是 Monitor →
`ArgumentNullException` / `ArgumentException`（`Monitor` 是内部类，运行时仍校验传入的句柄）。

快路径失败后**先短暂自旋再 park**（32 次 `spin_loop` + 8 次 `yield_now`，每次重试获取）：Monitor 保护的都是
O(1) 的 z42 片段，持有者通常转眼就释放，而 park 一次要拿全局 phase 锁、`notify_all`，被唤醒还要走条件变量。
`Wait` 不自旋——实测给它加自旋没有可测收益（见下「性能」）。

快路径与自旋都不 park 是安全的：内部锁只被 O(1) 临界区持有；在 park 区里持有它的线程不会在持有期间去等 GC
（它只在释放内部锁之后才退出 park），所以短暂等它的线程很快就能走到下一个 safepoint。

标准库里不走 Monitor 的 CAS 闸门（`ConcurrentDictionary` 分段锁、`ConcurrentQueue` 槽位发布等待、`ConcurrentBag`、
`ArrayPool`、`Pipe`、`Signals`）重试时调用 `Thread.SpinBackoff(attempt)`（`__thread_spin_backoff`）：前 6 次发出
`2^attempt` 个 `spin_loop` 提示，之后每次 `yield_now`。它是非阻塞 builtin——不 park、不进 `nanosleep`，
也不会让调用方被推断为可挂起；`Thread.Sleep(0)` 是阻塞 builtin，每次都要 park/unpark 并受定时器松弛影响。

`profile-contention` feature 下，慢路径计入 `lock_contentions` 并计时 `lock_wait_us`，默认构建零开销。

## 三个原语的 z42 实现

**`Mutex<T>`**：单次调用 `Monitor.TryEnterOrPark`——无争用时直接取得持有权；在非任务或禁止挂起边界（构造器/`ToString`/阻塞池）内争用时原地自旋并停放 OS 线程；仅当处于可挂起调度器任务且锁被占用时返回 `false`，再经 `Monitor.EnterAsyncShielded`（屏蔽环境取消）挂起任务 → `_value = body(_value)` → `finally ExitOne`。`body` 抛异常时赋值被跳过、值不变。

**`RwLock<T>`**：

- 用 64 位原子句柄 `_state` 打包活跃读者计数（低 31 位）与排队/活跃写者计数（高 31 位）：无写者排队或持锁时，读者经无等待 `Interlocked.HandleFetchAdd(+1L / -1L)` 进出，不触碰 `Monitor`，多核并发读者之间也不会发生 CAS 重试；仅当检测到写者位非零时回退该次加一并转入 `_enterReadSlow`；
- 写者 **`body` 期间持有 `Monitor`**：先将 `_state` 加上写者单位挡住新快路径读者，再在读者计数大于 0 时 `WaitAdaptive`（最后一个退出的读者检测到有写者等待时经屏蔽取消的加锁路径获取 `Monitor` 并单次唤醒写者），随后独占执行 `body`；
- **写者优先**：有写者等待或活跃时新读者转入 `Monitor` 等待队列，读多写少的负载不会饿死写者；同线程/同任务在 `Write` 内重入 `Read` 仍经 `Monitor` 立即检出并抛 `LockRecursionException`；
- `TryRead` / `TryWrite` / `TryUpdate`：`TryRead` 用 CAS 探测以免失败尝试扰动 `_state`，不满足条件即返回 `false`，不等待。

**`Channel<T>`**：实现 `IChannelReader<T>`、`IChannelWriter<T>` 与 `IEnumerable<T>`，环形缓冲 `_buf`，`_cap` = -1 无界（满则翻倍扩容）/ > 0 有界 / 0 会合（缓冲区 1 格）。
无界通道满时在锁内用 `Array.CopyRange` 先复制队首至数组末尾，再复制回绕到数组开头的元素，最后将队首重置为 0。

- `Send`：已关闭 → 抛 `ChannelDisconnectedException`；有界满则 `WaitAsync`（期间被关闭同样抛，且顶层与任务内均响应 `Task.Timeout` / `Cancellation`）；
  入队并记下自己的序号；会合模式下再 `while (_taken < 序号) WaitAsync`，直到被取走才返回（等待期间通道关闭则撤回未交付元素并抛 `ChannelDisconnectedException`）；
- `Recv`、`TryRecvBatch`、`Drain` 和 `foreach`：已有元素时直接出队（批量取出多项时广播唤醒所有等待发送者）。空且未关闭时循环 `WaitAsync`，只有会合通道需要登记等待接收者，超时或取消时也会在重新持锁后撤销登记。关闭且排空时 `Recv` 抛 `ChannelDisconnectedException`，枚举结束。
  出队后把该格写回 `default(T)`，已出队的值不被缓冲区拖住；
- `TrySend`：会合模式只有「已有接收者阻塞在 `Recv` 里」时才成功；
- 每个操作只持有 Monitor 做有界拷贝或 O(1) 状态推进。

### 同线程重入

| 写法 | 结果 |
|---|---|
| `Lock` 里再 `Lock` | 抛 `LockRecursionException`（否则永久自死锁） |
| `Write` 里再 `Write` / `Read` | 抛 `LockRecursionException`（否则永久自死锁） |
| `Read` 里 `Write` | **自等**：等自己的读者退出 |
| 有写者排队时 `Read` 里再 `Read` | **自等**：写者优先 ⇒ 等写者 |

后两行是读写锁的固有语义，与原 `parking_lot` 实现一致。**不要嵌套获取同一个 `RwLock`。**

## 性能

同一个 VM 二进制，分别配值存 Rust 侧的旧 stdlib 与当前 stdlib，交替各跑 5 次取中位数，
每项 30 万次操作，interp：

| 操作 | 旧（值存 Rust 侧） | 新（Monitor + z42） | 比值 |
|---|---|---|---|
| `Mutex.Lock` | 549 ms | 117 ms | 0.21 |
| `RwLock.Read` | 517 ms | 237 ms | 0.46 |
| `RwLock.Write` | 215 ms | 154 ms | 0.72 |
| `Channel` 同线程 Send+Recv | 554 ms | 405 ms | 0.73 |
| `Channel` 跨线程（有界 64，一生产者一消费者） | 338 ms | 540 ms | **1.60** |

锁类原语明显变快（旧实现每次加锁要跨 3 次 builtin 并在线程局部 map 里簿记守卫）。**跨线程高频争用的
Channel 变慢**：旧实现底下是 `std::sync::mpsc`，生产者和消费者几乎不互相阻塞；新实现两者争同一个 Monitor。
`enter` 加自旋前是 2.15 倍，加后 1.60 倍；再给 `Wait` 加自旋没有可测收益（已回退）。按每次操作折算约多 0.7 µs，
对以 I/O 为主的使用方可以忽略；若将来出现吞吐敏感的场景，方向是给 Channel
单独做无锁快路径，而不是退回把值存进原生容器。

## 测试

- `z42.core/tests/gc_sync_values_rooted.z42`：三种原语的值在强制回收后完好。**做过退回对照**——
  退回值存 Rust 侧的实现后 interp 下 8 条里 7 条失败（报的正是 `got Null`），JIT 下连测试宿主都被打崩；
  唯一仍通过的是「被丢弃的 Mutex 不保留值」，它防的是泄漏回归。
- `z42.core/tests/sync_semantics_edges.z42`：重入抛异常、关闭后 `Send`、会合、扩容跨回绕保序、
  跨线程 GC 压力、`Close` 放出所有阻塞的接收者。
- `corelib/monitor_tests.rs`：互斥、重入 / 非持有者报错、`wait` 释放并重新持有、两个等待者不空转、
  阻塞在 `enter` / `wait` 里的线程计入 `parked_count`。

⚠️ 写这类用例时，值必须**真的只剩原语一个持有者**：在调用方直接 `new Mutex<Box>(mk(7))`，`mk(7)` 的
临时寄存器会一直留在帧里把对象保活，用例「碰巧绿」。建锁一律放进只返回锁的辅助函数。
