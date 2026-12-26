# 堆保留诊断（Heap Retention Diagnostics）

> 应用场景见[程序集加载上下文](load-context.md#通用强引用链与卸载报告)。

## 为什么

宿主可以在 VM 内查询对象为何仍然存活，定位缓存、事件订阅和插件卸载中的强引用。

## API（`Std.Diagnostics.Heap`）

| 层级 | 方法 | 回答 |
|------|------|------|
| **L1** | `DirectReferrers(object) -> Retainer[]` | 哪些**堆对象**直接持有 target 的引用 |
| **L2** | `RetainingRoots(object) -> RootRef[]` | 从 target 反向可达的 **GC 根**（类别级） |
| **L3** | `GetRetentionReport(WeakHandle, int maxPaths = 16, int maxNodes = 100000) -> RetentionReport` | 从各个根到对象或数组的最短强引用链 |

- `Retainer`：`TypeName`（引用者 FQ 类型名，数组以 `[]` 结尾）+ `Id`（堆身份）。
- `RootRef`：`Kind: RootKind`（`StaticField` / `StackFrame` / `Pinned`）。
- L1 和 L2 对非堆对象返回空数组。L3 使用 `WeakHandle.MakeWeak` 创建的弱句柄，避免查询参数本身成为强引用。调用方仍然持有的局部变量可能出现在结果里。

## 机制 / 实现

### L3 从根查找路径

`diagnostics/paths.rs` 在 VM 暂停后检查弱句柄是否仍有效，只读取目标身份，不升格弱引用。
查询不强制回收，不依赖 profiler。无根可达与已经回收都会得到空路径，不能用它区分这两种状态。

搜索从静态字段、栈和固定根开始，按来源和对象身份去重，沿强引用广度优先遍历。
不同来源可经过同一个节点，每次访问分别计入节点预算。插件静态字段遵循 GC 的条件可达规则。
命中后按父节点还原路径，只为命中的路径解析字段、数组下标与程序集信息。
同一对象有多个字段或元素指向同一子对象时只展示首个匹配位置。
暂停结束后构建托管报告，报告不保留目标、引用者或元数据句柄。

两个预算均须为正。达到预算且仍有未检查节点或未返回路径时，`IsTruncated` 为真。
节点预算不限制扫描单个大数组所需的时间。查询适合排查问题时按需调用。
普通对象的 `Reason` 为 `Target`。ALC 用上下文编号匹配任一保留它的对象，
复用同一搜索和[报告结构](load-context.md#通用强引用链与卸载报告)。

### L1 和 L2 反向引用图
GC 只有**正向**追踪（`Value::trace_children`）；诊断需**反向**。查询时做一次堆扫描：

```
diagnostics::retention: collect_full()  // ① 在暂停内做全堆 GC（分代下是 major）
profiler::heap::retention::build_graph(heap): // ② 借暂停堆视图建反向图
  region_var 对象块: 每对象的字段里每条堆-ref child → rev[child].push(parent)
  region_var 数组块: 每数组的元素里每条堆-ref child → rev[child].push(parent)
  分类根 + pinned 根: 每个根 Value → root_ptrs[obj].push(RootKind)
L1 direct_referrers(target) = rev[target]（按 id 去重）
L2 retaining_roots(target)  = 从 target 沿 rev 反向 BFS，收集途经对象被根直接指向的 RootKind（按类别去重、有序）
```

对象身份用块头地址（`ObjRef::as_ptr` / `ArrRef::as_ptr` as usize）作 key。反向 BFS 用 `visited` 集处理环。
图构建、查询与纯图逻辑在 `crates/z42-profiler/src/heap/retention.rs`（`RetentionGraph`）。
`PausedHeap` 提供对象、数组和类别根遍历。区域回调在锁内执行，不得重入堆。
对象和数组分两遍枚举，直接借用区域内的值。

### 分类根

`threads` 为每个 VM 登记一个持有弱 Core 引用的 `GcRoots` 提供者。collector 读取根值，堆诊断
通过同一提供者读取根值和类别。静态字段和驻留串归 `StaticField`，每线程异常、寄存器帧和 arena
归 `StackFrame`。堆先枚举 pin 和强句柄根，类别为 `Pinned`。
独立堆注册的普通闭包只提供标记根。

### L1 和 L2 的准确性
诊断层通过 `request_gc_pause` 获取暂停，在 `diagnostics/retention.rs` 中先回收再把
`GcPauseGuard` 借出的 `PausedHeap` 交给 profiler。视图限定在暂停期和收集线程上，
因此读取其他线程的帧根时，其所有者已停在安全点或 native 等待区。另一收集器正在运行时，
当前线程先等待其结束，再重新申请暂停。完整回收之后才扫描存活区域，避免把浮动垃圾计入反向图。

## 边界 / 后续

- L3 可以显示静态字段名和可识别的栈帧，无法定位局部变量名。L2 只显示根类别。
- **常态零开销的保留边注册**（load-context.md §5 第 1 层「框架边」）—— 本能力走按需堆扫描（第 2 层路线）。

## 关联

- context 卸载诊断应用：[load-context.md](load-context.md)（`AssemblyLoadContext` 卸载不回收时用本工具查保留者）。
