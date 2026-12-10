# 分代 GC 触发策略、记忆集与闸门设计

> 代码：`src/runtime/src/gc/heap/auto_collect.rs`、`src/runtime/src/gc/heap/generational.rs`、`src/runtime/src/gc/heap/remembered.rs`、`src/runtime/src/gc/footprint.rs`
> 相关：[GC 子系统与 safepoint 协议](gc.md) · [GC 调参与诊断旋钮](gc-tuning.md) · [GC TLAB](gc-tlab.md) · [增量 major：SATB 屏障](gc-incremental-major.md)

## 自动回收 / safepoint 三态协议

allocator 判定「该回收了」后**不在分配线程就地回收**（那会让 scanner 与 mutator 的活寄存器读写竞争），
而是走一个由 `threads::wire_gc_pressure` 接入的共享请求标记。三态：

```text
① Register  VM 装配时由线程模块把共享 flag 和唤醒回调交给 heap。
            （mock heap / 无跨线程需求的 backing 保持默认 no-op → 永远停在 ③）

② Defer     alloc 时 maybe_auto_collect 判定触发（near-limit ∧ throttle）：
            flag.store(true, Release)，并把每个 mutator 的 safepoint 计数器置 1
            （poke_safepoints），然后返回，不在本线程回收。闸门重新武装在一个
            闸门之后（不是 u64::MAX）——请求若因故没落地，策略还会再被问到。
            ↓ 下一次任意 mutator 的 check_safepoint（函数入口 / 回边 / Call 返回）
            slow-path 看到 flag（只读）→ request_gc_pause 抢 collector 角色
            → 抢到者在暂停内清 flag（take_collect_request）并做 stop-the-world 回收；
              抢输者照常 park，flag 留给下一个 safepoint（粘性）

③ Fallback  flag 未注册 → maybe_auto_collect 直接 collect_cycles() 就地回收。
            保留 GC 单测（直接 Heap::default() 无 VmCore）的单线程行为。
```

**谁检查 / 何时**：flag 在**分配线程**、alloc 时**置位**；在**mutator 线程**的 safepoint 轮询时**检查**，
由拿到暂停的 collector **清除**。置位的 flag **从不阻塞 allocator**；因为置位时顺手戳了每个 mutator 的计数器，
回收在下一次 check 就开始，不必等满节流（`Z42_SAFEPOINT_THROTTLE`）。戳是跨线程普通 store、可能被 mutator 自己的
递减覆盖——那时退回到节流上界，flag 仍在。堆侧发布和清除请求的实现见 `gc/heap/auto_collect.rs`。

safepoint 本身的相位状态机（`Idle → Requested → Marking`）见 `threads/safepoint.rs` 顶注 + `GcPhase` 文档。

### ⚠️ safepoint 只能放在「活值已经是根」的位置

三态协议保证的是**回收不在分配线程就地发生**，它**不**保证回收发生时每个活值都被根覆盖。
后者是插桩点自己的责任，而且是一条独立的、更容易被违反的不变量：

> **一个 z42 值在跨越 safepoint 时，必须至少被一个 GC 根引用。**
> 只被 Rust 局部（`Vec<Value>` 临时、`&[Value]` 形参、返回值在途）持有的值**不是根**。

典型的违反方式：被调函数入口的
`check_safepoint` 若放在四个 `exec_function*` 入口里，就**在帧建立之前**：

```text
exec_function(ctx, module, func, args)
    check_safepoint(ctx)          ← 回收发生在这里
    Frame::new(args, …)           ← 参数此刻才被 clone 进 callee 寄存器
    exec_function_body(…)
        push_frame(&frame.regs)   ← 寄存器此刻才成为 GC 根
```

`args` 是**调用方的临时切片**。对 `new T(..)` 而言，那个临时里的 `args[0]` 就是刚分配出来的
接收者——它还没被写进任何寄存器、任何字段，**堆里没有第二条引用**。于是那次回收把它扫掉，
构造函数随后往一个已经死掉的对象上写字段，或者把一个已经死掉的实参写进字段：

```text
z42-gc-probe: STORING A DEAD VALUE at FieldSet: owner=Object[Z42.Syntax.Token]
              slot=2 value=Object[Z42.Core.Span]
  at Z42.Syntax.Token.Token(Token,int,string,Span)
  at Z42.Syntax.Lexer._emit(Lexer,int,string)
```

对外表现是编译器在几百次回收之后崩在一个悬垂引用上（`FieldGet … got Null` /
`__str_hash_code: arg 0 expected string, got Null`）——**症状与分代缺陷一模一样，
但根因完全不在分代那一侧**：STW 模式压小预算（`Z42_GC_MAX_BYTES=8M`）同样复现。

所以这一次 check 放在 `exec_function_body` 里，**紧接在 `push_frame` 之后**。同时
`resolve_function_tokens` 也在 push 之后——它会排空静态初始化器队列、执行 z42 代码，
因此本身能到达一个 safepoint。`Frame::new` 到 push 之间就只剩 `ref`/`out` 的 copy-in，
它只读不分配，够不到 safepoint。

🔑 **两条经验**：
1. **判「谁是根」要看代码，不要看直觉。** 参数「显然活着」——它在调用方的表达式里刚算出来。
   但调用方的**寄存器**才是根，临时 `Vec` 不是；`new` 的接收者甚至连调用方寄存器都还没进。
2. **这不是分代缺陷，是采集频率把它照出来了。** 32M 默认一次构建才 26 次回收，撞不上这个窗口；
   1M nursery 是 365 次，第 128 次撞上。**「只在小 nursery 下复现」不等于「是分代的锅」。**

## GC 的根集合到底有哪些

三条标记路径（`mark_phase` 全量 / `snapshot_roots_into_mark_queue` 并发 / `mark_phase_minor`
分代）各自组装根集合，**三处必须一起改**：

| 根 | 来源 |
|---|---|
| pinned roots | `RcHeapInner::roots`（`pin_root`） |
| **strong GC handles** | `RcHeapInner::handle_slab` 的 strong 槽 |
| external scanner | `VmContext` 的静态字段 / 调用栈帧 / 三个 arena / 内插字符串缓存等 |
| 记忆集（**仅 minor**） | 可能指向年轻对象的老属主 |

⚠️ **`GCHandle.AllocStrong` 必须锚住目标**：strong 槽是 mark root（见上表）。
若 mark 阶段不扫 `handle_slab`，Strong 与 Weak 的唯一可观察差别就只剩「能不能 `downgrade`」——而 `HandleEntry` 的
文档注释写的正是「strong slots … anchor their target across collection」。
因此必须有测试断言「强句柄能扛住一次回收」。

🔑 **加根的时候记住 minor 有自己的一套。** 只改全量标记，在默认收集器下等于没改 ——
绝大多数回收是 minor。反过来，测「strong 要锚住」时必须同时有一个 **weak 不许锚**的反向测试，
否则「把每个槽都当根」也能让正向测试变绿，却静默毁掉 `AllocWeak`。

## 分代 minor 的标记不变量：**minor 不给老对象留标记**

`mark_phase_minor` 的根 = 固定根 + external scanner + **记忆集里的每个属主**。这些根天然是
**老**的（写屏障只在 owner 是老、被写值是年轻时才记），而 minor 从不清扫老对象。
于是有一条不变量：

> **一次 minor 结束时，堆里不应留下任何被置位的 mark。**
> 年轻的幸存者由 `sweep_phase_young_only` / `VarRegion::sweep_young` 清位；
> 老对象**根本不该被置位** —— minor 不清扫它们，标记它们买不到任何东西。

违反它的后果不是「多留点浮动垃圾」，而是**把还被引用的对象扫掉**：

```
minor N    : 老 owner 作为跨代根出队 → mark_if_unmarked 置位 → 追踪它的孩子 ✓
（sweep_phase_young_only 只清年轻幸存者的位；老 owner 的位留着）
minor N+1  : 同一个 owner 再次入队 → mark_if_unmarked 撞见旧位 → 返回 false
             → 循环 `continue` → **它的孩子一个都没被追踪**
             → 只经由它可达的年轻对象全部未标记 → 当场清掉
```

`Z42_GC_MODE=generational` 因此在**第二次 minor 之后**就开始丢对象，编 `z42c.semantics`
挂在 `__str_hash_code: arg 0 expected string, got Null`（一个老的 `StrMap` 桶数组持有的
年轻 `Str` 被提前回收）。预算越小 minor 越多，128M 必炸、256M 因为只跑得到 2 次 minor 反而侥幸通过。

修法是**老对象直接穿透**：出队时先看年龄，老的不 mark、直接 `trace_children`。终止性仍然成立
—— 老的**孩子**从来不入队（只有 `gen_age < PROMOTION_THRESHOLD` 的才入），所以老对象只可能来自
有限的根集合；同一个老对象在根集合里出现两次的代价是 O(它的字段数)，不是 O(它的子图)。

⚠️ 同一族的缺陷还有 [gc-tlab-chunk-exclusive.md](gc-tlab.md) 记的
**陈旧 mark 位导致的 use-after-free**（闭包的 `env`）。
**「mark 位活过了它那一轮回收」是这套 GC 的惯犯 —— 任何新增的「置位但不由本轮清扫负责清位」的
路径，先问它谁来清。**

## minor 位与 major epoch 同字节分治

每个块头（`GcBlockHeader`）的 `marked` 字节拆成两段，由 `object::header::marks::MarkKind` 统一读写：

```
bit 0      minor 标记    —— minor BFS 置位，minor sweep 清位
bits 1..=7 major epoch   —— 1..=127；0 = 从未被 major 标记
```

**「major 已标记」⇔ 存的 epoch 等于本周期的 epoch。** 开一个 major 周期（`begin_major_mark`，只在周期入口调：
`run_cycle_collection_stw` / 并发 Phase 1）就是把堆的 epoch 前进一格 —— 全堆**同时变白**，不再需要逐条清位的
`reset marks`（`z42c.semantics` 上每次 major 6~11 ms，`13_gc_large_heap` 上每次 ~11 ms）。

**为什么不会有陈旧 major 标记**：每次 major sweep 访问**全部** alive 条目 —— epoch 是当前值的留下（epoch 原样保留，
这正是它下一轮自动变白的原因），不是的 tombstone。于是周期 `E` 结束后所有 alive 条目的 epoch ∈ {E, 0}，而下一个
epoch 两者都不是（127 之后回绕到 1，同样成立）。

两条易错点（都有测试守着）：

1. **epoch 按堆、且初值是 1。** 进程级计数器会被别的堆推着回绕到本堆上一轮的值。初值若是 0 再「读作 1」，
   就会与第一个周期的 epoch 撞车：第一次回收前打下的标记会被当成「本轮已标记」，子节点不追、
   仅经它们可达的对象被扫掉。
2. **minor 穿透老对象时不许顺手标记。** minor 穿透老属主（见上一节）只追不标；`refers_to_young` 只做检查，
   用不标记的 `visit_gc_children(None, …)`。major sweep 对幸存者顺带清 minor 位作兜底。

`debug_validate_invariants` 的第 3 条相应改成：**alive ⇒ minor 位为 0，且 epoch ∈ {当前, 0}**。

两段互不干扰还有一个用途：增量 major 的切片之间要跑 minor，minor 只动 bit 0，不会擦掉未完成
major 周期的标记。

实测（交错 ×3，产物逐字节一致）：semantics 最大停顿 36~39 → 28~32 ms；`13_gc_large_heap` 的 `reset marks`
161 ms → 0，但 `full mark` 同时 +85 ms —— 逐条 reset 遍历在标记前把每个条目摸了一遍，等于替标记预热了 cache；
总停顿净 −4%。

## ⚠️ GC 模式的 CI 覆盖（gate stage `gc modes`）

分代模式必须有 CI 覆盖——没有覆盖时，**「丢对象」类缺陷能活几个月**才被发现。
gate 里因此有一个 stage 用高频回收重编 `z42c.semantics`。

**它跑两条腿**：分代是默认，`stw` 也不能掉进「没人覆盖」的位置 ——
同一个坑不能踩第二次。

| 腿 | 设置 | 回收次数 | 它防的是 |
|---|---|---|---|
| 默认模式 | `Z42_GC_NURSERY_BYTES=1M`（**`Z42_GC_MODE` 不设**） | ~440 | 被调函数入口 safepoint 那类过早回收（需要 ~128 次才显形） |
| STW | `Z42_GC_MODE=stw`、`Z42_GC_MAX_BYTES=16M` | ~70 | 非默认模式的同类缺陷 |

🔑 **默认那条腿故意不设 `Z42_GC_MODE`** —— 它测的就是「默认是什么」；写死模式会让一次
默认翻转悄悄溜过去。**两条腿都断言了一个回收次数下界**：默认被改、或者哪次策略调整让
收集器不再触发，次数会塌掉、stage 变红，而不是继续绿着却什么都没测。

**为什么是编译器自建、不是 golden 套件**：golden 版**是空转的** ——
把分代标记缺陷放回去，整套 golden 依然全绿（每个 golden 都是短命小程序，一次 minor 都不做）。
这类缺陷都是以「编 z42c.semantics 编到一半崩在悬垂引用上」的形式暴露的，所以就跑那件事。

**为什么默认腿的 nursery 定 1M**：nursery 决定跑多少次回收，而这些缺陷都要**对象熬过好几次
回收**才显形。一次 `z42c.semantics` 构建：

| nursery | 回收次数 | 放回分代标记缺陷 | 放回 callee-entry safepoint 缺陷 | 干净树 | 墙钟 |
|---|---|---|---|---|---|
| 32M（默认） | 26 | 绿（**抓不到**） | 绿（**抓不到**） | 绿 | 6.8 s |
| 16M | 26 | 红 | 绿（**抓不到**，要 ~128 次） | 绿 | 6.8 s |
| **1M** | **365** | **红** | **红**（第 128 次） | **绿** ← 选它 | 13.4 s |

16M 在 callee-entry safepoint 缺陷下抓不到它（见上「safepoint 只能放在活值已经是根的位置」）；
1M 在干净树上绿，这个 stage 就是防该缺陷回归的那道门。多花的 6.6 s 换 14× 的回收次数。

⚠️ **callee-entry safepoint 缺陷不要误记为「1M nursery 下分代仍会丢对象」。它跟分代无关** ——
STW 模式压到 `Z42_GC_MAX_BYTES=8M`（199 次回收）同样丢对象。定位它的关键一步是一个
A/B：让 minor 的标记**穿透老对象**（不靠老→年轻的记录），结果与对照组**逐字节相同** ——
跨代记录是清白的，问题在根集合。

### 数组写屏障的覆盖面

任何把**堆引用**写进数组元素的路径都必须发写屏障。解释器的 `ArraySet` 与 JIT 的数组存储
helper 发；下面三处也必须发：

| 路径 | 说明 |
|---|---|
| `Array.SetValue` | 反射 / `Std.Array` 的单元素写 |
| **`Array.Copy`** | 最尖锐的一处：bulk 原语替代脚本侧的 `ArraySet` 循环，而**循环每次迭代都发屏障**，bulk 版也必须发 |
| 经 `ref` 写数组元素 | `RefKind::Array` 的写回 |

屏障记的是**数组块本身**（进记忆集）、与元素下标无关；但并发模式要逐个染色新值，所以 bulk copy
对写入区间的**每个**引用槽各发一次（引用数组是元素，struct[] 是元素的每个引用叶子——拿装箱或元素
整体判龄会漏掉老元素里的年轻叶子）。纯基元的拷贝**不记**（有测试盯着——屏障要精确，不能退化成
「这个数组被写过」）。

## 自动回收的触发：**每一个阈值都是相对量**（照 Mono SGen）

```
   分配 ──► used ≥ next_collect_at ？ ──否──► 什么都不做（一次 relaxed load）
                    │是
              decide_trip()
    ┌───────────────┴────────────────┐
    │ 分代                            │ STW（只有一代）
    │ promoted ≥ allowance → major    │ used − live ≥ allowance → major
    │ 否则 grown ≥ nursery → minor    │
    └────────────────────────────────┘

   allowance(live) = MAX(live × 0.33, unit × 4)，再被软上限压一道（unit：按条目封顶的配置 nursery）
```

**没有任何一处需要「一个字节预算先存在」** —— 这就是 GC 能默认武装的前提。
`Z42_GC_MAX_BYTES` 因此是**软上限**而非「武装开关」：不设 = 无上限
（和 Mono 的 `soft_heap_limit` 一样），设了只压 allowance 并额外给一个近上限触发
（两者都按堆的真实占用判，见下「真实占用记账与软上限」）。

两个比例直接取自 Mono SGen（`mono/sgen/sgen-conf.h`）：
`SGEN_DEFAULT_ALLOWANCE_HEAP_SIZE_RATIO = 0.33`（让老年代吃进上次全量回收后活集的
三分之一再扫一次）、`SGEN_DEFAULT_ALLOWANCE_NURSERY_SIZE_RATIO = 4.0`（下界，
否则活集极小的程序会不停回收 —— 「几乎没有」的三分之一还是几乎没有）。

⚠️ **为什么不是「按机器内存比例定一个默认预算」**：相对阈值自适应 —— 10 MB 的脚本和
4 GB 的服务共用同一套参数，而按机器内存的启发式在容器里还会读错。

### `next_collect_at`：默认武装的可负担性全在这里

`maybe_auto_collect` 要读 `inner` 里的水位线，也就是**要拿堆的互斥锁**。默认武装
= 每次分配都拿一次锁，那是 VM 里最热的路径。

做法是 Mono 的 `major_collection_trigger_size`：把**下一次该被询问的 `used` 读数**缓存
进一个原子。分配路径于是只剩**一次 relaxed load + 一次比较**，慢路径每个闸门至多进一次。

维护点两处，缺一不可：`maybe_auto_collect` 的**每一条出口**（包括「这次不收」——
否则下一次分配又走进来拿锁），以及 `sub_used_bytes`（四条回收路径唯一的公共汇合点）。
⚠️ **后者必须无锁**：其中三处调用时**正持着 `inner.lock()`**，`parking_lot::Mutex` 不可重入。

### nursery 是整套策略的计量单位

它同时是 minor 的闸门和 major allowance 的下界（×4）。Mono 取 4 MB，因为**它的 minor
是 O(young) 的**；z42 的 minor 还要做一遍 **O(堆)** 的 chunk 回收，所以频繁 minor 在这里
贵得多，默认取 **32M**。

实测（`z42c.semantics --release --no-incremental`，同一 seed，各 3 跑取中位）：

| 配置 | 周期 | 墙钟 | 峰值 RSS |
|---|---|---|---|
| 未武装（无自动回收） | 0 | 6.88 s | 1027.4 MB |
| **默认（无任何 env）** | 4 major | **7.07 s (+2.8%)** | **756.2 MB (−26.4%)** |
| 固定比率策略 + `MAX_BYTES=128M` | 14 major | 7.90 s | 614.7 MB |
| **相对余量策略 + `MAX_BYTES=128M`** | 12 major | **7.26 s (−8.1%)** | **593.7 MB (−3.4%)** |
| 默认 + generational | 10 minor / 1 major | 7.34 s | 758.5 MB |

**+2.8% 的墙钟换 −26.4% 的 RSS** —— 未武装时，不设 `Z42_GC_MAX_BYTES` 的程序
**一次都不回收**。设了软上限时相对策略也更好（墙钟 −8.1%）：allowance 随活集自适应，
不像固定的 `throttle_ratio × limit` 那样在活集变大后仍按同一格触发。

## 真实占用记账与软上限

`used_bytes` 是逐块的**活字节**（每个对象 / 数组 / 字符串 / 闭包按整块计：16 B 头 + payload）：
不含分配器的尺寸级取整、整块空出的 chunk、以及 GC 自己的侧表。
实测稠密负载 RSS 是它的 1.7–2 倍，流失负载 8 倍 —— 拿它判软上限，`gc-max-bytes=256M` 根本框不住
RSS。所以软上限按 `gc::footprint::Footprint` 判，这是一份**随变随记**的真实占用（读一次 = 一次原子
load，`HeapStats::committed_bytes` / `--stats` 的 `gc_committed_bytes` 就是它）：

| 记什么 | 何时记入 | 何时扣除 |
|---|---|---|
| 变长 chunk（bump 64K / dedicated 按分配器取整） | `push_chunk` | dedicated chunk `free_in_place` |
| 对象的 extras 盒子（只有带原生底座的对象有；字段在对象块里，算在变长 chunk 中） | 对象分配时（`alloc_object_block`） | 对象块被 tombstone 时（drop glue 返回盒子字节数，变长区扣回） |
| 变长侧表（chunk 列表、变长区的年轻位图与 size-class free list；[侧表的形状](gc-tlab.md#侧表位图与高水位)） | 每次 sweep 尾部重量（`refresh_side_tables`，O(chunks)） | 同左 |
| 池中 chunk 被 decommit（[GC TLAB · 池中空 chunk 的 decommit](gc-tlab.md#池中空-chunk-的-decommit)） | 复用时重新记入 | decommit 时扣除 |

region 与堆共用同一个 `Arc<Footprint>`（建堆时 `attach_footprint` 挂上）。块的字节全在 chunk 里，extras 随块 tombstone
当场释放，所以没有「死了但账还没扣」的滞后。

**`occupied` 与 `pooled`**：`pooled` 是 `committed` 里躺在 chunk 池（整块死透、可直接复用）的那部分。
软上限判的是 `occupied = committed − pooled`：池里的 chunk 下一次分配就能直接用、不会让占用增长，
回收也缩不了它；只有扑空池子的分配会让占用上涨。

major 回收完 chunk 后，如果 `occupied` 仍高于软上限，变长区会释放已经清空的尺寸类空闲表缓冲区，
随后更新侧表记账。这一步只释放空缓冲区，仍有可复用槽的表保留容量和条目顺序。minor 和未超上限的
major 保留空闲表容量，供后续分配复用。

软上限在策略里有两种读法（`heap/footprint.rs` 的 `SoftCap`）：

- **近上限跳闸 / 压力事件 / strict OOM / 软引用压力**：直接拿 `occupied` 比上限。
- **回收余量**（allowance）整套是按 `used` 单位写的，于是上限要**换算到 `used` 单位**再去压：
  `cap_used = cap × used / occupied`（当前每个活字节背着多少占用，上限就按这个比例折算）；不往上放大。
  余量的下界仍是「上限的三分之一」按**原值**算 —— 否则占用/活字节比高的堆会退化成每分配几 KB 就回收一次。

⚠️ **上限低于实际所需占用时必须真能退避**（两处，缺一就会无休止地每个余量做一次 major）：

1. **近上限跳闸受退避约束**：倍数 > 1 时，近上限跳闸也得等 `grown ≥ allowance × backoff`。
   否则它每次询问都跳，而每次回收后 `rearm_auto_collect` 把下次询问放在**不乘倍数**的一个闸门之后
   —— 退避根本够不着它。实测 `09_alloc_ctorless` 配 64MB 上限：2.5 s（不受约束）vs 0.6 s。
2. **上限要的回收按占用判产出**（`next_backoff_for_cap`）：从它的 trip 到下一次 trip 之间，占用还涨了
   超过 `gate / FUTILE_DIVISOR` → 徒劳。碎片化的堆每次 major 都能回收大量活字节，却永远降不到上限之下；
   按活字节判，它每次都「有产出」，于是一直回收（`13_gc_large_heap` 配 256MB 上限测得墙钟 ×3）。
   一次守住了占用的回收复位倍数。
3. 顺带：**结束一个已开周期的 major trip 不评判**（`finishing`）—— 它上一个 trip 要的是周期的开场切片，
   标记切片按设计回收 0，判成徒劳会让上限自己的回收被退避掉。

## 为什么分代是默认

**`Z42_GC_MODE` 的默认是 `generational`。** 分代要当默认，不能靠保守 —— 它在「两头都输」
（7.34 s / 758.5 MB vs STW 的 7.07 s / 756.2 MB）时不成立。它成立依赖四件事：

| 前提 | 它解掉的那一环 |
|---|---|
| 增量 chunk 回收 | minor 的 `O(堆)` 那一趟从停顿里拿掉（中位 −57%） |
| 跨代记录细粒度 + 扫过即清 | 跨代根集缩一个数量级（分代中位再 −29%） |
| CI 覆盖分代 | 堵上「丢对象缺陷活了几个月」的那个洞 |
| 被调函数入口 safepoint | 唯一剩下的丢对象缺陷 —— **而且它根本不是分代的** |

**实测**（`z42c.semantics --release --no-incremental`，各 3 跑，同一台机同一棵树）：

| | 墙钟 | 峰值 RSS | 回收次数 | 中位停顿 | 最大停顿 |
|---|---|---|---|---|---|
| `stw` | 6.52 s | 949 MB | 3 | 59.4 ms | 84.8 ms |
| **`generational`（默认）** | 6.74 s（**+3.4%**） | **777 MB（−18.1%）** | 16 | **20.5 ms（−65%）** | 85.5 ms |

**内存和中位停顿两个都赢**，代价是 3.4% 墙钟 —— 多做了 5 倍的回收。最大停顿不动：它由
major 决定，两种模式都要跑 major。

🔑 **这张表和「两头都不占优」的差别几乎全在 RSS 一栏**，而 RSS 那栏的优势不是分代变强了，
是 STW 在相对余量策略下只跑 3 次 full collection（相对余量
`live × 0.33` 随活集一起长），而分代的 minor 闸门是**绝对**的一个 nursery，所以它按分配量勤跑。
**「谁更省内存」取决于武装策略 —— 别拿别的策略下的数据推论。**

⚠️ **`Z42_GC_MAX_BYTES` 与分代闸门的交互**：分代的 minor 闸门是
nursery（默认 32M 绝对值，刻意与预算无关），于是一个远小于 nursery 的软上限**根本不会被执行**
—— `next_collect_at` 停在 `live + 32M`，策略在堆冲过上限之前一次都没被问过。
（`decide_trip` 本来会因为 `near_cap` 要一次 major，只是没人问它。）所以 minor 闸门取
`min(nursery, allowance)`，而 allowance 正是软上限压的那个量；没设上限时 allowance ≥ 4 个
nursery，`min` 恒等于 nursery，**默认路径逐字节不变**。
STW 那侧的闸门本来就是 allowance，所以这个洞只在分代下出现。

### chunk 回收：只做 `O(被回收的 chunk)` 的事

`reclaim_dead_var_chunks` 回收一个 chunk 时要让它的块从区里消失。变长区没有块表（块靠
`hwm[ci]` 以内的顺序遍历找到，见 [侧表：位图与高水位](gc-tlab.md#侧表位图与高水位)），所以这一步
是：沿被回收 chunk 走一遍（按 size class 记下它留在 free list 里的陈旧条目数），再把 `hwm[ci]` 归零。
年轻位此时已全清（块都 tombstone 过）。工作量正比于被回收的块，与堆大小无关。

⚠️ 这里的历史教训仍然成立：任何「为摘掉少数元素而对整张按对象增长的表做 `retain`」的写法，
都是把 `O(堆)` 塞进每次停顿（曾实测为一次 minor 停顿的 85%）。

`free_lists` 按 size class 组织、不按 chunk 分区，所以不在 `purge_blocks` 里扫，
而是 pop 时惰性校验（见 [gc-tlab-chunk-exclusive.md](gc-tlab.md)）。

### ⚠️ 「年轻」的判据必须先问「它是不是一个引用」

`gen_age_of` 对**一切非 GC 引用**答 `0`（`Null`、`I64`、栈句柄——它们没有年龄可言），
而 `0 < PROMOTION_THRESHOLD`。于是三处判据全部失真：

```rust
if Self::gen_age_of(child) < threshold { … }   // Value::Null 也满足！
```

后果按严重程度排：

1. **`refers_to_young` 恒为真** —— 它是晋升时（当时还有 major 后的重建）记录老→年轻边的判据。只要条目有
   **一个空槽或一个基元字段**就算「指着年轻的东西」⇒ **每个属主都被记下、而且再也清不掉**
   （「扫过即清」救不了：扫的时候它照样报告「有年轻的」）。
   实测稳态：**33 001 张脏卡、每次 minor 重扫 203 884 条目，只为找到约 100 个年轻对象。**
2. **标记队列被基元淹没** —— 每次 minor 推入 1 254 097 个值，其中 **1 254 047 个是基元/Null**
   （99.996%），全部被 `mark_if_unmarked` 原样拒绝。

修法就是先问 `is_heap_ref()` ——**写屏障 `debug_assert` 用的就是这个谓词**，两处口径本该一致。
实测（`z42c.semantics`）：脏卡 33 001 → **1–3**，minor mark 12.0 ms → **0.1 ms**，
中位停顿 21.5 → **14.4 ms**，RSS −3.4%，**`freed` 逐周期逐字节相同**。

#### 🔑 去掉一个「几乎总是真」的判据，会暴露所有搭它便车的缺陷

「每个属主永远被记着」意外保证了每个老属主每次 minor 都被追一遍；判据改诚实的那一刻，任何「只靠被追到才活着」
却不是 `Value` 孩子的东西就开始在活着的属主底下被扫掉——症状不是崩溃，而是**自举字节不动点断裂**
（gen1≠gen2），**单测一个都没红**。⚠️ **这类「把一个近似判据改准」的改动必须连自举不动点一起跑**——单测覆盖不到这种形状。

### 一个周期跑 minor **或** major，绝不两个都跑

升级启发式（`Z42_GC_MINOR_THRESHOLD`，年轻代存活率高 → 该收老年代了）**不在同一个 pause 里
紧接着跑一次完整 major**。`want_major` 那条（晋升字节闸门）同理：想要 major 时不先跑一遍 minor。

**那次 minor 会是纯白干** —— major 从固定根标记全堆、清扫所有 region，minor 能回收的它全包含。

```text
朴素做法：minor(全部年轻代)  →  major(全堆)        一个 pause 付两遍
实际：      想要 major → 只跑 major
      minor 发现存活率高 → 把 major 排到下一个周期（pending_major）
```

实测 `src/benches/scenarios/09_alloc_ctorless.z42`（存活率 100% 的分配循环，升级**每个周期**都
触发）：每周期 `minor 156.7 ms + major 188.5 ms` = 370 ms 停顿，`freed` 0 字节。

⚠️ **代价是 major 必须自己升龄**（下一节）—— 没有 minor 替它做。

> **增量 major（默认）不走这条**：它没有升龄趟，换成「开周期**绝不顶掉**策略要的 minor」——
> 同一次停顿里 minor 与开周期同时被要，先跑 minor、周期在下一个 safepoint 再开。见
> [增量 major「调度」](gc-incremental-major.md#调度一次停顿只做一件事)。

### major 也要给幸存者升龄

**升龄是唯一能排空 young 表的东西**（幸存者年龄到 `PROMOTION_THRESHOLD` 才离开）。
一旦 major 能单独跑，不升龄就意味着**所有存活条目都留在 young 表里**，下一次 minor
直接重标全堆 —— 实测 1 498 866 条、192.6 ms，本该只有一个 nursery 那么多。

语义上这也更对：**熬过一次 major 和熬过一次 minor 是同样强的长寿证据**。
`age_survivors_after_major` 让新变老的属主经 `remember_newly_old` 记下它们的 old→young 边。

### 徒劳退避：「白干一场」比「回收得不够」退得更狠

白干一场说明活集根本不产生垃圾，而下一次回收要多标记整整一个闸门的对象、回报仍是零 ——
**每多退一格，下一次白干就更贵**。所以 `reclaimed < gate/16` → ×4，其余重置为 1（只剩一档，
见「「回收得少」不等于「徒劳」」）。1/16 远低于健康回收的回报（健康 minor 能收回大半个 nursery），
也远高于 100% 存活时还回来的那几百字节，两种情形不会重叠。分代下这个倍数只作用于软上限的触发，单代下没被挤小的
闸门晚一步（见「「回收得少」不等于「徒劳」」）；白干的 minor 改由年轻代策略换成 tenure。

**三条合起来**（本地双二进制 A/B，对照 = 未做这三条）：`09_alloc_ctorless` 从
**1.93× 回到 0.885×**（比 STW 还快），其余场景全在 ±3.3% 内，而编译器负载的
RSS −18.2% / 中位停顿 −64% 一分没丢。

## 分代的两个闸门：新生代按分配量，老年代按晋升量

分代堆有两个独立的容量，就该有两个独立的闸门：

```
   分配 ──► used - baseline ≥ NURSERY_BYTES ──────────────► minor
   晋升 ──► promoted_since_major ≥ MAX_BYTES ─────────────► major
```

**为什么不能只用一个。** 若唯一闸门是 `used ≥ near_limit × MAX_BYTES`，而
`used_bytes` 记的是**活字节**。minor 回收年轻垃圾把活字节压得很低 —— 于是这个闸门在
分代模式下既不是新生代的容量（要等堆整体接近预算才开），也**看不见老年代的增长**
（死掉的老对象不在活字节里）。实测 `z42c.semantics`：`used` 稳定在 90 MB 上下，
而 RSS 到 1 GB。

**晋升字节数是堆里唯一看得见老年代增长的量**（老年代垃圾的上界就是流进去的量），
而且它的维护点在 minor sweep 里 —— 那里本来就在算「这一轮谁跨过了阈值」，
所以**分配路径零成本**。`Z42_GC_NURSERY_BYTES` 不设时取 `MAX_BYTES / 4`：
比例而非绝对值，同一个设置在任何预算下含义相同。

### ⚠️ minor 也必须还 chunk —— RSS 的主修

`reclaim_dead_chunks` / `reclaim_dead_var_chunks` **不能只在 major 里调**：否则 minor 把条目
tombstone 掉进 free list，却一块 chunk 都不还 —— 而 TLAB 是**整块**发给 mutator 的，
一阵短命对象通常整块死，正是 minor 最该收的形状。

| 128M 预算 | 周期 | 峰值 RSS |
|---|---|---|
| 分代（minor 不还 chunk） | 15 minor / 1 major | 986.3 MB |
| 分代（minor 还 chunk） | 15 minor / 1 major | **607.9 MB** |

同样的回收次数，**−38%**。「分代内存大是因为 major 跑得不够多」这个直觉是错的。

⚠️ **代价**：这个 pass 是 **O(堆)** 而不是 O(young)，是 minor 停顿的大头（中位 ~30 → ~75 ms），
给「nursery 越小停顿越低」压了一个由堆大小决定的地板。要拿到设计里
「p99 随 nursery 容量线性变化」，得先把它做成增量的（只看这一轮碰过的 chunk）。

### 两处容易算错的量

- **升级启发式不能把「晋升」当成「死亡」**：存活率若算 `young_after / young_before`，
  而熬过阈值的幸存者**会离开 young 表**，于是幸存者大多被算成死了，
  存活率永远低于 `Z42_GC_MINOR_THRESHOLD`，**升级永不触发**。
  正确口径是 `1 - 本次 tombstone 数 / 回收前 young 数`。
- **徒劳退避的判据不能跟着增长闸门走**：退避问的是「上一次回收值不值」，固定对着
  `throttle_ratio × limit` 比；增长闸门问的是「再试之前要有多少新分配」。分代下后者
  是 nursery（预算四分之一），若退避判据跟着它走，一次收掉大半个 32M nursery 的**健康** minor 也会被判
  「徒劳」，退避每次翻倍 —— 实测 minor 从 18 次掉到 8 次，堆干脆不收了。

### 实测（`z42c.semantics --release --no-incremental`）

| 配置 | 周期 | minor/major | 停顿中位/最大 | 墙钟 | 峰值 RSS |
|---|---|---|---|---|---|
| 未武装 | 0 | — | — | 8.31 s | 1013.8 MB |
| stw 128M | 14 | 0/14 | 78.7 / 113.5 ms | 7.47 s | 606.8 MB |
| stw 256M | 3 | 0/3 | 131.0 / 138.0 ms | 6.75 s | 763.2 MB |
| **gen 128M** | 15 | 15/1 | **76.7 / 84.1 ms** | 7.33 s | **618.7 MB** |
| gen 256M | 7 | 7/1 | 90.0 / 128.7 ms | 6.96 s | 728.1 MB |

nursery 旋钮（128M 预算）：8M → 27 周期 / 最大停顿 78.5 ms / RSS 609.2 MB；
64M → 8 周期 / 最大停顿 127.8 ms / RSS 679.8 MB。停顿与 RSS 朝相反方向单调走。

## 记忆集的粒度与寿命：按属主，穿过即清

minor 的跨代根是**记忆集**（见 [GC · 记忆集](gc-barriers.md#记忆集对象模型-r6--r9)）：老对象 / 老数组收到年轻引用就进集，
每个属主一次（块头 `REMEMBERED_BIT`）。两条规则让它保持小：

- **按属主，不按区域**。一次跨代写只让写入的那个属主成根，不会把邻居拉进来（按 chunk 记的卡表一张卡盖住
  一片条目，一次跨代写就把它们全变成根——实测后期的 minor 播了 51.8 万个卡根，只为找到 76 个年轻对象）。
- **穿过即清**。记录的含义是「这个属主**可能**有跨代边」，不是事实；minor 穿过它时顺便判断它是否还够得到年轻对象，
  够不到就清位出集。安全性来自下一节三处破口都有人负责。

播种时**老属主直接穿透**（追它、把年轻孩子入队），不推进 BFS 再出队重来一遍——BFS 对老条目本来就只做这件事，
挪到播种处省一次 push/pop，并且让「它还够不够得到年轻的东西」有地方可判。

⚠️ 记着的**年轻**属主（tenure / 降线前后留下的）照样当根入队：它按理不是根，但去掉它改的是「收什么」，
要单独立项、单独拿证据（按 chunk 卡表时代试过去掉，停顿没多赚、小 nursery 档 RSS +6%）。

## 记忆集的不变量：老属主指着年轻的，它就必须在记忆集里

分代 minor 的正确性完全压在这一句上：

> **一个存活的老对象 / 老数组，只要还指着任何年轻的东西，它就必须在记忆集里。**

因为 minor 的标记只从三种种子出发（固定根 / external scanner / **记忆集里的属主**），
而老的孩子从不入队。老属主若既不是根、又不在记忆集里，它的年轻孩子就没有任何人去标记
—— 当场被扫，而它还被引用着。

这句话有**三个**可能被破坏的时刻，缺一处就丢对象：

| # | 时刻 | 谁负责 |
|---|---|---|
| 1 | 往老属主里**写**一个年轻引用 | 写屏障 `maybe_remember_owner` |
| 2 | 一个持有年轻引用的属主**被晋升成老的** | minor sweep / major 后老化的 `remember_newly_old` |
| 3 | 自适应晋升**降线**，一批属主一下子变成老的 | `lower_line_after_minor` / `remember_lowered_cohort` |

**破口 2（晋升造边）**：父对象比子对象先分配 → 先老。它跨过 `PROMOTION_THRESHOLD` 的
那一瞬间就成了「老对象持有年轻对象」，而当初那次写是 young→young，屏障正确地什么都没做。
实测形状：老的 `Z42.IR.StrMap`（age 2）持有它后来才扩容出来的桶数组（age 1），
数组被 minor 扫掉，`ContainsKey` 读到 `Null`。
补法 = 晋升时补做屏障的活：**只检查真正跨阈值的属主**，且**只有确实还指着年轻对象的才入集**。

major 不清空记忆集（它本就是 major 之后仍成立的那张表的超集，minor 会自己排空它），所以 major 不是破口。

⚠️ **固定根上的老对象不踩破口 2** —— minor 会「穿透」老根去追踪它的孩子（见上一节）。
只有**图中间**的老属主（既不是根、又只靠记忆集）才会。**写这类回归测试时 owner 必须藏在一个
root 后面，直接 pin owner 的测试是空转的。**

其余块不需要同样的处理，这是论证过的、不是遗漏：`Str` / PRIM 数组是叶子；`Closure` 的 `ClosureData`
**创建后不可变**、`env` 数组必然先于闭包块存在 —— 闭包块永远不会比它的 `env` 老，「老父亲 → 年轻儿子」这个方向构造不出来。

## `PROMOTION_THRESHOLD` 怎么变成旋钮的：构造期读取，不是热路径读取

晋升阈值**不做成热路径读取**的 knob，两条理由：

1. **热路径成本**：它被 `gc/heap/barrier.rs::maybe_remember_owner`
   —— 即**写屏障** —— 每次堆引用写读取。改成 `runtime_config()` 读取会给每次引用写
   注入一次全局查找。
2. **约 20 处测试**以 `for _ in 0..PROMOTION_THRESHOLD` 的形式把它当编译期常量硬编码。

**折中：做成构造期读取**，
而不是 write-barrier 的运行时读。

- `Z42_GC_PROMOTION_AGE` 经门面解析并传入 `GcConfig`，在**建堆时规范化一次**（`GcConfig::promotion_age`），
  值分发给 `Heap` / `VarRegion` 各存一份 `promotion_age`；
- 写屏障读的是 `self.promotion_age` —— 一个**普通字段**，不是原子、不是全局，
  热路径成本为零；
- `PROMOTION_THRESHOLD` 常量**保留**，语义从「值」变成「默认值」，
  那 20 处测试一行不用改；
- 值**在堆的生命周期内不可变** —— 这正是三份缓存副本能安全存在的原因。

**范围**：`1..=MAX_GEN_AGE`（当前 3）。上界是硬的 —— 年龄打包在
`GcBlockHeader::type_tag` 的两个空闲位里，3 是能表示的最大值（同一字节剩下的位：
bit 6 是字符串块的「全 ASCII」位——字符串分配时写入，`Length` / `CharAt` / `Substring` 据此直接按字节下标、
不查每字符串元数据缓存，JIT 内联的 `Length` / 字符访问也直接读它（[JIT 字符串原语内联](jit-inlining.md#字符串原语内联)）；年龄的 STW 读改写都保留它；bit 5、bit 7 空闲——年轻集合成员关系在 region 的位图里）。0 会让一切在第一次 minor
就晋升（等于没有年轻代）。越界**警告并 clamp**，不是饱和：一个饱和的年龄永远
「到不了」，于是什么都不会被晋升。

## 大对象门槛 `Z42_GC_LOH_BYTES`

变长块的尺寸超过这个门槛就走 **dedicated chunk**（按 payload 精确定尺的独立 malloc），
死后内存**直接还给分配器**（见 [gc-tlab-chunk-exclusive.md](gc-tlab.md)
的 chunk 三种归宿）。门槛降低 → 更多块走这条路 → 更快归还，代价是每块一次 `malloc`。

`GcConfig::loh_bytes` 为每个堆提供初始门槛。同一进程的 VM 可通过各自的堆配置使用不同值。
构造时完成限幅，分配入口按所属堆的门槛分类，再分派给无锁 TLAB 或加锁分配路径。
字符串元数据缓存也以所属堆的门槛判断哪些条目需要记录 chunk 身份。

门槛范围从最小块占用（16 B）到 bump chunk 大小（64 KiB）。

## 关联

- [interp-jit-semantics.md](interp-jit-semantics.md)：safepoint check 在 interp / JIT 的插桩点。
- [heap-diagnostics.md](heap-diagnostics.md)：回收后的堆保留诊断。

