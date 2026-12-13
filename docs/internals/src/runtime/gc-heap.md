# GC 堆布局、分配与引用

> **代码** `src/runtime/src/gc/`
>
> **相关** [GC 与 safepoint 协议](gc.md) · [TLAB 线程本地分配](gc-tlab.md) · [GC 句柄表](gc-handle.md)

## 具体堆与嵌入接口

GC 由 `crate::gc::Heap` 具体类型提供，VM、对象构造与当前堆 TLS 直接使用它，堆实现不经过动态派发。
状态与身份位于 `gc/heap.rs`，公开操作在 `gc/heap/api.rs`，分配、标记、屏障、策略等实现按 concern
位于 `gc/heap/`。分代 / STW 模式仍可在运行时选择，不需要为模式选择更换堆类型。

接口按以下能力组组织，原有对象布局、回收、引用和嵌入契约一致：

| 能力组 | 主要方法 | 用途 |
|-------|---------|------|
| 1. Allocation | `alloc_object` / `alloc_array` | 脚本驱动堆分配 |
| 2. Roots | `pin_root` / `unpin_root` / `PinnedRoots`（`heap.pinned_roots()` / `heap.pin_all(..)`，作用域结束自动 unpin 的守卫）/ `PersistentRoot`（运行时内部单个持久根的守卫）/ `enter_frame` / `leave_frame` / `for_each_root` | host pin + frame scope + GC scan |
| 3. Write barriers | `write_barrier_field` / `write_barrier_array_elem` | 分代模式用（对象 / 数组的记忆集），默认 no-op |
| 4. Object Model | `object_size_bytes` / `scan_object_refs` | trace / snapshot 基础设施 |
| 5. Collection | `collect_cycles` / `force_collect` / `collect_full` / `pause` / `resume` | GC 控制。`force_collect` 按当前模式跑一次（分代下是 minor，Rust 测试用它驱动 minor）；`collect_full` 不论模式都做全堆回收（分代下是 major），`GC.ForceCollect()` 与保留图诊断走它 |
| 6. Heap config | `set_max_heap_bytes` / `used_bytes` | 堆上限 / 用量 |
| 7. Finalization | `register_finalizer` / `cancel_finalizer` | 析构回调（sweep 时触发，或 `Std.GC.Finalize` 显式触发）|
| 8. Weak refs | `make_weak` / `upgrade_weak` | 弱引用 |
| 9. Observers | `add_observer` / `remove_observer` | GcEvent 订阅（Before/After Collect / NearHeapLimit / OOM）|
| 10. Tool hooks | `set_alloc_sampler` / `iterate_live_objects` | 分配采样回调与存活遍历；摘要和图工具归 `crates/z42-profiler/src/profiler/heap` |
| 11. Stats | `stats` | HeapStats 快照（8 字段）|

`VmCore` 持有地址稳定的 `Box<Heap>`，同一 VM 的各 `VmContext` 共享它，独立 VM 使用独立堆；所有脚本驱动分配走 `ctx.heap().alloc_*(...)`；JIT helper 通过
`vm_ctx_ref(ctx).heap().alloc_*(...)` 调用同一接口；嵌入 host 通过同一
`heap()` 入口访问 root / observer / profiler 等所有能力。

### 堆策略输入

GC 只接收 `GcConfig` 的不可变策略快照，不解析进程设置。VM 构造时由门面
`RuntimeConfig::gc_config` 转换已按优先级解析的值，再传给 `Heap::new`。
独立堆用 `Heap::default()` 时采用纯默认策略；需要进程设置的调用方显式传入转换结果。
不同堆可分别设置 nursery、软引用阈值、阶段计时和停顿窗口，互不修改或读取对方的输入。
`set_mode` 和堆上限 API 继续控制原有可变运行状态。线程 safepoint 配置仍由线程协议消费。

## 堆的 backing 与对象访问

`Heap` 只有一个 region：`region_var: Mutex<VarRegion>`——**对象**（`Value::Object` / `Value::BoxedStruct`，对象模型 R6）、
**数组**（`Value::Array`，R9）、字符串、闭包全是它的变长块（下一节）。

**对象 = 一个变长块、一个 16 B 头**（对象模型 R8）：块头的 GC 字（generation 含存活位 / mark / `type_tag` / payload 长度）
加种类字里的 `TypeDesc` 指针就是对象头，后面是字段单元（泛型 / 带原生底座的实例再加一个 meta 字），一次分配；
`&ScriptObject` 是盖住整块的胖引用（布局见 [object-abi.md](object-abi.md) §1）。
类型字拥有的强引用与 meta 字指着的 extras 盒子由变长区的 drop glue 在块被 tombstone 时释放（`var_drop_glue` 的 `Object` 臂，
返回 extras 的字节数，变长区记回占用账；之后把种类字清空，槽位的下一个占用者看到的总是空字）。

**数组 = 一个变长块、同一个 16 B 头**（对象模型 R9）：种类字里是数组的描述符（`&'static ArrayDesc`：元素类型、模式、MIXED 零种类，
按元素类型 × 模式驻留；低位带着模式与零种类，热路径不解引用它，见 [object-abi.md](object-abi.md)「数组元素」），元素紧跟在头后面；长度不单存，是 payload 长度除以元素宽度。
值 struct 数组的元素布局随数组而定（两个加载上下文可以给同名类型不同布局），所以它是唯一多一个字的模式：
payload 开头一个计数的 `Arc<StructTypeLayout>`，由 drop glue 的 `ArrayStruct` 臂释放。`&ArrayObj` 同样是盖住整块的胖引用。
`long[8]` 一块 80 B（16 B 头 + 64 B 元素），`int[0]` / `object[0]` 只有 16 B 头。

分配都走 `acquire_var_block`（TLAB：先无锁填同 size class 的空洞、再无锁 bump，见 [GC TLAB · 空洞复用](gc-tlab.md#空洞复用tlab-按-size-class-成批认领死槽m12)；或锁路径），
对象与数组都在块里建好再发布（`gc/heap/alloc_object.rs`、`alloc.rs` 的 `alloc_array_block`）。
chunk 永不移动 —— 地址在块生命周期内**绝对稳定**（`ObjRef::as_ptr` / `ArrRef::as_ptr` 身份哈希契约的物理基础，
JIT 按帧提升的字段基址、数组元素基址也依赖它）。

句柄都是 8B 标记指针（64 位：低 48 位块头地址 + 高 16 位 generation 快照；32 位：`{ptr, gen}`）：
`ObjRef`（[object/header/obj_ref.rs](https://github.com/z42-lang/z42/blob/main/src/runtime/src/object/header/obj_ref.rs)）指对象块头，
`ArrRef`（[object/header/arr_ref.rs](https://github.com/z42-lang/z42/blob/main/src/runtime/src/object/header/arr_ref.rs)）指数组块头，`VarGcRef` 是二者底下的无类型块句柄。
- Clone = memcpy 8 字节，**零原子 op**（相对 `Arc::clone` 每次
  `fetch_add` 2-4 ns）

### 访问：`borrow()` 给 `&T`，没有锁

`ObjRef::borrow()` / `ArrRef::borrow()` 比一次 generation（块活着时 generation 为奇数，句柄存的就是它），
然后给 `&ScriptObject` / `&ArrayObj`，没有每对象锁。
对象与数组跨线程共享，字段 / 元素读写都是 `&self` 上的同宽原子单元访问（机制与内存序见
[object-abi.md](object-abi.md) §3「字段单元的内存序」）。`type_desc` / `type_args` / `NativeData`、数组的描述符
在发布之前定好、之后不变。需要独占的只有 GC 自己：清扫死块、槽位复用 / decommit / region drop（块已死，持 region 锁或在停顿里）。

- Drop = no-op（无 refcount）
- `ptr_eq` 比地址 + generation（stale-vs-fresh 区分）
- `as_ptr` 返回块头的稳定地址

**弱引用**。`WeakObjRef` / `WeakArrRef` 除句柄外**多记一个所在 chunk 的复用 epoch**：
变长区的地址会被重新切分——整块死掉的 bump chunk 进池后从偏移 0 重新 bump，旧地址可能落在新块的中间；
大块的专用 chunk 死后直接还给分配器。所以 `upgrade` 由堆来做（`Heap::upgrade_weak_object` / `upgrade_weak_array`，持变长区锁）：
先比 `VarRegion::chunk_epoch(chunk)`（chunk 进池或被释放时 +1），不等就是死了、**根本不读那块内存**；
相等才说明地址仍是这个 chunk 里的块头，再看 generation（含存活位）。弱引用不会让 chunk 推迟回收。块头不记所属 chunk：
`downgrade` 时持变长区锁按地址查一次（`VarRegion::chunk_of`，chunk 基址的有序索引，`O(log chunk 数)`）。

**Sweep 路径**：`sweep_phase` 就是一次 `VarRegion::sweep`（未标记 → drop glue → tombstone）。region 是 authoritative
liveness store（无 `heap_registry`）。清扫尾巴的 `reclaim_dead_chunks_and_measure` 先 `process_flagged_dead`
（触发对象 / 数组的 finalizer、丢掉死块的软引用条目与记忆集条目），再回收整块死掉的 chunk——**顺序不能反**：
回收之后死块的头可能已被重新 bump 或还给分配器。

**生命周期契约**：句柄不能 outlive 它所指 region 所属的
`Heap`。z42 现有架构所有句柄都活在 VmContext 范围内，契约
天然满足。Embedder 需注意 drop order。

## 变长块堆：单一 GC 堆

对象、数组、字符串、闭包都是同一个变长块 region 的块，CLR/JVM 式的**单一堆**（为将来移动/压缩/去重 GC 铺路）：
`region_var: Mutex<VarRegion>`（[`gc/var_region.rs`](https://github.com/z42-lang/z42/blob/main/src/runtime/src/gc/var_region.rs)），
一个托管值 = **单块 `{GcBlockHeader, inline payload…}` 单次分配**。

```
VarRegion 变长块（16B 对齐原始 chunk + size-class free-list + oversized 专用块）
┌──────────────── GcBlockHeader (16B, repr(C,align8)) ────────────────────────┐┌── payload (8B 对齐) ──┐
│ GcWord: generation u16 │ marked u8 │ type_tag u8 │ size u32 │ 种类字 (8B)   ││  inline bytes / [T;n]  │
│         (bit0 = 存活)                          对象: TypeDesc / 数组: 描述符 ││  对象: 字段 [+ meta]   │
└──────────────────────────────────────────────────────────────────────────────┘└───────────────────────┘
   ▲ VarGcRef = type-erased 8B 标记指针（low48 地址 + high16 gen；wasm32 用 {ptr,gen}）
   payload 指针必须从原始 NonNull 派生（D8：绝不经窄 &GcBlockHeader reborrow → SB UB）
```

头里只放每块必须有、又推不出来的东西（对象模型 R8：块头与对象头是同一个 16 B 头）：

| 字段 | 为什么在头里 / 推不出来的东西去了哪 |
|---|---|
| `generation: u16` | 陈旧句柄守卫，句柄本来就只存 16 位。**最低位是存活位**：活块为奇数，tombstone 变偶、复用变下一个奇数，所以 `borrow` / `resolve` 一次相等比较同时判「死了」与「被复用」；M12 填进空洞的块保持偶数 generation 直到 `publish` 以 release 写入奇数（遍历者 acquire 读） |
| `marked: u8` | 标记位（minor 位 + major epoch，`object::header::marks::mark_cell`） |
| `type_tag: u8` | 块种类 / 代龄 / 记忆集 / ASCII 或 meta / 侧表位（位表见 [GC TLAB](gc-tlab.md#变长区的分代)），屏障在 mutator 线程无锁读 |
| `size: u32` | payload 长度：字符串长度、数组的元素区（数组长度由它和元素宽度推出）、对象的字段区 + meta。**size class 是它的函数**（`chunk::payload_class`），chunk 遍历按它的 footprint 步进 |
| 种类字 | 对象指向 `TypeDesc` 并持有强引用，数组指向 `ArrayDesc`；字符串块惰性缓存 `GetHashCode` 的 FNV 值（不可变 ⇒ 块常量；null=未算，carve/复用必清）；闭包恒空 |
| size class（不单存） | 由 `size` 推出；块是否在专用 chunk 由 chunk 自己记（`Chunk::dedicated`） |
| 所属 chunk（不单存） | 清扫、TLAB、空洞认领本来就按 chunk 走、手里有下标；从句柄出发的少数调用（弱引用 `downgrade`、`finalize_now`、OOM 退款）用 `VarRegion::chunk_of` 按地址查 |
| 存活位（不单存） | 并进 generation 的最低位 |

**BlockType 分派**（`var_drop_glue`，注入 region 让 `var_region.rs` 保持纯字节分配器；数组的块类型就是它的模式）：

| BlockType | payload | 消费者 | drop-glue |
|-----------|---------|--------|-----------|
| `Object` | 字段单元 [+ meta 字]（类型字在块头，整块即 `ScriptObject` DST） | `Value::Object` / `Value::BoxedStruct`（`ObjRef`）| **有**：释放类型描述符的强引用与 extras 盒子、清空种类字，返回 extras 字节数供占用账扣回 |
| `Str` | inline UTF-8 | `Value::Str`（8B 细指针，**不可变叶子**，trace 无出边）| POD，无 |
| `Closure` | 一个 `ClosureData{env: ArrRef, fn_id: FnId}` | `Value::Closure` | **POD，无**（目标是函数 id，闭包全 POD）|
| `ArrayPrim` | PRIM 数组：紧凑基元 `[T;n]`（叶子） | `Value::Array`（`ArrRef`，整块即 `ArrayObj` DST）| POD，无 |
| `ArrayRef` | REF 数组：`[u64;n]` 8 B 引用字 | 同上 | POD，无 |
| `ArrayCell` | MIXED 数组：`[u64;2n]` 16 B 型参单元 | 同上 | POD，无 |
| `ArrayStruct` | STRUCT 数组：布局字（计数的 `Arc<StructTypeLayout>`）+ blob，引用叶子是 8 B 引用字 | 同上 | **有**：释放布局字的 `Arc`、清空种类字 |
| `ArrayValue` | FROZEN 数组：inline `[Value;n]`（闭包环境、种类 7 值盒子）| 同上 | `Value` 有 drop glue 时才需（当前 `Value: Copy`，无）|

drop glue 只对类型掩码里的块调用（`drop_type_bit`：`Object`、`ArrayStruct`），其余块回收时只多一次分支。
空洞复用（M12）把块填进同 size class 的死槽，不管原来是哪种块：填洞时把种类字清空（对象的种类字 drop glue 已清，
数组的描述符是不计数的 `&'static`、tombstone 时原样留在死头里）。

**数组直接在块里构造**（[`object/array/storage.rs`](https://github.com/z42-lang/z42/blob/main/src/runtime/src/object/array/storage.rs)）：
所有构造器（`alloc_filled` / `alloc_from_iter` / `alloc_typed_iter` / `alloc_struct` / `alloc_frozen` / `alloc_bytes` / `deep_copy`）
都经一条 `Heap::alloc_array_with(desc, len, layout, init)`：按 `desc.payload_bytes(len)` 取一个清零块、写入描述符（与 STRUCT 的布局字）、
在**未发布**的数组上跑 `init` 写元素，然后 `publish` 并记账——与对象的漏斗同形。`ArrayNew`（interp + JIT `jit_array_new`）/
`Array.CreateInstance` 走 `alloc_filled`，`ArrayNewLit` / `ToCharArray` 走 `alloc_from_iter` / `alloc_typed_iter`（从源寄存器 / 迭代器直写），
中间没有 `Vec<Value>` 暂存——峰值内存 = 目标块本身（扩容 `List<T>.EnsureCapacity` = `new T[2n]` + `Array.Copy` 时 = 旧块 + 新块）。
分配器本就把 payload 清零，所以默认值恰为该模式的零（packed `0`/`'\0'`/`false`/`+0.0`，REF / MIXED 的整字 0
= `null`，MIXED 的基元 `T` 记作描述符的零种类）时**新块即数组**、零逐元素写；否则逐元素原地写一次。
`init` 可以分配（装不进单元的值要装箱）：数组在发布前谁也够不着，而单条指令 / builtin 的执行中途不会回收。
payload 超过块的长度上限（`u32` 字节）的数组按内存不足拒绝（返回 `Null`，引擎抛 `OutOfMemoryException`）。
数组定长：没有原地改长度的 API，`List<T>` 扩容是分配新数组再拷贝。
同种 PRIM 数组之间的 `__array_copy` 按元素宽度逐元素原子移动（REF → REF 逐字、同一 struct 的 struct[] 逐元素拷 blob，都经引用字写原语记 SATB）；
拷完对写入区间的每个引用槽发写屏障（`objops::array_bulk::barrier_after_range_store`：
REF / MIXED / FROZEN 是元素本身，struct[] 是元素的每个引用叶子，只对真正的堆引用发、不分配），packed 目的数组不持引用、没有可扫的槽。

**分配落地 = ambient 堆**（[`exec/ambient.rs`](https://github.com/z42-lang/z42/blob/main/src/runtime/src/exec/ambient.rs)）：`current_heap()` +
`HeapGuard` 在引擎入口设 thread-local（ctx 栈底帧 push 时、宿主 invoke、`jit::run_fn`；见
[vm-architecture.md](vm-architecture.md#寄存器池引擎入口-guardframe_id)），
`Str::new`/`.into()` 走活堆分配 → **~189 处 `.into()` 站点零改动**；无堆上下文（无 VM 的单测）
回退 `alloc_leaked`。避免了「188 处线程穿透 `&heap`」的侵入式改造（D11）。

**堆 epoch（per-heap 单调标识）**：每个 `Heap` 构造时从全局
`AtomicU64` 领一个**永不复用**的 `epoch`（`Heap::heap_epoch()`），`HeapGuard` 把它随
`current_heap` 一起装进 thread-local（`current_heap_epoch()`，热路径只多一个 `u64` 读）。
用途：**给「按 GC 块地址索引、但生命周期长于单个堆」的 thread-local 缓存做作用域**。典型即
`object/string/str_meta` 的字符元数据缓存——它跨 `VmContext` 拆毁存活；旧堆拆毁后 `VarRegion` 的
chunk 内存还给系统 malloc，新堆可能在**同一地址**重分配块，且 bump 新块 `generation` 归零，
于是旧堆遗留条目（同址、同 gen=0）会**假命中**返回错误串长（wasm32 上线性内存密集复用地址 →
`"".Length==13` 类串味；`is_live` 的 gen 守卫只防同 region 内复用，防不住跨堆）。epoch 单调 ⇒
换堆必变 ⇒ 缓存整清 ⇒ 复用地址永不被误判为旧堆的活条目。

**同一个堆里也有一种地址会还给 malloc：超大块的独占 chunk。** bump chunk 空了只进池、region 活着就一直映射，
所以 gen 守卫对它们够用。足迹超过所属堆大对象门槛（默认 64 KiB）的块独占一个 chunk，块一死该 chunk 就 `dealloc`，
malloc 下一次在同址放下的块（另一个超大块，或新 bump chunk 的首块）从 `FIRST_GEN` 起——与死串的
generation 相同，旧条目照样假命中。`str_meta` 通过 `Heap::dedicated_var_chunk_stamp` 为独占 chunk 的条目
记录 `(chunk, epoch)`，chunk 被释放时 epoch 前进。每次查表比一次进程级的「独占 chunk 释放计数」（`chunk::dedicated_free_count`，
一次 load；epoch 与计数都经 `ambient::cache_scope` 这一个入口取），计数变了才在 region 锁下逐条核对带戳条目、丢掉 chunk 已释放的——在读它的块头之前。
bump chunk 里的条目从不核对，别处释放大块只让带戳条目多一次加锁、不重算。

**融合拼接分配 `alloc_str_concat2(a, b)`**：字符串 `+`
（IR `StrConcat` / `Std.String.Concat`）若走 `alloc_str(&format!("{a}{b}"))` 是**两次堆分配**
（中间 `String` + GC 块）+ interp 侧还各 clone 一份操作数（`str_val`）共 **4 次分配 / 3 次 O(n) 拷贝**。
`Heap::alloc_str_concat2`（[`gc/heap.rs`](https://github.com/z42-lang/z42/blob/main/src/runtime/src/gc/heap.rs)，`Heap` 覆写
`alloc_str_concat2_in_region`）按 `a.len()+b.len()` **一次性**分配 `BlockType::Str` 块、直接拷入两段，
**降到 1 次分配 / 1 次拷贝**（两段皆合法 UTF-8 → 拼接合法）。interp `str_concat`/`Add` 字符串臂借
`&str` 直传、JIT `jit_str_concat` / `jit_add` helper 同步。`Add` 的混合臂（`"k" + i`）把非串操作数
经 `dispatch::with_obj_str` 以 `&str` 视图直接拷进同一个块（标量在栈缓冲里格式化），同样 1 次分配、零中间串
（见[对象协议派发](object-protocol-dispatch.md)）。产出字节相同。热字符串 workload 实测 mimalloc 压力
减半、拼接密集环 ~1.3× interp。

**驻留串 = 每 VM 惰性驻留**（D-lazy）：加载期无堆 → 不物化；某个字符串 id 首次执行 `ConstStr(idx)`
时经 `VmContext::const_str` 用活堆分配，发布进 VmCore 的 `StrTable` 槽位并记入它的 `roots`，
`roots` 经 external root scanner 注册为 **GC root**；之后各线程命中都是无锁读。机制见
[vm-architecture.md「ConstStr：每 VM 的字符串表」](vm-architecture.md#conststr每-vm-的字符串表)。

**mark/trace 统一到单一访问器**：`Value::visit_gc_children(marking, visit)` 是
mark 阶段与 heapsnapshot/retention 枚举的**单一来源**，二者只在闭包上不同（标记时把 env 数组作为孩子交出，
枚举时直接下到捕获值）；`trace_children`（`Some(kind)`）/ `scan_object_refs`（`None`）是薄委托。

```mermaid
flowchart TD
  MARK["mark_phase BFS<br/>(STW / minor / 增量切片同源)"] -->|"mark_if_unmarked(v)"| M{"v 是堆引用?"}
  M -->|"Object/Array/Closure/Str"| RV["ObjRef / ArrRef / VarGcRef::mark → 块头置位"]
  RV --> TC["v.visit_gc_children(Some(kind), push child)"]
  TC -->|"Object / Array"| MB["visit_refs 推出边（字段单元 / 元素）"]
  TC -->|"Closure"| CE["推 env 数组"]
  MB --> Q["子节点入队 → 循环"]
  CE --> Q
  SWEEP["sweep_phase (mark 后, STW)"] --> S3["region_var sweep<br/>未标块 → drop-glue(对象头 / struct 数组布局) → tombstone<br/>→ process_flagged_dead → chunk 回收"]
```

**safepoint = 几乎免费**（关键去风险，D-safepoint）：`maybe_auto_collect` 在 wired VmCore 下**只置
`needs_auto_collect` 标志、延到 `check_safepoint` 才 collect**（默认 `max_bytes=None` 全不
auto-collect）→ GC 从不在单条指令/builtin 的 Rust 执行中途运行 → 临时 string 落寄存器前天然安全
（frame regs 已被 root scanner 扫），与既有 Object/Array 临时值同一不变式。

**权衡**：纳入 GC 换掉 Arc/Box 的**确定性释放** → 浮动垃圾↑、内存峰值↑；
收益是**架构统一 + 为移动/压缩/去重 GC 铺路**，非短期性能。实测 string-heavy 吞吐反而 **1.76× 更快**
（消除原子 refcount：Clone=8B 拷贝、Drop=no-op），峰值 RSS +13%（默认不 auto-collect 累积）。

## OOM 异常（strict 模式）
- alloc 失败抛 `Std.OutOfMemoryException`（脚本 `try/catch` 可捕获），替代 strict 模式返 `Value::Null`
- 理由：脚本端 OOM 处理更自然；当前返 Null 后续访问产生 NRE，丢失"why null"信息
- **实现要点**：
  - `Std.OutOfMemoryException`（`z42.core/src/Exceptions/OutOfMemoryException.z42`）
  - `exec/ops/obj_new.rs`：`alloc_heap_instance`——解释器与 JIT 的对象堆分配共用，分配返回 `Null` 即抛
    OOM，构造器不执行
  - `exec/ops/object/array.rs`：`array_new` / `array_new_lit` 同样 OOM 检测，两引擎共用
  - `exec/ops/call.rs`：两引擎通过 `make_closure_from_regs` 创建环境，与 `make_closure` 共用 `finish_closure`。
    两次分配均检查返回值。当前严格限额由环境数组执行，闭包块分配没有单独的限额拒绝路径，详见下表。
  - `GC.SetMaxHeapBytes(n)` / `GC.SetStrictOOM(b)` 两个 builtin 暴露给脚本
- 两个引擎经同一批分配函数抛同一异常，`interp` 与 `jit` 模式对同一程序行为一致

### 闭包创建的限额边界

`MkClos` 先创建冻结环境数组，再创建引用它的闭包块。两次分配分别记账。
环境数组取得槽位后，严格检查比较 `occupied_bytes + 数组块字节数` 和限额。
这里的占用已计入可能新增的整个堆区块，数组块字节数含块头和载荷。两者之和等于限额时允许分配。

| 边界 | 目标寄存器和异常 | 事件与记账 |
|---|---|---|
| 环境检查超过限额 | 保留原值，抛 `Std.OutOfMemoryException` | 作废环境槽位并发出 `OutOfMemory`，环境不计入成功分配，也不创建闭包块 |
| 环境通过，闭包块使实际占用超过限额 | 写入闭包，调用方可继续执行 | 两块均记账，分配后的压力检查发出 `OutOfMemory`，不回滚 |
| 两块均在限额内 | 写入闭包 | 两块均记账，不发出 `OutOfMemory` |

因此，观察到 `GcEvent::OutOfMemory` 不能单独判定脚本抛出了异常。构造异常时
`make_oom_exception` 暂时关闭严格检查，消息和异常对象仍记账，也可能触发压力事件。
构造后恢复严格检查。环境槽位作废也不保证立刻释放其所在的整个区块。

回归测试 `cargo test --locked -p z42 --lib strict_limit_boundaries` 使用默认分配配置，
在解释器指令和 JIT 运行时辅助函数上分别覆盖 STW 与分代 GC。测试先占用半个区块，
使环境数组用完剩余空间，迫使闭包块申请新区块，避免复用现有空间掩盖超限事件。

## 软引用（SoftHandle）
- 内存压力下 GC 可主动回收的引用，介于 strong 与 weak 之间
- 用于缓存场景（"内存够则保留，紧张则丢弃"），无需手动 weak + 重建
- **实现要点**：
  - `SoftRegistry`（`gc/soft_registry.rs`）：类型擦除的 `Vec<ErasedSoftEntry>`（数组：region entry 指针 + generation 快照；对象：块头地址 + `ObjRef` 原始位，登记时给块头置 `SIDE_BIT`，对象死时 `process_flagged_dead` 删掉它的条目）；mark 之后、sweep 之前跑 revive pass
  - 压力判定：`occupied / max_heap_bytes >= soft_threshold` 时不复活（`occupied` = 堆的真实占用，见 [分代 GC 策略 · 真实占用记账](gc-generational-policy.md#真实占用记账与软上限)）、软目标按普通对象被回收；低于阈值则复活。`Z42_GC_SOFT_THRESHOLD` 控制阈值（默认 0.80）；`max_heap_bytes == 0`（无限）时软引用永不清除
  - 2 个 builtin：`__soft_handle_create(target: object) -> SoftHandle`；`__soft_handle_get(self) -> object`
  - `Std.SoftHandle` 类（`z42.core/GC/SoftHandle.z42`）暴露给 z42 脚本
  - 原子值（int / string / bool）无法被软引用；`Create(atomicVal)` 返回 `Get()` 始终 null 的句柄
  - **复活必须 trace 子对象（不变量）**：压力低于阈值时 revive 不仅要 mark 软目标本身，还要把它**入灰队列继续 trace**——否则仅经该目标可达的对象 / 数组在随后的 sweep 被回收，留下悬垂句柄（release UAF / debug generation mismatch）。**三条收集路径都要满足**：增量 major 走 `revive_soft_refs_into`（push 进 mark 栈），STW / one-shot-major 走 `revive_soft_refs`（push 进 `mark_queue` 后 `drain_mark_queue`）。回归测试 `stw_softref_revive_keeps_the_targets_children`；**新增收集路径必须同时接这条不变量**。
- **延后**：泛型 `SoftRef<T>`，见[升级计划](gc.md#softref-generic-upgrade-泛型-softreft-升级)。
