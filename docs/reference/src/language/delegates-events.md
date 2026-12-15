# 委托与事件

## 1. 委托与订阅类型

z42 把"可调用值"拆成**两类互不混淆的类型**：

- **单播** —— `delegate` 关键字声明的类型（`Action` / `Func` / `Predicate` 及用户自定义），
  一个实例最多持 **1 个** handler；
- **多播** —— stdlib 的 `MulticastAction<T>` / `MulticastFunc<TArg, TResult>` /
  `MulticastPredicate<T>` 三个 sealed class，一次注册 **N 个** handler。

发布者可以用委托字段保存一个可选回调，或用多播对象管理订阅。公开订阅接口可以只暴露
订阅方法，把调用权限留在发布者内部。

## 2. 单播：`delegate` 类型

### 2.1 stdlib 类型

```z42
namespace Std;

public delegate void Action();
public delegate void Action<T>(T arg);
public delegate void Action<T1, T2>(T1 a, T2 b);
public delegate void Action<T1, T2, T3>(T1 a, T2 b, T3 c);
public delegate void Action<T1, T2, T3, T4>(T1 a, T2 b, T3 c, T4 d);

public delegate R Func<R>();
public delegate R Func<T, R>(T arg);
public delegate R Func<T1, T2, R>(T1 a, T2 b);
public delegate R Func<T1, T2, T3, R>(T1 a, T2 b, T3 c);
public delegate R Func<T1, T2, T3, T4, R>(T1 a, T2 b, T3 c, T4 d);

public delegate bool Predicate<T>(T arg);
```

**arity 覆盖 0–4**（`Predicate` 覆盖 1–4 参，返回恒 `bool`）。C# 的 `Action<T1..T16>` / `Func<T1..T16, R>`
在 z42 **不存在**——实测 examples / tests 里 5+ 元 callable 为 0 个，超出 4 元请自己写
一个具名 `delegate`。

### 2.2 语义

| 项 | 行为 |
|----|------|
| 持有量 | 一个实例持 0 或 1 个 handler（target + method）|
| 实参个数 | **校验**：多传报 E1006、少传报 E1005（`f(args)` 与 `f.Invoke(args)` 同一条）。实参**类型**也查（E0402）。**`delegate` 形参不能写默认值**：委托类型只记参数类型，调用点走间接调用、没有可选参数这一层 ⇒ 默认值永远落不下来，故在**声明处**报错（E0402），而不是让调用点收到一个看起来矛盾的 E1005 |
| 调用 | `f(arg)` 等价 `f.Invoke(arg)`。**委托类型的字段 / 属性可以直接调用**：`obj.F(arg)`、`C.S(arg)`（静态）等价于先读出成员再调用这个委托值，参数个数与类型照委托签名检查；类上同名**方法优先**，静态性要对得上（经实例调静态字段仍报 E0401）。`.Invoke` 脱糖成与括号调用同一个间接调用。调用路之外，委托值上可读族基类 `Std.Delegate` 的属性（见 §2.6）；其余成员名报 E0401 |
| null | 调用 null delegate 抛 `Std.NullReferenceException`（可 `catch`，两个后端一致）。**触发前仍应查空**：`var h = X; if (h != null) { h.Invoke(args); }`（委托字段默认就是 null；靠异常发现「没人订阅」不是好写法）。⚠️ `?.Invoke()` **已不可用**——`?.` 已移除（E0480）|
| 方法组转换 | **自由函数** `Action<int> a = SomeMethod;`、**实例方法** `obj.Method` 与**类静态方法** `C.F`（含全限定 `Ns.C.F` 与类内裸名 `F`，沿基类链按声明类取）都编译期合成 delegate 值。**重载的按目标消解三族同规**：自由函数 / 实例 / 静态方法组在有目标委托类型的写法位（声明 / 赋值 / return / 初始化器）都按签名精确选中，无匹配报 E0477、见 [§2.5](#25-重载自由函数取引用按目标委托消解)；无目标写法（`var f = …`）静态报 E0425、实例绑 primary。**实参位**同样延迟消解（feat/method-group-arg-deferral：`Run(obj.M)` / `Run(C.F)` 按形参委托签名选中；复杂 receiver 表达式与基类链上的重载保持急切绑定）。经派生类名取基类静态方法引用与调用路同口径拒绝（E0401 点名声明类）|
| Lambda 转换 | `Func<int,int> f = x => x*2;` |
| 目标何时解析 | **创建 delegate 值时**（lambda、方法组转换求值的那一刻），不是第一次调用时。目标函数所在的包在这时加载；目标找不到（例如运行时缺了它所在的依赖包）就在**创建处**抛 `Std.MissingSymbolException`（可 `catch`），之后的调用不再查找名字 |
| 名字查找 | 用户 `delegate` 的身份是全限定名：两个命名空间里的同名 `delegate` 是两个类型，各用各的签名。写短名按[命名空间规则](namespaces.md)找（外围 → `using` → prelude），找不到报 `E0436`。**依赖包导出的 `public delegate` 同样可用**（`using` 它的命名空间后当类型写：局部 / 形参 / 字段，lambda 与方法组都能转进去）|
| `+=` / `-=` | 委托值上的 `f += g` 和 `f -= g` 报 E0402。多个处理器通过多播对象的 `Subscribe` 和 `Unsubscribe` 管理。 |

### 2.5 重载自由函数取引用：按目标委托消解

自由函数可以重载（同名不同参数类型）。把一个**重载**自由函数当值取引用时，编译器按**目标委托
类型**在候选间精确选中——目标存在于赋值、变量声明、`return`、字段/属性初始化器、以及**调用实参**位：

```z42
int  Parse(string s);
long Parse(string s, int radix);

Func<string, int>       f = Parse;          // 选 int Parse(string)
Func<string, int, long> g = Parse;          // 选 long Parse(string, int)
xs.Reduce(Parse);                           // 实参位：按形参委托签名选中
```

消解语义是 **精确全签名匹配**（形参类型逐位 + 返回类型都要与委托相等）——z42 委托无协变/逆变，
唯一能当某委托的重载就是签名与它完全相等的那个。因此：

- **无目标委托类型**（`var f = Parse;`、把重载函数用在纯表达式位）→ 无从消解，报 **E0425**，
  诊断提示「赋给目标委托类型的变量/参数以消歧」。
- **目标存在但没有重载与之精确匹配**（如 `Func<string, bool> b = Parse;`）→ 报 **E0477**，
  列出该名字下全部候选签名。

> **单播 vs 多播**：本消解只发生在取引用（方法组转换）那一步，与委托是单播还是多播无关——
> `MulticastAction<T>.Subscribe(Handler)` 的 `Handler` 实参同样按 `Action<T>` 形参签名消解。

> **实例/静态方法组** `obj.M` / `T.M`（`M` 有重载）取引用的按目标消解已支持（2026-11
> feat/method-group-target-typed）：与自由函数同一条 `BindWithTarget` 精确匹配，选中重载经
> mangle 键定向派发（实例 thunk 的 VCall 名 / 静态的 LoadFn 目标）。实参位经
> feat/method-group-arg-deferral 同样延迟消解；剩余收窄：复杂 receiver 表达式
>（`arr[i].M` / `this.x.M` 等）与基类链上声明的重载保持急切绑定（先赋带类型局部再传）。

### 2.3 嵌套 delegate

delegate 可以声明在 class 内部，与 C# 一致：

```z42
public class Btn {
    public delegate void OnClick(int x);
    public delegate int  Compute(int a, int b);
}
```

**外部引用用 dotted-path**：

```z42
public class Listener { public Btn.OnClick handler; }

Btn.OnClick MakePrinter() { return (int x) => Console.WriteLine(x); }
void Run(Btn.OnClick h, int v) { h(v); }
```

> **限制**：嵌套 delegate 在类内部**不能**用裸名（`OnClick handler;`）引用——嵌套类型
> 被展平成 `Outer+Inner`，裸名解析不到。类内外一律写 `Btn.OnClick`。

### 2.4 delegate 值的引用相等

`Std.Delegate.ReferenceEquals(a, b)` 判两个 delegate 值是否指向同一 target + method。
`MulticastAction.Unsubscribe(handler)` 使用这项身份比较。

### 2.6 族基类 `Std.Delegate`

所有委托类型（`Action<T>` / `Func<..>` / `Predicate<T>` / 用户 `delegate` / `(T) -> R`）
共享一个族基类 `Std.Delegate`，对标 C# 的 `System.Delegate`——但**值表示不变**：委托在
运行时仍是函数值，基类只提供族公共接口，不引入堆对象形态（多播仍是独立的
`Multicast*` 类型）。

```z42
namespace Std;

public class Delegate {
    public static extern bool ReferenceEquals(object a, object b);   // 与 == 同判据
    public extern object Target { get; }        // 方法组 receiver（Closure env[0]）；无目标为 null
    public extern string FnName { get; }        // 目标函数全限定名（实例方法组为合成 thunk 名）
    public static extern object MakeClosure(string fnName, object[] env);   // 重建闭包（弱订阅内部用）
}
```

- **成员读**：`f.Target` / `f.FnName` 在任意委托类型的值上直接可读（属性，非调用路）。
- **隐式上转**：`Delegate d = f;` 合法（镜像数组 → `Std.Array`）；反向 `(Action<int>)d`
  是显式下转，运行期按擦除规则放行。
- **`is`**：`f is Delegate` 为 true。
- **泛型约束**：`where TD : Delegate` 可用——函数类型实参满足该约束（订阅包装类的
  自定义策略可用它收窄）。
- **约束成员直读**：`where TD : Delegate` 的泛型体内 `h.Target` / `h.FnName` 直接可读（2026-11 feat/delegate-constraint-members，免手写 `(Delegate)h` 上转）；任意**类约束**（`where T : SomeClass`）的字段 / 属性 / 方法同样直读（运行期收者是真实对象）。
- **Object 协议方法**（feat/delegate-object-methods）：委托值上 `ToString()`（= 目标函数全限定名，与 `FnName` 同源）、`Equals(other)`（与 `==` / `ReferenceEquals` 同判据）、`GetHashCode()`（与相等一致）直接可用；`GetType()` 折叠为 `typeof(静态委托类型)`（同值类型的 GetType 折叠先例，`(Delegate)f` 收者报族基类 `Std.Delegate`）。
- **调用列表快照**：多播专属——`bus.GetInvocationList()` 返回 strong 通道处理器快照（COW，取之后再订阅/退订不影响本数组；advanced 包装通道不可材料化）。单播委托无列表可枚举（恒 `[自身]` 的 API 信息量为零，已裁撤）。
- **反射**：`typeof(任意委托类型).BaseType` 是 `Std.Delegate`；`IsDelegate` 位不受影响。
- ⚠️ `Target` 返回 `Closure` 的 `env[0]`——实例方法组即 receiver；捕获了值的 lambda
  是首个捕获槽（表示上无法区分二者）。`FuncRef`（无捕获 lambda / 自由函数）为 null。

## 3. 多播：三个 Multicast 类

### 3.1 API 表面

三族多播类型与单播委托族同覆盖 **0–4 参**（`MulticastAction` 0/1/2/3/4、`MulticastFunc` 1–4 参加
返回、`MulticastPredicate` 1–4 参；feat/multicast-arity-family——变体由 1 参原版机械生成，语义
逐位同款）。以下签名以 `MulticastAction<T>` 为例，其余元数同构：

```z42
namespace Std;

public sealed class MulticastAction<T> {
    public int Count();                                              // 方法，不是属性
    public Action<T>[] GetInvocationList();                         // strong 通道处理器快照（COW）
    public IDisposable Subscribe(Action<T> handler);                 // 裸 handler → fast path
    public IDisposable SubscribeAdvanced(ISubscription<Action<T>> wrapper);
    public void Unsubscribe(Action<T> handler);
    public void Invoke(T arg, bool continueOnException = false);
}

public sealed class MulticastFunc<TArg, TResult> {
    public int Count();
    public Func<TArg, TResult>[] GetInvocationList();              // strong 通道处理器快照（COW）
    public IDisposable Subscribe(Func<TArg, TResult> handler);
    public IDisposable SubscribeAdvanced(ISubscription<Func<TArg, TResult>> wrapper);
    public void Unsubscribe(Func<TArg, TResult> handler);
    public TResult[] Invoke(TArg arg, bool continueOnException = false);
    public int InvocationCapacity();
    public int InvokeInto(TResult[] destination, TArg arg, bool continueOnException = false);
}

public sealed class MulticastPredicate<T> {
    public int Count();
    public Predicate<T>[] GetInvocationList();             // strong 通道处理器快照（COW）
    public IDisposable Subscribe(Predicate<T> handler);
    public IDisposable SubscribeAdvanced(ISubscription<Predicate<T>> wrapper);
    public void Unsubscribe(Predicate<T> handler);
    public bool[] Invoke(T arg, bool continueOnException = false);
    public bool All(T arg);   // && 折叠（短路：遇 false 立即返回）
    public bool Any(T arg);   // || 折叠（短路：遇 true 立即返回）
}
```

**要点（和 C# 直觉不同的地方）**：

- `Count` 是**方法** `Count()`，不是属性；
- 裸 handler 走 `Subscribe`，`ISubscription` 包装走 **`SubscribeAdvanced`**（两个不同的
  方法名，不是重载）；
- `MulticastFunc` 的泛型参数叫 **`TArg` / `TResult`**（不是 `T` / `R`）；
- `Subscribe` / `SubscribeAdvanced` 返回 `IDisposable` 订阅 token，`Dispose()` 即退订。

### 3.2 调用语义

| 类型 | `Invoke` 返回 | `continueOnException=false`（默认） | `continueOnException=true` |
|---------|------|--------------------------------|------------------------|
| `MulticastAction<T>` | `void` | 首抛即停；抛原异常 | 全跑完；有失败则抛 `MulticastException` |
| `MulticastFunc<TArg,TResult>` | `TResult[]` | 首抛即停；前面的值丢失；抛原异常 | 全跑完；失败位置 = `default(TResult)`；有失败则抛 `MulticastException<TResult>` |
| `MulticastPredicate<T>` | `bool[]` | 同上 | 同上，失败位置 = `false`，抛 `MulticastException<bool>` |

**调用顺序 spec 化为 FIFO**：注册顺序 = 调用顺序，且 strong 通道全部先于 advanced 通道。
C# 把顺序定义为 "unspecified"，z42 钉死。

### 3.3 快照与重入

内置多播对象在首个回调前取得普通和高级两个通道的快照。订阅列表未变时复用缓存。
回调中的 `Subscribe`、`Unsubscribe` 和 `Dispose` 影响下一次调用（包括重入调用），
当前调用继续使用原来的列表。高级订阅在轮到它时才按策略获取处理器。
多个线程并发访问同一对象时，调用方仍需同步。

### 3.4 自定义多播与 foreach

`MulticastDelegate<THandler>` 要求 `THandler : Delegate`。派生类继承 `+=`、`-=`
和 `IEnumerable<THandler>`，可以在 `Invoke` 里自行组合普通处理器的返回值。

```z42
public delegate int Modifier(int value);

public sealed class Pipeline : MulticastDelegate<Modifier> {
    public Pipeline() : base() { }

    public int Invoke(int value) {
        foreach (var handler in this) {
            value = handler(value);
        }
        return value;
    }
}

void Main() {
    var pipeline = new Pipeline();
    Modifier add = (int x) => x + 3;
    IDisposable token = pipeline += add;
    pipeline += (int x) => x * 2;
    Assert.Equal(8, pipeline.Invoke(1));
    pipeline -= add;
    Assert.Equal(2, pipeline.Invoke(1));
    token.Dispose();
}
```

`foreach` 按注册顺序遍历取得迭代器时的普通订阅，保留重复项，范围与 `GetInvocationList()` 相同。
`Count()` 还包含存活的高级订阅，因此可能大于遍历次数。枚举不会消费一次性订阅。
`-=` 移除同一委托的全部普通订阅，`token.Dispose()` 只移除对应的一次注册。

派生类需要访问高级订阅时，可在类内调用受保护的 `VisitHandlers(Func<THandler, bool> visitor)`。
它先访问普通订阅，再访问高级订阅，两者都使用遍历开始时的快照。访问函数返回 `false` 时，
`VisitHandlers` 立即返回 `false`，未访问的一次性订阅保留到下次。完整遍历返回 `true`。
访问函数负责调用拿到的委托。拿到一次性委托即消费该订阅，即使访问函数没有调用它或抛出了异常。

### 3.5 复用结果数组

`MulticastFunc` 的 1–4 参数版本均支持 `InvokeInto`。第一个实参为结果数组，后面与 `Invoke` 相同。

```z42
var bus = new MulticastFunc<int, int>();
bus += (int x) => x + 1;
var buffer = new int[bus.InvocationCapacity()];
int written = bus.InvokeInto(buffer, 7);
Assert.Equal(1, written);
Assert.Equal(8, buffer[0]);
```

`InvocationCapacity()` 给出当前注册项的数量上限，包含暂时停用的高级订阅。
`Count()` 只统计活跃项，可能小于所需容量。订阅增加后要重新检查容量。
数组过小时，调用在执行任何回调之前抛出 `ArgumentException`。
只读取返回长度以内的元素，其余位置保留原值。聚合异常的 `Results` 是独立副本，
后续复用数组不会改变它。重入时应使用不同的缓冲区。

## 4. 订阅策略：`ISubscription` 包装

### 4.1 接口

```z42
namespace Std;

public interface ISubscription<TD> {
    TD Get();          // 取出处理器，生命周期策略允许返回 null
    bool IsAlive();    // 查询是否活跃，不消费订阅
    void OnInvoked();  // 处理器正常返回后通知包装器
}
```

> `Get` / `IsAlive` 都是**方法**（不是属性）。接口层的 `TD` 故意**不加约束**（保持包装面
> 最大）；自定义包装类可用 `where TD : Delegate`（见 §2.6）收窄，传错类型在构造期 fail-fast。

### 4.2 内置包装类

| 类 | 语义 |
|---|---|
| `StrongRef<TD>` | 强引用直通；`IsAlive()` 恒 true，`OnInvoked()` 是 nop |
| `OnceRef<TD>` | 调用前消费并释放委托引用，`IsAlive()` 转 false |
| `WeakRef<TD>` | 弱引用 receiver；receiver 被 GC 后 `Get()` 返回 null、`IsAlive()` 转 false |
| `CompositeRef<TD>` | 组合：`int Modes` 位标志，`Once` 与 `Weak` 可叠加 |

```z42
namespace Std;

// mode 标志位（z42 暂无 [Flags] enum，用 int 常量 + 位运算）
public class ModeFlags {
    public static int None = 0;
    public static int Once = 1;
    public static int Weak = 2;
}

public sealed class CompositeRef<TD> : ISubscription<TD> {
    public int Modes;
    public CompositeRef(TD h, int modes);
    public CompositeRef<TD> WithMode(int additional);   // 累加 flag，复用同一对象
}
```

用法：

```z42
bus.SubscribeAdvanced(new OnceRef<Action<int>>(handler));
bus.SubscribeAdvanced(new WeakRef<Action<int>>(listener.OnEvent));
bus.SubscribeAdvanced(new CompositeRef<Action<int>>(handler, ModeFlags.Once | ModeFlags.Weak));
```

> **链式门面**（feat/asweak-facade）：`handler.AsWeak()` / `handler.AsOnce()` /
> `handler.AsOnceWeak()` 在任意委托值上可用——转发到 `Std.Subscriptions` 的同名泛型静态
> 助手（类型实参 = 收者的委托类型，返回 `ISubscription<TD>`），等价于手写
> `new WeakRef<TD>(handler)` 等构造。收者须是**具体委托类型**（`Action<int>` 等有类型的
> 变量 / 方法组；无目标类型的 lambda 字面量与 `(Delegate)` 上转值不行——前者无从定型，
> 后者类型已擦除）。

**`WeakRef` / `CompositeRef(Weak)` 的退化**：包装类构造时把 handler 拆成
"弱引用 receiver + 函数名"。没有 receiver 的 handler（静态方法、无捕获 lambda）
**退化为 strong**，`IsAlive()` 恒 true。

**`WithMode` 的坑**：构造后追加 `Weak` **不会**重新拆解 handler。要 weak 就在构造器里
一次给全 mode。

### 4.3 自定义策略

普通 `ISubscription<TD>` 实现先检查 `IsAlive()`，活跃时才调用 `Get()`。
暂时返回 `false` 不会移除订阅。处理器正常返回后才调用 `OnInvoked()`。

需要在调用前消费订阅或一次获取弱引用目标时，还可实现 `ISubscriptionLifetime`。
调用路径直接执行 `Get()`，取不到处理器时返回 `null`。随后执行 `RetireAfterGet()`，
即使 `Get()` 返回了 `null` 也会执行。返回 `true` 表示该注册项永久失效，
当前已经取得的委托仍可执行。下次访问高级订阅列表时批量清理失效项。
`Count()` 仍可能单独查询 `IsAlive()`，查询不得消费订阅。

## 5. 回调字段与订阅接口

`event` 是普通标识符。单个回调用委托字段保存，通过赋值替换，通过赋 `null` 清除。
显式创建多播对象后，用 `+= handler` 注册，用 `-= handler` 按身份退订。多播基类提供
[复合赋值重载](operator-overloading.md#复合赋值重载)，注册表达式返回 `IDisposable`。
发布者可通过接口公开订阅方法，把多播对象留作私有字段。

```z42
public interface IClickSource {
    IDisposable SubscribeClick(Action<int> handler);
}

public class Button : IClickSource {
    private MulticastAction<int> _clicked = new MulticastAction<int>();
    public Action<string> KeyDown;

    public IDisposable SubscribeClick(Action<int> handler) {
        return this._clicked.Subscribe(handler);
    }

    private void RaiseClick(int value) { this._clicked.Invoke(value); }

    private void RaiseKeyDown(string key) {
        var handler = this.KeyDown;
        if (handler != null) { handler(key); }
    }
}
```

`Subscribe(handler)` 与 `+= handler` 都返回 `IDisposable`，用 `Dispose()` 或 [`using`](using-statement.md) 结束订阅。
持有多播对象时，也可以用原处理器调用 `Unsubscribe`，或用 `SubscribeAdvanced` 安装弱引用和一次性订阅。

## 6. 异常聚合：`MulticastException`

### 6.1 类型

```z42
namespace Std;

// 无值版本 —— MulticastAction 抛
public class MulticastException : AggregateException {
    public Exception[] Failures;       // 与 FailureIndices 平行：第 i 个失败的异常
    public int[]       FailureIndices; // 与 Failures 平行：失败 handler 的 0-based 序号
    public int         TotalHandlers;  // 本次实际调用到的 handler 总数
    public int SuccessCount();         // = TotalHandlers - Failures.Length
}

// 带值版本 —— MulticastFunc / MulticastPredicate 抛
public class MulticastException<TResult> : MulticastException {
    public TResult[] Results;          // 与 Invoke 的返回数组等长；失败位置 = default(TResult)
}
```

`Failures` / `FailureIndices` 是**两条平行数组**（不是字典、不是元组数组）——用
`Failures.Length` 取个数，用同一个下标去两边取值。索引口径统一 0-based，strong 通道在前、
advanced 通道在后。

### 6.2 行为矩阵

| 场景 | 抛出 |
|------|------|
| `continueOnException=false`，0 异常 | 不抛 |
| `continueOnException=false`，≥1 异常 | 第一个异常**原样**抛出（不包装；与 C# 一致）|
| `continueOnException=true`，0 异常 | 不抛 |
| `continueOnException=true`，≥1 异常 | 抛 `MulticastException` / `MulticastException<TResult>` |

**关键性质**：默认行为零包装 → 单 handler 多播退化为 C# delegate 的所有用法都不变。

### 6.3 用法

```z42
// 默认 fail-fast —— 接具体异常，不用理会 MulticastException
try {
    validators.Invoke(42);
} catch (ArgumentException e) {
    log.Error($"validator threw: {e.Message}");
}

// continueOnException —— 完整审计
try {
    string[] results = validators.Invoke(42, continueOnException: true);
} catch (MulticastException<string> e) {
    Console.WriteLine($"{e.Failures.Length}/{e.TotalHandlers} 失败");
    int i = 0;
    while (i < e.Failures.Length) {
        Console.WriteLine($"  [{e.FailureIndices[i]}] {e.Failures[i].Message}");
        i = i + 1;
    }
    string[] partial = e.Results;   // 失败位置 = default(string) = null
}
```

`catch` 子句接受泛型类型（`catch (MulticastException<int> e)`）。

## 7. 性能特征

| 订阅方式 | 调用行为 |
|---|---|
| `Subscribe(h)` | 使用普通通道，无策略包装 |
| `SubscribeAdvanced(OnceRef)` | 取出委托，在进入回调前消费 |
| `SubscribeAdvanced(WeakRef)` | 一次升级弱引用，目标存活时重建闭包 |
| `CompositeRef(Once\|Weak)` | 一个包装器组合两种策略 |

高级通道每次注册额外保存一个注册项，缓存可选生命周期协议，避免每次调用重新判断类型。

选择策略时的逃生口：

| 选项 | 用法 | 适用场景 |
|------|------|--------|
| 只接裸 delegate | 不对外暴露 `SubscribeAdvanced` | 极致性能事件（60fps 渲染 / 高频输入）|
| 使用单播 `Action<T>` | 至多 1 handler | 只有 1 个 listener 的场景 |

## 8. 一次性订阅与回放

> C# 里"事件触发一次后晚来的订阅者拿历史值"通常用 `TaskCompletionSource<T>` 表达，
> 而不是 event。z42 同样把这两件事分开。

`OnceRef` 与启用 `Once` 的 `CompositeRef` 在进入回调之前即失活。重入不会再次执行，
回调抛异常也不会自动重试。消费状态保存在包装器上，同一包装器重复注册共享一次机会。
如果希望每个注册项独立触发一次，应为每项创建新的包装器。

> "**这个**订阅触发一次后自动失活，其他订阅者不受影响"

z42 **不提供** per-event once with replay：

> "**事件本身**只触发一次，晚来的订阅者立即拿到历史值"

后者留给独立的 `Promise<T>` / `TaskCompletionSource<T>`（L3 async 落地后的独立议题），
当前 stdlib 中不存在。

## 9. 改进项映射（C# → z42）

### 9.1 delegate 侧

| C# 缺陷 | z42 改良 |
|--------|---------|
| `Action` × 16 + `Func` × 17 × 16 的 stdlib 爆炸 | 只提供 0–4 元；超出自己写具名 `delegate` |
| 多播返回值只保留最后一个 | `MulticastFunc.Invoke` 返回 `TResult[]` |
| 多播链中某 handler 抛异常 → 后续不调用 | `continueOnException=true` + `MulticastException` |
| 匿名 lambda 不可比较，难以退订 | `Subscribe` 返回 `IDisposable` token，不依赖 `==` |
| 变型必须显式 `in`/`out` | 暂不支持变型（见 §10）|

### 9.2 订阅侧

| C# 缺陷 | z42 改良 |
|--------|---------|
| lapsed-listener 内存泄漏 | `IDisposable` token + `WeakRef` 包装 |
| invoke 异常不隔离 | `continueOnException` + `MulticastException` |
| `EventHandler<T>` 强制 sender + args | 推荐 plain `Action<T>`，需要 sender 时显式塞进 T |
| 无 once / weak / scoped 订阅 | `OnceRef` / `WeakRef` / `CompositeRef` + `IDisposable` |
| 回调期间修改订阅列表 | 遍历开始时固定快照 |

## 10. 明确不做

| 项 | 理由 |
|----|------|
| Variadic generics | 复杂度过高；C# / Rust 都没做 |
| 协变 / 逆变（`<in T, out R>`）| 推迟到 L3 后期 |
| `BeginInvoke` / `EndInvoke` | 用 L3 async/await 替代 |
| 反射式 `DynamicInvoke` | 与反射轨道一并设计 |
| `[Weak]` / `[Once]` attribute | 由 `ISubscription` 包装替代；声明端零 attribute |
| per-event once with replay | 见 §8 |

## 关联文档

- [访问权限控制](access-control.md) —— `public` / `private` 等修饰符
- [泛型约束](generic-constraints.md) —— `ISubscription<TD>` 的 `TD` 为什么没有约束
- [命名约定](../conventions/naming.md) —— 委托类型的命名规则
