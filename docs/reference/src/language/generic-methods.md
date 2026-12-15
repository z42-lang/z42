# 泛型方法（方法级类型参数）

方法可以有**自身的类型参数**（独立于所在类的类型参数），在调用点用 `Foo<Type>(args)` 显式指定，
方法体内可对这些类型参数做 `typeof(T)`、`new T()`、`default(T)`：

```z42
Type Of<T>()      { return typeof(T); }     // T 的具体运行期句柄
T    Zero<T>()    { return default(T); }    // T 的零值（引用→null / 值→0/false）
object New<T>()   { return new T(); }        // 反射构造一个 T 实例

class Reflector {
    public static T Deserialize<T>(string json) { /* … typeof(T) 驱动 … */ }
}

var t = Of<Point>();              // typeof(Point) —— 真句柄，可 .GetFields() 枚举
var z = Zero<int>();              // 0
var p = New<Point>();             // new Point()
```

自由函数与静态/实例方法都支持。通过接口调用泛型方法时，跨包也能显式传入或推断方法类型实参，并检查声明上的 `where` 约束。

## 与类级泛型的关系

[类级类型参数](generic-types.md)（`class Box<T>`）与方法级类型参数是**两套独立作用域**。方法体内一个类型名同时可能是
类形参或方法形参时，**方法级优先**（就近作用域）：

```z42
class Box<T> {
    U Convert<U>(T input) {   // T = 类形参，U = 方法形参
        var tu = typeof(U);   // 方法级：读 frame.method_type_args → 具体类型
        var tz = default(T);  // 类级：读实例 type_args → 具体零值
        var tt = typeof(T);   // 类级：同样读实例 type_args → 具体类型
        …
    }
}
```

### 类级型参的具化以**实例**为载体

方法级型参的实参随调用传入（帧槽），类级型参的实参**跟着实例走**（每个对象自己的
`type_args`，由 `ObjNew` 在构造时填）。两级都能具化，但类级的前提是**手上有那个实例**：

```z42
class Box<T> {
    public string full()  { return typeof(T).FullName; }
    public bool   isInt() { return typeof(T) == typeof(int); }
}
new Box<int>().full()    // → "Std.Int32"
new Box<int>().isInt()   // → true
```

在 `class Derived : Box<int>` 的实例上调用基类方法时，运行时沿继承链解析 `Box` 的类型实参。
此时 `typeof(T).FullName` 是 `"Std.Int32"`，`default(T)` 是 `0`。派生类自身的类型实参与基类的类型实参分别解析。

静态方法缺少接收者实例，类级 `typeof(T).FullName` 返回占位名 `"T"`，`default(T)` 返回 `null`。
静态方法需要具化类型实参时，可以改用方法级类型参数，例如 `Convert<U>()`。

类级 `typeof(T)` 与类级 `default(T)` 共用运行期类型实参解析逻辑（具体实现机制属内部细节，本参考页不展开）。

## `<` 的歧义消解

`名<...>(` 既可能是泛型调用的类型实参、也可能是小于比较（`a < b > c`）。parser 用**有限前瞻 +
零副作用回滚**：`名<` 后尝试解析「类型列表 `>`」且其后紧跟 `(` → 判为泛型调用；否则回退为比较。

```z42
bool r = a < b && b > c;   // 两个比较，不是泛型调用
int  g = Id<int>(x);       // 泛型调用
```

## 调用结果的类型

调用的静态类型 = 声明的返回类型**按类型实参代换**后的类型。显式写出 `<...>` 与省略（从实参推断）一致：

```z42
T Id<T>(T x) { return x; }
T[] Pair<T>(T a, T b) { T[] r = new T[2]; r[0] = a; r[1] = b; return r; }

int a = Id(3) + 1;              // Id(3) 的类型是 int
int b = Id<int>(3) + 1;
string s = Id(3);               // ❌ E0402：int 不能赋给 string
Vec2 v = Id(p);                 // 值 struct：拿到的是副本，改 v 不影响 p
Vec2[] ps = Pair<Vec2>(p, q);   // 组合返回（T[] / List<T> / Func<T> …）同样代换
```

推断可以**穿过接口实现**：形参是 `IVisitor<R>`、实参是实现了 `IVisitor<int>` 的类时，推出 `R = int`。

```z42
interface IVisitor<R> { R VisitLit(Lit n); }
abstract class Node { public abstract R Accept<R>(IVisitor<R> v); }
class Eval : IVisitor<int> { public int VisitLit(Lit n) { return n.V; } }

int total = node.Accept(new Eval()) + 1;   // Accept(...) 的类型是 int
```

## 显式类型实参与重载

同名方法既有非泛型重载、又有泛型重载时，写出 `<…>` 的调用只在**恰好声明这么多个类型形参**的重载里选：
非泛型重载、类型形参个数不同的泛型重载都不参与。留下的重载把类型形参换成写出的类型实参，再按普通的重载规则
（实参个数、默认值、命名实参、类型匹配、择优）选一个。实例方法、静态方法、自由函数、继承来的方法、
另一个包里声明的方法都一样：

```z42
class Command {
    public void AddOption(Option option) { … }
    public CliOption<T> AddOption<T>(string name, T defaultValue, string help = "") { … }
}
class Build : Command {
    public Build() {
        this.AddOption<string>("os", "", help: "target os");   // AddOption<T>，T = string
        this.AddOption(new Option("verbose"));                 // 不写 <…>：AddOption(Option)
    }
}

string F(int x)  { return "plain"; }
string F<T>(T x) { return "generic"; }
F<int>(1);   // "generic"：写了 <int>，F(int) 不是候选
F(1);        // "plain"
```

没有任何重载声明这么多个类型形参时报 `E0446`。

⚠️ 反过来，同名有多个重载时，**不写 `<…>` 的调用目前选不中泛型重载**（`F("s")` 报 `E0401`，类型实参推断
只在同名只有一个候选时进行）——要调用泛型重载就写出类型实参：`F<string>("s")`。

## 校验

- **arity**：类型实参数必须等于方法声明的类型形参数，否则 `E0446`（有多个同名重载时，是「没有一个重载
  声明这么多个类型形参」）。
- **where 约束**：方法的 `where` 子句在调用点校验（复用 `ConstraintChecker`，与类级同规则）。

## 推断与类型参数转发

省略类型实参时，编译器从调用实参推断，再检查约束并确定返回类型。例如 `Map(nums, n => n*n)` 可以先从集合得到元素类型，再用它检查 Lambda 的参数。类型信息不足时，显式写出类型实参，见[类型推断](inference.md)。

方法可以把自己的类型参数传给另一个泛型方法，也可以把它放进泛型实参内部。

```z42
using Std.Collections;

Type Actual<T>() { return typeof(T); }
Type Nested<T>() { return Actual<List<T>>(); }

void Main() {
    Assert.Equal(typeof(List<int>), Nested<int>());
    Assert.Equal(typeof(List<string>), Nested<string>());
}
```

这里每次调用都按当前 `T` 构造 `List<T>`，不会沿用上一次的元素类型。

## 反射式调用（MakeGenericMethod + Invoke）

> 直接调用在**编译期**把类型实参编进 `CallGeneric` 指令；反射式调用让
> 类型实参在**运行期**经 `MethodInfo` 绑定后再调用，路径不同但**复用直接调用的帧槽物化**。参照 C#
> `System.Reflection.MethodInfo.{IsGenericMethod, GetGenericArguments, MakeGenericMethod}`。

```z42
using Std.Reflection;

class Reflector { public static string TypeName<T>() { return typeof(T).Name; } }

MethodInfo def  = /* 从 typeof(Reflector).GetMethods() 取到的 "TypeName" */;
Assert.True(def.IsGenericMethod);
Assert.True(def.IsGenericMethodDefinition);          // 未绑定的定义态
Type[] tp = def.GetGenericArguments();               // 定义态 → 类型形参占位 [T]

MethodInfo made = def.MakeGenericMethod(typeof(Box));// 绑定 → 构造态
Assert.Equal(false, made.IsGenericMethodDefinition);
object r = made.Invoke(null, new object[]{});        // == 直接调用 Reflector.TypeName<Box>()
```

### 数据流（复用帧槽）

```mermaid
flowchart LR
  A["MethodInfo 定义态<br/>__typeParamNames=['T']"] -->|"MakeGenericMethod(typeof(Box))"| B["MethodInfo 构造态<br/>__typeArgs=[typeof(Box)]"]
  B -->|"Invoke(obj, args)"| C["读 __typeArgs → FQ 名 ['…Box']"]
  C -->|"exec_function_with_type_args"| D["Frame.method_type_args = ['…Box']"]
  D --> E["方法体 opcode 物化<br/>typeof(T)/new T()/default(T)"]
```

- **构造态无独立子类型**（参 C#）：`MakeGenericMethod` 返回同为 `MethodInfo` 的对象，只是多带隐藏
  `__typeArgs`（`Std.Type[]`），并翻转 `IsGenericMethodDefinition=false`。
- **元数据来源无格式 bump**：方法级类型形参名早已由 zbc SIGS 段的 `tpCount` 槽承载
  ，`ZbcWriter` 填真实值——非泛型方法 `tpCount=0` 逐字节不变，
  reader 全链路（z42 + Rust）早已就绪。反射侧经 `Function.type_params()` → `build_method_info`
  露出 `IsGenericMethod` + `__typeParamNames`。
- **Invoke 线程**：`builtin_method_invoke` 读 `__typeArgs` 的每个 `Type` 取其 FQ 名，经
  `exec_function_with_type_args` 填入 callee `frame.method_type_args`（直接调用用的同一个槽）→ 方法体
  `MethodTypeArg`/`MethodDefault` opcode 物化，与直接调用**逐点一致**。空切片（非泛型/定义态）→
  与非泛型 Invoke byte-identical。
- **arity 校验**：`MakeGenericMethod` 在 native 层校验（非泛型 / 实参数 ≠ 类型形参数 → 可 catch 的
  `Std.Exception`）。反射式 `where` 约束校验留 Deferred（直接调用有编译期约束校验）。

## 构造函数反射（MethodBase / ConstructorInfo）

> 反射类型层级对齐 C# `MemberInfo → MethodBase → {MethodInfo,
> ConstructorInfo}`。`ConstructorInfo.Invoke(args)` 提供**带参构造**（`Activator.CreateInstance`
> 只无参、且不跑构造函数）。

```z42
ConstructorInfo[] ctors = typeof(Point).GetConstructors();
ConstructorInfo two = /* GetParameters().Length == 2 的那个 */;
object p = two.Invoke(new object[]{ 3, 4 });         // 分配 + 跑 ctor + 返回初始化实例
```

- **层级**：`MethodBase : MemberInfo` 承载 `IsStatic` 和 `GetParameters()`；
  `MethodInfo` 与 `ConstructorInfo` 各自继承并各带 `Invoke`（语义不同：方法调用 vs 建实例）。
- **枚举靠 `func_index` 而非 `own_methods`**（**关键坑**）：构造函数是命名为
  `<ClassFQN>.<SimpleName>[$N]` 的普通函数，**单个非重载 ctor 不进 `own_methods`/vtable**（只重载
  ctor 才进）。故 `__type_constructors` 扫 `module.func_index` 键，取 `<ClassFQN>.` 前缀后、首个
  `$` 前的段等于类简名者；按 func-index 去重（bare + mangled 别名）+ 按键排序（确定序）。
- **`ConstructorInfo.Invoke(args)` = 带参构造**：解析类 → 默认字段分配（同 `__activator_create`）→
  以新对象为 reg0 + args 跑 ctor 函数 → 返回对象。arity 错 / ctor 体内 throw 均走 catchable 通道。
  `Activator.CreateInstance(Type)` 保持无参快路径不变。
- **Deferred**：`GetConstructor(Type[])` 按参数类型的重载解析（调用方用 `GetConstructors()` +
  `GetParameters()` 自选）。
