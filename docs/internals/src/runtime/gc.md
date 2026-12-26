# GC 子系统与 safepoint 协议

> **代码** `src/runtime/src/gc/` · `src/runtime/src/threads/`
>
> **相关** [VM 总体架构](vm-architecture.md) · [原生代码与 GC 的协作约定](native-gc-contract.md)

VM 的 mutator 协调停世界边界，堆在暂停期间访问根并执行回收。分代模式将常见回收限制在年轻代，并可把 major 拆成多个暂停切片。

| 要查的机制 | 入口 |
|---|---|
| 对象和数组布局、分配、堆上限与软引用 | [GC 堆布局、分配与引用](gc-heap.md) |
| 老到新引用、写屏障和记忆集校验 | [GC 写屏障与记忆集](gc-barriers.md) |
| 年轻代触发条件、晋升和 major 调度 | [分代 GC 触发策略](gc-generational-policy.md) |
| 压力测试、停顿统计与堆快照 | [GC 验证与停顿诊断](gc-verification.md) |

<a id="记忆集对象模型-r6--r9"></a>
<a id="记忆集不变量核对z42_gc_verify_cards"></a>

使用 `Z42_GC_VERIFY_CARDS` 检查跨代边时，见 [记忆集不变量核对](gc-barriers.md#记忆集不变量核对z42_gc_verify_cards)。

## GC 与 VM 的服务边界

GC 只认识 `gc/to_vm.rs` 中的根、暂停和上下文回收契约。`GcRoots` 提供根访问，
持久提供方捕获 `Weak<VmCore>`；`GcToVm` 由当前 `VmContext` 适配线程暂停，返回借用该上下文的
RAII 令牌。`GcToVm` 的实现须保证令牌有效期间所有其他 mutator 已停止，根访问只能在暂停内进行。
具体状态机和 root registry 遍历位于 `threads`，当前堆 TLS 位于 `exec/ambient.rs`。
`threads/roots.rs` 的同一份枚举同时提供 collector 的普通根视图和诊断的分类根视图，
包括静态字段、驻留串及各线程的异常、帧和 arena。两种视图都遵守同一暂停协议。
堆销毁按 heap epoch 幂等撤销 SATB 注册，覆盖增量标记与 one-shot 回调 unwind；不能只依赖增量 phase 判断。

加载上下文回收由 `loader/context_gc.rs` 提供。标记后取得 Loader 的关联快照，GC 把同一批
标记对象交给它观察；清扫结束后才消费快照回收未被保留的上下文。增量 major 将这份不透明快照
保留到最后一个清扫切片，不把 ContextId 或 VM 注册表放进 GC。

## Safepoint 协议

多线程下，GC scanner 通过 `vm_contexts` 注册表
对每个 VmContext 走 raw `frame.regs` 指针扫 root —— 但 worker
线程同时在跑 interp 指令、改写 regs，构成 Rust 内存模型层 data race。Safepoint
协议引入 stop-the-world 屏障：

```
VmCore {
    gc_phase:     Mutex<GcPhase>,     // Idle / Requested / Marking
    gc_phase_cv:  Condvar,
    parked_count: AtomicUsize,        // mutator parked 数（不含 collector）
}

enum GcPhase { Idle, Requested, Marking }
```

**Mutator 侧**：interp dispatch loop 在三类位置调 `crate::threads::safepoint::check_safepoint(ctx)`：

| 位置 | 理由 |
|------|------|
| `exec_function` 入口 | 新 spawn 的 worker 在执行任何指令前先 yield 给未决 GC |
| 后向 branch（`Br` / `BrCond` target ≤ 当前 block_idx）| 循环回边 = 长流程的天然 yield 点 |
| `Call` / `CallIndirect` 返回后 | callee 跑完返回本帧时检查；长 callee 的 GC 请求被父帧捕获 |

fast path（Idle）：一次 Mutex lock + 一次 enum compare。slow path（Requested/Marking）：
`parked_count.fetch_add(1)` + `gc_phase_cv.notify_all()`（唤醒等阈值的 collector）+
`gc_phase_cv.wait()`（等回 Idle）+ `parked_count.fetch_sub(1)`。

**Collector 侧**：`crate::threads::safepoint::request_gc_pause(ctx) -> GcPauseGuard`
RAII guard：

1. 写 `gc_phase = Requested`
2. 每轮通过 `ThreadState::registered_context_count()` 读取注册数，等到 `parked_count`
   达到除 collector 自身外的线程数。每次重读计入暂停请求期间新注册的上下文。
3. 写 `gc_phase = Marking`
4. caller 跑 mark + sweep
5. Drop 时写 `gc_phase = Idle` + `notify_all()` 释放所有 mutator

**接入点**：`corelib/core/gc.rs` 的 `builtin_gc_collect` / `builtin_gc_force_collect`
（即 z42 `Std.GC.Collect()` / `ForceCollect()`）持 RAII guard 调
`heap.collect_cycles()` / `collect_full()`。

**范围**：

| 维度 | 行为 |
|------|------|
| JIT-mode safepoint | JIT translate 在 function entry / 后向 Br / 带后向目标的 BrCond / `Call` / `CallIndirect` 返回后共 4 类 site（5 处 call）emit safepoint 检查，与 interp 协议完全对齐；JIT-mode multi-thread workloads 不会死锁。fast path 是 `emit_safepoint_check` 内联的原生 `load+sub+store+brif`（~1-2ns/site），仅 counter 归零走 `jit_check_safepoint_slow` helper |
| Auto-threshold (`maybe_auto_collect`) | Safepoint-aware：trip 时 set `VmCore.threads.needs_auto_collect: Arc<AtomicBool>` flag 而非 inline `collect_cycles()`；同时通过 `poke_safepoints` 把每个 mutator 的 safepoint 计数器置 1；下个 `check_safepoint(ctx)` 看到 flag 即 safepoint-wrapped collect。flag **粘性**：只读不 swap，由抢到 collector 角色、拿到暂停的那个线程清（`take_collect_request`），抢输的线程不消费它。`threads::wire_gc_pressure` 在 VM 装配时向堆注入请求标记和唤醒回调。独立构造的测试堆仍可就地回收。 |
| 检查频率节流 | Counter-throttled fast path：`ThreadLocalState` 内部计数器，`check_safepoint` fast path **普通 load/store 递减**，JIT 将同样的 load/store 内联到生成码；每 N=1024 次（默认）才走 slow path（Mutex lock + 真正的 phase + auto-collect drain）。`Z42_SAFEPOINT_THROTTLE` env override（设 1 = disable throttling）。`ctx.threads().force_safepoint()` 强制下次走慢路径。GC pause latency 上限 = N × 单 iter (~50ns) ≈ 50us，远小于实际 collect 时间 |
| 多 collector 仲裁 | `VmCore.threads.collector_active: AtomicBool` + `request_gc_pause` 返 `Option<GcPauseGuard>`，前置 CAS claim；失败 collector 自动 park-as-mutator 返 `None`。`GcPauseGuard::drop` 释放 collector_active 让下一个 claim 通过。`Std.GC.Collect()` / `ForceCollect()` 在另一 collector active 时静默 no-op（best-effort 语义同 C# / Java） |

多线程 workloads 推荐用显式 `Std.GC.Collect()` 触发；或将 `max_bytes` 配
足够大以避免 auto-collect 在 contended 路径触发。

> GC 是纯 tracing 语义：Rust-local `Value` 强引用**不隐式作为 root**，embedder 必须 `pin_root`
> 显式标记保留对象。finalizer 触发契约见下「Finalizer contract」；自动回收触发见 [GC 调参](gc-tuning.md)。

### GC mode selection

`Heap` 支持运行时选择 GC 算法（默认模式与分代模式的旋钮见 [GC 调参](gc-tuning.md)）；
默认模式是 `GenerationalMarkSweep`；`StwMarkSweep` 为可选 opt-in。

**切换方式：**

- **Env var**：进程启动前设 `Z42_GC_MODE=stw`（或 `=generational`；取值与非法值的处理见
  [运行时设置](https://z42-lang.github.io/z42/reference/toolchain/runtime-settings.html)）。
- **API**：运行期调 `heap.set_mode(GcMode::StwMarkSweep)`。下次
  `collect_cycles_with_vm` 起生效；进行中的 collect 完成时仍按原
  模式（per spec scenario）。
- **生产入口**：`safepoint::check_safepoint_slow` 的 auto-collect 路径
  + `Std.GC.Collect()` builtin 都改走 `collect_cycles_with_vm`，
  由 heap 内部按 mode 分发。

**当前可选模式：**

| Mode | 描述 | 何时用 |
|------|------|--------|
| `GenerationalMarkSweep`（默认）| 年轻代 minor（O(young) 停顿）+ major；major 默认拆成增量切片，见 [增量 major](gc-incremental-major.md) | 所有 workload |
| `StwMarkSweep` | 一次性停世界跑 mark + sweep | 单线程、对 throughput 敏感 |

两种模式的每次停顿都是 STW（collector 与 mutator 从不同时运行）；对停顿敏感的场景靠分代模式的
增量 major 切片，而不是并发标记。

**遇到 bug 的回退路径**：`Z42_GC_MODE=stw` 强制走最简单的稳定路径（一代、无分代屏障、无增量切片）。
生产报错优先 fallback STW 看是否复现，把 bug 定位到分代路径（minor / 记忆集 / 增量切片）还是更
底层（Heap / barrier / safepoint）。

### 自动回收的运行时旋钮

自动回收的 `Z42_GC_*` 旋钮、增长闸门、徒劳退避与 safepoint 三态协议见 [GC 调参与自动回收 / safepoint 协议](gc-tuning.md)。

### Mark bit 的内存序

mark bit 用 `Relaxed` 原子仍然安全：

- 每个 mark 操作是 CAS（atomic + idempotent）—— 只有一次 0→1 transition 成功，其余返回
  false 跳过 enqueue（不会重复 trace）
- 一个 cycle 内 mark 单调（epoch 戳只会被写成本周期的值）
- 标记只在 collector 持有停顿时进行；跨线程可见性来自停顿边界上 `gc_phase` Mutex 的
  Acquire/Release，以及 `mark_queue` 的 `parking_lot::Mutex`

若未来让标记与 mutator 同时运行（并发标记），或把 `mark_queue` 换成 lock-free 队列，必须重新
评估这里的 ordering。

### 标记的预取环

> 代码：`gc/heap/mark_ring.rs`；用在 `mark_phase`（STW / 一次性 major）、`drain_mark_queue`、
> `mark_phase_minor`、增量 major 的 `mark_slice`。标记、查标记、取年龄与写屏障读被存值的年龄，都经
> `Value::gc_block()`（`object/value/representation.rs`）拿到值背后的堆块：拥有堆块的五种值只在那里枚举一次。

标记是指针追逐：读到一个对象的头（标记 CAS、类型、引用字段）之前，它指向谁都不知道。一次只处理一个对象 ——
弹出、标记、追踪、再弹出刚压进去的孩子 —— 每一步都要等一次缓存缺失；全是长链的堆（`09_alloc_ctorless`：
4096 条、每条约 370 个对象）于是按内存延迟标记，实测全量标记每对象 40–55 ns，而行已在缓存里时约 10 ns。
硬件能藏掉多少次缺失又取决于布局上的巧合（两个对象共用一条缓存行、相邻行预取），同一个标记器只因对象大小
不同就快慢 2–3 倍。

所以每个要标记的值先进一个 16 格的 FIFO：进环时对它的头所在行发一次写预取（标记要 CAS 它），等后面又进了
16 个值才轮到它被标记、追踪。标记器因此总有至多 16 次互不依赖的缺失在途，与对象图的形状无关（链状的堆就是
16 条链轮流前进）。两种循环各自的接法：

- **出栈时才标记**（`mark_phase`、`mark_phase_minor`）：出栈的值先进环，从环里出来的才 CAS + 追踪；两种循环
  的循环开头是同一个 `MarkRing::next(&mut queue)`——队列还有值就进环、环满了才交出等得最久的，队列空了再
  把环排空，`None` 表示走完；
- **发现时就标记**（`mark_slice`、`drain_mark_queue`，栈里的都已标记 = 灰）：追踪时发现的孩子先进环，从环里
  出来才 CAS、赢了才压栈；栈空、切片结束交还 `mark_queue` 之前都先把环排空，所以「栈 / `mark_queue` 里的值都已
  标记」这条不变式不变。切片到达预算时把原缓冲区交回 `mark_queue`，切片之间的 minor 从中读取尚未追踪的灰根。
  STW 处理 SATB 记录和复活的软引用目标时，`drain_mark_frontiers` 轮换使用灰队列与已排空的根快照缓冲区，
  按层追踪灰对象，每层结束前排空预取环。暂停结束前只归还空缓冲区，每个最多保留 256 KiB。
  容量上限只约束空闲存储，增量标记在切片间保留的待追踪对象不受这个上限约束。

只改顺序，不改结果：进环的值都会出环，而标记与顺序无关。实测（release，macOS arm64）：`09_alloc_ctorless`
STW 全量标记 48 → 9 ms（838 452 个对象），`13_gc_large_heap` STW 最大停顿 79.6 → 54.7 ms，09 墙钟分代 −17%、
STW −29%；环 32 格与 16 格无差别（标记已不再受延迟限制）。

### Finalizer contract

Finalizer **不**在句柄
出 scope 时触发（句柄是 `Copy` 的 8 B 标记指针，无 refcount）。两条触发路径：

1. **自动**：GC 清扫到 unreachable 对象 → take finalizer →
   触发 → tombstone。时机不可控（依赖下次 collect）。
2. **手动**：用户显式调 `Std.GC.Finalize(target)` → 立即 take + 触发
   finalizer → tombstone。匹配 .NET `IDisposable.Dispose()` /
   Java `AutoCloseable.close()` 语义。

**对象与数组的 finalizer 都在侧表里**
（`RcHeapInner::obj_finalizers`，按块头地址做 key）：块没有 finalizer 槽，登记时给块头置 `SIDE_BIT`；
块被 tombstone 时变长区把它的地址记进「带标记的死块」列表，堆在每个清扫尾巴（回收 chunk 之前）
`process_flagged_dead` 取出列表、取走并触发这些 finalizer（在所有锁之外）。增量清扫每扫完一个桶也处理一次。

**RAII 模式建议**：

- 资源类型（文件 handle / socket / FFI handle）暴露显式 `Close()` /
  `Dispose()` 方法；用户主动调用
- 不依赖 finalizer 做"scope exit 立即释放" —— 该模式在 z42 不成立
- finalizer 是 **safety net**（防泄漏），不是即时释放机制

**Strong reference 检测**（design D5）: 显式 `Std.GC.Finalize` 后，
其他 strong reference 之后 `borrow`（`ObjRef::borrow` / `ArrRef::borrow`）会 panic（generation mismatch
detection）。该守卫 **debug 与 release 均生效**：release 若被编译掉，块被复用后会静默读到**另一个对象**（type confusion）。
成本是每次 `borrow` 一次 relaxed 读 generation（每次 tombstone 都 bump generation）+ 冷路径 panic。

## GC 后续迭代规划

以下为尚未实施的工作。

- **分配站点追踪**需要稳定的跨包站点标识，才能按源代码位置聚合分配次数与字节数。当前可用堆观察器与快照分析分配和存活规模。[GC 验证与停顿诊断](gc-verification.md)
- **MMTk 后端**需要定义编译期 GC 适配边界并实现 `VMBinding`。当前 VM 使用具体的 `Heap` 类型。

### runtime-gc-array-cards: 数组记忆集分段

当前记忆集记录属主，minor 需要遍历进入记忆集的整份数组。分段卡表可把大数组的扫描范围收敛到被写入的区间。
需要覆盖解释器、JIT 和批量拷贝的写屏障，也要在晋升和增量 major 时维护相同的区间语义。
触发条件是大数组中稀疏的老到新写入成为可复现的 minor 停顿瓶颈，当前由属主粒度保证可达性。

### softref-generic-upgrade: 泛型 `SoftRef<T>` 升级

`SoftHandle.Get()` 返回 `object`，调用方用 `as T` 转成目标类型。泛型版本可将目标类型保留到返回值，需要另行定义目标消失时的 API。
