# 迭代（foreach）

`foreach` 遍历数组和集合。z42 支持**三种**可迭代形态，编译器按固定顺序判定用哪一种。

## 语法

```z42
foreach (var item in collection) { /* ... */ }
foreach (string s in names)      { /* ... */ }   // 也可以写显式类型
```

- 写 `var` 时元素类型由编译器推断，与写出显式类型等价：数组取元素类型，索引路径取 `this[int]` 的返回类型、
  泛型容器按类型实参代换（`List<Entry>` → `Entry`），枚举器路径取 `Current` 的类型。写显式类型时按该类型绑定。
- `in` 后面的表达式**只求值一次**，不是每轮一次。
- 直接遍历整数[范围](control-flow.md#foreach)时，`foreach (var i in 0..n)` 和显式 `int` 循环会编译为计数循环。先把范围保存到变量再遍历时，使用枚举器。`0..n` 不包含 `n`，`0..=n` 包含 `n`。
- 循环体里可以用 `break` / `continue`。
- 非 `ref` 的 `foreach` 迭代变量为只读，循环体内重新赋值报编译错误（需要原地修改请使用 `foreach (ref var x in ...)`）。
- 返回 `IEnumerable<T>` 或 `IEnumerator<T>` 的函数/方法支持 `yield return expr;` 与 `yield break;` 惰性状态机生成器：调用时不立即执行函数体，每次 `MoveNext()` 按需推进到下一个 `yield return`（支持无限序列），`IEnumerable<T>` 每次 `GetEnumerator()` 产生独立枚举状态，提前 `break` / `Dispose()` 或异常退出时自动执行活动中的 `using` / `finally` 清理块。

## 原地更新数组

```z42
int[] numbers = [1, 2, 3];
foreach (ref int n in numbers) { n *= 2; }
Assert.Equal(4, numbers[1]);
```

`foreach (ref var x in array)` 可推断元素类型。数组表达式只求值一次。
每轮 `x` 都指向当前数组元素，赋值会写回。支持同步函数中的一维数组和可写 `Span<T>`，
不接受字符串、只读视图、普通索引器或枚举器，不能捕获循环引用。详见[局部引用](parameter-modifiers.md#数组元素的局部引用)。

## 循环变量解构

```z42
foreach (var (key, value) in dict) { /* 使用 key 和 value */ }
foreach (var (x, _) in pairs) { /* 忽略第二项 */ }
foreach (Point(x, y) in points) { /* Point 是位置 record */ }
```

解构在每次迭代开始时执行，绑定仅在循环体内可见。元组模式也可用于
`Std.Collections.KeyValuePair`，按 `Key`、`Value` 的顺序读取。模式必须不可失败。
要跳过不匹配的元素，在循环体内用 [`is` 模式](pattern-matching.md)筛选。

```z42
union Message { Text(string), End }

int TotalLength(Message[] messages) {
    int total = 0;
    foreach (var msg in messages) {
        if (msg is Message.Text(s)) { total += s.Length; }
    }
    return total;
}
```

## 三条路径与判定顺序

编译器按下面的顺序决定 `foreach` 怎么编译——**顺序很重要，前面的赢**：

| 顺序 | 条件 | 走哪条路径 |
|---|---|---|
| 1 | 目标是数组 `T[]` | **数组路径** |
| 2 | 有**整数下标**的 `get_Item`，**且**有计数成员 `Count` 或 `Length` | **索引路径** |
| 3 | 有 `GetEnumerator()`（而不满足第 2 条） | **枚举器路径** |

判定看的是目标**静态类型的成员**，不看它是类还是接口——`foreach (int x in xs)` 里
`xs` 声明成具体类还是声明成接口，走的是同一条路径、编出同样的代码。

`string` 走第 2 条（`Length` + `this[int]`），所以 `foreach (char c in s)` 直接可用，
**不物化 `char[]`**；`Length` / `CharAt` 都是 O(1) 摊还，按**字符**（scalar）计而非字节。

> ⚠️ 第 2 条优先于第 3 条。**一个同时提供整数索引器和 `GetEnumerator()` 的类型会走索引路径**，
> 即使它实现了 `IEnumerable<T>`。
>
> 「整数下标」这个限定是必要的：`Dictionary<K,V>` 的索引器是 `this[TKey]`，若只看「有没有
> `get_Item`」，它会被判去走索引路径、拿 `int` 计数器调 `get_Item(TKey)`。

> 目标的静态类型写成**接口**时同样适用：接口上的计数成员只以 `get_Count` / `get_Length` 形态
> 出现（接口没有字段面），这一档同样认。

标准库的 `List<T>` 走字段那档，`string` 走 `Length` 属性那档。

> `Count` 写成**属性**也认：auto 属性的存储叫 `__prop_Count`、计算属性根本没有存储，所以不能按源名发 `field_get`。


当集合或元素是结构体时，也可以使用整数索引器。集合表达式和计数成员在循环开始前各求值一次，进入每一轮时读取相应下标。JSON 对象和 TOML 表的 `Entries()` 视图支持这种遍历，也支持 `foreach (var (key, value) in node.Entries())` 解构。

### 路径 3：枚举器协议

类型提供 `GetEnumerator()` 即可，**不要求显式实现 `IEnumerable<T>`**——按形状匹配，
返回的枚举器也按形状调用，是具体类型而非接口，因此**不装箱**。

枚举器需要满足：

```z42
public interface IEnumerator<T> : IDisposable {
    bool MoveNext();
    T Current { get; }        // 是属性，不是方法
}
```

`foreach` 在这条路径上等价于：

```z42
var __e = collection.GetEnumerator();
try {
    while (__e.MoveNext()) {
        var item = __e.Current;
        /* 循环体 */
    }
} finally {
    __e.Dispose();
}
```

正常结束、`break`、`return` 或抛异常离开循环时都会调用 `Dispose()`。`continue` 只进入下一轮，不会提前释放枚举器。另见[`using` 语句](using-statement.md)。
`IEnumerator<T>` 继承 `IDisposable` 正是为了这个。

> **`Dispose` 是条件步骤，不是必需成员。** 枚举器**没有** `Dispose` 时，脱糖就只剩那个 `while`
> ——连 `try`/`finally` 一起省掉（finally 里没有任何事可做）。所以上面那两个成员
> （`MoveNext` + `Current`）就是枚举器形状的**全部**要求，与 C# 一致。
>
> 「有没有 `Dispose`」按**继承面**问，口径与你自己写 `__e.Dispose()` 时编译器找成员的完全一致：
> 从父接口继承（`IEnumerator<T> : IDisposable`）或从基类继承来的 `Dispose` **都算有**。

## 协议接口

`Std.IEnumerable<T>` / `Std.IEnumerator<T>` 定义在标准库里。`foreach` 本身**不要求**你实现它们
（三条路径都是按形状匹配的），但显式实现有两个好处：

- 能用作泛型约束：`where T : IEnumerable<U>`
- 向读代码的人声明「这个类型可迭代」

显式实现它们与自定义形状走的是同一条路径：`Std.*` 在另一个包，跨包导入的接口带着父接口链，
`IEnumerator<T>` 上因此能找到继承自 `IDisposable` 的 `Dispose`，脱糖的 `finally` 照常成立
（见[接口](interfaces.md)的「接口继承」一节）。

## `Dictionary<K, V>`

`Dictionary<K, V>` 走**枚举器路径**（第 3 条）：它的索引器是 `this[TKey]`，不是整数下标，
因此不命中第 2 条。直接 `foreach` 即可，元素是 `KeyValuePair<K, V>`：

```z42
foreach (var kv in dict) { /* kv.Key / kv.Value */ }
```

遍历按**插入顺序**：覆盖已有键不改变位置，删除后再插入的键排到末尾；遍历期间新增键会让下一次
`MoveNext` 抛 `InvalidOperationException`。完整规则见[List 的遍历顺序](../stdlib/core.List.md)。
只要键或只要值时，`Keys()` / `Entries()` 仍然可用，但它们返回的是**快照数组**（每次调用分配一次），
逐项遍历用 `foreach (var kv in dict)` 更省。

## 已知陷阱

> ### 迭代变量的只读性未强制
>
> C# 禁止给 `foreach` 的迭代变量赋值。**z42 当前没有这项检查**，写了也不报错，
> 但普通循环变量的赋值只影响副本、不会写回集合。别依赖这个行为。

## 为什么这样设计

- **为什么不让 `foreach` 无条件走 `IEnumerable`**——索引路径对数组式集合能生成更紧凑的代码，
  没有枚举器对象、没有虚调用。有索引面就用索引面。
- **为什么 `IEnumerator` 是 C# 风格（`MoveNext` + `Current`）而不是 Rust 风格（`next() -> Option<T>`）**
  ——z42 的类型系统没有 `Option<T>`，C# 风格不需要它。
- **为什么 `IEnumerator<T>` 继承 `IDisposable`**——迭代状态可能持有需要释放的资源，
  统一由 `foreach` 生成的 `finally` 负责。

## 相关

- [数组](arrays.md)
- [控制流](control-flow.md)——`break` / `continue` 的规则
- [泛型约束](generic-constraints.md)——`where T : IEnumerable<U>`
