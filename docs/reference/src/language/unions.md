# 具名联合（union）

具名联合声明一组互斥的分支。每个值携带当前分支和该分支的载荷。分支可以只有名字，也可以携带一个或多个位置值。

```z42
union ReadResult { End, Bytes(int) }

ReadResult result = ReadResult.Bytes(3);
int count = result switch {
    ReadResult.End => 0,
    ReadResult.Bytes(n) => n,
};
```

用 `U.Branch` 构造无载荷分支，用 `U.Branch(args)` 构造有载荷分支。匹配语法与覆盖条件见[模式匹配](pattern-matching.md#union-分支的穷尽检查)。

## 省略联合类型名

声明、赋值、返回值或已确定的形参给出联合类型时，可以用 `.Branch` 或 `.Branch(args)` 构造分支。匹配时，分支从当前被匹配值的类型中查找。

```z42
union Read { End, Bytes(int count, bool complete) }

Read ReadChunk(int n) {
    return .Bytes(n, true);
}

Read value = .End;
value = ReadChunk(3);
int received = value switch {
    .End => 0,
    .Bytes(complete: true, count: n) => n,
    .Bytes(complete: false, ..) => 0,
};
```

具名子模式按声明中的载荷名匹配，位置子模式须写在具名子模式之前。每个字段只能指定一次。末尾的 `..` 忽略所有未指定的字段。省略 `..` 时须覆盖全部字段。

`var x = .End;` 没有给出目标类型。请写成 `Read x = .End;` 或 `var x = Read.End;`。多个重载需要依靠该实参来区分时，也应写出联合类型名。

## 值语义与成员

单包内可以构造、复制、按值传参、返回和匹配具体 union。载荷可以包含标量、字符串、对象引用、数组引用，以及由这些值组成的结构体和嵌套 union。
构造与匹配绑定复制载荷值。复制引用时，两个值持有同一个对象的引用。匹配可以继续检查聚合字段和内层分支。
具体 union 可用作数组元素，也可用作同包非泛型类和结构体的 `private` 或 `internal` 实例字段及静态字段。数组和字段的默认值选择首分支并使用默认载荷。若默认值应表示尚未写入，建议把无载荷的空分支放在首位。读取取得独立的 union 值。静态字段遵循同类其他字段的初始化顺序。分支含引用时，复制保留对同一对象的引用。相同类型的数组可以用 `Array.CopyRange` 批量复制。

union 按其大小和对齐直接存入结构体，复制结构体会同时复制它的 union 字段。含引用载荷时，GC 跟踪当前分支中的引用。

同包非泛型类和结构体的 `private` 或 `internal` 字段也可以使用 `U[]`。这两类成员类型同样适用于自动属性，例如 `internal Result Current { get; set; }`。只读自动属性可在所属类型的构造器中赋值。`U[]` 成员默认值为 `null`，赋值及复制所属结构体时会共享数组。

## 跨包使用

依赖包可以声明非泛型的 `public union`。消费包可以构造和匹配它的分支，穷尽检查使用定义方声明的全部分支。载荷可按位置传入，也可在声明提供名字时按名字传入。

```z42
// 库
namespace Storage;

public union ReadResult { End, Bytes(int), Error(string message) }
public ReadResult Read() => ReadResult.Bytes(42);
```

```z42
// 消费包
using Storage;

ReadResult result = Read();
int count = result switch {
    ReadResult.End => 0,
    ReadResult.Bytes(n) => n,
    ReadResult.Error(_) => -1,
};
```

公开的非泛型自由函数可以按值接收、返回这类联合，也可以传递它的一维数组。联合值使用定义方的紧凑布局并按值复制。联合数组共享数组引用。

公开泛型自由函数、类和结构体的公开静态方法及非虚实例方法也支持这些签名。联合布局必须独立于宿主和方法的型参。例如，`Ledger<T>` 中的 `public T Write(ref Choice<string> dst, T result)` 可以跨包调用，`ref Choice<T>` 仍需特化。

类的非泛型虚方法、抽象方法及其覆盖方法，以及公开接口的非泛型实例方法，都可以通过声明类型跨包调用。实现类可以放在另一个包中。通过泛型基类调用虚方法时，仍执行实际对象的覆盖方法。

公开或受保护的实例构造器也可以按值接收布局独立于宿主型参的具体联合和它的一维数组。参数可以通过 `new`、`this(...)` 和 `base(...)` 传入，也可以随构造器继承。可见性遵循实例构造器的访问规则。[实例构造器与初始化子句](constructors.md)

消费包的非泛型类和结构体可以在 `private` 或 `internal` 的实例字段、静态字段和自动属性中存储导入的具体联合。字段沿用定义包的值布局，读取和复制宿主结构体时复制联合值。GC 跟踪字段当前分支中的引用。

非泛型结构体的公开实例字段和自动属性可以使用本包或依赖包中声明的公开非泛型联合。自动属性的后备字段仍是私有的，消费包遵循访问器的可见性。跨包传递、返回或复制结构体时，联合的分支和载荷一起复制。复制含引用的载荷时，引用仍指向同一对象。联合数组属性复制的是数组引用。含引用联合的外包非泛型结构体也可以按值嵌入本包的结构体或类的实例字段。例如，外包的 `Frame` 含有 `Message.Text(string)` 分支时，本包的 `Packet` 可以包含 `Frame` 字段。将 `Packet` 复制到数组后，修改原字段的分支不会影响数组中的副本。即使只复制结构体而不访问联合成员，消费包也需要声明联合及其载荷类型所在的依赖包，否则可能报告 `E0511`。

非泛型结构体可以通过公开静态字段、静态自动属性和自定义静态访问器共享公开非泛型联合或其一维数组。静态成员不占用实例空间。联合值按值复制，数组共享引用。实例上的计算属性也可以通过自定义访问器读写联合，省略 `this.` 时同样调用访问器。

公开泛型接口的非泛型实例方法可以按值接收或返回联合及其一维数组，实例属性也支持这些类型。消费包通过闭合接口调用时，联合的布局按声明该方法的接口实参确定。例如 `IStore<string>` 中的 `Value<T>` 按 `Value<string>` 传递。实现类和接口可以在不同包内。

```z42
public union Value<T> { Empty, Item(T) }

public interface IStore<T> {
    Value<T> Echo(Value<T> input);
}
```

非泛型类的 `public` 或 `protected` 实例字段与静态字段也可以声明具体的公开联合及其一维数组。消费包按字段的可见性读写。实例字段继承时沿用声明类的布局和访问规则，`readonly` 字段只能在声明方初始化。

非泛型类的公开及受保护属性也支持这些类型，包括实例和静态自动属性、带访问器体的属性，以及有实现的虚属性和覆盖属性。公开非泛型接口可以声明实例联合属性，通过接口类型或相应的泛型约束访问。读取和赋值遵循各自访问器的可见性。只读自动属性可在声明类初始化。联合属性按值传递，联合数组属性共享数组引用。

如果签名、字段或属性使用第三个包定义的联合，消费包需要在清单中声明联合定义包。即使使用 `var` 推断类型，编译器也需要定义方的布局来生成调用或成员访问。

## 泛型联合

闭合泛型 union 支持构造、默认值、复制、按值传参与返回、匹配以及数组元素。不同实参产生独立的类型和布局。定义包可导出 `public union Outcome<T, E> { Empty, Ok(T value), Err(E error) }`。消费包读取分支、形参及约束，按具体实参计算布局。公开函数可以将闭合联合用作按值参数和返回值，同一签名可以包含同一定义的多个实例，例如 `Outcome<string, long> Convert(Outcome<int, string> input)`。匹配时从被匹配值取得类型实参。

```z42
union Result<T, E> { Missing, Ok(T), Error(E) }

Result<int, string> result = Result<int, string>.Ok(42);
int value = result switch {
    Result.Missing => 0,
    Result.Ok(n) => n,
    Result.Error(_) => -1,
};
```

同包类和结构体的 `private`、`internal` 字段及自动属性可使用在声明处就已确定的 union 或其数组，例如 `Slot<T>` 中的 `Result<int, string>`。实例与静态成员都支持这种声明。`Slot<int>` 和 `Slot<string>` 各有自己的静态槽及初始化器，宿主内部可直接使用自己的静态成员。通过其他泛型类型访问静态 union 时，需要确定宿主的具体实参。

同包内部泛型类和结构体也可在实例或静态字段及自动属性中使用 `Result<T, string>` 和 `Result<T, string>[]`。在 `Slot<int>` 这样的闭合宿主上，成员的类型与布局按宿主实参确定。

```z42
class Slot<T> {
    internal static Result<T, string> Last { get; set; }
    internal Result<T, string>[] History;
}

Slot<int>.Last = Result<int, string>.Ok(42);
var slot = new Slot<int>();
slot.History = new Result<int, string>[2];
```

每个闭合宿主的静态联合值独立初始化。省略初始化器时，默认联合值选择首分支。依赖型参的数组成员默认值为 `null`，赋值及复制所属结构体时共享数组。

同包内部的非分部泛型类和结构体可以在普通成员体、构造器和字段或自动属性初始化器中，读写依赖宿主型参的联合值。构造闭合宿主时，联合字段和局部值使用该宿主实参对应的布局。

```z42
class Remembered<T> {
    internal Result<T, string> Current { get; private set; } = Result<T, string>.Missing;

    internal void Save(T value) { Current = Result<T, string>.Ok(value); }
    internal bool HasValue() { return Current is Result.Ok(_); }
}

var saved = new Remembered<int>();
saved.Save(42);
bool present = saved.HasValue();
```

同包内部非分部泛型宿主的 `internal` 或 `private` 非虚实例方法、静态方法与构造器可以在按值参数中使用依赖宿主型参的联合及其一维数组。方法也可以返回这些类型。闭合宿主上的调用按宿主实参匹配签名。联合值按值复制，联合数组共享引用。

## 泛型方法与直接调用

同包的 `internal` 或 `private` 泛型自由函数可以在局部值、按值参数及返回值中使用依赖函数型参的联合。直接调用可显式传入类型实参，也可由实参推断。联合参数按值复制，联合数组的参数和返回值共享数组。编译器按具体类型实参为每份函数体确定联合布局。

```z42
internal bool HasValue<T>(T input) {
    var value = Result<T, string>.Ok(input);
    return value is Result.Ok(_);
}

bool found = HasValue<int>(42);
```

同包顶层的非分部、非泛型类和结构体中，`internal` 或 `private` 静态泛型方法和非虚泛型实例方法也可在直接调用时使用依赖方法型参的联合局部值、按值参数、返回值和一维数组。方法型参可以显式给出，也可以从联合实参推断。

```z42
class Cache {
    internal Result<T, string> Echo<T>(Result<T, string> value) => value;
}

var cache = new Cache();
var copy = cache.Echo(Result<int, string>.Ok(42));
```

同包的内部非分部泛型类和结构体也可在非虚的 `internal` 或 `private` 泛型方法中同时使用宿主型参和方法型参。直接调用时，两组实参都必须能确定。不同的宿主实参和方法实参组合各自确定联合布局。

```z42
union Pair<A, B> { Empty, Data(A, B) }

class Holder<T> {
    internal Pair<T, R> Make<R>(T first, R second) => Pair<T, R>.Data(first, second);
}

var holder = new Holder<int>();
var pair = holder.Make<string>(42, "ok");
```

上述泛型自由函数和支持联合值的泛型宿主成员体可以创建、遍历和按下标读写依赖型参的联合数组。每个元素采用具体联合的布局，读取元素得到独立的值。

## 闭包捕获

lambda 和局部函数可以捕获布局已确定的联合值。捕获保存创建闭包时的分支和载荷，外部改写变量不会改变快照。载荷中的对象引用仍指向同一对象。捕获联合数组时共享原数组，后续下标写入对闭包可见。捕获下文支持的闭合泛型容器时共享容器引用。例如，捕获 `Queue<Message>` 后再入队，闭包调用 `ToArray()` 可以读取新元素。详见[闭包与捕获语义](closures.md)。

## 装箱和容器

具体联合赋给 `object` 时，装箱保留联合类型并复制当前值。用 `is` 测试类型，或用显式转换拆箱。类型不符时抛出 `InvalidCastException`，拆箱 `null` 时抛出 `NullReferenceException`。闭合的泛型实参参与类型检查。

联合值和装箱值的 `GetType()` 都返回对应的声明类型。例如，`Choice<string>.Item("x").GetType()` 与 `typeof(Choice<string>)` 相等。对一维联合数组，`GetType()` 与 `typeof(Choice<string>[])` 一致，`GetElementType()` 保留闭合泛型实参。通过 `FieldInfo.FieldType` 查询联合字段和联合数组字段也得到相同的声明类型。

```z42
union Entry { Empty, Text(string) }

object saved = Entry.Text("ok");
Entry copy = (Entry)saved;
bool present = copy is Entry.Text(_);
```

### 按值比较和哈希

同一闭合联合类型的两个值可以用 `==` 和 `!=` 比较。分支相同、载荷相等时两个值相等。`Equals(object)` 也检查联合类型和泛型实参，遇到 `null` 或其他类型返回 `false`。相等的值有相同的 `GetHashCode()`，不要依赖具体的哈希数值。

比较沿用装箱联合的表示规则。标量载荷按位比较，所以浮点正零和负零不同，位模式相同的 NaN 相等。字符串按内容比较，普通类实例和数组按引用身份比较。联合数组本身的 `==` 仍比较数组身份。

```z42
using Std.Collections;

union Key { None, Name(string), Index(int) }

var labels = new Dictionary<Key, string>();
labels[Key.Name("x")] = "横轴";
bool found = labels.ContainsKey(Key.Name("x"));
var seen = new HashSet<Key>();
seen.Add(Key.Index(1));
bool added = seen.Add(Key.Index(1)); // false
```

### 泛型容器中的联合值

`List<Entry>`、`Queue<Entry>`、`Stack<Entry>` 和 `Dictionary<int, Entry>` 通过装箱保存联合值，读取并修改副本不会改写原元素。列表、队列和栈的 `ToArray()` 返回独立的内联联合数组，分别按列表顺序、队首到队尾和栈顶到栈底排列。联合也能用作 `Dictionary` 的键和 `HashSet` 的元素。`Keys()`、`Values()` 和集合的 `ToArray()` 按插入顺序返回独立快照，跳过已删除项。

需要连续内联存储时可用 `Entry[]`。通过 `Array.AsReadOnly<Entry>(items)` 或 `new ReadOnlyCollection<Entry>(items)` 创建的只读视图可见原数组的后续修改。视图的 `ToArray()` 返回独立快照。

自定义泛型类可实现标记接口 `Std.IBoxedStorage<T>`，声明哪个型参支持按装箱值存取。下面的类允许 `Buffer<Entry, int>`。同一个类的 `Buffer<int, Entry>` 和 `Buffer<Entry, Entry>` 都会报 `E0501`，因为 `K` 没有声明此契约。

```z42
class Buffer<V, K> : IBoxedStorage<V> {
    private V[] items;
    public Buffer() { this.items = new V[1]; }
    public void Put(V value) { this.items[0] = value; }
    public V Get() { return this.items[0]; }
    public V[] Snapshot() { return (V[])Array.Snapshot(this.items, 0, 1); }
}
```

符合存储契约的闭合容器可以作为 `private` 或 `internal` 字段（含静态字段），例如 `private List<Entry> _items = new List<Entry>();`。字段保存容器引用，元素由容器装箱存储。此规则不扩展到公开签名或属性。

容器类型须闭合，含联合的每个型参都须单独声明契约。可嵌套使用，例如 `List<Buffer<Entry, int>>`。标记只声明存储能力，编译器不验证方法体是否遵守契约。实现者应通过泛型值槽读写元素，不能假设元素的内联布局或地址。需要按值查找时应使用 `Equals` 和 `GetHashCode`。向调用者返回数组快照时使用 `Array.Snapshot`，直接返回泛型方法体中新建的 `T[]` 可能与调用者要求的内联数组布局不匹配。

## 委托

局部函数类型可按值接收和返回已确定布局的联合。可以将签名匹配的非泛型函数、实例方法或 lambda 赋给它，例如 `(Entry) -> Entry copy = (Entry x) => x;`。仍需特化的泛型函数须直接调用。

## 通过 Array 读写

将联合数组赋给 `Array` 后，`GetValue(i)` 返回元素的装箱快照。后续修改数组不改变快照。`SetValue(value, i)` 要求装箱的联合类型与元素类型相同。即使两个联合的布局完全相同，也不能混用。类型不匹配或传入 `null` 时抛出 `InvalidCastException`，原元素不变。

## 通过 ref 写回

自由函数、静态方法和实例方法可以用 `ref` 接收联合，包括非泛型虚方法、抽象方法的覆盖实现和公开接口的非泛型实例方法。跨包调用时，函数或方法以及联合类型都必须公开。类、结构体和自由函数的公开签名须在声明时确定联合布局。

泛型接口可在闭合时确定布局。例如，`IWrite<T>` 声明 `void Put(ref Choice<T> dst, T value)` 后，通过 `IWrite<string>` 调用时必须传入 `Choice<string>` 变量。继承该方法的接口也遵循同一规则。

同包的 `internal` 或 `private` 泛型函数和方法可以在调用时特化联合布局。转发 `ref` 时，实参与形参必须是同一个闭合联合类型。

```z42
union Choice<T> { Empty, Item(T) }

void Replace<T>(ref Choice<T> dst, T value) {
    dst = Choice<T>.Item(value);
}

void Main() {
    var item = Choice<string>.Empty;
    Replace(ref item, "ready");
    Assert.True(item is Choice.Item("ready"));
}
```

调用时须传入已有的局部变量或参数。可以继续向另一个函数转发，不能在同一次调用中把同一个联合变量传给多个 `ref` 参数。数组元素、字段、内联声明和丢弃符不支持这种传递方式。

## 当前限制

闭包捕获依赖未闭合型参的联合值仍需布局支持。布局依赖尚未闭合的型参时，开放调用或直接委托引用报告 `E0501`。

未声明装箱存储契约的泛型容器中的 union 值、依赖类、结构体或函数型参的公开联合签名、泛型虚方法的联合签名、构造器的 `ref` 联合参数和 `ref` 联合数组，以及开放泛型联合方法的委托引用仍需布局或类型元数据支持。上述类型查询不提供联合分支和载荷的反射接口。
