# 运算符语义

自定义类型如何声明 `operator`、何时使用 `static`，见[运算符重载](operator-overloading.md)。

本页讲运算符的**求值规则**：优先级、短路、复合赋值、`default(T)`。类型转换本身的规则
（哪些隐式、哪些要写 `(T)`）在[类型转换](conversions.md)。

## 优先级与结合性

命名实参的执行顺序、短路和下标写回见[表达式与求值顺序](evaluation.md)。

从**紧**到**松**：

| 层级 | 运算符 | 结合性 |
|------|--------|--------|
| 后缀 | `a.b` `a[i]` `f(x)` `a++` `a--` | 左 |
| 前缀 | `-a` `+a` `!a` `~a` `++a` `--a` `(T)a` `new` `typeof` `default` `nameof` `sizeof` `checked` `unchecked` | 右 |
| 乘除 | `*` `/` `%` | 左 |
| 加减 | `+` `-` | 左 |
| 移位 | `<<` `>>` `>>>` | 左 |
| 关系 / 类型检查 | `<` `<=` `>` `>=` `is` `as` | 左 |
| 相等 | `==` `!=` | 左 |
| 按位与 | `&` | 左 |
| 按位异或 | `^` | 左 |
| 按位或 | `\|` | 左 |
| 条件与 | `&&` | 左 |
| 条件或 | `\|\|` | 左 |
| 整数范围 | `..` `..=` | 左 |
| 条件 | `?:` | 右 |
| 赋值 | `=` `+=` `-=` `*=` `/=` `%=` `&=` `\|=` `^=` `<<=` `>>=` `>>>=` | 右 |

整数范围可用于[循环](control-flow.md)。在[切片](arrays.md)中可省略起点或开区间终点，边界前的 `^` 从末尾计数。

> **这张表的真相源是编译器里的 `ParseTable`**（`src/compiler/z42c.syntax/src/Parser/ParseTable.z42`：
> 每个 token 的绑定力 + led 角色 + 可选特性名），本页是它的人类可读镜像。数值与不变式
> 由 `tests/parse_table.z42` 钉住（改动某个绑定力会让那道门红）。
>
> 其中 `| ^ & << >> >>>` 及位运算的复合赋值（`&=` `|=` `^=` `<<=` `>>=` `>>>=`）在语法表里挂
> `bitwise` 特性位、`?:` 挂 `ternary` 特性位（在工程清单 `[syntax]` 中禁用对应特性后，使用该语法会报 **E0301**）。

```z42
if (a && b || c) { }   // ≡ ((a && b) || c)
int n = 1 | 2 & 3;     // ≡ 1 | (2 & 3) = 3
int m = 1 + 2 << 3;    // ≡ (1 + 2) << 3 = 24
```

## 二元数值提升

两个操作数的数值类型不同时，**在运行期加宽到共同类型后再运算**。加宽规则对
**算术、关系、相等**三类运算符是同一套：

| 操作数 | 加宽到 | 适用 |
|--------|--------|------|
| 整型 × 浮点型 | `double` | `+` `-` `*` `/` `%`、`<` `<=` `>` `>=`、`==` `!=` |
| `char` × 整型 | `long`（按码点） | `<` `<=` `>` `>=`、`==` `!=` |

```z42
using Std.IO;

void Main() {
    int i = 5; double d = 5.0; char c = 'A';
    Console.WriteLine(i + d);     // 10   —— 加宽到 double 后相加
    Console.WriteLine(i == d);    // true
    Console.WriteLine(i <= d);    // true
    Console.WriteLine(c == 65);   // true —— 'A' 的码点
    Console.WriteLine(c < 66);    // true
}
```

注意这与[类型转换](conversions.md)是**两回事**：那里讲的是赋值 / 传参 / 返回等
「协变点」要不要写 `(T)`（`long → double` 在那里是**显式**转换）；二元运算符的操作数不走
协变点，一律运行期加宽，不要求也不插入 `(T)`。

> ⚠️ 加宽到 `double` 的组合里，`long` 超出 53 位尾数时会有舍入：
> `9007199254740993L == 9007199254740992.0` 为 `true`。需要精确比较时别混用类型。

### 无符号（`ulong`）的运算域

任一操作数是 `ulong` 时，比较、除法、取模、右移按 **u64 位域**执行（同 C#），
`ulong` 参与的算术结果类型也是 `ulong`：

```z42
ulong hi = 0xFFFFFFFFFFFFFFFFul;          // 2^64-1
hi > 10ul          // true（不是 false）
hi / 10ul          // 1844674407370955161
hi % 10ul          // 5
hi >> 1ul          // 9223372036854775807 —— 逻辑右移（零填充）
$"{hi}"            // "18446744073709551615"
```

`ulong` 与带符号整型混合时，带符号一侧按位模式进入 u64 域（同 C 的 usual
arithmetic conversions：`-1` 的位模式是 2^64-1，`hi < (ulong)(-1)` 为 `false`）；
需要带符号语义时先显式转换到 `long`。`byte` / `ushort` / `uint` 零扩展恒正，
比较与移位天然正确，无此分派。`ulong` 的 `&` `|` `^` `~` `<<` 与插值格式化均按
无符号解释；`(double)hi` 加宽为 `1.844e19`（不是 `-1.0`），`(ulong)(-1.0)` 饱和到
`0`。`>>>`（逻辑右移）对无符号类型与 `>>` 等价，见[逻辑右移](#无符号逻辑右移)。

### 装箱后的相等是另一回事

一旦两个值被装箱成 `object`（例如传给 `Assert.Equal(object, object)`），比较的是
**装箱后的类型 + 字节**，不再加宽——`(object)5` 与 `(object)5.0` **不相等**。这与 C# 的
`((object)5).Equals((object)5.0)` 一致。

## 逻辑运算符短路

`&&` 与 `||` **短路求值**——左侧已经决定整体结果时，右侧表达式完全不求值（不触发副作用、
不抛异常）：

```z42
using Std.IO;

class P { public static bool Probe() { Console.WriteLine("probe!"); return true; } }

void Main() {
    int[] arr = null;
    Console.WriteLine(arr != null && arr[0] > 0);   // false —— 不会索引 null
    Console.WriteLine(true || P.Probe());           // true  —— 不打印 probe!
}
```

有符号整数运算按每一步的结果类型绕回。以 `int x = 2147483647;` 为例，
`x + 1` 的结果是 `-2147483648`，因此 `x + 1 < 0` 为真。
`(long)(x + 1)` 把已经绕回的结果拓宽为 `long`，值仍是 `-2147483648`。
要得到 `2147483648`，可以先把一个操作数拓宽，写成 `(long)x + 1`。

## 内置整数位运算

`&` `|` `^` `~` `<<` `>>` 的内置运算要求整型操作数（枚举例外见下）。与 C# 不同，z42 **不允许**把它们用在
`bool` 上作"不短路的逻辑运算"：

```z42
bool x = true & Probe();   // ✗ E0402: operator `&` requires integral operand, got `bool`
```

需要"两侧都求值"的逻辑时，把右侧先算进一个局部变量。

### `>>>`：无符号（逻辑）右移

`>>>` 高位补零，不看符号位（对齐 C# 11）。移位域按**左操作数的宽度**：

```z42
int  a = -1;    // 0xFFFF…FFFF（符号扩展存储）
a >>> 1         // 2147483647   —— 32 位域零填充，不是对 64 位载荷直移
long b = -1L;
b >>> 1         // 9223372036854775807 —— 64 位域
ulong c = 0xFFFFFFFFFFFFFFFFul;
c >>> 1         // 9223372036854775807 —— 无符号类型上与 `>>` 等价
```

对无符号类型（`byte`…`ulong`）`>>>` 与 `>>` 相同；对带符号类型它是「按同宽无符号
重解释再右移」。移位量与 `>>` 同规 mask 低 6 位（`x >>> 64` 等于 `x`）。

**enum 例外**：同 enum 的 `&` `|` `^` 与一元 `~` 合法（`[Flags]` 位标志场景），底层
按 64 位逐位运算、结果类型是该 enum；见[枚举](enums.md#算术不参与位运算同-enum-可用)。

## 复合赋值

对 `+=` 和 `-=`，先查左侧类型是否声明了对应的[实例重载](operator-overloading.md#复合赋值重载)。
命中时左侧只求值一次，无需写回。没有对应实例重载时，下表的 `x` 表示已确定的同一个存储位置。

| 运算符 | 等价于 | 运算符 | 等价于 |
|--------|--------|--------|--------|
| `+=` | `x = x + rhs` | `%=` | `x = x % rhs` |
| `-=` | `x = x - rhs` | `&=` | `x = x & rhs` |
| `*=` | `x = x * rhs` | `\|=` | `x = x \| rhs` |
| `/=` | `x = x / rhs` | `^=` | `x = x ^ rhs` |
| `<<=` | `x = x << rhs` | `>>>=` | `x = x >>> rhs` |
| `>>=` | `x = x >> rhs` | | |

```z42
x += 1;
arr[i] -= 2;
s += " world";     // string 拼接，与 `s = s + " world"` 一致
flags |= 0x4;
```

**不支持**：`??=`——`??` 本身已移除（见下）。移位复合赋值 `<<=` / `>>=` / `>>>=`
原先不支持，现与 `&=` 族同规（语义层脱糖 `x = x op rhs`，含操作符重载派发）。

### 两条类型规则

1. 普通复合赋值按对应的二元运算符检查操作数。`x += y` 可以做数值加法、字符串拼接，也可以调用自定义的二元重载。
2. 运算结果必须能[隐式转换](conversions.md)到左侧类型。`int x` 写 `x += 2.5;` 和 `x = x + 2.5;` 都报 `E0439`。若想先把右值转为整数，可写 `x += (int)2.5;`。反过来，`double d` 写 `d += 2;` 合法。

内建整数运算提升到 `int` 时，如果右值能隐式赋给左侧，则复合赋值保留左侧类型。
例如 `byte b` 可以写 `b += 1;` 或加上另一个 `byte`，但 `b += 256;` 和加上 `int` 变量都报 `E0439`。
这项检查只看类型和常量范围，不检查运算结果是否溢出。移位量只指定位数，`b <<= count;` 允许 `count` 为 `int`。

### 提升后的整数写回

对 `byte`、`sbyte`、`short`、`ushort` 和 `uint`，复合赋值和自增自减在写回前按目标位宽回绕，
与计算后显式转换回目标类型一致。无符号类型保留低位，有符号类型按补码解释这些位。
例如 `short` 从 32767 加 1 后变为 -32768。

假设每一行都从 `byte b = 255;` 开始。

| 表达式 | 表达式的值 | 执行后的 `b` |
|---|---|---|
| `b + 1` | 256（`int`） | 255 |
| `b += 1` | 0 | 0 |
| `++b` | 0 | 0 |
| `b++` | 255 | 0 |

### 支持的左值

局部变量、数组元素、实例字段、嵌套 struct 字段、静态字段、静态属性，包括跨包导入的成员。

### 复合赋值和自增自减只定位一次

先求接收者，再求下标，读取原值后才计算右侧。写回时沿用第一次确定的位置。
例如 `arr[Next()] += 5` 只调用一次 `Next()`。

```z42
using Std.IO;

int Next(ref int calls) { return calls++; }

void Main() {
    int[] arr = [10, 20];
    int calls = 0;
    arr[Next(ref calls)] += 5;
    Console.WriteLine($"{arr[0]}, {arr[1]}, calls={calls}");   // 15, 20, calls=1
}
```

即使右侧修改了下标变量，写入位置也保持不变。例如 `i` 初值为 `0` 时，
`arr[i] += (i = 1)` 更新 `arr[0]`。普通赋值 `arr[i] = (i = 1)` 先计算右侧，写入 `arr[1]`。

`++` 和 `--` 也只定位一次。后缀形式返回旧值，前缀形式返回新值。两种形式都要求操作数是
**可写的数值**。例如 `bool b = false;` 之后，`++b` 和 `b++` 都报 E0402。
`42++` 和 `--GetNumber()` 没有可写位置，报 E0482。常量和只读成员沿用赋值的限制。
更新属性时，需要访问 getter 和 setter，先读一次再写一次。

## `default(T)`

`default(T)` 求值为类型 `T` 的零值：

| T | `default(T)` |
|---|--------------|
| 所有整型（`int` / `long` / `byte` …） | `0` |
| `float` / `double` | `0.0` |
| `bool` | `false` |
| `char` | `'\0'` |
| `string` | `null` |
| class / interface / 数组 / `T?` | `null` |

```z42
using Std.IO;

void Main() {
    Console.WriteLine(default(int));            // 0
    Console.WriteLine(default(bool));           // false
    Console.WriteLine(default(char) == '\0');   // true
    Console.WriteLine(default(int[]) == null);  // true
}
```

**泛型类型形参**也可以：泛型类的实例方法、泛型方法的 `default(T)` 都会在运行期解析到真实
的类型实参。

```z42
using Std.IO;

class Box<T> { public T Slot() { return default(T); } }
class Util { public static T Make<T>() { return default(T); } }

void Main() {
    Console.WriteLine(new Box<int>().Slot());           // 0
    Console.WriteLine(new Box<string>().Slot() == null); // true
    Console.WriteLine(Util.Make<int>());                // 0
}
```

仍未覆盖的路径：**泛型类上的 static 方法**（`Box<T>` 的 `static T Zero()`）没有接收者也没有
方法级类型实参，`default(T)` 在那里退化为 `null`。

### `default(自定义 struct)`

对值 struct，`default(T)` 产出一个**所有字段都是零值**的 struct——基元叶子为 `0` /
`false` / `'\0'`，引用叶子为 `null`：

```z42
struct Pt { public int X; public int Y; }

var p = default(Pt);        // X=0, Y=0
Console.WriteLine(p.X);     // 0
```

等价于 `new Pt()`。

## 类型检查与转换

- `(T)expr` — 显式转换。
- `expr is T` — 类型检查，返回 `bool`。
- `expr as T` — 尝试转换，失败得 `null`。

`is T` / `as T`（及模式里的类型）后紧跟的 `?` 与 C# 同规则消歧：`?` 之后的 token
**能开始一个表达式**就是条件运算符，否则才是可空后缀——`o is List<int> ? a : b` 是三目，
`x as Foo?;`、`(x as Foo?)`、`x as Foo? == null` 是可空类型。因此 `x is Foo? v`
（可空类型 + 绑定）不成立。

**哪些转换是隐式的、哪些必须写 `(T)`、数值溢出与 NaN 的行为、用户自定义 `implicit` /
`explicit operator`** 全部在[类型转换](conversions.md)——z42 的隐式转换集比 C# 更严
（例如 `int → float`、`long → double` 在 z42 是**显式**转换），不要按 C# 的直觉推断。

```z42
using Std.IO;

void Main() {
    long n = (long)3.7;                 // 3，向零截断
    int  c = (int)'A';                  // 65
    char a = (char)65;                  // 'A'
    Console.WriteLine($"{n} {c} {a}");
    Console.WriteLine((int)(0.0 / 0.0));     // 0 —— NaN → 0
    Console.WriteLine((int)100000000000L);   // 1215752192 —— 截低位
}
```

> ⚠️ **`bool` 与数值之间的 cast 编译期不拦截。** `int i = (int)true;` 能通过编译，在运行期抛
> `InvalidCastException`。用条件表达式代替：`int i = flag ? 1 : 0;`。
> `string` 与数值之间同理——用 `Parse` / `ToString`。

## ~~`??`~~ 与 ~~`?.`~~ —— 均已移除（E0480）

空合并 `??` 与空条件成员访问 `?.` **都不再支持**。两者是同一个口子的两种写法：
把「可能为 null」这件事**静默收尾掉**，读代码的人看不见它、崩溃现场也离病因很远。

```z42
var v = n?.value;                                  // ✗ E0480
var t = n;  if (t != null) { var v = t.value; }    // ✓

string s = a ?? b;                                 // ✗ E0480
string s = a;  if (s == null) { s = b; }           // ✓
```

两者都**保留 token**：诊断会带上迁移写法，并把表达式按等价合法形态解析完
（`?.` 按 `.`，`??` 只取左侧），所以不会级联出一串无关的语法错。

### 「读一个设置，取不到用默认值」

这是 `??` 最常见的用途——全仓 **70 处**写的都是
`Environment.GetEnvironmentVariable("X") ?? ""`。这种情况**别在调用点兜底，
让 API 收默认值**：

```z42
string home = Environment.GetEnvironmentVariable("HOME", "");   // 结果保证非空
```

同款：`AppProperties.GetOrDefault(key, fallback)` /
`RuntimeConfig.GetOrDefault(key, fallback)`。

## 关联页面

- [可空标记与空值检查](null-checks.md) — 判空、局部变量与 `Expect`
- [类型转换](conversions.md) — 隐式 / 显式转换的完整规则
- [基本类型与字面量](types.md) — 各类型的取值范围
- [委托与事件](delegates-events.md) — 委托与订阅 API
- [模式匹配](pattern-matching.md) — `is` 的模式形态、`switch` 表达式
