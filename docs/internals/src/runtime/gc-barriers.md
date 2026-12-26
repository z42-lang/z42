# GC 写屏障与记忆集

> **代码** `src/runtime/src/gc/heap/` · `src/runtime/src/exec/ops/`
>
> **相关** [GC 与 safepoint 协议](gc.md) · [分代 GC 策略](gc-generational-policy.md) · [增量 major 的 SATB 删除屏障](gc-incremental-major.md)

老对象写入年轻引用时，分代收集器用记忆集保留跨代可达性。增量 major 还需要保存被覆盖的旧引用。解释器、JIT 和原生代码都要遵守相应的写入协议。

## 屏障契约

`Heap` 包含两个 write-barrier 钩子：

```rust
fn write_barrier_field(&self, owner: &Value, slot: usize, new: &Value);
fn write_barrier_array_elem(&self, arr: &Value, idx: usize, new: &Value);
```

`Heap` 的 STW 模式是 no-op；分代模式执行
真实逻辑：老属主（对象或数组）收到年轻引用 → 把它放进**记忆集**（见下「记忆集」）。**call-site wiring + 调用契约**与模式无关（no-op 实现下仅
`#[cfg(test)]` 时 dispatch 到 test-only `BarrierObserver`）。

**Caller 契约**。引擎（interp / JIT）的写入全部经 `objops`（`field_set` / `store_named` /
`array_set` / `elem_store` / `struct_field_set_val`），分代那一半屏障就在那里发，一处实现、两个引擎共用：

1. **Filter at call site**: 只在 `new.is_heap_ref()` 时 invoke barrier。堆引用是
   `Object / Array / Closure / Str / BoxedStruct`（字符串是块，有真实年龄，
   年轻字符串存进老对象同样要记）；基元、`Null`、`PinnedView`、arena 句柄
   （`Ref` / `StructRef` / `StructRefHeap` / `StackObject` …）skip——它们不是堆边，靠 arena 根扫描保活。
   `is_heap_ref()` 是 `Value` 上 inherent 方法，与 `trace_children` 平行：一个判定，一个遍历。
2. **Post-write order**: barrier 在 slot/elem 写之后调用。记忆集
   自然 fit；需要看 *旧* 值的 SATB 删除屏障不走这两个钩子，放在写原语里
   （见 [增量 major](gc-incremental-major.md)）。
3. **Borrow released before call**: 调用前放掉对属主的借用（没有锁，但让 override 可以自由
   re-borrow `owner`）。
4. **IC fast path 也 dispatch**: FieldSet 的 inline cache 命中路径与未命中路径共用
   `objops::field` 里同一个写后屏障（`barrier`，按 `FieldWrite` 发：装箱时屏障看的是盒子）——快路漏一次就是 hot code 里的 UAF。
5. **StaticSet 不 dispatch**: static fields 是 GC root，"old → new"
   写永远在 root，不存在 cross-region/cross-generation 关心的场景。
6. **引用叶子被拷进别处时，按叶子发**：装箱 struct 写进 `struct[]`（STRUCT 数组）时
   写入把盒子的 blob（含引用叶子）**拷进**数组，数组持有的是叶子而不是盒子 ⇒ 屏障按每个叶子发
   （`object::barrier_array_element`），不能拿盒子判龄（老盒子、年轻叶子就漏记）。

### VM 自己的写入点

不经 `FieldSet` / `ArraySet` 指令、由 VM 往**已存在**对象里写引用的地方，规则同上：一律经 objops
的写入 + 屏障原语，不直接调 `set_field_value` / `try_set_field_value` / `set_boxed`
（那只覆盖 SATB 那一半）。

| 写入点 | 经由 |
|---|---|
| throw 点补 `Exception.StackTrace` | `object::store_field_slot` |
| 反射 `FieldInfo.SetValue`（普通字段） | `object::store_field_slot` |
| 反射 `FieldInfo.SetValue`（装箱 struct 字段 / 对象内联 struct 叶子） | `write_blob` / `set_struct_ref_leaf`，落下的每个引用发 `write_barrier_field` |
| 反射构造泛型 `Type`（`__typeArgs` / `__fullName`） | `object::store_field_slot` |
| `Std.Array.SetValue` | `object::try_store_array_element` |
| `Std.Array.Copy`（`__array_copy`） | `objops::array_bulk::copy_range` + `barrier_after_range_store`（对写入区间每个引用槽，含 struct 元素的引用叶子） |
| `PropertyInfo.SetValue` | 调 setter ⇒ 走 `FieldSet` |

**免屏障的写入点**——只有下面几类，新增一处必须能归进其中之一，并在调用点写清是哪一类：

| 类别 | 例子 | 为什么安全 |
|---|---|---|
| **分配时初始化** | `alloc_object` 的初始槽值、`ArrayObject` 构造器的 `init`（`alloc_from_iter` / `alloc_typed_iter` / `alloc_frozen` 的元素，数组还没发布）、`pack_struct_elem`（刚分配、还没进寄存器的 `struct[]`）、`box_struct_blob` 的 `refs_mut_raw`、`box_struct_slot` 在 arena 锁下直接写新盒子、`obj_new` 的泛型零值覆盖 | 对象出生年龄 0、旧值全是 `Null`（SATB 无可记）；从分配到这次写入之间没有 safepoint，minor 插不进来，对象不可能已老；增量周期里它是 allocate-black，而 SATB 的论证本就不需要插入屏障 |
| **根** | 静态字段（`StaticSet`）、帧寄存器、`struct_arena` / `stack_arena` / `transient_arena` 的槽 | 每次回收都当根扫 |
| **同一容器内重排** | `__array_sort_prims`（`sort_prims_prefix`） | 只置换数组里已有的引用，不引入新边；记忆集按数组记 |
| **GC 自己** | 清扫 / 终结时给死对象断边（`refs_mut_raw`、`clear_inline_refs`） | 见 SATB 一节 |

「分配时初始化」的论证依赖两条事实，改动它们的人必须回来重审这张表：**新对象一律出生在年轻代**
（没有预晋升 / 直接分配进老年代的路径——大块只是独占 chunk，年龄照样从 0 起）；
**单条指令 / builtin 的 Rust 执行中途不跑 GC**（见上「临时 string 落寄存器前天然安全」）。

### 记忆集（对象模型 R6 / R9）

变长区没有卡表，老年代指向年轻代的边由属主自己记：**记忆集**——「持有年轻引用的老属主（对象或数组），下一次 minor
一定会从它重新出根」（`gc/heap/barrier.rs`）：

- **入集**：写屏障看到老属主收到年轻引用，或晋升（minor 清扫、major 后的老化）让一个仍持有年轻引用的属主变老
  （`remember_newly_old`），就对块头 `type_tag` 的 `REMEMBERED_BIT`（bit 5）做一次 `fetch_or`；
  **只有把位从 0 置成 1 的那一方**把块句柄压进 `Heap::remembered`，所以每个属主只进一次。
  mutator 路径不拿 region 锁：一次 relaxed 读代龄、一次原子 or，只有首次才在记忆集自己的锁下 push。
  能进集的是对象和能持引用的数组（`BlockType::may_be_remembered`：REF / MIXED / STRUCT / FROZEN）；
  PRIM 数组与字符串是叶子，闭包唯一的边是构造时定死的 env 数组（比闭包先分配，不会比它年轻）。
- **出根**：minor 的 `seed_from_remembered` 逐个「穿过」记忆集里的属主（老属主不标记，只把年轻孩子入队），
  **不再有年轻孩子就清位、出集**。已死（tombstone 还没排出）的跳过并出集，增量 major 清扫期的 doomed 属主同样跳过。
- **直接根去重**：同一次停顿中，记忆集先把老数组的年轻孩子入队。之后从固定根或外部根再次遇到
  仍在记忆集里的老数组时，minor 不再扫描其元素。年轻数组在记忆集出根阶段只入队，必须保留后续扫描。
  `minor_array_pressure_probe` 分别测量直接固定和间接可达的数组，按数组宽度和年轻边数报告 200 次
  minor 的 P50、P95、P99。年轻边重复指向同一个对象，计时不含写入和弱引用验证。
- **粒度是属主**：一个记着的数组每次 minor 被整个穿过，直到它不再持有年轻元素；没有按元素段的卡。
  大 `object[]` 持续新增年轻元素时，minor 会重新扫描整个数组。见 [数组记忆集分段的前置条件](gc.md#runtime-gc-array-cards-数组记忆集分段)。
- **死亡**：带 `REMEMBERED_BIT` 的块被 tombstone 时进「带标记的死块」列表，`process_flagged_dead` 在 chunk 回收之前把它从记忆集删掉，
  所以记忆集里的地址永远是一个块头。
- **晋升线降低**（adaptive promotion）有两个时机。没有周期开着时就在**定下降线的那次 minor 之后**
  （`lower_line_after_minor`）：此刻年轻集合里只剩这次 minor 的幸存者、minor 标记已清，新线判老的那批整批摘出年轻集合，
  只对这一批做晋升屏障——持有年轻孩子的对象 / 数组进记忆集，不用一次 major。
  周期开着时等周期收尾，走 major 路径：只看新线**刚划成老**的那一批——年龄落在 `[新线, 旧线)` 的属主，恰好是年轻集合里
  已到线的属主（`VarRegion::owners_past_lowered_line`），持有年轻孩子的入集（`remember_lowered_cohort`，`O(年轻集合)`）。
  旧线下就已是老的属主不必看：新线下年轻的孩子在旧线下也是年轻的，它们的老→新边早被屏障或晋升记过，
  而记忆集只在属主再也够不着年轻孩子时才放它出集。逐个扫全部块是一次 `O(堆)` 的停顿内工作——`13_gc_large_heap` 上 21.6–23.0 ms，
  正是该负载的最大停顿。
- major 不清空记忆集：minor 会自己把它排空。

### 记忆集不变量核对（`Z42_GC_VERIFY_CARDS`）

漏一个写屏障不会当场出事：年轻对象在之后某次 minor 被扫掉，症状是隔了几次回收的 UAF。
`Heap::verify_card_invariant`（`gc/heap/card_verify.rs`）从头重算这条不变量——遍历每个活着的老对象与老数组，
持有年轻引用却不在记忆集里就报出来（带属主类型名 / 数组的元素类型与长度）。代价 O(老年代)，
所以是开关：`Z42_GC_VERIFY_CARDS=1` 时每次 minor 开始前核对一次、不成立就 panic；单测直接调它
（经 `Heap::verify_card_invariant`）。字符串、PRIM 数组与闭包都不需要：前两者是叶子，
闭包的引用在构造时定死，老了以后不会再长出年轻孩子。

**屏障契约**:

- 实现可以 `debug_assert!(new.is_heap_ref())` 检测 caller 是否漏 filter
- 可以自由 `owner.borrow()`（对象没有锁，读字段不会与 caller 冲突）
- STW 的 no-op 与分代屏障均不修改 `HeapStats`（stats 反映
  alloc/free，不反映 barrier dispatch 次数）

> **这条契约有两个消费者**：记忆集不变量（「老属主的年轻子节点
> 一定能从记忆集到达」）被 minor BFS 依赖（所以它**不把老年子节点入队**），也被增量 major 的
> 周期根集依赖：周期的灰队列 / SATB 队列播种给 minor 时**只播种年轻条目**，老条目靠记忆集覆盖。
> ⇒ 任何削弱 barrier 覆盖面的改动（漏一个写入点、给某类属主免掉记录）会同时打断两处，
> 而**只有后者要等增量 major 周期打开时才现形**。见 [增量 major](gc-incremental-major.md)。

## 调试不变量

`Heap::debug_validate_invariants`（[`gc/heap/observe.rs`](https://github.com/z42-lang/z42/blob/main/src/runtime/src/gc/heap/observe.rs)）
在每次 collect 末尾检查堆级不变量，任何违反立即 panic 并附详细消息；它只在 `#[cfg(debug_assertions)]` 下编译，
release 构建零开销。检查两条：

- mark_queue 必须在 cycle 外为空（major 的 mark 必须 drain 完整；增量周期进行中不查）；
- 没有活着的对象 / 数组块带陈旧的标记（minor 位已清、major epoch 是 0 或当前 epoch）——带陈旧 epoch 的块会让下一次 major
  跳过它的孩子。

变长区自己的簿记（年轻集合位图与 `young_len`、每 chunk 普查、空闲表的 epoch 戳）在各操作里以 `debug_assert!` 守住，
年轻集合里不允许出现 hole stash 之外的死块（`young_entry_is_block`）。

**触发时机**：`collect_cycles` 尾部（StwMarkSweep + GenerationalMarkSweep）与 `collect_cycles_with_vm` 的分代分支末。

**测试方法**：healthy path（典型 workload + collect + 隐式检查）与 corruption path（手动注入陈旧标记 / 残留灰队列 +
`#[should_panic(expected = "...")]`）都在 `heap_tests/invariants.rs`。
