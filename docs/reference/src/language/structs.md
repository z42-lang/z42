# 结构体

`struct` 定义**值类型**：赋值、传参、存进字段都是**复制内容**而不是共享引用。

本页讲 struct 怎么定义、能写什么、有哪些限制。
「哪些类型复制值、哪些复制引用、`ref`/`out`/`in` 与装箱」这些跨类型的语义规则在
[所有权与内存模型](memory-model.md)。

## 定义

```z42
using Std.IO;

public struct Color {
    public byte R;
    public byte G;
    public byte B;

    public Color(byte r, byte g, byte b) { R = r; G = g; B = b; }

    public int ToRgb() => (R << 16) | (G << 8) | B;

    public override string ToString() => $"#{R}-{G}-{B}";
}

void Main() {
    var red = new Color(255, 0, 0);
    var copy = red;                   // 值拷贝
    copy.G = 128;
    Console.WriteLine($"{red.G} {copy.G}");        // 0 128 —— 改副本不影响原件
    Console.WriteLine(red.ToRgb().ToString());     // 16711680
}
```

struct 可以有字段、方法、构造器、`static` 方法、[运算符重载](operator-overloading.md)，也可以
[实现接口](interfaces.md)、带 [`[Record]`](record-attribute.md)。

调用数组元素上的普通 struct 实例方法时，方法可以直接修改该元素。例如 `items[0].Increment()` 的字段写入
会留在数组里。把元素赋给局部变量，或从方法按值返回该元素，都会得到独立副本。对象协议的自定义方法（如 `GetHashCode()`）接收该元素的值副本。

本包类中，类型已确定的可写内联 struct 字段能作为普通实例方法的接收者。`host.Field.Bump()` 和
`host.Outer.Inner.Bump()` 会把修改留在原字段。读取字段值或把它装箱时会得到独立副本。`readonly` 字段和属性值也使用副本。

## 默认对象方法

`Std.ValueType` 提供按字段工作的 `Equals(object?)` 和 `GetHashCode()`。调用这两个签名时，
具体 struct 的实现优先。其余重载按声明的参数类型选择，例如 `Equals(Pair)`。

```z42
struct Pair { public int A; public int B; public Pair(int a, int b) { A = a; B = b; } }

var a = new Pair(1, 2);
var b = new Pair(1, 2);
var c = new Pair(9, 9);

a.Equals(b);                          // true —— 值相等
a.Equals(c);                          // false
a.GetHashCode() == b.GetHashCode();   // true
```

通过具体 struct 调用继承的 `GetType()`，得到该类型的 `typeof` 结果。
如果 struct 自己声明了零参数的 `GetType()`，则执行该方法。只声明带参数的重载时，零参数调用仍使用继承的方法。

默认 `ToString()` 返回短类型名（`"Pair"`）。可以通过下列方式显示字段内容：

- 自己写 `public override string ToString() => ...`；
- 或者用 [`[Record]` struct](record-attribute.md)，它合成记录式的输出：

```z42
[Record] struct Vector2(double X, double Y);

new Vector2(1.5, 2.5).ToString();     // Vector2 { X = 1.5, Y = 2.5 }
```

[元组](tuples.md) `(a, b)` 就是编译器合成的值元组 struct，语义与手写 struct 一致。

## 默认值

`default(T)` 产出一个**所有字段都是零值**的 struct。基元叶子为 `0`、`false` 或 `'\0'`，
引用叶子为 `null`。即使 struct 没有实例字段，结果也有该 struct 的类型，可以调用它的方法。
`default(T)` 跳过实例构造器，求值本身也不会触发静态构造器。

```z42
struct Pt { public int X; public int Y; public string Tag; }

var p = default(Pt);
p.X;      // 0
p.Tag;    // null
```

每次求值都产出**独立**的一份，不是共享的单例。

## 静态字段可以持有 struct 值

```z42
struct Color {
    public int R; public int G; public int B;
    public Color(int r, int g, int b) { R = r; G = g; B = b; }

    public static readonly Color White = new Color(255, 255, 255);
}

Color.White.R;        // 255
```

带不带 `readonly` 都可以，声明在 struct 自身或别的类里都可以。

读取静态 struct 字段拿到的是**独立副本**，改副本不影响静态字段本身；
而**就地**改静态字段的某个成员（`Color.White.R = 0`）是持久的：

```z42
var c = Color.White;
c.R = 0;                  // 只改副本
Color.White.R;            // 仍是 255

Color.White.R = 0;        // 就地改
Color.White.R;            // 0
```

## 属性

struct 支持**自动属性**与**计算属性**，写法与类一致：

```z42
struct Rect {
    public int W { get; set; }        // 自动属性：编译器合成后备存储
    public int H { get; set; }
    public Rect(int w, int h) { W = w; H = h; }

    public int Area { get { return W * H; } }   // 计算属性：无存储
}

var r = new Rect(3, 4);
r.W;         // 3
r.W = 5;
r.Area;      // 20
```

自动属性的后备存储占 struct 布局里的一格，与普通字段并列，因此
「自动属性 + 普通字段」混用时各自的偏移互不影响。计算属性不占存储。

计算属性也可以提供 setter。结构体方法里的 `Level = n` 和 `this.Level = n` 调用同一个访问器。
写入数组元素的计算属性时，setter 对元素字段的修改保留在数组里。

<!-- z42-check -->

```z42
using Std.IO;

struct Meter {
    public int Raw;
    public int Level {
        get { return Raw; }
        set { Raw = value * 2; }
    }
    public void Update(int n) { Level = n; }
}

void Main() {
    var m = new Meter();
    m.Update(3);
    Meter[] readings = [m];
    readings[0].Level = 4;
    Console.WriteLine(m.Level);
    Console.WriteLine(readings[0].Raw);
}
```

```text
6
8
```

> 自动属性不改变值语义：`var b = a;` 仍是整份 blob 复制，改 `b.W` 不影响 `a.W`。

## 隐式基类与装箱

`struct` 和内置值类型的直接基类是抽象类 `Std.ValueType`，其基类是 `Std.Object`。
将 `struct` 赋给 `ValueType` 会装箱为值的快照。显式转换回原类型会受检拆箱。
`typeof(ValueType).IsValueType` 为 `false`。

struct 的 `:` 后只能写接口。显式声明类基类型、继承一个 struct，或显式继承
`Std.ValueType` 都会报 `E0504`。

## 只读结构体与只读成员

在 `struct` 声明前加 `readonly` 可声明不可变值类型：所有实例字段必须标记 `readonly`，实例自动属性不得包含 `set` 访问器，构造器之外修改任何实例成员均报告 `E0415`。

在普通可变 `struct` 中，也可以单独将不会修改自身状态的实例方法、属性或 `get` 访问器标记为 `readonly`：

```z42
public readonly struct Vec2 {
    public readonly double X;
    public readonly double Y;
    public Vec2(double x, double y) { X = x; Y = y; }
    public double LengthSq() => X * X + Y * Y;
}

public struct Counter {
    public int Value;
    public readonly int Peek() => Value;          // 只读方法：修改 this.Value 会报 E0415
    public void Increment() { Value = Value + 1; }
}
```

在 `readonly` 实例成员内部直接给 `this` 的字段或属性赋值报告 `E0415`；若调用本结构体的非 `readonly` 实例方法，则在副本上执行，不修改当前 `this`。此外，无论是否显式标注 `readonly`，只要被调函数在任何路径上都不修改某个按值传入的 `struct` 形参，优化器都会自动改用零拷贝只读别名传参。

## 内存布局

`struct` 默认采用 `LayoutKind.Sequential`：实例字段（含自动属性后备存储）按声明顺序排布，遵循各自的自然对齐并在末尾补齐到整体对齐的整数倍。

可通过 `[StructLayout]` 切换为紧凑重排（`Auto`）、C 联合体（`CUnion`）或显式字节偏移（`Explicit` + `[FieldOffset(n)]`），并指定 `Pack`、`Align`、`Size`。含有重叠字段（`CUnion` 或字段区间相交的 `Explicit`）的 `struct` 仅允许非托管值字段，其默认 `ValueType.Equals` 与 `GetHashCode` 按底层字节载荷整体比较与哈希。完整规则与诊断码见[自定义 Attribute 与反射](attributes.md#控制内存布局structlayout-与-fieldoffset)。

### 定长内联数组 `[InlineArray(N)]`

在仅含**单个非静态实例字段**的 `struct` 上标注 `[InlineArray(N)]`（`N >= 1`），可将元素类型 `T` 在结构体内连续重复排布 `N` 份，总大小与对齐等于 `N` 个连续 `T` 槽位，零独立堆数组头开销：

```z42
[InlineArray(4)]
public struct Buffer4<T> {
    private T _element0;
}

var buf = default(Buffer4<int>);
buf[0] = 10;
buf[3] = 40;
int sum = buf[0] + buf[3];   // 50
```

- 支持编译期常量或运行期 `int` 下标读写 `buf[i]`（越界抛 `IndexOutOfRangeException`）、`foreach (var x in buf)` 遍历，以及在可寻址存储上取引用（如数组元素或对象字段上的内联缓冲）。
- 若 `N <= 0`、实参不是整数常量、贴在非 `struct` 声明或与 `Explicit` / `CUnion` 混用报告 `E0921`；若结构体实例字段数不等于 1 报告 `E0922`。

## 限制与已知缺口

### 泛型 struct 不能用更深一层的自己

泛型 struct 的每个实例化各有一份代码（布局不同）。如果它的成员里用到**类型实参再包一层**的自身，
展开就没有尽头——编 `Rec<int>` 需要 `Rec<Rec<int>>`，后者又需要 `Rec<Rec<Rec<int>>>`：

```z42
struct Rec<T> {
    public T V;
    public Rec<Rec<T>> Next() { return new Rec<Rec<T>>(); }   // error E0503
}
```

只要程序用到它的某个实例化（如上面的 `Rec<int>`），编译器就报 `E0503`，位置在该泛型的声明处。用同一类型实参引用自身（`Rec<T>`）没有问题；
同样的写法换成 `class` 也没有问题——引用类型的实例化共用一份代码，不需要逐层展开。

### 表达式体构造器 + 元组赋值会静默失效

```z42
public Pair(int a, int b) => (A, B) = (a, b);   // ⚠️ 编译通过，字段全是 0
```

`(A, B) = (a, b)` 是**解构声明**——它声明两个新的局部变量 `A` / `B`，
不是给已有字段赋值。struct 构造器请写花括号体：

```z42
public Pair(int a, int b) { A = a; B = b; }
```

### 值语义与字段数无关

一个字段的 struct 与多字段 struct 走**同一个**值模型（字节 blob + 逐叶子复制）：赋值、传参、
返回、数组元素、类的内联字段一律是复制。

### `ToString` 在所有字符串化路径上一致

自定义的 `ToString` 在**每一条**字符串化路径上生效，答案完全相同：

| 写法 | 结果 |
|------|------|
| `s.ToString()` | ✅ 自定义结果 |
| `$"{s}"` 插值 | ✅ 自定义结果 |
| `"x" + s` 拼接 | ✅ 自定义结果 |
| `((object)s).ToString()` | ✅ 自定义结果 |
| `Console.WriteLine(s)` / `Write(s)` | ✅ 自定义结果 |

**没有**自声明 `ToString` 的类型，五条路一律给**短类型名**（`Point`，不是 `Point{...}`）；
`[Record]` 的合成 `ToString` 给 `Point { X = 1, Y = 2 }`；enum 给成员名。

⚠️ **自指的 `ToString` 会无限递归**：`public override string ToString() => "P" + this;`
—— 拼接会再次调用 `ToString`，栈溢出（C# 同）。要打类型名用 `GetType().Name`。

## 与接口一起用

struct 可以实现接口；经接口静态类型调用会装箱：

```z42
interface IArea { int Area(); }

struct Rect : IArea {
    public int W;
    public int H;
    public Rect(int w, int h) { W = w; H = h; }
    public int Area() { return W * H; }
}

var r = new Rect(3, 4);
r.Area();                  // 12（直接调用，不装箱）
IArea a = r;               // 装箱
a.Area();                  // 12
```

struct 也可以实现带静态成员的接口（如 `Std.INumber`），
从而在泛型约束下参与运算符派发——见[接口](interfaces.md)与[泛型约束](generic-constraints.md)。

## 相关

- [所有权与内存模型](memory-model.md)——值/引用语义、复制点、`ref`/`out`/`in`、装箱
- [元组](tuples.md)——合成的值元组 struct
- [`[Record]` attribute 与主构造器](record-attribute.md)——`[Record] struct`
- [类](classes.md)——引用类型的对应物
- [接口](interfaces.md) / [泛型约束](generic-constraints.md)
