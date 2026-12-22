# 类型转换

赋值、传参和返回时，编译器检查表达式能否隐式转换到目标类型。需要显式转换时写 `(T)expr`。二元算术、比较的共同类型另见[运算符语义](operators.md#二元数值提升)。

| 场景 | 隐式转换 | 显式转换 |
|---|---|---|
| 数值 | 无损拓宽，如 `int → long` | 窄化或可能丢失精度，如 `long → double` |
| 引用 | 派生类到基类、类到已实现接口、接口到祖先接口 | 基类到派生类，需要运行时检查 |
| 值类型与引用类型 | [装箱](#装箱与拆箱) | 拆箱，目标类型必须匹配 |
| 用户定义 | `implicit operator` | `implicit operator` 或 `explicit operator` |

[复合赋值](operators.md#两条类型规则)写回时也要检查运算结果的类型。整数提升和移位量的处理见该节。

`null` 可以赋给引用类型。标记 `?` 的检查见[可空标记与空值检查](null-checks.md)。

## 数值转换

整数转浮点数时，按源类型的整个取值范围判断能否无损表示。

| 转换 | z42 | C# | 理由 |
|------|-----|----|----|
| `int→long`、`byte→int`、`short→long` … | 隐式 | 隐式 | 整数拓宽无损 |
| `int→double`、`uint→double` | 隐式 | 隐式 | 32 位整数 < double 53 位尾数，无损 |
| `float→double` | 隐式 | 隐式 | 无损 |
| `char→int/uint/long/ulong/float/double` | 隐式 | 隐式 | char 是 21 位 Unicode 标量，无损 |
| **`int→float`、`uint→float`** | **显式** | 隐式 | 32 位 > float 24 位尾数，**丢精度** |
| **`long→float`、`ulong→float`** | **显式** | 隐式 | 丢精度 |
| **`long→double`、`ulong→double`** | **显式** | 隐式 | 64 位 > double 53 位尾数，**丢精度** |
| `long→int`、`int→byte`、`double→int` … | 显式 | 显式 | 窄化 |

## 整数常量

整数常量在目标整型范围内时允许直接赋值。变量即使在运行时恰好有相同的值，也仍按声明类型判断。

```z42
byte a = 48;      // 合法，48 在 0 到 255 之间
sbyte b = -1;     // 合法
byte c = 300;     // E0439，超出 byte 范围
int n = 48;
byte d = n;       // E0439，int 到 byte 需要显式转换
byte e = (byte)n;
```

## 装箱与拆箱

装箱与拆箱的适用场景如下。

| 方向 | 规则 |
|------|------|
| 值类型 → `object` / `ValueType` / 已实现的接口 | **隐式**装箱 |
| 具体枚举 → `Std.Enum` | **隐式**装箱 |
| 装箱基类引用或接口 → 具体值类型 | **显式**：`(T)o` 或 `o as T`，运行期受检 |
| `object[]` 的元素 | `a[i] = 5` 逐元素装箱；`(int)a[i]` 逐元素拆箱 |
| 引用类型 → `object` | 引用上转，不是装箱 |
| 数组协变 | **不支持** `int[] <: object[]`（避免 store-hole）|

**保留精确类型**是这套规则里唯一需要记住的东西：装箱**不会**把 `int` 悄悄变宽成 `long`。

```z42
object a = 5;      // int
object b = 9L;     // long
a is long          // false
b is long          // true
a.GetType().Name   // "Int32"
b.GetType().Name   // "Int64"
```

`enum` 同样保精度——装箱后仍是它自己的类型，不塌成底层整数（详见 [enum](enums.md)）：

```z42
object c = Color.Green;
c.GetType().Name     // "Color"
c.GetType().IsEnum   // true
c.ToString()         // "Green"
```

`struct` 值装箱后保持**引用身份**（与 C# 一致）：每装箱一次得到一个新的盒。

### cast 的目标可以是闭合泛型

`(T)x` 的 `T` 接受**带类型实参**的泛型类型，与 `as` 同口径：

```z42
object o = new GBox<int>(42);
GBox<int> g = (GBox<int>)o;              // 单实参
Pair<int, string> p = (Pair<int, string>)q;   // 多实参，逗号在 `<…>` 内
GBox<GBox<int>> n = (GBox<GBox<int>>)m;       // 嵌套（`>>` 正确拆开）
```

> `(f<int>)(x)` 仍解析为**泛型调用**而非 cast（与 `(f)(x)` 一致，这条歧义刻意留给调用）。
> 要在那种形状下转换，请用 `as` 或临时变量。

`is` / `as` / `(T)` 对构造泛型核对**类型实参**，本包定义的泛型与导入的泛型（`Std.Collections.List<T>`）
同口径；不写实参的 `x is List` 匹配任一实例化：

```z42
object o = new List<Entry>();
o is List<Entry>                 // true
o as List<string>                // null
List<int> xs = (List<int>)o;     // InvalidCastException
o is List                        // true
```

> 运行期判不了实参时按「任一实例化」回答：非泛型类实现泛型接口（`class Bar : IFoo<int>`）的接口表
> 不记实参，于是 `bar is IFoo<string>` 也为真。

目标里的**型参**按本次调用 / 本个实例绑定的实参判 —— `o is T`、`o as T`、`(T)o`、`o is List<T>`、
`catch (Err<T> e)` 都是；泛型体里 `new List<T>()` 构造的实例同样记着具体实参：

```z42
bool IsT<T>(object o) { return o is T; }
class Bag<T> { public object Make() { return new List<T>(); } }

IsT<Entry>(new Sub())                     // true（子类）
IsT<int>(5)                               // true；IsT<long>(5) 为 false
new Bag<int>().Make() is List<string>     // false
```

`(T)o` 类型不符抛 `InvalidCastException`；`T` 绑到数组类型时同样核对元素类型，数组不变，
绑到委托类型时任一 lambda / 方法组都放行（它们不记得自己被转成了哪个委托类型），绑到 enum 时整数值放行
（enum 以 `long` 为底，`Enum.Parse` 返回的就是整数）。
类级型参只在实例方法里有实参可读 —— 静态方法里的 `o is T` 读不到，不匹配任何对象（同静态方法里的
`typeof(T)` 只得占位名）。

### 拆箱失败抛可捕获的异常

`(T)o` 在运行期核对盒里的精确类型，不符即抛，且**两种失因分开**：

| 情形 | 异常 |
|---|---|
| `o` 是 null，`T` 是**值类型** | `NullReferenceException` |
| `o` 是 null，`T` 是**引用类型** | **不抛**，结果是 null（C# 同） |
| `o` 非 null 但类型不符 | `InvalidCastException` |

```z42
object o = "hello";
try { int n = (int)o; }
catch (Exception e) { Console.WriteLine(e.GetType().Name); }   // InvalidCastException
```

「没有对象」与「对象类型不对」是两种不同的错，分成两个异常种类是为了让调试时一眼看出是哪一种。

**健全性**：装箱 = 加宽上转（安全）+ 受检下转（运行期核对精确类型）。因为装箱值携带精确类型，
下转可靠、`is` / `as` 精确——没有办法把一个类型当成另一个用。引用类型之间的硬转换同样受检。

值 `struct`（含泛型 struct 的实例化）拆箱同此表：`(P)o` 在 `o` 为 null 时抛 `NullReferenceException`，
装的不是 `P`（包括 `Wrap<string>` 拆成 `Wrap<int>`）抛 `InvalidCastException`。

> 想要「不符就给 null」而不是抛，用 `as`：两者的分工是**明确要求** vs **试一下**。
> `(T)x` 说的是「它就是 T」，说错了应当立刻响；`x as T` 说的是「是 T 的话给我」。

> 泛型形参的值表示随具体类型而定。例如 `List<int>` 的元素沿用整数标量表示。

## 必败的显式转换在编译期报错（E0424）

`(T)x` / `x as T` 若在**任何**运行期值上都不可能成功，编译期报 **E0424**（对应 C# CS0030 / CS0039），
而不是留到运行期才抛或给 null：

| 情形 | 示例 |
|---|---|
| 两个类互不在对方的基类链上 | `class A {} class B {}` → `(B)a` |
| 同一泛型类的不同实例化（类不变） | `(Box<int>)boxOfString`、`boxOfInt as Box<string>` |
| sealed 类 / 值类型 与它没实现的接口 | `sealed class S {}` → `(IA)s`、`(S)ia` |
| 元素类型不同的数组（数组不变） | `(long[])intArray` |
| 数组 与 `object` / `Array` 以外的类 | `(int[])someA`、`(A)intArray` |
| 引用类（含 `string`）与值类型之间 | `(P)someA`、`(int)"5"`、`(string)'c'` |

**可能**成功的转换照常编译、在运行期核对（不符抛 `InvalidCastException`，`as` 给 null）：基类 → 派生类
（含派生的泛型实例化 `(Sub<int>)baseRef`）、`object` / 接口 → 任意类型、非 sealed 类 ↔ 接口、
接口 ↔ 接口、`Array` → `T[]`、含泛型形参的类型。

## 用户自定义转换（User-defined conversions）

转换运算符声明为 `public static`，与其他形式的签名对照见[运算符重载](operator-overloading.md)。

```z42
class Celsius {
    public int Deg;
    public Celsius(int d) { this.Deg = d; }
    public static implicit operator int(Celsius c) { return c.Deg; }      // 隐式：Celsius → int
    public static explicit operator Celsius(int d) { return new Celsius(d); }  // 显式：int → Celsius
}

Celsius c = new Celsius(25);
int x = c;                 // 隐式：赋值/return/传参协变点自动调 op_Implicit → 25
Celsius c2 = (Celsius)30;  // 显式：(T)x 调 op_Explicit → Celsius(30)
int y = (int)c2;           // (T)x 亦接受 implicit → 30
```

### 匹配与冲突

- 隐式上下文只接受 `implicit`。若只有 `explicit`，省略显式转换会报 E0439。`(T)x` 可以使用两种声明。
- 同一对源类型与目标类型只能声明一次转换。即使一次写 `implicit`、另一次写 `explicit`，仍会在声明处报 E0440。
- 用户转换要求源类型和目标类型精确匹配。不会自动串联多个转换，也不会自动在用户转换前后插入标准转换。若只有 `A → B` 和 `B → C`，显式写出 `(C)(B)x`。
- `as`、`is` 和模式匹配不调用用户转换。

## 关联文档

- [enum](enums.md)——枚举值装箱后的类型身份
- [结构体](structs.md)——值类型的复制语义
