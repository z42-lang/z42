# 所有权与内存模型

**z42 没有所有权、借用、生命周期。内存由 GC 管，你不需要写 `clone()`、`&`、`&mut`、`'a`。**

写 z42 时关于内存只有一件事要搞清楚：**赋值的时候，复制的是值还是引用。**

## 没有所有权

z42 始终带 GC，这是一条固定决策，不会改：

- 不需要标注生命周期，不会有借用检查器报错。
- 一个对象可以被任意多个变量同时引用，最后一个引用消失后由 GC 回收。
- 代价是 GC 停顿。调优旋钮见[运行时设置](../toolchain/runtime-settings.md)。

## 值类型与引用类型

| 类型 | 语义 | 赋值 / 传参 / 存进容器时 |
|---|---|---|
| `int` `long` `float` `double` `bool` `char` 等基本类型 | 值 | 复制值 |
| `string` | 引用，但**不可变** | 复制引用；因为改不了，观察不到与值语义的区别 |
| `struct` | 值 | **逐字段复制**（⚠️ 见下方「已知偏差」） |
| `enum` | 值 | 复制值 |
| 元组 `(int, string)` | 值 | 底层是合成的值元组，按值复制 |
| `class` | 引用 | 复制引用——**两个名字指向同一个对象** |
| 数组 `T[]` | 引用 | 复制引用 |
| 接口类型 | 引用 | 复制引用 |
| 委托 / lambda | 引用 | 复制引用 |

```z42
class C { public int x; }
struct S { public int x; public int y; }

var c1 = new C(); c1.x = 1;
var c2 = c1;      // 复制引用
c2.x = 99;        // c1.x 也变成 99 —— 同一个对象

var s1 = new S(1, 2);
var s2 = s1;      // 逐字段复制
s2.x = 99;        // s1.x 仍是 1 —— 两份独立的值
```

数组是引用类型，但**数组元素**按元素类型的语义走：`S[]` 里存的是一份份独立的 `S` 值，
`var e = arr[0]` 拿到的是副本，改 `e` 不会写回 `arr[0]`。

## 复制发生在哪里

对值类型，下面每一处都会产生一次复制：

- 赋值给另一个变量：`var b = a;`
- 按值传给函数、方法或构造器，包括属性和索引器 setter 的隐式参数 `value`
- 从方法返回
- 存进数组、字段或其它容器
- `foreach` 每一轮拿到的循环变量

对引用类型，上面每一处复制的都是引用，指向的对象只有一个。

例如，下面的 setter 修改传入的结构体。属性保存的是修改后的副本，调用方的变量保持原值。
如果结构体中有对象字段，复制后两边的字段仍指向同一对象。

<!-- z42-check -->

```z42
using Std.IO;

struct Point { public int X; }
class View {
    Point stored;
    public Point Position {
        get { return stored; }
        set { value.X++; stored = value; }
    }
}

void Main() {
    var p = new Point();
    p.X = 6;
    var view = new View();
    view.Position = p;
    Console.WriteLine(view.Position.X);
    Console.WriteLine(p.X);
}
```

```text
7
6
```

## ref：按引用传参

在参数和调用点同时写修饰符，方法就能改到调用方的变量：

```z42
void Increment(ref int x) { x = x + 1; }

var c = 0;
Increment(ref c);     // c 变成 1
```

`ref` 传递存储位置。被调方可以读写同一个槽位，传大 struct 时也可避免参数复制。形参与实参必须同时标记 `ref`。`out` 和 `in` 参数修饰符报 `E0471`。零值初始化、可传入的位置及诊断见[按引用参数](parameter-modifiers.md)。

## 装箱

把 `struct` 或基本类型赋给 `object` 或接口类型时会**装箱**——值被复制到一份堆对象里。
装箱后的那份有自己的引用身份，改原值不影响它。装箱的完整规则见[类型转换](conversions.md)的 `Boxing` / `Unboxing` 两节。

## 什么时候真的需要关心

大多数代码不需要。下面三种情况要留意：

- **大 struct 频繁传参**——每次传参都是一次逐字段复制。
- **以为改的是原件，其实改的是副本**（或反过来）——上面 `class` / `struct` 的例子就是这个坑。
- **循环里意外装箱**——把值类型塞进 `object[]` 或接口变量，每次都会分配堆对象。

> 字段数不影响值语义——一个字段与多字段的 struct 走同一个值模型。

## 与 C# / Rust 对照

| | z42 | C# | Rust |
|---|---|---|---|
| 内存回收 | GC | GC | 所有权 + 作用域 |
| 所有权 / 借用 / 生命周期 | 无 | 无 | 有 |
| `class` | 引用类型 | 引用类型 | —— |
| `struct` | 值类型 | 值类型 | 值类型（`Copy` / `Clone` 另说） |
| 按引用传参 | `ref` | `ref` / `out` / `in` | `&` / `&mut` |

## 相关

- [结构体](structs.md)——struct 的定义与限制
- [类型转换](conversions.md)——值类型与 `object` 之间的装箱 / 拆箱
- [参数修饰符](parameter-modifiers.md)——`ref` / `out` / `in` / `params` 的完整语法
