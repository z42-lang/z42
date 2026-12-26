# z42.collections — 集合、惰性序列与对象池库

## 职责

提供次级集合、面向 `IEnumerable<T>` 和数组的惰性查询、无锁或分段锁并发容器与泛型数组对象池。

> 最基础的三件套 `List<T>` / `Dictionary<K,V>` / `HashSet<T>` 已上提到
> [`z42.core/src/Collections/`](../z42.core/src/Collections)，与核心类型共享隐式 prelude 包；本包专注
> 于需要显式 `using Std.Collections;` 或 `using Std.Collections.Concurrent;` 触发加载的进阶容器与缓冲池。

## 功能索引

公开 API 完整签名见 [reference 包页](https://z42-lang.github.io/z42/reference/stdlib/collections.html)（由源码 doc 注释生成）。

| 功能 | 入口 / 文件 |
|---|---|
| 惰性序列 | `Std.Collections.Sequence<T>`（`src/Sequence.z42`），支持 `Where`、`Select`、`Take`、`Any`、`ToArray` |
| 队列 / 栈 | `Std.Collections.Queue<T>`（`src/Queue.z42`）、`Stack<T>`（`src/Stack.z42`） |
| 双向链表 | `Std.Collections.LinkedList<T>` / `LinkedListNode<T>`（`src/LinkedList.z42`） |
| 固定范围位集合 | `Std.Collections.BitSet`（`src/BitSet.z42`） |
| 有序集合 / 优先队列 | `Std.Collections.SortedSet<T>`（`src/SortedSet.z42`）、`PriorityQueue<T>`（`src/PriorityQueue.z42`） |
| 泛型数组池与零分配租约 | `Std.Collections.ArrayPools` / `ArrayPool<T>` / `ArrayLease<T>`（`src/ArrayPool.z42`） |
| 并发哈希字典 | `Std.Collections.Concurrent.ConcurrentDictionary<TKey, TValue>`（`src/Concurrent/ConcurrentDictionary.z42`） |
| 无锁并发队列 | `Std.Collections.Concurrent.ConcurrentQueue<T>`（`src/Concurrent/ConcurrentQueue.z42`） |
| 工作窃取并发袋 | `Std.Collections.Concurrent.ConcurrentBag<T>`（`src/Concurrent/ConcurrentBag.z42`） |

## 核心文件

| 文件 | 类型 | 说明 |
|------|------|------|
| `Sequence.z42` / `SequenceIterator.z42` | `Sequence<T>` 及枚举器 | 按需筛选和转换，短路、耗尽和异常时释放上游。数组前缀经单次 Select 后，ToArray 按索引直接写入结果，前后的 Take 都限制读取数量 |
| `Queue.z42` | `Queue<T>` | 单线程环形队列（FIFO），支持 TryDequeue / TryPeek |
| `Stack.z42` | `Stack<T>` | 单线程动态数组栈（LIFO），支持 TryPop / TryPeek |
| `LinkedList.z42` | `LinkedList<T>` / `LinkedListNode<T>` | 双向链表（O(1) 端点 / O(n) Find） |
| `BitSet.z42` | `BitSet` | 按位索引，按 64 位字原地计算并集、交集与差集 |
| `SortedSet.z42` | `SortedSet<T> where T: IComparable` | 有序集合，CompareTo == 0 判定成员等价 |
| `PriorityQueue.z42` | `PriorityQueue<T> where T: IComparable` | 最小堆优先队列，支持 O(log n) TryDequeue 和 O(1) TryPeek |
| `ArrayPool.z42` | `ArrayPools` / `ArrayPool<T>` / `ArrayLease<T>` | 按类型隔离共享池门面、2 的幂分桶（无锁快槽 + 细粒度桶锁）数组池与栈上零堆分配 `using` 租约 |
| `Concurrent/ConcurrentDictionary.z42` | `ConcurrentDictionary<TKey, TValue>` | 无锁并发读取 + 分段锁写入与锁外工厂求值的线程安全字典 |
| `Concurrent/ConcurrentQueue.z42` | `ConcurrentQueue<T>` | 链式无锁定长段（`FetchAdd` 入队 + CAS 出队）MPMC FIFO 队列 |
| `Concurrent/ConcurrentBag.z42` | `ConcurrentBag<T>` | `ThreadLocal` 本地 LIFO + 跨线程 FIFO 工作窃取无序集合 |

## Namespace

单线程容器与 `ArrayPool<T>` 位于 `Std.Collections`；并发容器位于 `Std.Collections.Concurrent`。

## 如何测试验证

```bash
xtask test stdlib z42.collections     # 本库全部 [Test]
xtask bench stdlib z42.collections    # 本库全部 [Benchmark]
```

## 关联文档

- 用法与规则（参考手册）：[核心集合](https://z42-lang.github.io/z42/reference/stdlib/core.List.html) · [z42.collections](https://z42-lang.github.io/z42/reference/stdlib/collections.html)
- 设计 / 机制（实现内幕）：[标准库三层架构](../../../docs/internals/src/stdlib/architecture.md) · [包划分与 interop 归属](../../../docs/internals/src/stdlib/organization.md)

## 依赖关系

仅依赖 `z42.core`。
