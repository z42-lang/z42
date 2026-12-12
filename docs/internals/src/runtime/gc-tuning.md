# GC 调参与自动回收 / safepoint 协议

> 代码：`src/runtime/src/config/mod.rs`（knob）、`gc/heap/auto_collect.rs`（自动回收策略）、
> `gc/trace.rs` + `gc/phase_timer.rs` + `gc/heap/card_verify.rs`（诊断旋钮）、
> `gc/heap/alloc.rs`（压力事件），
> `threads/safepoint.rs`（协作式 safepoint）、`gc/heap.rs`（具体堆状态；公开操作见 `gc/heap/api.rs`）、
> `interp/run/exec_support.rs` + `interp/run/mod.rs`（被调函数入口 safepoint 的插桩点）。

## 为什么

GC 的「何时自动回收」由几个**比率魔数**决定（near-limit 90%、pressure 75%、throttle 10%）。
它们若硬编码在 `alloc.rs` 的条件里，调优实验就必须改代码 + 重编 VM。本页记录：

1. 这些比率**收进 `RuntimeConfig`**，通过 `Z42_GC_*` 环境变量 / `[runtime]` TOML 层可调，代码不动；
2. 自动回收触发后**如何流转**——allocator 只置 flag、真正的回收延迟到 mutator 的下一个
   safepoint 执行（**register / defer / fallback 三态协议**），这部分集中说明于此；
3. 哪些 GC 常量**刻意不做**成运行时 knob（`PROMOTION_THRESHOLD`），及其判据。

## GC 调参 knob（`Z42_GC_*`）

所有 knob 走统一的 `RuntimeConfig` 解析链（**env > `[runtime]` TOML > 内置默认**，见
[load-context.md](load-context.md) 无关；解析在 `config.rs`）。缺失 / 空 / 越界 → 回落默认；
非法值 → 一行 stderr 警告后回落。

| Knob | 默认 | 语义 | 消费点 |
|------|------|------|--------|
| `Z42_GC_NEAR_LIMIT_RATIO` | 0.90 | 堆**真实占用**（occupied，见「真实占用记账与软上限」）达 max-bytes 上限的此比率 → 触发自动回收 + 发 `NearHeapLimit` 事件 | `heap/auto_collect.rs`、`heap/alloc.rs` |
| `Z42_GC_PRESSURE_RATIO` | 0.75 | 真实占用落在 `[pressure, near)` 区间 → 发 `AllocationPressure` 事件（应低于 near-limit 比率） | `heap/alloc.rs` |
| `Z42_GC_THROTTLE_RATIO` | 0.10 | ⚠️ **不参与自动回收的触发**（闸门是相对余量）；保留供未来的去抖策略使用 | — |
| `Z42_GC_PROMOTION_AGE` | **3** | **分代专用**：熬过几次 minor 才晋升到老年代；范围 1–3（年龄只有两位）。默认值就是上界 ⇒ **只能调低、不能调高**。**建堆时读一次**，写屏障读的是字段 | `gc/mod.rs` |
| `Z42_GC_LOH_BYTES` | 64K | 变长块走 dedicated chunk 的尺寸门槛（死后内存直接还给分配器），每堆在构造时固定，上界为 64K | `gc/config.rs`、`var_region/chunk.rs` |
| `Z42_GC_NURSERY_BYTES` | **16M** | **整套策略的计量单位**：自上次回收以来分配这么多就触发 minor（分代）；×4 是 major 余量的下界（两种模式）。**不设时** 16M 是字节上限，默认闸门另按分配次数封顶（256 Ki 次，见「默认闸门按条目封顶」）；**显式设置**是纯字节的手动挡（同时关掉自适应与条目封顶）。买停顿上界的那个旋钮，**调它必须连 `Z42_GC_PROMOTION_AGE` 一起想**（见下「过早晋升」） | `heap/auto_collect`、`heap/entry_unit.rs` |
| `Z42_GC_PAUSE_TARGET_MS` | **10** | **分代专用**：minor 停顿的目标上限（ms），nursery 按实测代价反推而非常量；它折算出的条目预算同时是年轻代策略的「超预算」线（幸存者单独就占满预算 → 接下来 tenure，见「年轻代策略」）。`0` 关掉自适应（也关掉超预算判定），显式设 `Z42_GC_NURSERY_BYTES` 也会关掉它（手动挡优先）。clamp 到 `[0.5, 1000]`。见下「按停顿预算自适应 nursery」 | `heap/pause_budget.rs`、`heap/young_policy.rs` |
| `Z42_GC_MAX_BYTES` | **unset = 无上限** | **软上限，不是武装开关**：设了只压回收余量并加一个近上限触发；**按真实占用判定**（不是 `used`），见「真实占用记账与软上限」 | `heap/auto_collect`、`heap/footprint.rs` |
| `Z42_GC_MINOR_THRESHOLD` | 0.75 | minor GC 后年轻代存活比率高于此 → 下次回收立即升级 major（上一次 major 徒劳时不升级，见「年轻代策略」） | `heap` |
| `Z42_GC_SOFT_THRESHOLD` | 0.80 | 堆压力比率高于此 → `SoftHandle` 弱引用变为可回收 | `gc/soft_registry.rs` |
| `Z42_GC_PAUSE_WINDOW` | 1024 | per-heap 滚动 pause-time 队列容量（entries），clamp 到 `[1, 65536]` | `gc/types.rs` |
| `Z42_SAFEPOINT_THROTTLE` | 1024 | 每线程 safepoint 快路径计数；每 N 次才走真 Mutex 轮询。`1` = 禁节流 | `threads/safepoint.rs` |
| `Z42_GC_INCREMENTAL` | **on** | **分代专用**：major 拆成有界 STW 切片、切片之间 mutator 与 minor 照常运行（最大停顿与堆大小脱钩）；`0` = 一次性 major（A/B 与排障开关）。见 [增量 major](gc-incremental-major.md) | `heap/incremental.rs` |
| `Z42_GC_SLICE_MS` | **2** | 一个增量 major 切片的时间预算（ms），clamp 到 `[0.01, 1000]`。极小值（如 `0.05`）是压力配方：让 mutator / minor 最大程度地插进周期中间 | `heap/incremental.rs` |
| `Z42_GC_MODE` | **`generational-mark-sweep`** | GC 算法：`stw` / `generational`。默认 `generational`（见下「为什么分代是默认」） | `gc/mode.rs` |

## 诊断旋钮（`Z42_GC_TRACE` / `Z42_GC_PHASES` / `Z42_GC_VERIFY_CARDS`）

调参旋钮改的是行为，这几个只**看**行为，默认全关、关掉零成本。

| Knob | 语义 | 消费点 |
|------|------|--------|
| `Z42_GC_TRACE` | 每次回收一行：种类（这次停顿**实际做的工作**：`Minor` / `Slice`（增量 major 的一个切片）/ `Major`（整堆回收做完：STW、一次性 major、或同步做完的增量周期）——不按入口命名，分代下的 `GC.Collect()` 通常就是 `Minor`）、堆 used 前后、回收字节、停顿 ms、第几个周期；外加近上限 / 超预算两条边沿。关掉时连 observer 都不装 | `gc/trace.rs` |
| `Z42_GC_PHASES` | 把那一行停顿**拆开**：每个阶段一行耗时 + 处理条目数，外加一行「这次回收是被哪个闸门触发的」 | `gc/phase_timer.rs` |
| `Z42_GC_VERIFY_CARDS` | **分代专用**：每次 minor 开始前从头核对记忆集不变量（老对象 / 老数组持有年轻引用 ⇒ 它在记忆集里），不成立就 panic 并报出属主——漏写屏障在第一次 minor 就现形，而不是几次回收后的 UAF。O(老年代)/次，只用于排障与压力测试。见 [GC · 记忆集不变量核对](gc-barriers.md#记忆集不变量核对z42_gc_verify_cards) | `gc/heap/card_verify.rs` |

**读数边界。** 经 VM 发起的自动收集先记录 `vm/suspend all`，包括等待其他线程到达安全点及暂停准备。它在停顿直方图计时之前结束。若另一个收集者接管请求，这行后面可能没有本次收集。独立堆没有这一步。

| 子阶段 | 括号内的计数 |
|---|---|
| `minor/pinned roots` | 从固定根和强句柄复制到队列的条目 |
| `minor/cycle roots` | 检查过的 SATB 和灰队列条目，包含被跳过的老条目 |
| `minor/external roots` | 外部扫描器提交的根，未去重 |
| `minor/remembered owners` | 扫过的记忆集属主，单个大数组也只算一个 |
| `minor/bfs` | 广度遍历弹出的条目，含重复引用和穿透的老根 |
| `minor/promoted owners` | 晋升后需检查跨代引用的属主 |

前五项包含在 `minor mark` 中，后者的计数是首次标记的年轻对象数。`minor/promoted owners` 包含在 `minor/var sweep` 和上层 `minor sweep` 中，只计晋升后的记忆集维护。分析总耗时时不要重复累加父子阶段。逐行输出本身也有开销，定位后关闭诊断复测。

以下节选一次 minor 和随后被年轻代策略换成的一次 tenure（`z42c` 工作区构建）。

```text
z42-gc:   trip minor  gate 10.6M  grown 10.6M  (last freed 13.7M)  unit 16.0M at 139 B/alloc
z42-gc:     minor roots  pinned+handles 0, satb 0 (skipped old 0), grey 0 (skipped old 0)
z42-gc:     remembered seed  2394 blocks
z42-gc:     minor bfs  popped 248865 (old 2397), children 580083, marked 231140
z42-gc:   minor mark                     9.730 ms  (231140)
z42-gc:   minor/sweep objects            1.706 ms  (64865)
z42-gc:   minor/sweep arrays             3.103 ms  (183723)
z42-gc:   minor/var sweep                0.487 ms  (21854)
z42-gc:   minor/chunk reclaim            0.143 ms
z42-gc:   promotion  age 2  tier 2 survived 0/0  lowered true
z42-gc:   minor sweep                    5.486 ms
z42-gc:   yield  minor 2.1M in 15223 us  Outyielded (major 51.2M in 38200 us)  -> tenure x1
z42-gc: Minor used 136.9M -> 134.9M  freed 2.1M  pause 15.2ms  (cycle 107)
…
z42-gc:   trip minor  gate 12.7M  grown 12.7M  (last freed 3.0M)  unit 16.0M at 122 B/alloc
z42-gc:   tenure  objects 53858  arrays 155512  var blocks 180349  -> old 23.4M  (run 1)
z42-gc: Minor used 99.1M -> 99.1M  freed 0B  pause 1.6ms  (cycle 64)
```

major 打的是另一组名字：`full mark` / `sweep` 的四个半程 +
`sweep/var` + `sweep/chunk reclaim` / `age survivors`。自适应晋升降线的那次停顿多一行：没有周期开着时，
是定下降线的那次 minor 本身——`promotion  age 3 -> 2 after a minor  (cohort: …)` 与 `promotion/lower after minor`
（新线刚划成老的那批块摘出年轻集合，持有年轻孩子的对象 / 数组进记忆集，条目数是这批的个数）；周期开着时，
降线等到周期收尾，那次切片在 `promotion  age 3 -> 2` 之后有 `promotion/remember cohort`（`O(年轻集合)`，见
[GC · 记忆集](gc-barriers.md#记忆集对象模型-r6--r9)）。

**怎么读这些行**——耗时单独看没有意义，要看它和**条目数的比值**：

- `full mark 25.6 ms (953988)` 是正常的；`full mark 12 ms (84)` 是缺陷——标记只找到 84 个对象
  却走了 12 ms，说明根集合里塞满了不该在那儿的东西（这正是「推进标记队列的 125 万个值里
  99.996% 是基元」的形状）。
- `trip` 行说的不是「花在哪」而是「**为什么是现在**」，它决定了后面所有阶段要啃多大一片年轻代。
  行尾的 `unit … at … B/alloc` 是按条目封顶后的计量单位与每次分配的字节读数（见「默认闸门按条目封顶」；
  读数为 0 = 尚未采样或手动挡）。
  行尾若有 `xN`，是徒劳退避的倍数（见「「回收得少」不等于「徒劳」」）—— 分代下它只作用于软上限
  自己的触发，所以只在设了 `Z42_GC_MAX_BYTES` 时出现。
- `yield` 行是年轻代策略对这次 minor 的判定（`Futile` / `Outyielded`，以及接下来几次 trip 做 tenure）；
  `tenure` 行是被换下来的那次：多少条目进了老年代、计入晋升字节闸门多少。见「年轻代策略」。

`--stats` 退出时的统计块里并排给出两种堆大小：`gc_used_bytes` 是逐对象估算的活字节（自动回收策略
的增长闸门按它算），`gc_committed_bytes` 是堆的**真实占用**（见「真实占用记账与软上限」）——
chunk、region 外的逐对象分配、侧表都在内，贴近 RSS 里 GC 的那一份。两者差多少，就是「空洞复用 /
还内存」那条线能拿回多少的上界。

这套打点常驻，是因为**它每次都是定位的第一步**，而临时手打一遍的成本远高于让它常驻——
常驻的代价只有「关掉时每阶段一个 `Option` 判断」。

## nursery 与晋升年龄是一对 —— 过早晋升

`Z42_GC_NURSERY_BYTES` 是「买停顿上界」的那个旋钮：一次 minor 只扫年轻代，所以 nursery 多大、
minor 的停顿就多大。直觉上把它调小应该同时省停顿和省内存 —— **后半句会反过来**，除非同时
动晋升年龄。

> minor 会把熬过它的东西晋升。nursery 减半 ⇒ 一个对象只要多活一半的分配量就会被晋升 ⇒
> 本来该死在年轻代的对象被搬进老年代，而那里只有 major 能回收 —— 在一个「对象都死得早」的
> 负载上，major 可能**根本不会跑**。

实测 `12_gc_churn`：同样扫约 390 万个对象，nursery 16M / 年龄 2 时晋升 **1 326 948 个（33.6%）**，
32M / 年龄 2 时只有 **684 444 个（17.9%）** —— 峰值 RSS 因此从 198 MB **涨到** 405 MB。
把年龄提到 3，同一档变成 **142 MB**，比 32M 年龄 2 还低。

## 按停顿预算自适应 nursery

nursery 是**测出来的量**、不是常量：每次 minor 结束时
记下「这次停顿 / 扫了多少个年轻代条目」，用 `Z42_GC_PAUSE_TARGET_MS` 反推下次允许扫多少条目，
再折算回字节当闸门。

**按条目而不是按字节**，因为年轻代里不只有上一个 nursery 的分配量：一个条目要熬过
`promotion_age` 次 minor 才离开年轻代表，所以一次 minor 扫的是「新条目 + 前几次的幸存者」。
实测 `13_gc_large_heap` 上一次按 4 MB 增长触发的 minor 仍然标记了 **751 778** 个条目 —— 按字节
计量的模型看不见这些幸存者、把它们算作 0，这正是「4 MB 的 nursery 依然打出 36 ms 停顿」的由来。

代价读数取**衰减最大值**而不是均值：要压的是最坏那次 minor，而均值会被一串便宜的 minor
（堆还小、缓存还热）说服去放大 nursery。实测启动阶段均值读到 13 ns/条、把 nursery 从 16M 涨到
32.9M，等堆长到 300 MB 再读就是 25 ns/条 —— 那一趟的三次 29~33 ms 停顿就是这么来的。

### nursery 买不到的那部分

一次 minor 里有相当一部分工作**与年轻代大小无关**，它给停顿设了一个 nursery 够不到的地板。
`Z42_GC_PHASES` 会把两个主要来源打出来（`minor roots` / `remembered seed` / `minor bfs` 三行）：

| 来源 | 量级（实测） | 为什么与 nursery 无关 |
|---|---|---|
| 记忆集穿透 | 每个记着的老属主（含大数组）整个穿过一遍 | 与老年代里持有年轻引用的属主成比例 |
| 增量 major 的灰队列和 SATB 队列 | 按队列长度检查年龄，只有年轻条目入队 | 周期未结束时必须保护标记器仍在使用的年轻对象 |

所以模型不会收敛到目标值，而是停在这个地板上：目标设 10 ms 时，`z42c.semantics` 落在
**15.1 ms**（原 23.5），合成负载落在 ~25 ms。再往下缩只是让固定成本乘更多遍 ——
`13_gc_large_heap --large` 上把 nursery 压到 4M 下限，**总停顿反而涨了 224%**。
要真的做到 10 ms，得把 minor 本身也切片化（尚未做）。

> 注意**堆能长多大不归这里管**：那是 `collection_allowance`，它的计量单位是**配置的** nursery
> （`allowance_unit`，按条目封顶，见下一节），刻意不跟着自适应值走。若不拆开，nursery 自适应缩到 4M 让 major 余量的
> 下界（`nursery × 4`）跟着缩了 4 倍 ⇒ major 周期从 **4 次涨到 29 次**、墙钟 2.41 s → 4.40 s。

这就是默认值把 nursery 与晋升年龄**一起**定为 16M / 年龄 3（而非 32M / 年龄 2）的原因：三个负载、两个二进制、各三跑：

| | `09_alloc_ctorless` 墙钟 | `12_gc_churn` RSS / p90 | `z42c.semantics` 墙钟 / RSS / p90 |
|---|---|---|---|
| 32M 年龄2 | 0.38 s | 184 MB / 29.7 ms | 7.00 s / 628 MB / 23.6 ms |
| 24M 年龄3 | 0.36 s | 186 MB / 21.0 ms | 6.91 s / 617 MB / 18.0 ms |
| **16M 年龄3（默认）** | 0.45 s | **142 MB / 16.4 ms** | 7.19 s / **595 MB / 14.1 ms** |

停顿 p90 降 40%–45%、峰值 RSS 降 5%–23%，代价是墙钟 +2.7%～3.3%，以及：

**`09_alloc_ctorless` 墙钟回归约 18%，是有意接受的。** 它是 100% 存活的病理形状 —— 分配的
东西一个都不死，所以每次回收都是白干，而 nursery 变小让它在徒劳退避饱和之前多塞进一次回收
（24M 下 2 次、16M 下 3 次）。24M 能躲开这一下、且在每个负载上都小赚；16M 付掉它、换来
其余负载上大约两倍的停顿收益。这条线是停顿线，而那个回归发生在一个「回收本来就不可能有用」
的合成负载上。

> 给自己的负载调 nursery 时，**别只看停顿**。把 `Z42_GC_PHASES=1` 打开看
> `minor/promote objects` 的条目数：如果调小 nursery 之后它明显变大，你买到的停顿是拿
> 老年代的内存换的 —— 那就该把 `Z42_GC_PROMOTION_AGE` 一起调上去（上界 3）。

## 默认闸门按条目封顶

> 代码：`gc/heap/entry_unit.rs`（读数、封顶、探针）、`auto_collect.rs::allowance_unit`、
> `pause_budget.rs::Bounds`。

回收的**工作量按对象算**（minor 标记、清扫的是条目，major 追踪活条目、清扫死条目），而决定**何时**回收的默认闸门
——默认 nursery 16M、major allowance 的下界 4 个 nursery、切片间隔与增量周期的增长目标（它们的分数）——若只按字节计，
对象模型把同样的对象装进更少的字节时（空类 16 B、`{int}` 24 B），同一个字节闸门就装进更多对象，每个决定都换了位置。于是默认闸门**按分配次数陈述、按原来的字节值封顶**，哪个先到就在哪儿触发：

```text
每字节分配数读数 = Δ(used + 累计回收) / Δallocations         每次策略询问时采样（≥ 4096 次分配才读），EWMA
unit            = min(配置 nursery 字节, 256 Ki × 每次分配字节)
默认 nursery = unit；停顿预算的界 = [min(4M, unit/4 的条目), min(64M, 4×unit 的条目)]
major 下界 = 4 × unit；切片间隔 ≤ unit / 4；周期增长目标 = allowance / 2
```

- **256 Ki 次分配 = 64 B 一次的 16M**：平均每次分配不小于 64 B（一条缓存行，`09_alloc_ctorless` 的节点）的程序，
  闸门与纯字节时**逐字节相同**；只有小对象程序的闸门在字节上变小、在对象数上相等。按内存说话的量不动：
  allowance 的 `live × 0.33`、软上限、`MAX_NURSERY`。
- **按分配，不按年轻条目**：`allocations` 是每条分配路径本来就在加的无锁计数，采样只在本来就拿堆锁的慢路径多读两个
  原子；一个数组算一次（数组是一个块）。`13_gc_large_heap` 每次分配 82–86 B（节点 +
  `long[8]`），所以它的闸门不变；`12_gc_churn` 41–43 B，unit 约 10.5M。
- **探针**：读数出来之前不知道对象多大，首次询问就武装在 256 Ki × 16 B（最小块）= 4M —— 任何布局都不可能在那之前
  越过条目界；在那里的询问采样、再武装到真正的闸门。
- 显式 `Z42_GC_NURSERY_BYTES`（以及测试里 `set_nursery_bytes_for_test`）是字节手动挡，不封顶。

参考尺寸本身是取舍：取更大的参考尺寸（例如 128 B，`unit` = 128 Ki 次分配），R8 的所有基准都会按对象数触发，
最大停顿与峰值 RSS 明显下降，但回收更勤、墙钟变慢。默认取 64 B，
只保证「对象变小不会让一个闸门装进比 64 B 对象更多的对象」。

## 年轻代策略：按收益判定 minor，不划算就 tenure

> 代码：`gc/heap/young_policy.rs`（判定 + `run_tenure`）、
> `var_region/generation.rs`（`tenure_young`）、`incremental.rs`（`GenWork::Tenure`）。

一次 minor 的代价是它标记的年轻代 + 一块固定成本（记忆集与周期的 grey 队列），只有年轻代**大部分是垃圾**
时才值。两种形状打破它：

| 形状 | 实测 | 一次 minor |
|---|---|---|
| **什么都不死**（`09_alloc_ctorless`、正在搭建的数据结构） | 每次回收 0 B | 纯成本；幸存者还要在每个闸门被重标，直到够晋升年龄 |
| **死得少**（`13_gc_large_heap` 开着 major 周期时，每个 nursery ~90% 存活） | minor 0.02~0.06 MB/ms | 同期 major 的切片 0.6~1.2 MB/ms，**差 20 倍** |

### 判定：每单位停顿回收多少，对比上一次 major

```text
每次真 minor 之后：unproductive = freed < gate / 16                                   (Futile，按字节)
                              || 回收条目 < 扫描条目 / 16                             (Futile，按条目)
                              || 幸存者 ≥ 扫描条目 / 2 且 ≥ 预算留给它们的条目数          (OverBudget)
                              || freed/pause < (上次 major freed / 其切片停顿和) / 4      (Outyielded)
                   unproductive → run = clamp(2·run, 1, 8)，接下来 run 次 minor trip 做 tenure
                   productive   → run = 0
minor trip：       还有 tenure 名额 → tenure；否则真 minor（它同时是探针）
```

**判定不随对象大小漂移。** 徒劳线按字节、也按条目各判一次：同一个程序换一种更紧凑的对象布局，所有
字节读数都会变小，只按字节判时，「哪一次 minor 被判徒劳」会落到程序的另一个阶段上。

**超预算（`OverBudget`）。** 停顿预算模型知道一个年轻条目要花一次 minor 多少（ns/条，衰减最大值）、
目标停顿买得起多少条目、刚定下的 nursery 会带来多少新条目（按字节/条折算）。预算减去这些新条目，剩下的
才是留给继承下来的幸存者的；幸存者到了这个数，模型已经把 nursery 挪到了它能挪的极限（一次至多减半、
不低于下限），下一次 minor 仍然会超目标、把停顿花在重标这一次刚标过的东西上 —— nursery 只管新分配的条目，
而幸存者要熬够 `promotion_age` 次 minor 才离开年轻代。这与上面两种形状是同一件事（minor 不再划算），
只是按实测代价判出来，于是给同一个答案：tenure。另要求幸存者至少占这次扫描的一半：一次 minor 的每条代价
若被固定部分（记忆集、周期的 grey 队列）抬高、幸存者却不多，tenure 它们帮不上忙。
实测形状：`13_gc_large_heap` 换成更紧凑的对象布局后，首个 major 之后有一次 minor 回收了 5.2 MB（按字节、
按条目都不算徒劳），留下 67.5 万个幸存者，而预算（14 ns/条 → 71.4 万条）减去下限 nursery 的 8.7 万个新条目
只剩 62.7 万；下一次 minor 扫 76.5 万条、停 16–19 ms，而布局不变时那里是一次 tenure、最大停顿 12 ms。

在现有布局上它同样起作用（release，与不带这两条的策略交错 11 次中位数）：`13_gc_large_heap` 分代 jit 最大停顿
12.3 → 7.9 ms、p99 11.3 → 6.7 ms、墙钟 −10%（interp：13.5 → 8.6 ms、−7%），代价是峰值 RSS 344 → 380 MB——多出来的
tenure 把一部分年轻垃圾送进老年代，major 次数随之变少（切片 208 → 134）、每次收得更多；STW、`12_gc_churn`、
`09_alloc_ctorless`、`z42c` 工作区构建持平。

**为什么对比 major。** 一字节年轻垃圾，要么现在由 minor 收，要么 tenure 进老年代、由下一次 major 收。
tenure 让它计入晋升字节闸门（老年代增长），所以它的价钱是 major 每回收一字节的成本 `1 / major 收益`；
minor 的价钱是 `1 / minor 收益`。两者同单位（字节 / 微秒停顿）、同机器、同一次运行里测，**不需要任何
绝对阈值**。系数 4 让比较只往一边倒：tenure 的垃圾在下一次 major 之前还占着内存，所以 minor 只要
不比 major 差 4 倍以上就照跑。实测 `13_gc_large_heap` 差 ~20 倍、`z42c` minor 0.5~1.4 vs major 1.1~1.5
（≤ 2.5 倍），4 落在两者之间。wasm32 没有微秒时钟，只用 1/16 那一档。

还没有 major 可比时（程序刚开始），只有 `Futile`（1/16 闸门，与单代退避同一条线）起作用。

### tenure：整个年轻代晋升，不标记

`run_tenure` 把年轻集合走一遍，每个块的年龄设成晋升年龄、清空年轻集合：
**不追踪、不扫记忆集、不清扫** —— 实测是它替下的那次 minor 的约十分之一（`z42c` 15 ms → 1.6 ms），
且不随这个阶段持续多久而变大。闸门仍是停顿预算算出的 nursery，所以年轻代永远不超过一个 nursery，
下一次真 minor 的代价与平常一样。tenure 不喂停顿预算模型（它不是 minor 代价的样本），只把模型的
增长基线挪到当前水位。

**正确性**（模型 D 覆盖，见 [增量 major](gc-incremental-major.md#周期期间的-minor年轻代归-minor-管)）：

- **不需要记任何东西**：记忆集不变量是「老属主指着年轻的就必须在记忆集里」，tenure 之后没有年轻块了 ——
  除了下一条那种，而它们是垃圾、没有活对象指着。之后的老→年轻写照常走写屏障。
- **周期在清扫期**：标记已完成，不带本周期 epoch 的年轻条目是清扫游标还没走到的垃圾（已走过的
  chunk 里的早被回收了），它们**留在 young 表**、由清扫回收；于是 tenure 晋升的每个条目都带 epoch，
  与 minor 的 `promote_black` 保证相同。
- **周期在标记期**：被 tenure 的周期前出生的白条目若在快照里可达，Yuasa 论证保证标记结束前会被标到
  —— 与 minor 在标记期晋升同一个论证。tenure **不能**给它晋升的东西置标记位（模型 D 反例：被 tenure
  的 X 不再被追踪，它的老子对象 O 被清掉）。
- **只有策略要的 minor 才会变成 tenure**（`pending_minor`）：显式 `GC.Collect()` 仍是真 minor，
  守住「返回时不可达的年轻对象已回收」的承诺。

### 老年代那一侧

tenure 把「什么都不死」阶段分配的每个字节都送进老年代，于是这类堆会走到晋升字节闸门 —— 以前它们靠
「幸存者一直留在年轻代」躲开了。两条规则让老年代不为此白干：

- **上一次 major 什么都没收到（`< allowance 下界 / 16`）**：minor 的高存活率不再升级成 major
  （`Z42_GC_MINOR_THRESHOLD` 那条）——上一次看过了，老年代里没有垃圾。
- **而且**最近一次真 minor 也是 `Futile`（两代都不产垃圾）：下一次 major 的晋升闸门多等一个
  allowance 下界（4 个配置 nursery）。**加一个固定量、不乘倍数**：allowance 本身相对活集，
  乘倍数会复利 —— 老年代的垃圾抬高基线、基线又放大要去收它的闸门（实测 binary-trees ×4：
  峰值 RSS 588 → 1369 MB）。只看 major 不看 minor 也不行：`z42c` 启动时第一次 major 徒劳、
  之后 minor 都在回收，推迟它的第一次真 major 实测把峰值 RSS 抬了 3%。
- 软上限把 allowance 挤小时，晋升闸门触发的 major 也算「软上限要的」：按真实占用判、徒劳就退避
  （与近上限触发同一套）。否则活集超过上限的堆每晋升一个被挤小的 allowance 就 major 一次。
- **周期期间的晋升量结转到下一个周期**：增量周期收尾时晋升字节计数不清零，而是留下「快照之后晋升的量」。
  周期期间出生的一切都按黑分配，minor / tenure 在周期里把它们晋升进老年代，这个周期一个字节也收不回；清零就把
  它们忘了，下一个周期要在其上再攒满一整个 allowance 才开。tenure 让这份量变大（它把整个年轻代、连同年轻垃圾一起晋升，
  `13_gc_large_heap` 上的 tenure 大多跑在周期里）：年轻代策略在 13 分代上多出来的峰值 RSS 主要由此而来——结转之后
  13 分代 jit 峰值 RSS 376 → 320 MB（低于引入该策略之前），代价是 major 更勤、墙钟 +3~13%。

### 实测

同机交错、取中位（负载 load average 7~19；`/usr/bin/time` 的墙钟 / 峰值 RSS / 最大停顿，
`09` / `12` 的墙钟取 hyperfine 25 次均值）：

| | 墙钟 | 峰值 RSS | 最大停顿 |
|---|---|---|---|
| `13_gc_large_heap`（interp） | 3.31 → **2.52 s** | 917 → 846 MB | 74.9 → **18.2 ms** |
| `13_gc_large_heap`（jit） | 3.55 → **2.70 s** | 896 → 854 MB | 75.6 → **18.8 ms** |
| `13_gc_large_heap --large` | 17.7 → **10.2 s** | 2361 → 2297 MB | 205 → **31 ms** |
| binary-trees（depth 18） | 13.74 → **13.12 s** | 582 → **519 MB** | 94 → **25 ms** |
| `12_gc_churn` | 持平 | 持平 | 持平 |
| `09_alloc_ctorless`（interp / jit） | 406 → **299 ms** / 425 → **298 ms** | 223 → 212 MB | 85 → **18 ms** |
| `09_alloc_ctorless` + `Z42_GC_MAX_BYTES=64MB` | 585 → **325 ms** | 222 → 212 MB | 112 → **17 ms** |
| `z42c` 工作区构建（`--jobs 1`） | ≈ 持平（17.70 → 17.82 s） | ≈ 持平（870 → 876 MB） | 停顿合计 −11%、p99 21.3 → 16.2 ms |

`13_gc_large_heap` 省下的几乎全是 minor：基线 104 次 minor 合计 1657 ms（墙钟的四成多）、只收回 196 MB；
现在每 9 次 trip 只有 1 次真 minor，其余 tenure 合计 ~0.3 s。

**被否掉的做法**：

- **给退避乘数封顶**：年轻代不再膨胀，但「不划算」时照样每个 nursery
  标记一遍 —— `09_alloc_ctorless` 墙钟 +94%、`13_gc_large_heap` 实测 3.4 → 4.1 s。省不下工作，只把它摊开。
- **周期打开时提早到年龄 1 晋升**：minor 照样标记整个 nursery，`13_gc_large_heap` 3.42 → 3.38 s。
- **major 徒劳就把晋升闸门 ×4**：上面的复利，binary-trees 峰值 RSS 翻倍还多。

## 「回收得少」不等于「徒劳」

自动回收的增长闸门上挂着一个**徒劳退避**倍数：判定为「几乎没回收到东西」的回收会把下次触发
所需的增长量乘 4（上限 `MAX_BACKOFF = 64`），一次有效回收清零。它防的是一种真实病理——活集合
本身就超过了预算，于是每次回收都回收不到东西、堆却还在长，只看增长的闸门会永远重新武装。

**这个倍数乘在哪。** 分代：**只乘软上限自己的触发**（近上限触发、被软上限挤小的晋升闸门）。单代：被软上限挤小的
增长闸门乘满倍数；没被挤小的**晚一步**才乘（`backoff / 4`，即连续两次徒劳才开始退避）。没被挤小的 allowance 本来就
相对活集，一次徒劳是每个搭建期都会有的，第一次就 ×4 是在赌这个阶段还会继续、阶段一变就输：实测 `13_gc_large_heap`
STW 活集搭建期那次回收几乎什么都没收到，下一次（有产出的）回收之后的闸门 ×4，一次清扫 256 MB 流失、停 60~85 ms
（整跑最大停顿），峰值 RSS 跟着到 484 MB；晚一步之后最大停顿 ~40 ms、峰值 RSS ~260 MB。连续两次都徒劳的是一直不死的
阶段（`09_alloc_ctorless`），从那里起照旧退避——完全不乘时 ×4 长度的 09 STW 墙钟 +47%，晚一步 +6~12%。
**也绝不乘 minor 闸门** ——

> nursery 不是内存闸门，它是「一次 minor 要啃多大一片年轻代」的上界，也就是**停顿上界**。

乘在 nursery 上，「这个程序什么都不死」得到的回应就是「那下次扫 4 / 16 / 64 倍」，而任何一个「不死」
阶段之后跟着「有垃圾」阶段的程序，都要在一次超长 minor 里还这笔账（`13_gc_large_heap` 67~144 ms、
`--large` 301 ms、binary-trees 101~137 ms）。分代下 minor 不划算时改为 tenure，见「年轻代策略」。
tenure 本身回收 0 字节是设计使然，不参与这个倍数的判定（同切片）。

**判据仍然必须窄**：判据一宽，「这个程序存活率高」也会被当成徒劳、把软上限的回收推迟。要分开的
是两种形状，它们都「回收量远不到半个闸门」（下表是倍数还乘在 nursery 上时测的）：

| 形状 | 实测（同为 32 MB 闸门） | 该怎么办 |
|---|---|---|
| **真徒劳**：活集合根本不产生垃圾 | `09_alloc_ctorless`：**384 B、然后 0 B** | 退避。而且**不花钱**——100% 存活的堆不回收也不涨 RSS（实测 243 MB vs 照收的 257 MB），照收反而 **+78% 墙钟** |
| **只是存活率高**：程序正把大部分分配物留在手里，工作完全正常 | `z42c.semantics`：**8.4 MB、10.1 MB**（闸门的 26% 和 32%） | **不该退避** |

若判据是「不到**半个**闸门 ⇒ 倍数翻倍」就分不开这两者：会把 `z42c.semantics` 那两次判成徒劳、
把倍数推到 4，于是紧随其后的两次 minor 扫了 96 MB / 160 MB 的年轻代、停了 **45.4 ms / 64.6 ms**
——占整次构建停顿的 39%，而同一跑里闸门正常的 minor 只要 6–22 ms。

只保留一档判据：**`FUTILE_DIVISOR`（闸门的 1/16）**。它两边都留足了余量——2 MB 远低于任何
正常回收的回收量，又远高于 100% 存活负载吐出来的那几百字节。

「minor 不管用了」另有两个机制：`minor_escalation_threshold` 会**升级成 major**（上一次 major
徒劳时不升级），年轻代策略会把不划算的 minor **换成 tenure** —— 都不是把 nursery 养大。

`z42c.semantics --release --no-incremental`，两个二进制各三跑：

| | 墙钟 | 峰值 RSS | 回收次数 | 停顿合计 | 中位 | p90 | 最大 |
|---|---|---|---|---|---|---|---|
| 半个闸门判徒劳 | 6.80 s | 766 MB | 11 | 261.8 ms | 20.5 ms | 45.9 ms | 58.7 ms |
| **只有 1/16 判徒劳** | 6.82 s | **583 MB** | 17 | 275.9 ms | **16.0 ms** | **26.3 ms** | **44.5 ms** |

p90 −43%、最大 −24%、峰值 RSS −24%，代价是墙钟 +0.3% 与停顿合计 +5%（多 6 次回收的固定开销）。
RSS 一并降下来，是因为被撑大的闸门同时也让堆 used 冲到了 274 MB。

> 三个比率各自独立 clamp 到 `[0,1]`，**不强制跨 knob 排序**（若把 pressure 设得高于 near，
> pressure-事件分支自然变死代码，无害）——保持每个 knob 独立可预测，不做"惊喜"式静默改写。

比率的三处消费点：
- `maybe_auto_collect`（`auto_collect.rs`）：near-limit（触发）+ throttle（去抖）；
- `check_pressure`（`alloc.rs`）：near-limit（发 `NearHeapLimit`）+ pressure（发 `AllocationPressure`）；
- `maybe_reset_near_limit_warned`（`alloc.rs`）：near-limit（回收后 used 降到阈值下 → 复位事件闩，使下次跨阈值能再发）。

三处共用当前堆 `GcConfig::near_limit_ratio` 的同一比率——保证「发事件」与「复位事件闩」用同一阈值、不错位。

## 增长闸门的基线：必须是「上次回收**结束**时」，不是「上次触发时」

throttle 去抖比 near-limit 触发更容易写错，且错了不会报错、只会**静默不回收**。

触发要同时满足两条：① `used ≥ near_limit_ratio × budget`；② `used` 距上次至少再涨
`throttle_ratio × budget`。**②的基线取哪个时刻，决定了这个预算是不是真预算**：

- ❌ 取**上次 trip 时**的 `used`——那是回收**前**的高水位，而条件 ① 恰好把它钉在
  `near_limit_ratio × budget`。于是再次触发要求
  `used ≥ (near_limit_ratio + throttle_ratio) × budget` = **整个预算**起步，且每回收一次，
  触发点就再自涨一格 `throttle_ratio × budget`。一个能干活的回收器把堆压在预算以下，
  于是第二次回收**永远不来**；真涨上去的场景里，触发点也在无限棘轮，`used` 随之无界增长。
- ✅ 取**上次回收结束时**的 `used`——闸门问的是「上次收完之后又新分配了多少」，触发点稳定
  停在 `near_limit_ratio × budget`，预算才真正封顶。

这个基线不需要往各条回收路径里插钩子：上次 trip 记下的 `used` 减去那次回收 `reclaimed` 的
字节数，就是它收完时的水位（`stats.reclaimed_bytes` 的增量，每条回收路径本就在维护）。

> 实测（`z42c.semantics --release --no-incremental`，256MB 预算）：基线取 trip 时，全程只收
> **一次**——cycle 1 在 230.4MB 处释放 186.3MB，闸门随即要 295.3MB（110% 预算，倍数已被下面
> 的退避翻倍过一次），而这次编译分配 450MB、退出时 `used` 停在 273.6MB，够不着。改成收完时
> 的水位后，同一次编译收 2 次，`used` 全程被压在 230MB 附近。

## 徒劳回收的退避

去抖只看**增长**，这在存活集真的超过预算时不够用：每次回收都收不出东西，堆照涨，增长闸门
无限复位。实测 `src/benches/scenarios/09_alloc_ctorless.z42`（150 万对象全存活）配 64MB 预算，
每涨 6MB 就来一次 75ms 的零收益 mark-sweep，0.29s 的程序 9 分钟没跑完。

所以每次**无产出**的回收把闸门要求的增长量翻倍（上限 `MAX_BACKOFF = 64`），一次有产出的回收
复位为 1。「无产出」= 上次回收释放的字节数不足一个增长闸门。软预算于是表现得像软预算：
尽量守住，一旦证明守不住就别再烧 CPU。

⚠️ 产出率读的永远是**上一次 trip 所要求的那次回收**的战果，因此第一次 trip 没有可判之物——
把那里读到的 0 当作「徒劳」，会让退避倍数在第一次回收发生之前就已经是 2。`gc_cycles == 0`
判为中性，不是徒劳。


---

## 分代触发、记忆集与软上限策略

自动回收 / safepoint 三态协议、根集合、分代标记不变量、真实占用记账与软上限、记忆集与大对象门槛 `Z42_GC_LOH_BYTES`，详见独立机制页：[分代 GC 触发策略、记忆集与闸门设计](gc-generational-policy.md)。

## 关联

- [分代 GC 触发策略、记忆集与闸门设计](gc-generational-policy.md)：safepoint 三态协议、真实占用记账与记忆集不变量。
- [interp-jit-semantics.md](interp-jit-semantics.md)：safepoint check 在 interp / JIT 的插桩点。
- [heap-diagnostics.md](heap-diagnostics.md)：回收后的堆保留诊断。
