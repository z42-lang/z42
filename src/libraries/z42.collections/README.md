# z42.collections — 集合库

## 职责

z42 **次级集合类型**（FIFO / LIFO / 有序 / 专用场景容器）。

> 最基础的三件套 `List<T>` / `Dictionary<K,V>` / `HashSet<T>` 已上提到
> [`z42.core/src/Collections/`](../z42.core/src/Collections)，与核心类型共享隐式 prelude 包；本包专注
> 于"需要显式 `using Std.Collections;` 触发加载"的进阶容器。

## 功能索引

公开 API 完整签名见 [reference 包页](../../../docs/reference/src/stdlib/collections.md)（由源码 doc 注释生成）；命名空间为 `Std.Collections`（需显式 `using Std.Collections;`）。

| 功能 | 入口 / 文件 |
|---|---|
| 队列 / 栈 | `Std.Collections.Queue<T>`（`src/Queue.z42`）、`Stack<T>`（`src/Stack.z42`） |
| 双向链表 | `Std.Collections.LinkedList<T>` / `LinkedListNode<T>`（`src/LinkedList.z42`） |
| 固定范围位集合 | `Std.Collections.BitSet`（`src/BitSet.z42`） |
| 有序集合 / 优先队列 | `Std.Collections.SortedSet<T>`（`src/SortedSet.z42`）、`PriorityQueue<T>`（`src/PriorityQueue.z42`） |

## 核心文件

| 文件 | 类型 | 说明 |
|------|------|------|
| `Queue.z42` | `Queue<T>` | 队列（FIFO） |
| `Stack.z42` | `Stack<T>` | 栈（LIFO） |
| `LinkedList.z42` | `LinkedList<T>` / `LinkedListNode<T>` | 双向链表（O(1) 端点 / O(n) Find） |
| `BitSet.z42` | `BitSet` | 按位索引，按 64 位字原地计算并集、交集与差集 |
| `SortedSet.z42` | `SortedSet<T> where T: IComparable` | 有序集合，CompareTo == 0 判定成员等价 |
| `PriorityQueue.z42` | `PriorityQueue<T> where T: IComparable` | 最小堆优先队列（O(log n) Enqueue/Dequeue / O(1) Peek） |

## Namespace

所有类型位于 `Std.Collections` namespace；用户代码需要 `using Std.Collections;`
才能无限定访问。

> 注意：`List<T>` / `Dictionary<K,V>` 虽然物理位于 `z42.core` 包，但 namespace
> 仍是 `Std.Collections`（包位置与 namespace 解耦）。

## 如何测试验证

```bash
xtask test stdlib z42.collections    # 本库全部 [Test]
```

## 关联文档

- 用法与规则（参考手册）：[核心集合](../../../docs/reference/src/stdlib/core.List.md) · [z42.collections](../../../docs/reference/src/stdlib/collections.md)
- 设计 / 机制（实现内幕）：[标准库三层架构](../../../docs/internals/src/stdlib/architecture.md) · [包划分与 interop 归属](../../../docs/internals/src/stdlib/organization.md)

## 依赖关系
仅依赖 `z42.core`。

## 待办
- `SortedDictionary<K,V>`（有序映射，红黑树）
