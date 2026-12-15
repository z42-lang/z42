# 泛型类型与静态字段

在类型名后声明类型参数，例如 `class Box<T>`。用具体类型替换所有参数后得到**闭合类型**，例如 `Box<int>`。同一个定义可以产生多个不同的闭合类型。

## 声明与使用

<!-- z42-check -->

```z42
using Std.IO;

class Box<T> {
    public static int Count;
    public T Value;
    public Box(T value) { this.Value = value; Count += 1; }
    public T Get() { return this.Value; }
    public string ElementName() { return typeof(T).Name; }
}

void Main() {
    Box<int> a = new Box<int>(3);
    Box<int> b = new Box<int>(4);
    Box<string> c = new Box<string>("hi");
    Console.WriteLine(a.Get());
    Console.WriteLine(c.ElementName());
    Console.WriteLine(Box<int>.Count);
    Console.WriteLine(Box<string>.Count);
    object o = a;
    Console.WriteLine(o is Box<int>);
    Console.WriteLine(o is Box<string>);
}
```

```text
3
String
2
1
true
false
```

## 成员类型

- 在 `Box<int>` 中，字段 `Value`、构造器参数 `value` 和 `Get()` 的返回类型都是 `int`。在 `Box<string>` 中，三者都是 `string`。
- 实例方法中的 `typeof(T)` 取得该实例的类型实参。上例的 `c.ElementName()` 返回 `String`。静态方法若要在调用时取得类型信息，可声明独立的[方法类型参数](generic-methods.md)。
- `class Pair<A, B>` 按位置替换类型参数。`Pair<int, string>` 中 `A` 是 `int`，`B` 是 `string`。用 `where` 限制类型实参时，参见[泛型约束](generic-constraints.md)。

## 静态字段

同一个闭合类的所有实例共享一份静态字段。不同闭合类各有一份，即使字段的类型与 `T` 无关也如此。上例创建了两个 `Box<int>` 和一个 `Box<string>`，所以两个 `Count` 分别是 2 和 1。

在类内，`Count += 1` 更新当前闭合类的计数器。类外用 `Box<int>.Count` 访问。写入它不会改变 `Box<string>.Count`。静态字段的初始值也分别设置。初始化时机见[静态构造函数](static-constructors.md)。

## 类型检查与转换

把 `a` 赋给 `object` 后，运行时仍能区分 `Box<int>` 和 `Box<string>`。因此 `o is Box<int>` 为 `true`，`o is Box<string>` 为 `false`，`o as Box<string>` 得到 `null`。

[显式转换](conversions.md#cast-的目标可以是闭合泛型)也检查类型实参。泛型接口还需考虑[接口方差](variance.md)。
