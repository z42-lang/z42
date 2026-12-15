# 可空标记与空值检查

引用类型默认可以保存 `null`。`string?` 和 `string` 是同一种类型，不能仅靠 `?` 区分重载。标记决定哪些位置需要编译器检查。值类型不能写 `?`，见[基本类型](types.md)。

## 按诊断查修法

| 诊断 | 触发条件 | 处理方式 |
|---|---|---|
| E0475 / E0476 / E0483 | 把 `null` 赋给值类型、给值类型加 `?`、把值类型与 `null` 比较 | 用单独的成功标志表示缺失 |
| E0478 | 直接解引用带标记的形参、调用结果或接收结果的局部变量 | 先检查，调用结果先保存到局部变量 |
| E0479 | 把仍需检查的值从未标记的返回类型传出 | 先判空或给返回类型加 `?` |
| E0484 | 直接解引用带标记的字段或属性 | [先读取一次再检查](#字段与属性) |
| E0489 | 重写或实现方法时放松了检查 | 核对形参与返回类型的标记方向 |
| E0490 | `Expect` 没有提供有效理由 | 传入非空字符串字面量 |

## 形参与局部变量

```z42
int Length(string? s) {
    if (s == null) { return 0; }
    return s.Length;
}
```

仅写 `string? local = null;` 不会让后续读取自动受检。若 `Find` 的返回类型标了 `?`，即使写的是 `string local = Find(true);`，访问 `local.Length` 前仍需判空。没有诊断也不能推断一个引用非空。

成员访问、下标、实例调用、`foreach` 的集合和 `throw` 的操作数都会触发检查。与 `null` 比较或把引用作为普通实参传递不会触发解引用检查。

除了上例中的提前返回，也可以在 `s == null` 时抛出异常，或只在已排除空值的分支访问它。下列各行分别展示一种写法。

```z42
if (s != null) { return s.Length; }
return s == null || s.Length == 0;
return s != null && s.Length > 0;
return s != null ? s.Length : 0;
```

## 返回值

直接访问 `Find(found).Length` 会报 E0478。先把调用结果保存到局部变量，再检查这个变量。

```z42
string? Find(bool found) { return found ? "ok" : null; }

int Size(bool found) {
    string v = Find(found);
    if (v == null) { return 0; }
    return v.Length;
}
```

受检的值要从未标记的返回类型传出，必须先排除空值，否则报 E0479。

```z42
string Bad(string? s) { return s; }       // E0479
string? ForwardValue(string? s) { return s; }
string OrEmpty(string? s) {
    if (s == null) { return ""; }
    return s;
}
```

直接写 `return null;` 可以通过未标记的引用返回类型返回空值。E0479 针对来自受检位置且尚未排除空值的表达式。

## 字段与属性

形参可以就地检查，字段**不行**：

```z42
class C {
    string? F;

    int A() { if (this.F != null) { return this.F.Length; } return 0; }   // ✗ E0484
    int B() { string v = this.F; if (v != null) { return v.Length; } return 0; }   // ✓
}
```

两次读取 `this.F` 可能得到不同的值。字段可能在两次读取之间被改写，属性的 getter 也可能每次返回不同结果。`B` 中检查和使用的都是同一个局部变量。

最常见的落地形态是**记忆化惰性初始化**，写法是把快照提到最前面：

```z42
Attribute[]? __cache;

public Attribute[] GetCachedAttributes() {
    Attribute[] c = this.__cache;                 // 快照
    if (c != null) { return c; }                  // ✓ 检查的是局部
    Attribute[] result = this.__compute();
    this.__cache = result;
    return result;                               // 返回局部变量，避免再读字段
}
```

## 检查范围与限制

- 跨包调用保留形参、返回类型、字段和属性上的标记，也包括接口方法、属性访问器和索引器。
- 转换到值类型（如 `(int)x`）需要先判空。转换到引用类型（如 `(string)x`）允许 `null` 通过。`x as T` 本身不触发解引用检查。
- 字段检查覆盖 `this.F` 和 `other.F` 等直接访问，更深的链如 `a.b.F` 可能漏报。
- 短路和条件表达式之后可能漏报。例如 `bool empty = s == null || s.Length == 0;` 只保证右侧求值时 `s` 非空。下一条语句再次访问 `s.Length` 前仍应判空。

## 标准库里标了 `?` 的 API

下面列出常见示例，完整签名见[标准库](../stdlib/README.md)。

| 包 | API | `null` 的含义 |
|---|---|---|
| `Std.IO` | `StreamReader.ReadLine` / `StringReader.ReadLine` / `TextReader.ReadLineBase` | 到了 EOF |
| `Std.IO` | `ProcessHandle.TryWait` | 子进程还在跑 |
| `Std` | `Environment.GetEnvironmentVariable(name)` | 变量没设（想要兜底值就用两参重载） |
| `Std` | `Version.TryParse` / `TimeZone.FromName` | 解析失败 / 不是已知短码 |
| `Std` | `Type.GetInterface` / `Type.GetAttribute`、`FieldInfo`·`MethodInfo`·`ParameterInfo`·`PropertyInfo.GetAttribute` | 没有 |
| `Std` | `WeakHandle.Upgrade` | 目标已被回收 |
| `Std.Runtime` | `RuntimeConfig.Get` / `Describe`、`AppProperties.Get` / `Raw` | 未知 key / 没有属性 |
| `Std.Net` | `IPAddress.TryParse` | 格式非法 |
| `Std.Net.Http` | `HttpHeaders.Get` / `HttpClient.GetCookieJar` | 头不存在 / 没设 cookie jar |
| `Std.Json` | `JsonPath.Select` | 路径不存在 |
| `Std.Collections` | `LinkedList.Find` / `First` / `Last`、`LinkedListNode.Next` / `Previous` | 找不到 / 空表 / 到头 |
| `Std.Cli` | `SubcommandRouter.Match` | 没路由到 |

> ⚠️ **配了「存在性测试」的查找 API 刻意没标** —— 例如 `TomlValue.Get`（配 `ContainsKey`）、
> `Type.GetElementType`（配 `IsArray`）。它们的惯用法是「先测再取」，而
> `if (t.ContainsKey(k)) { t.Get(k).X }` 这种**跨 API 的不变式流分析看不见** ⇒
> 标上只会逼你把已经正确的代码重写一遍。**判据是实测的调用形态，不是 API 的名字。**

## override / 接口实现：`?` 只能加严（E0489）

标记进了签名，**子类和接口实现就不能悄悄把它改松**：

| 位置 | 允许 | 禁止 |
|---|---|---|
| 返回类型 | 实现方**去** `?` | 实现方**加** `?` |
| 形参 | 实现方**加** `?` | 实现方**去** `?` |

```z42
interface I { string M(); int N(string? s); }

class C : I {
    public string? M() { return null; }      // ✗ E0489：接口没标 ⇒ 经 `I` 调用的人不会查
    public int N(string s) { return 0; }     // ✗ E0489：接口承诺「任何实现都查」，这个不查
}
```

两条禁的都是**比自己兑现的契约更松**那一侧。反方向（实现方承诺更强、或对自己查得更多）
永远合法：经基类 / 接口那条路调用的人最多白查一次。

> 这条检查在**签名已配对成功之后**才比标记位（`?` 不进类型身份，不影响重载消解），
> 所以它不会改变「哪个方法覆盖哪个」的判定，只审查配对成功的那一对。

### 修改公开签名

给返回类型加 `?` 时，调用方需要处理可能为空的结果。给接口形参加 `?` 时，已有实现也必须保留该标记。反过来，从接口返回类型去掉 `?` 时，仍带 `?` 的实现会违反 E0489。修改签名时应同时检查调用方和实现方。

## 用 `Expect` 检查非空（E0490）

有时你确知一个值非空，而编译器看不出来（典型是「构造器里已经填过了」）。这时用 `Expect`：

```z42
class C {
    Config? _cache;
    public C() { this._cache = Config.Load(); }

    public int Port() {
        return this._cache.Expect("构造器里已经填过 _cache").Port;
    }
}
```

**它不是 C# 的 `!`。** 差别就在「真检查」三个字：

| | C# 的 `x!` | z42 的 `x.Expect("理由")` |
|---|---|---|
| 编译期 | 解除义务 | 解除义务 |
| 运行期 | **什么都不做**（纯擦除） | 为 null 就抛 `NullReferenceException` |
| 出事时 | 在离现场很远的地方崩 | 当场崩，消息 = 你写的理由 |
| 「为什么你认为它非空」 | 无处可写 | **必须写下来** |

理由参数**必须给、必须是字符串字面量、且不能是空串**，否则 **E0490**：

```z42
s.Expect()                  // ✗ E0490：没给理由
s.Expect(why)               // ✗ E0490：不是字面量（运行期拼出来的东西，review 时读不到）
s.Expect("")                // ✗ E0490：空理由等于把它还原成 `!`
s.Expect("上游已经查过")      // ✓
```

> ⚠️ **`Expect` 不是保留字。** 收者类型上若有你自己声明的 `Expect` 成员，**你的成员优先**，
> intrinsic 不介入 —— 否则升级编译器会静默改变你已有调用的行为。值类型收者同样不介入：
> 值类型永不为 null，对它 `Expect` 是个恒真检查。

> `Expect` 只解除**空检查**义务，不影响**确定赋值**（E0407）——
> `string s; s.Expect("…")` 照样报「使用未赋值的局部变量」。两件事不同源。

## 「可能没有」的结果怎么表达

按返回类型分流：

| 返回的是 | 写法 |
|---|---|
| **引用类型** | `V? Find(…)` —— 单个可空返回值，**不要** bool |
| **值类型** | `bool TryX(…, ref T v)` —— 失败时出参写零值 |

引用类型自带「缺席」的表示；值类型没有，才需要第二个通道。

```z42
int n;
if (Int32.TryParse(s, ref n)) { use(n); }     // 值类型

IPAddress? a = IPAddress.TryParse(s);          // 引用类型
if (a != null) { use(a); }
```

这样 **bool 与可空值的组合永远不会出现**，也就不会出现「我检查了 bool、编译器还要我检查值」
的双重检查。「总是有，但是多个」用元组：`(int, string) Split(…)`。
