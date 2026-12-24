# 闭包与捕获语义

lambda 的写法、函数类型 `(T) -> R` 的写法、局部函数的声明形式见[函数与方法](functions.md)。
本页只讲一件事：**lambda 引用了外层的变量时，它到底看见什么。**

**创建闭包时复制变量的当前值。** 值类型复制值，引用类型复制指向对象的引用。
结构体按值复制时，其中的引用字段仍然指向原来的对象。

## 值类型按快照捕获

创建闭包时**拷贝**值类型变量的当前值；此后外部再改那个变量，闭包看不见。

```z42
var x = 5;
var f = () => Console.WriteLine(x);
x = 10;
f();   // 5 —— 不是 10
```

这与 C# **不同**：C# 把被捕获的局部变量提升进 display class、按引用共享，所以 C# 里这段会打印 10。
z42 选快照，是为了一次性消掉 C# 两类经典陷阱——「循环变量晚绑定」和值类型幻读。

## 给捕获变量赋值

每次创建闭包时，闭包取得一份独立的绑定。赋值、复合赋值和自增自减都会更新这份绑定。修改立即可见，后续调用同一闭包时继续使用新值，外层变量保持原值。

<!-- z42-check -->

```z42
using Std.IO;

void Main() {
    int x = 1;
    () -> int next = () => { x = x + 1; return x; };
    () -> int alias = next;
    Console.WriteLine(next());
    Console.WriteLine(alias());
    Console.WriteLine(x);
}
```

```text
2
3
1
```

复制函数值保留闭包身份，所以 `alias` 接着 `next` 的进度计数。再次执行同一个 lambda 表达式会创建新的闭包，计数互不影响。嵌套闭包在创建时取得外层闭包当时的值，之后两者各自更新。局部函数遵循相同规则。

## 引用类型按对象身份共享

捕获的是**对象身份**，闭包内外是同一个对象：

```z42
class Counter { public int n = 0; }

var c = new Counter();
var inc = () => c.n = c.n + 1;
inc(); inc();
Console.WriteLine(c.n);   // 2
```

外部把变量重新指向另一个对象，**不影响**已创建的闭包——闭包握着的是创建时那个对象：

```z42
var c = new Counter();
var inc = () => c.n = c.n + 1;
c = new Counter();   // c 指向新对象
inc();               // 仍然改的是原来那个
```

## 循环变量每次迭代是新绑定

`for` / `foreach` / `while` 都一样，每轮迭代捕获到的是那一轮的值：

```z42
var fns = new List<() -> int>();
foreach (var i in new int[] { 1, 2, 3 }) {
    fns.Add(() => i);
}
foreach (() -> int f in fns) { Console.WriteLine(f()); }   // 1 2 3 —— 不是 3 3 3
```

这是值快照规则（上一节）的直接后果，不是循环的特殊规则。C 风格 `for` 同样成立——这一点比 C# 走得更远，
C# 5 只修了 `foreach`。

> 上面第二个 `foreach` 的循环变量必须写出 `() -> int` 而不能用 `var`：函数值必须先落到一个
> **写明函数类型**的变量上才能调用，理由见[函数与方法](functions.md)。

## 如何把修改传给外层

**调用方需要更新自己的变量**时，让函数返回新值，由调用方赋回。例如 `x = plusOne(x)` 每次都从外层当前的 `x` 算起。
**多个回调需要共享进度**时，把整数放进同一个对象的字段，让所有读写方都访问这个字段。

<!-- z42-check -->

```z42
using Std.IO;

class Counter {
    public int Value;
    public Counter(int initial) { this.Value = initial; }
}

void Main() {
    int x = 1;
    (int) -> int plusOne = (int n) => n + 1;
    x = plusOne(x);
    Console.WriteLine(x);

    var state = new Counter(x);
    () -> int next = () => ++state.Value;
    () -> int read = () => state.Value;
    next();
    Console.WriteLine(read());
    Console.WriteLine(x);
    x = state.Value;
    Console.WriteLine(x);
}
```

```text
2
3
2
3
```

`new Counter(x)` 只复制初值。调用 `next()` 后，`read()` 已经能读到 3，外层的 `x` 要等到显式赋值后才会更新。
也可以用单元素数组共享 `box[0]`。给捕获的引用重新赋值（如 `state = new Counter(0)`）只会让当前闭包改指另一个对象。

z42 **不提供** Rust 风格的 `Ref<T>` / `Box<T>` 包装类型——共享可变状态的推荐路径就是 class。

> 编译器目前**不会**对「在闭包里赋值给捕获来的值类型变量」发出任何警告。诊断码 `W0604`
> 只在码表里存在，没有任何发射点。

## 捕获的边界

- 同步调用可以用 [`ref` 形参](parameter-modifiers.md) 写回调用方的变量。lambda 捕获 `ref` 形参时只复制当时的值，后续调用闭包不会沿 `ref` 写回。数组元素的局部引用不能被捕获。
- 局部函数与 lambda 的捕获规则完全一致。

## 单目标：没有多播

一个函数类型的值最多绑定**一个**目标，不支持 C# 的 `+=` / `-=` 组合：

```z42
(int) -> void f = (int x) => Console.WriteLine(x);
f += (int x) => Console.WriteLine(x * 2);
```

> ⚠️ 这行**当前编译得过**，运行到才炸：
> `type mismatch in arithmetic: FuncRef(...) vs FuncRef(...)`。编译期拦截未实现。

要多个订阅者就用 stdlib 的 `MulticastAction<T>` / `MulticastFunc<TArg,TResult>` /
`MulticastPredicate<T>`，退订用 `Subscribe` 返回的 `IDisposable` token。完整规则见
[委托与事件](delegates-events.md)。

## 比较与序列化

- **`==` 比的是身份**：同一个函数引用、或同一个闭包（同 lifted 函数 + 同 env）为 `true`；
  函数体相同但各自独立创建的两个 lambda 为 `false`；两侧都为 `null` 为 `true`。
  `Delegate.ReferenceEquals(a, b)` 是同一条判据的另一个入口（库代码里按处理器退订用它，
  见[委托与事件](delegates-events.md)）。
- 闭包不实现任何序列化契约，不能被序列化。

## 并发

多个线程调用同一个闭包时共享它的可写绑定。`x++` 等读改写操作不保证原子性，需要调用方同步。

闭包跨线程用 `Std.Threading.Thread.Start(Action)`。跨线程时**值快照捕获仍然生效**——线程体里
给捕获来的值类型变量赋值，主线程读不到，必须用 class 或数组 cell 把结果传回来（见上）。

z42 目前**没有** `spawn` / `task` 语法，也没有自动 move 捕获或 `Send` 派生；跨线程共享的安全性由
你自己用引用类型与同步原语保证。

## 相关

- [函数与方法](functions.md)——lambda 字面量、`(T) -> R` 函数类型、局部函数的写法
- [委托与事件](delegates-events.md)——单播委托、多播订阅与引用相等
- [所有权与内存模型](memory-model.md)——值类型 / 引用类型的复制规则
- [迭代（foreach）](iteration.md)——接收谓词的高阶 API
