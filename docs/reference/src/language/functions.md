# 函数与方法

函数的声明形式、参数与返回值、重载决议、局部函数与 lambda。

## 声明形式

函数可以写在**文件顶层**（自由函数），也可以写在类型里（方法）。两者的签名语法一致：
返回类型在前、参数表在后。

```z42
using Std.IO;

// 顶层函数
int Add(int a, int b) {
    return a + b;
}

// 表达式体（`=> expr;` 代替 `{ return expr; }`）
int Multiply(int a, int b) => a * b;

void Main() {
    Console.WriteLine(Add(1, 2).ToString());       // 3
    Console.WriteLine(Multiply(3, 4).ToString());  // 12
}
```

表达式体同样适用于 `void` 方法（此时 `=>` 后是一条表达式语句）：

```z42
public static class Diag {
    public static void Log(string msg) => Console.WriteLine(msg);
}
```

`extern` 方法（`[Native(...)]` 绑定到宿主实现）没有函数体，`)` 之后直接写 `;`。

> ### 自由函数参与重载
>
> 同一命名空间下同名顶层函数按**参数类型序列**区分身份，与类型成员方法走同一套重载决议：
>
> ```z42
> int F(int a)    { return a; }
> int F(string s) { return 1; }   // ✓ 合法重载：按实参类型选一个
> ```
>
> 只有**签名完全相同**（同名、同参数类型；形参名与返回类型不算区别）才是重复声明，报
> `E0408`。重载决议规则见下文「重载决议」。

## 方法声明与接收者

重载与重写在同一次调用中如何选择，见[方法调用与分派](dispatch.md)。

**看声明中的 `static` 判断方法种类。** 调用时写在点号前面的名字不足以判断。

| 声明位置与形式 | 常用调用 | 方法体中的 `this` |
|---|---|---|
| 文件顶层的自由函数 `int F(int n)` | `F(3)` | 无 |
| 类中的静态方法 `public static int F(int n)` | `C.F(3)` | 无 |
| 类中的实例方法 `public int F(int n)` | `obj.F(3)` | 指向接收者 `obj` |

实例方法内部可以用 `F(3)` 调用同类的实例方法，等价于 `this.F(3)`。静态方法没有隐含接收者，要调用实例方法需提供对象。

例如下文的 `K.Bigger(k, 5)` 把对象 `k` 写在第一个实参位置，`Bigger` 仍是实例方法。此形式对重载有限制，见[实例方法的静态形式](#实例方法的静态形式接收者作第一个实参)。

字段共享与同名遮蔽见[静态成员与实例成员](static-members.md)。`operator` 声明的参数个数另见[运算符重载](operator-overloading.md)。

## 参数

### 默认值

```z42
void Greet(string name, string prefix = "Hello") {
    Console.WriteLine($"{prefix}, {name}!");
}

Greet("Alice");                 // Hello, Alice!
Greet("Bob", prefix: "Hi");     // Hi, Bob!
```

把带默认值的参数排在最后是惯例——z42 **目前不强制**这个顺序
（`F(int a = 1, int b)` 能编译），但可选参夹在中间时，位置调用没法跳过它，
只能靠[命名实参](named-arguments.md)。

### 命名实参

任何形参都可以按名字传，命名实参之间可乱序、可跳过中间的可选参。完整规则见
[命名实参](named-arguments.md)。

### `params` 变长参数

`params` 放在**最后一个**参数之前，该参数的类型必须是数组 `T[]`：

```z42
class Text {
    public static string Join(string sep, params string[] parts) { return "typed"; }
    public static string Join(string sep, params object[] parts) { return "object"; }
}
```

调用点有两种形态，由实参形状在编译期静态决定：

| 形态 | 写法 | 含义 |
|---|---|---|
| **expanded** | `Join(",", "a", "b", "c")` | 散列实参由编译器打包成 `new string[] { "a", "b", "c" }` |
| **normal** | `Join(",", new string[] { "a", "b" })` | 直接传一个数组，不打包 |

`params` **必须是最后一个参数**（否则 `E0206`），且**不能**同时带 `ref` / `out` / `in`
或默认值（`E0208: 'params' cannot combine with 'ref'/'out' or a default value`）。

`params` 与重载一起用时的优先级：

1. **normal form 优先**：单个实参且类型与 `T[]` 精确匹配时，直接当数组传，不展开。
2. 两个 `params` 重载都以 expanded form 适用时，**元素类型更具体的胜出**——
   `params string[]` 优于 `params object[]`（前者精确匹配，无需装箱）。
3. 实参类型混杂（`Join(",", 1, "x")`）不满足 `params string[]` 的适用性，回落到 `params object[]`，逐实参装箱。
4. `params` 之前可以有普通定参，定参部分按普通规则参与决议。

### `ref` / `out` / `in`

三个修饰符写在参数类型之前，调用点必须重复写出修饰符：

```z42
void Increment(ref int x) { x = x + 1; }
bool TryTake(string s, out int v) { v = s.Length; return true; }

int c = 0;
Increment(ref c);              // c == 1，callee 的写入会传回调用方
TryTake("hey", out var n);     // out var 内联声明
```

适用范围、写回的边界与已知缺口见[参数修饰符 `ref` / `out` / `in`](parameter-modifiers.md)。

## 返回值

单返回值照常写。需要**多返回值**时用元组：

```z42
(bool, int) TryParseTwo(string s) {
    return (true, 42);
}

(ok, v) = TryParseTwo("42");     // 解构：声明两个新局部 ok / v
Console.WriteLine($"{ok} {v}");  // true 42
```

> 元组**元素没有名字**：`(bool ok, int v) TryParse(...)` 这种具名元素语法不被接受。
> 解构写的是裸 `(ok, v) = expr;`——前面**不加** `var`。
> 元组的类型、赋值与限制见[元组](tuples.md)。

### 所有路径必须 `return`

非 `void` 函数的**每条路径**都必须以 `return` 或 `throw` 离开，否则报
[`E0403`](../appendix/error-codes.md)：

```z42
int Bad(int x) {
    if (x > 0) { return 1; }
}                              // ✗ E0403：x <= 0 时没有 return
```

以下形态**都算数「不会落下来」**，合法：

| 形态 | 例 |
|---|---|
| `if` / `else` 两支都退出 | `if (c) { return 1; } else { return 2; }` |
| `throw` | `throw new Exception("x");` |
| 条件恒真的循环且无 `break` | `while (true) { … }` / `for (;;) { … }` / `do { … } while (true);` |
| `switch` 有 `default` 且每臂都退出、无 `break` | `switch (x) { case 1: return 1; default: return 0; }` |
| `try` 与**每个** `catch` 都退出，或 `finally` 自己不落下来 | `try { return 1; } catch (E e) { return 2; }` |

> ⚠️ **嵌套里的 `break` 绑定到最内层的循环或 `switch`**，不影响外层：
> `while (true) { switch (x) { default: break; } }` 仍算永不落下来。
>
> 漏 `return` 报 `E0403`：否则函数编得过、零诊断，运行期返回 `null`，然后在**调用方的某个毫不相干的位置**崩成
> `VCall: expected object, got Null`。

## 重载决议

同名函数可以用参数类型和 `ref` 传递方式区分。返回类型或形参名不同不足以构成重载。候选选择、继承关系、歧义消解和参数个数诊断见[重载决议](overload-resolution.md)。

### 实例方法的静态形式：接收者作第一个实参

在类名上调一个**实例**方法时，接收者写成第一个实参——`Int32.ToString(n)` 就是这个形式：

```z42
class K {
    public int V;
    public bool Bigger(int n) { return this.V > n; }
}

K k = new K();
bool a = k.Bigger(5);        // 普通实例调用
bool b = K.Bigger(k, 5);     // 等价：静态形式，接收者作第一个实参

int n = 42;
string s = Int32.ToString(n);   // 基元包装类型上的同一个形式
```

规则：

- **实参个数必须恰好是形参数 + 1**，否则 `E1005` / `E1006`，消息会点明「takes the receiver
  as its first argument」。
- **第一个实参必须能赋给该方法所属的类型**，否则 `E0402`，消息尾标 `(receiver)`：

  ```z42
  K.Bigger("bogus", 5);   // ✗ E0402: cannot assign string to K (receiver)
  ```

- 其余实参按**形参位**逐一检查，与普通调用同一条门。

> 🔴 **有重载时这条路走不通**：`M` 在该类上有多个重载时，静态形式解析不到方法，报
> `E0401: no static method 'M' on 'K'`。这是当前实现的边界——有重载就写普通的实例调用
> `k.M(...)`。

## 局部函数

方法体内可以声明只在该方法内可见的函数，支持直接递归，也**可以捕获外层局部变量**：

```z42
int Outer() {
    int scale = 3;
    int Helper(int x) => x * scale;                       // 捕获外层 scale
    int Fact(int n) => n <= 1 ? 1 : n * Fact(n - 1);      // 直接递归
    return Helper(4) + Fact(5);                           // 12 + 120 = 132
}
```

## Lambda 与函数类型

z42 用 **`(T) -> R`** 表示函数类型（没有 `Func<>` / `Action<>` 这类泛型委托作为基础形式），
配 C# 风格的 lambda 字面量。注意函数类型用细箭头 `->`，lambda 用粗箭头 `=>`。

```z42
// 函数类型的局部变量
(int) -> int sq = (int x) => x * x;
Console.WriteLine(sq(7).ToString());        // 49

// 语句体 lambda
var step = (int x) => {
    var y = x * 2;
    return y + 1;
};

// 函数类型作为形参
int Apply(int v, (int) -> int f) { return f(v); }
Apply(5, x => x + 1);                       // 6：形参类型已知时可省略 lambda 参数类型
```

无返回值的函数类型写成 `(int) -> void`，可以作为字段 / 集合元素类型：

```z42
class EventBus {
    public List<(int) -> void> Handlers = new();
}

var bus = new EventBus();
bus.Handlers.Add((int x) => Console.WriteLine($"h {x}"));

bus.Handlers[0](9);                  // 从索引器取出的函数值可以就地调用
var h = bus.Handlers[0];             // `var` 接到的是 `(int) -> void`
h(9);
```

> 🔴 **函数类型不能当数组元素类型**：`((int) -> void)[] arr` 连声明都过不去
> （报 `E0401: undefined: arr`）。要数组就用**委托类型**写（`Action<int>[]`），
> 要 `(T) -> R` 拼写就用 `List<(int) -> void>`。

**函数类型与委托类型可以双向互赋**——`(T) -> R` 和 `Action` / `Func` / `Predicate` /
用户 `delegate` 在编译器里是**同一种类型**，赋值按**结构**（arity + 各形参 + 返回类型）判定，
不看名字：

```z42
Func<int, int> dg = (int x) => x * 2;
(int) -> int   ft = dg;      // 委托 → 函数类型
Func<int, int> back = ft;    // 函数类型 → 委托
```

**参数类型推断是有限的**：目标类型是具体函数类型时，`x => ...` 可以省略参数类型；
目标类型里还含未定的型参（例如在 `List<T>` 的泛型方法上）时必须写全，
否则形参会被当成 `T` 而报错：

```z42
var pos = list.FindAll((int x) => x > 0);   // ✓ 写出 (int x)
// list.FindAll(x => x > 0);                // ✗ E0402: operator `>` … got `T`
```

**捕获**：lambda 可以引用外层的局部变量：

```z42
int k = 10;
var add = (int x) => x + k;
Apply(5, add);                              // 15
```

> z42 的 `List<T>` 上**没有** `Map` / `Filter`，也没有 LINQ。
> 最接近的投影/筛选入口是 `FindAll` / `Find` / `Exists` / `TrueForAll` 等谓词方法。

## 泛型函数

型参、约束与推断见[泛型方法](generic-methods.md)与[泛型约束](generic-constraints.md)。

## 相关

- [命名实参](named-arguments.md)——按名字传参的完整规则
- [参数修饰符 `ref` / `out` / `in`](parameter-modifiers.md)
- [元组](tuples.md)——多返回值
- [泛型方法](generic-methods.md) / [泛型约束](generic-constraints.md)
- [委托与事件](delegates-events.md)——单播委托与多播订阅
- [实例构造器与初始化子句](constructors.md)——构造器是另一套规则
- [属性与索引器](properties-indexers.md)——`get` / `set` 访问器也是方法
