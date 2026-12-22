# 表达式与求值顺序

[优先级](operators.md)决定表达式如何分组。判断副作用发生几次，还要看所在位置是否短路、是否重排实参、是否需要写回。

## 调用和条件求值

```z42
using Std.IO;

int Mark(int n) { Console.WriteLine(n); return n; }
int Pair(int a, int b) { return a * 10 + b; }

void Main() {
    Console.WriteLine(Pair(Mark(1), Mark(2)));
    Console.WriteLine(Pair(b: Mark(3), a: Mark(4)));
    Console.WriteLine(false && Mark(5) > 0);
    Console.WriteLine(true ? Mark(6) : Mark(7));
}
```

| 表达式 | `Mark` 的输出 | 外层输出 |
|---|---|---|
| `Pair(Mark(1), Mark(2))` | 1、2 | 12 |
| `Pair(b: Mark(3), a: Mark(4))` | 4、3 | 43 |
| `false && Mark(5) > 0` | 无 | false |
| `true ? Mark(6) : Mark(7)` | 6 | 6 |

当前实现把[命名实参](named-arguments.md)归到形参位置后求值。第二行先求 `a` 再求 `b`。若两次调用之间有顺序要求，应先分别保存到局部变量，再传给函数。`&&` 在左侧为假时跳过右侧，`||` 在左侧为真时跳过右侧。条件表达式只求选中的分支。

## 实参何时取值

按值传参时，每个实参保留求值时的值。下面第一次调用先读到 `1`，再把 `x` 改为 `2`，所以 `Pair` 收到的是 `1` 和 `2`。第二次调用从 `2` 开始，两次前置自增分别得到 `3` 和 `4`。

<!-- z42-check -->

```z42
using Std.IO;

int Pair(int a, int b) { return a * 10 + b; }

void Main() {
    int x = 1;
    Console.WriteLine(Pair(x, x = 2));
    Console.WriteLine(Pair(++x, ++x));
}
```

```text
12
34
```

传入对象时保留的是对象引用，后续修改同一对象的字段仍然可见。`ref` 实参则指向原来的存储位置。

## 二元运算和数组

二元运算先求左侧的值。数组字面量从左到右求各元素的值。后面的赋值不会改变前面已经读到的值。

<!-- z42-check -->

```z42
using Std.IO;

void Main() {
    int x = 1;
    Console.WriteLine(x + (x = 2));
    int[] a = [x, ++x, x];
    Console.WriteLine(a[0]);
    Console.WriteLine(a[1]);
    Console.WriteLine(a[2]);
}
```

```text
3
2
3
3
```

访问 `a[i]` 时先取得数组引用，再求下标。即使计算下标时把 `a` 改指向另一个数组，这次读、写或传入 `ref a[i]` 仍使用原数组。对于 `a[i] = expr`，当前实现先求右侧 `expr` 的值，再定位要写入的元素。

## 读、写与重复求值

| 位置 | 规则 |
|---|---|
| `foreach (var x in Make())` | 只求值一次集合表达式，见[迭代](iteration.md) |
| `Get().Signal += handler` 命中实例重载 | 左侧只求值一次，表达式结果是重载的返回值，见[运算符重载](operator-overloading.md) |
| `arr[Next()] += 1`、`arr[Next()]++` | 先确定数组和下标，读写同一元素。`Next()` 只调用一次，见[复合赋值](operators.md#复合赋值) |
| 判空后再次访问属性 | 两次读取可以触发两次 getter。保存局部快照，见[空值检查](null-checks.md) |
