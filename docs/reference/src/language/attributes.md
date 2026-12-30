# 自定义 Attribute 与反射

attribute 是**用户自定义的元数据注解**：贴在声明上，运行期经反射读回**活实例**。
语法取自 C#，但修掉了 C# 的几处长期缺陷（见下「对 C# 的改进」）。

## 定义与应用

attribute 是一个继承 `Std.Attribute` 的普通类，**类名必须以 `Attribute` 结尾**，
应用时**剥去后缀**——类 `RouteAttribute` 写作 `[Route]`：

```z42
using Std;
using Std.Reflection;

class RouteAttribute : Attribute {
    public string Path;
    public string Method;
    // 全部状态走构造器（命名实参 + 默认值）——单一初始化路径
    public RouteAttribute(string path, string method = "GET") {
        this.Path = path;
        this.Method = method;
    }
}

[Route("/users", method: "POST")]
class UsersController { }

void Demo() {
    Type t = typeof(UsersController);

    // 全部 attribute：活实例，按应用顺序
    Attribute[] all = t.GetAttributes();   // [ RouteAttribute 实例 ]

    // 按类型单查（不存在返回 null）——反射用**真实类名**（带后缀）
    RouteAttribute r = (RouteAttribute) t.GetAttribute(typeof(RouteAttribute));
    Console.WriteLine(r.Path);     // "/users"
    Console.WriteLine(r.Method);   // "POST"

}
```

规则：

- attribute 的实参限**编译期常量**，违规报
  [`E0500`](../appendix/error-codes.md)。允许的形式恰好这些：

  | 形式 | 例 |
  |---|---|
  | 字面量 | `"/users"` / `42` / `-1` / `true` / `'x'` / `null` |
  | 常量表达式（操作数递归满足即可）| `1 + 2 * 3` / `"a" + "b"` / `1 << 4` / `!false` |
  | enum 成员 | `Color.Green` |
  | `const` 字段（限定名，或同类内的裸名）| `K.MAX` / `MAX` / `K.MAX + 1` |
  | `typeof(T)` | `typeof(UserService)` |
  | [`methodof(X.M(..))`](methodof.md) | `methodof(Api.Get(string))` |
  | [`fieldof(X.F)`](fieldof.md) / [`propertyof(X.P)`](fieldof.md) | `fieldof(Row.Total)` / `propertyof(Row.Title)` |
  | 以上元素构成的数组 | `new string[]{ "a", "b" }` / `new Type[]{ typeof(int) }` |

  拒掉的是**依赖运行期状态**的写法——方法调用（`K.Make()`）、可变静态字段（`K.Mutable`）、
  `new` 出来的对象、lambda。理由不只是「元数据该是常量」：attribute 实例由编译器合成的工厂
  产出。限制实参为编译期常量，使每次查询使用相同的构造参数。
- 应用位剥后缀：`[Route]` 被展开成 `RouteAttribute` 去解析。缺后缀的 `: Attribute` 类
  （`class Route : Attribute`）报
  `E0444: attribute class 'Route' must end with 'Attribute' suffix`。
- 反射查询用**真实类名**（`typeof(RouteAttribute)`）。`GetAttribute(Type)` 按实例的运行期类型
  精确比较，包含泛型实参和程序集归属。

### 泛型 attribute

attribute 类可以是泛型的，应用时写类型实参（剥后缀规则不变）：

```z42
class ExpectsAttribute<T> : Attribute {
    public Type Expected() { return typeof(T); }
}

class PairAttribute<K, V> : Attribute { }

[Expects<InvalidOperationException>]
[Pair<string, List<int>>]
class Holder { }

void Demo() {
    Attribute[] all = typeof(Holder).GetAttributes();
    ExpectsAttribute<InvalidOperationException> e = all[0] as ExpectsAttribute<InvalidOperationException>;
    Console.WriteLine(e.Expected().Name);   // "InvalidOperationException"
}
```

- 类型实参可以是任意类型表达式（多个实参、嵌套泛型）；读回的是**真正的实例化**，类里的
  `typeof(T)` 给出应用时写的类型。
- 类型实参解析不到、个数与类声明不符，按普通 `new` 的规则在**应用处**报错。

## 可以贴在哪、怎么读回来

各类反射成员从 `MemberInfo` 继承查询 API。

| 载体 | 取全部 | 按类型单查 | 贴法 |
|---|---|---|---|
| `Std.Type` | `GetAttributes() : Attribute[]` | `GetAttribute(Type) : Attribute?` | `[X] class C { }` |
| `MethodInfo` | 同上 | 同上 | `[X] public void M() { }`（类的方法；顶层函数见下）|
| `ConstructorInfo` | 同上 | 同上 | `[X] public C() { }` |
| `FieldInfo` | 同上 | 同上 | `[X] public int f;`（实例 + 静态）|
| `ParameterInfo` | 同上 | 同上 | `void M([X] int p)` |
| `PropertyInfo` | 同上 | 同上 | `[X] public int P { get; set; }` |

`GetAttributes()` 为当次查询构造一批活实例。修改返回的数组或实例只影响当次结果。
`GetAttribute(Type)` 按运行时类型身份筛选应用记录，构造第一个匹配项。无匹配时返回 null。
所选构造函数抛出的异常会传播给调用方。旧包若缺少泛型应用的类型实参，查询会在同一泛型定义的
候选中构造实例来核对实参。

```z42
Type t = typeof(Service);
foreach (MethodInfo m in t.GetMethods()) {
    if (m.Name == "List") {
        Attribute[] attrs = m.GetAttributes();
        DocAttribute d = (DocAttribute) m.GetAttribute(typeof(DocAttribute));
        ParameterInfo[] ps = m.GetParameters();
        Attribute[] pa = ps[0].GetAttributes();
    }
}
foreach (FieldInfo f in t.GetFields())     { f.GetAttributes(); }
foreach (PropertyInfo p in t.GetProperties()) { p.GetAttributes(); }
```

自动属性和计算属性都可通过 `PropertyInfo.GetAttributes()` 或 `GetAttribute(Type)`
读取声明上的特性。查询不执行访问器。没有标注时，前者返回空数组，后者返回 `null`。

> 顶层（自由）函数上的 attribute 经 [`Assembly.GetFunctions()`](../stdlib/core.Assembly.md)
> 读回：它列出一个包的自由函数（`MethodInfo`），可在其上调用 `GetAttributes()` 和 `Invoke`。
> [`methodof`](methodof.md) 语法上强制带 owner 类型，拿不到自由函数。

## 读取构造器元数据

`GetAttributesData()` 按应用顺序返回 `AttributeData[]`。它读取包中记录的构造器和实参，
适用于隔离程序集。构造器参数采用绑定后的参数顺序，包含命名实参和补齐的默认值。
标量保存其值，数组保存元素，类型和成员引用保存限定名。
旧包只提供 attribute 类型名，`ConstructorArguments` 返回 null。
无法静态还原的实参以 `AttributeArgumentKind.Unavailable` 表示。

## 对 C# 的改进

| # | C# 的问题 | z42 |
|---|---|---|
| 1 | `Attribute` 后缀**可选** + 双拼法（`[Foo]` 与 `[FooAttribute]` 都行，无后缀类也合法）| **后缀强制、单拼法**：类名必须 `*Attribute`（否则 `E0444`），应用只接受剥后缀的 `[Foo]` |
| 2 | 双初始化路径（positional → ctor，named → 公开字段直写）| **单一构造器路径**：全部实参走 ctor，复用命名实参 + 默认值 |
| 5 | `AttributeUsage` 是自循环的元属性 + 反直觉默认值 | **暂不提供**；将来做成一等声明子句，不做元属性 |

**刻意保留的 C# 约束**：实参限编译期常量（安全 + 「attribute 是数据不是行为」的心智模型，见上；z42 在此之上多收了 member-of 家族：`methodof` / `fieldof` / `propertyof`）；
attribute 是被动的——它只是数据，不会主动改写被注解的声明。

**暂未提供**：`AttributeUsage` 式的 target / 重复性限制（attribute 可以贴在任何支持的位置）；
`GetAttribute<T>()` 泛型糖（用 `GetAttribute(typeof(T))`）。

## 局部抑制诊断：`#suppress` / `[Suppress]`

关闭某条诊断规则，对应 C# 的 `#pragma warning disable/restore` 与 `[SuppressMessage]`。
两者都是**纯编译期**的，不写进产物：

```z42
#suppress Z9002 "这段是生成代码"       // 区间起
try { risky(); } catch (Error e) { }   // 此处 Z9002 被抑制
#restore Z9002                          // 区间止（省略则延伸到文件尾）

[Suppress("Z9002")] void Hot() { }      // 声明级：Hot 及其内部抑制 Z9002
```

- `#suppress <Id> ["reason"]` / `#restore <Id>` 按**源码区间**生效，规则 Id **精确匹配、无通配**
  （通配与项目级 severity 覆盖归 `z42.toml` 的 `[lints]` 段，不在本页）。
- `[Suppress("<Id>", "reason")]` 按**声明子树**生效，比区间精确。
- `Suppress` 是保留名，不能再定义同名的自定义 attribute 类。

## 控制内联与优化：`[MethodImpl]`

对应 C# 的 `[MethodImpl(MethodImplOptions...)]`，只贴在有体的方法上：

```z42
[MethodImpl(MethodImplOptions.AggressiveInlining)]
int FastMix(int a, int b) { return (a ^ b) + (a << 3); }

[MethodImpl(MethodImplOptions.NoInlining)]
int Slow(int x) { return x * x; }

[MethodImpl(MethodImplOptions.NoInlining | MethodImplOptions.NoOptimization)]
object Keep(object v) { return v; }
```

- `AggressiveInlining`：向编译器提示放宽该方法的内联尺寸与调用方内联预算上限，适用于超过默认内联阈值但位于热路径上的有体方法。
- `NoInlining`：调用方把它当黑盒——不内联，也不当纯函数，所以重复调用不会被合并、循环里的调用不会被提出循环。
- `NoOptimization`：它自己的函数体原样编译，不做任何 IR 优化，也不把别的函数内联进来。
- 选项可用 `|` 组合（如 `NoInlining | NoOptimization`），但 `NoInlining` 与 `AggressiveInlining` 互斥，同时指定会报 `E0918`；这是编译器内建词表，不需要 `using`。写成别的选项、多给参数、贴在没有体的声明上都报 `E0918`。
- `MethodImpl` 是保留名，不能再定义同名的自定义 attribute 类。

## 强制词法作用域释放：`[MustDispose]`

贴在实现 `IDisposable` 的 `class` 或 `struct` 上，强制消费方只能通过 [`using` 语句](using-statement.md#强制词法释放mustdispose)接管其实例（允许工厂方法直接 `return` 新建实例）：

```z42
[MustDispose]
public sealed class LeaseGuard : IDisposable {
    public void Dispose() { ... }
}
```

- 不接受实参或类型实参，且只能贴在 `class` / `struct` 上，违规报 [`E0512`](../appendix/error-codes.md)。
- 任何裸丢弃、非 `using` 变量绑定、存入字段 / 容器 / 泛型实参、传参、擦除转型或闭包捕获均报 [`E0513`](../appendix/error-codes.md)。
- `MustDispose` 是编译器内建指令名，不需要 `using`，也不合成运行期反射实例。

## 控制内存布局：`[StructLayout]` 与 `[FieldOffset]`

贴在 `struct` 或非静态 `class` 上，控制该类型本层直接实例字段（含自动属性后备存储）在内存中的字节排布：

```z42
using Std.Runtime.InteropServices;

[StructLayout(LayoutKind.Sequential, Pack = 1)]
public struct PackedHeader {
    public byte Tag;
    public int Length;    // 偏移 1，总大小 5
}

[StructLayout(LayoutKind.CUnion)]
public struct ScalarBits {
    public long I64;      // 偏移 0
    public double F64;    // 偏移 0
    public int Lo32;      // 偏移 0
}

[StructLayout(LayoutKind.Explicit, Size = 16, Align = 16)]
public struct PacketSlot {
    [FieldOffset(0)] public int Kind;
    [FieldOffset(4)] public int Flags;
    [FieldOffset(8)] public double Value;
}
```

### 布局种类（`Std.Runtime.InteropServices.LayoutKind`）

| 枚举项 | 排布规则 | 默认适用载体 |
|---|---|---|
| `LayoutKind.Sequential` | 按字段声明顺序依次排布，遵循字段自然对齐（或 `Pack` 上限） | `struct` 默认 |
| `LayoutKind.Auto` | 按对齐降序（`64 -> 32 -> 16 -> 8 -> 4 -> 2 -> 1`）重排，同对齐档保持声明序以消除填充空洞 | 非静态 `class` 默认 |
| `LayoutKind.CUnion` | C `union` 排布：本层所有直接实例字段起始偏移均为 `0`，总大小取最大字段尺寸按类型对齐取整 | 需显式标注 |
| `LayoutKind.Explicit` | 显式偏移排布：本层每个直接实例字段（及自动属性）均须标注 `[FieldOffset(n)]`（`n >= 0`） | 需显式标注 |

### 命名参数与约束

- `Pack`：字段对齐上限，允许 `{0, 1, 2, 4, 8, 16}`（`0` 表示不限制，使用字段自然对齐）。
- `Align`：类型整体最小对齐要求，允许 `0` 或 `1..=64` 之间的 2 的幂（最终对齐取 `max(自然/Pack 对齐, Align)`）。
- `Size`：类型本层的最小字节总大小（`>= 0`）。若 `Size > 0`，当 `Size` 小于字段排布所需的自然字节数时报 [`E0922`](../appendix/error-codes.md)；对无字段的 `struct` 指定 `Size > 0` 可声明固定字节宽度的不透明块。
- **继承与分层**：`class` 的布局控制作用于本类新增的直接实例字段层；派生类的字段层接在基类布局之后（基类段按 8 字节边界向上取整后叠加派生类本层偏移）。
- **GC 类型安全**：`LayoutKind.CUnion` 与 `LayoutKind.Explicit` 不可用于泛型类型；`CUnion` 的本层直接字段不得包含托管引用类型或内含引用的嵌套 `struct`；`Explicit` 允许非托管值字段任意重叠，也允许包含托管引用字段，但每个托管引用槽位必须按 8 字节对齐且不得与任何其他字段重叠；含托管引用或类型参数的类型不得指定非零 `Pack < 8`（违者均报 [`E0922`](../appendix/error-codes.md)）。
- **错误码**：指令落点、参数名称或常量取值非法、`[FieldOffset]` 与 `LayoutKind.Explicit` 不配对或重复标注（含 `partial` 多分片）报 [`E0921`](../appendix/error-codes.md)；违反引用重叠/对齐禁令、`Pack < 8` 约束或 `Size` 尺寸/对齐倍数约束报 [`E0922`](../appendix/error-codes.md)。
- `StructLayout` 与 `FieldOffset` 是编译器内建指令名，不需要为特性名本身写 `using`（首参写 `LayoutKind.*`，可带或不带 `Std.Runtime.InteropServices.` 限定前缀）。

### 双平面类与堆外 `extern` 字段

非静态、非泛型的 `class` 可声明 `extern` 实例字段，将类划分为正交的**托管对象平面**（普通字段，由 GC 追踪）与**堆外原生平面**（`extern` 字段，映射堆外原生内存或只读 `mmap` 区）：

```z42
using Std.Runtime.InteropServices;

[StructLayout(LayoutKind.Sequential)]
public class NativeHeader {
    public extern uint KindAndFlags; // 相对堆外首地址偏移 +0
    public extern uint NameOff;      // +4
    public extern uint NameLen;      // +8
    public string CachedName;        // 托管平面普通字段
}
```

- **原生平面排布**：含 `extern` 字段的类默认按 `LayoutKind.Sequential` 排布其 `extern` 字段（亦支持 `CUnion` / `Explicit` / `Pack` / `Align` / `Size`，不可显式指定 `LayoutKind.Auto`）。派生类复⽤基类的堆外首地址，新增 `extern` 字段从基类原生平面总大小处续排。
- **句柄绑定与访问检查**：通过 `NativeMarshal.SetHandle(obj, ptr)` / `GetHandle(obj)` / `HasHandle(obj)` / `NativeSizeOf(typeof(T))` 绑定与查询堆外首地址；解引用未绑定（`IntPtr.Zero`）对象的 `extern` 字段自动抛出 `NullReferenceException`。
- **原生指针类型**：`IntPtr`（别名 `nint`）与 `UIntPtr`（别名 `nuint`）表示堆外原生地址（在结构体与原生平面中固定按 8 字节宽度与对齐排布）；`Ptr<T>` 提供类型化堆外指针索引与字段访问（要求 `T` 为非 `LayoutKind.Auto` 的非托管值类型）。
- **安全约束与诊断**：`extern` 字段不得声明在 `struct` / `static class` / 泛型类上，不得带 `static` / `const` 或初始化器，且字段类型必须为不含托管引用的非托管值类型；违规均报 [`E0923`](../appendix/error-codes.md)。

## 编译期 caller 宏

对齐 C# 的 `[CallerMemberName]` / `[CallerLineNumber]` / `[CallerFilePath]`——四个内建的编译期宏，
**只能用作可选参数的默认值**；调用点省略该实参时，编译器注入**调用方的**上下文：

```z42
class Log {
    public static void info(string msg,
                            string member = caller_member!(),   // 调用方的 enclosing 成员名
                            int    line   = caller_line!(),     // 调用点行号
                            string file   = caller_file!(),     // 调用点源文件
                            string mod    = module_path!()) {   // 调用点命名空间
        Console.WriteLine(msg + " @" + member + ":" + line.ToString());
    }
}

void run() {
    Log.info("hello");                 // member="run"、line=本行、file=本文件、mod=本命名空间
    Log.info("bye", "customCaller");   // 显式实参覆盖对应的 caller 默认值
}
```

- 写法是 `name!()`。**只有这四个宏名合法，且只合法于参数默认值位**。宏名写错 / 参数类型不符
  （`member`、`file`、`mod` 须 `string`，`line` 须 `int`）/ 用在普通表达式位 → `E0450`。
- **跨包也按调用点注入**：调用一个别的包里的方法时注入的是**你这边**的上下文，不是库定义处的。
- 反射里 caller 参数的 `ParameterInfo.DefaultValue` 是 `null`——它没有固定值，值由调用点决定。
- 目前只做**单层**注入；没有 Rust `[track_caller]` 那样的多层传播。

另一个编译期宏 `available!(...)` 的合法位置相反（只能用在普通表达式位），见
[`available!()` 符号可用性探测](available-macro.md)。

## 相关

- [`[Record]` 与主构造器](record-attribute.md)——编译器内建 attribute 的一例
- [`[Forward]`（成员转发）](member-forwarding.md)
- [`available!()` 符号可用性探测](available-macro.md)
- [错误码表](../appendix/error-codes.md)——`E0444` / `E0450` 等的完整条目
