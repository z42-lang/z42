# 语言特性的决策台账

> 代码：`src/compiler/z42c.syntax/src/Lexer.z42`（关键字表）、
> `src/compiler/z42c.symbols/src/Declarations/HandlerRegistry.z42`（内建 attribute 集）
>
> 规则面（怎么写、报什么错、有哪些形态）**一律在**[语言参考](https://z42-lang.github.io/z42/reference/language/index.html)，
> 本页不重复。这里只回答一个问题：**为什么是这个形状，而不是另一个。**

改 z42 时要提一个语言特性提案，先在这里找同类决策——多数争论上一轮已经吵过一次。
顶层取舍（为谁设计、五条不可动摇的约束）见[设计哲学](philosophy.md)。

---

## 怎么读这一页

每条 = **决策**（一句话）+ **为什么**（排除了什么）+ **规则在哪**。
「还没有的东西」单列一节，它是当前状态的一部分，不是遗漏。

---

## 一、类型与值

### 关键字是标量类型的规范拼写

标量类型采用 C# 风格关键字，包装类型名在类型检查时归一到对应的关键字。

**为什么**：同一套关键字贯穿源码、类型比较和字节码，减少重载检查与诊断在多套名字之间的转换。

→ [基本类型与字面量](https://z42-lang.github.io/z42/reference/language/types.html)

### `string` 内部是 UTF-8，`char` 是完整 Unicode 标量值

**为什么不是 UTF-16**：VM 里一个字符串对象就是「长度 + 内联 UTF-8 字节」的单次分配，
C ABI、文件与网络 I/O 也全按 UTF-8 走——选 UTF-16 等于每次跨边界都转一次码。
`Length` 按 Unicode 标量计数，`ByteLength` 按字节计数。字符下标和字符串切片使用前一种口径。
插值洞先解析表达式，再解析可选的对齐宽度和格式。数值格式交给核心库的 `Std.Interpolation`，
最后按宽度填充。普通插值无需经过数值格式化。

`char` 选 32 位（而不是 C# 的 16 位 UTF-16 code unit），是为了让「一个 `char` = 一个字符」
这条直觉成立，代理对问题在语言层直接消失。

→ [字符串](https://z42-lang.github.io/z42/reference/language/strings.html)

### struct 是值类型，`[Record]` 是正交的第三根轴

`class` / `struct` 是**身份轴**（引用 vs 值）；`[Record]` 是 opt-in 的**数据载体轴**，
两种身份都能戴。带 `[Record]` 的类型获得位置参数展开为 public 字段 + 主构造器 + 值相等 +
记录式 `ToString` + 反射里的 `IsRecord` 标记。

**为什么不是 `record` 关键字**：C# 的 `record` 既能是 class 又能是 struct，把一根正交的轴
缠进了身份轴。用 attribute 表达同一件事，作用于两种身份，语言机制更简单，也不占关键字预算——
`record` 在 z42 里是普通标识符，可以当类名和变量名（实测可用）。

→ [`[Record]` 与主构造器](https://z42-lang.github.io/z42/reference/language/record-attribute.html)、
[结构体](https://z42-lang.github.io/z42/reference/language/structs.html)

### 元组由 `ValueTupleN` 承载，arity 2–8

`(a, b)` 在语义层 desugar 成 `new Std.ValueTupleN<...>`，背后是 stdlib 里真实的 `[Record] struct`。

类型中的元素名称和字面量中的标签由编译器映射到 `Item1` 至 `Item8`。名称不参与类型身份。
跨包函数和类方法的直接元组返回值用 `$TupleNames` 属性引用保存顶层名称，不改变字段布局。

**为什么有上界**：8 之后应该定义一个具名类型。不设上界要么递归嵌套（`ValueTuple8<...,TRest>`
那套 C# 把戏），要么无限生成——两者都是为极少数用例付永久复杂度。

→ [元组](https://z42-lang.github.io/z42/reference/language/tuples.html)

## 二、空值

### `T?` 是注解，不是类型

`string?` 与 `string` 具有相同的运行时表示。编译器在带标记的形参、返回值、字段和属性等位置检查空值，
并跟踪部分局部变量的判空状态。未标记的引用仍可能为 `null`。值类型没有 `Nullable<T>` 包装。
`??` 与 `?.` 已移除，解析器报告 `E0480`。

→ [可空标记与空值检查](https://z42-lang.github.io/z42/reference/language/null-checks.html)

## 三、错误处理

### 异常与显式分支

抛出和捕获异常使用 `throw`、`try`、`catch` 和 `finally`。需要在类型上区分几种返回结果时，
程序可以声明自己的 `union`，用 `switch` 完整处理，或用 `is` 匹配指定分支。
语言没有为特定联合约定成功分支，也不提供后缀 `?` 错误传播。

→ [异常](https://z42-lang.github.io/z42/reference/language/exceptions.html)

## 四、抽象与多态

### 单继承 + 任意多接口 + Rust 式 `impl` 块

一个类只有一个基类；接口可以实现任意多个；跨包给已有类型补实现走
`impl Trait for Type` 块，静态解析成自由函数。

**为什么是 `impl` 而不是 `trait`**：被 `impl` 的那个东西就是 `interface`，不需要第二种抽象类型。
`impl` 块解决的是「我想给别人的类型加实现，但改不了它的源码」——这是 C# 扩展方法解决不了的
（扩展方法满足不了接口），而 Rust 的 orphan 规则形态刚好合适。

### 没有多继承，所以有 `[Forward]`

单继承是[不可动摇的约束](philosophy.md)之一，组合是唯一替代。但组合出来的链式访问累赘，
于是 `[Forward]` 把一个字段的部分成员面**生成为外层类型上的真方法**。

**为什么生成真方法而不是编译期重写调用点**：只有真方法才能满足接口、被反射看见、被 IDE 跳转。

→ [接口](https://z42-lang.github.io/z42/reference/language/interfaces.html)、
[`[Forward]` 成员转发](https://z42-lang.github.io/z42/reference/language/member-forwarding.html)

## 五、函数与闭包

### 顶层函数是一等的

不需要套一个 class。表达式体 `=>`、默认参数值（调用点展开）、`params` 变长参数都在。

**为什么**：脚本与小程序不该为「写一个函数」交类的税。这条也是
[单一命令入口](#单一命令入口)的前置——单文件程序用顶层 `void Main()` 就能跑，
`z42 run <file>.z42` 直接编译并执行。

### 闭包按值快照捕获值类型

创建闭包时拷贝被捕获变量的当前值。写入保存在该闭包中，复制函数值共享它的状态，独立创建的闭包各自更新。引用类型捕获的是对象身份，内外可以修改同一个对象。

**为什么与 C# 反着来**：C# 把捕获变量提升进 display class 按引用共享，代价是两类经典陷阱
——循环变量晚绑定、值类型幻读。z42 选快照，一次性消掉两者。代价是「闭包里改外层变量」写不了，
需要共享可变状态时请显式共享一个对象。

→ [函数与方法](https://z42-lang.github.io/z42/reference/language/functions.html)、
[闭包与捕获语义](https://z42-lang.github.io/z42/reference/language/closures.html)、
[命名实参](https://z42-lang.github.io/z42/reference/language/named-arguments.html)

## 六、泛型

### 代码共享 + 运行期具化，两头都不选

类级与方法级类型参数、Rust 风格 `where` bounds（`+` 组合、关联类型）、约束检查、类型实参推断都在。
实现策略是 **C# 式代码共享 + 具化**：一份字节码服务所有实例化，TypeDesc 携带 type_args，
`typeof(T)` / `is T` / `as T` 在运行期都可用。

**为什么不单态化（Rust / C++）**：VM 的 `Value` 已经是统一表示，执行时照样按 tag 派发——
单态化**消不掉**这层开销，却要付代码膨胀和编译变慢的账。同理，**值类型特化也不做**：
`Value` 把数值统一成 I64 / F64，特化收益极小。

**为什么不 Java 式擦除**：擦除丢掉运行期类型信息，`List<int>` 与 `List<string>` 不可区分，
`typeof(T)` / `is` / `as` 全部作废。反射是 z42 的一等能力，这条不能让。

> ⚠️ 源码注释里把这叫「类型擦除」（`EmitContext` / `ClassDescBuilder`），指的是
> **方法体内看不到具体 class name**，不是运行期没有类型实参。两者别混。

### 类型实参推断只驱动诊断，不回写调用点

调用点省略 `<...>` 时，编译器按结构统一形参类型与实参类型推出方法级类型实参，
用于实参检查与 `where` 约束校验——但**不把结果写回发出的调用指令**。

**为什么不回写**：回写会把 opcode 从 `Op.Call` 翻成 `Op.CallGeneric`、打乱 zbc 字符串池、
并让解释器的 native 快路径失效；而树里绝大多数隐式泛型调用的类型参数纯粹是编译期装置。
被调方真的在运行期消费 `T`（`typeof(T)` / `new T()` / `default(T)` / `new T[n]`，或转发给
嵌套泛型调用）时，**E0455** 要求显式写出类型实参——把一个静默的错值变成编译错误。
推断失败时静默退化，不产生诊断。

→ [泛型约束](https://z42-lang.github.io/z42/reference/language/generic-constraints.html)、
[泛型方法](https://z42-lang.github.io/z42/reference/language/generic-methods.html)；
实现见[泛型的实现](compiler/generics.md)、[泛型类型实参推断](compiler/generic-inference.md)

### `List<T>` / `Dictionary<K,V>` 是真 stdlib 泛型

它们是 `z42.core` 里普通的 `public class List<T>` / `Dictionary<TKey, TValue>`，不是
编译器里硬编码的伪类。编译器里唯一的硬编码是**集合字面量的 desugar 目标名**——只是点名，
不是定义。

→ [集合字面量](https://z42-lang.github.io/z42/reference/language/collection-literals.html)、
[Std.Collections](https://z42-lang.github.io/z42/reference/stdlib/collections.html)

### 范围和切片

直接遍历整数范围会降为计数循环。保存为 `Std.IntRange` 后再遍历，每次调用 `GetEnumerator()` 取得独立游标。
游标在处理闭区间终点后标记结束，避免对最大整数再加一。
下标内的范围由解析器单独处理，切片和倒数读取分别调用 `Std.SequenceSlice.Copy` 和 `At`。
数组切片通过 `Array.CopyRange` 复制元素，字符串切片使用 `Substring`。字符串切片与字面量比较时可直接校验区间并比较。
视图切片共享底层存储。同步引用遍历保留数组和物理下标。部分基本类型的数组视图遍历在循环外读取起点和长度，循环内直接读取数组。只读字符视图也可能引用字符串，不能假定其来源是数组。

→ [控制流](https://z42-lang.github.io/z42/reference/language/control-flow.html)、
[数组](https://z42-lang.github.io/z42/reference/language/arrays.html)

## 七、模式匹配

### 模式匹配与解构共用模式文法

`switch`（语句 + 表达式）与 `is` 共用一套 Rust 风格结构化模式：通配、常量、类型、
record 位置解构、属性模式、嵌套、裸绑定、`if` 守卫，外加 or-模式 `|`、`@` 绑定、
闭区间 `..=`、关系模式 `> 0`。

**为什么不引入 `match`**：`switch` 已经在那儿，模式文法可以直接长上去。多一个关键字
= 多一份文法、多一份教学负担，换不来任何表达力。record 的位置解构也不需要
`Deconstruct` 方法或 `out` 参数——主构造器的声明序就是解构序。

具名联合是一组封闭分支，其 `switch` 语句和表达式漏掉分支或载荷取值时报告 E0510。对 `bool`、枚举和符合封闭条件的类层次，`switch` 语句和表达式覆盖不全时报告 W0700。

普通解构和 `foreach` 循环头都要求模式不可失败。循环头先取出元素，再在循环体开头解构。

→ [模式匹配](https://z42-lang.github.io/z42/reference/language/pattern-matching.html)

## 八、不可变性

### 不可变性做在字段上，不做在局部变量上

`readonly` 字段：只能在声明类的实例构造器里（经 `this.<field>`）或字段初始化器赋值，
其它位置赋值（含跨包消费方）报 **E0415**。`const` 是无存储的编译期常量，与 `readonly` 均随包元数据跨 `.zbin` 导出。

它是**字段槽位**不可变，不深冻被引用的对象——与 C# `readonly` 同义。优化器据此对同包与跨包 `readonly` 字段执行块内 CSE，并在接收者非空可证或位于循环头必执行前缀时外提循环不变读取。

`readonly struct` 要求所有实例字段声明为 `readonly` 且禁止含 `set` 的自动属性（违规报 **E0415**）；普通 `struct` 的实例方法、属性 `get` 与索引器 `get` 可单独标 `readonly`，编译期禁止修改 `this` 及其内联值类型字段链，调用未标 `readonly` 的实例方法时自动对接收者做防御性副本。编译器优化管线另对所有静态不挂起函数自动推导并跨包导出只读 `struct` 形参摘要（`$ReadOnlyParam`），在安全调用点消除冗余按值复制。

→ [readonly 字段](https://z42-lang.github.io/z42/reference/language/readonly-fields.html)、
[const 编译期常量](https://z42-lang.github.io/z42/reference/language/const.html)、
[结构体（值类型）](https://z42-lang.github.io/z42/reference/language/structs.html)；
优化侧见[优化管线](runtime/optimization-pipeline.md)

## 九、并发

### OS 线程、无染色并发与结构化作用域

核心并发与同步原语（`Task` / `Task<T>` / `TaskScope` / `TaskPromise*` / `Cancellation*` / `Channel<T>` / `Mutex<T>` / `RwLock<T>` / `Semaphore` / `Atomic*` / `Selector` / `Thread`）物理归属 `z42.core`（命名空间 `Std.Threading`），随隐式 prelude 自动加载；高阶工具（`PeriodicTimer` / `Broadcast<T>` / `Watch<T>` / `AsyncLazy<T>` / `StateMachine<TState, TEvent>` / `Once` / `CountdownEvent` / `Barrier` / `Parallel`）位于 `z42.threading`。

**为什么临界区不做成关键字**：`Mutex<T>.Lock(body)` 用闭包表达同一件事，零新语法。
`lock` 关键字还会诱导「锁住任意对象」这种 C# 式反模式——`Mutex<T>` 把锁和它保护的数据绑在一起。

函数采用零签名染色模型：声明签名不写 `async` 修饰符，顺序调用也不写 `await`；编译器通过全程序与跨包调用图不动点推导 `MaySuspend`（覆盖方法、自由函数、局部函数、计算属性、索引器、运算符、用户转换、`impl` 与 `[Forward]`），并在包编译 IR 层按负向极性导出静态非挂起证明（仅对含潜在动态挂起点的具体体标记 `$MaySuspendIr`，纯非挂起函数零额外字节）供跨包逃逸分析与循环分配复用消费。所有调用共享同一物理调用约定（`0=ok / 1=throw / 2=suspend`），真正挂起时才在调用点按需捕获 `Continuation`（Interp 扁平 `BcOp` 块内直跳与 Cranelift JIT 原生 `resume_entry` 跳转表均支持直接恢复，覆盖 `sret` 与 `catch_block` 异常恢复）。调用点 `async` 派生一等 `Task` / `Task<T>` 并发句柄（配合 `Task : IDisposable` 的 `using var t = async ...` 实现词法取消收尾，动态批量任务池使用 `Task.Scope()` + `scope.Spawn`），`await` 专用于解包单一 `Task` / `Task<T>`，禁挂起边界由构造器/初始化器护栏与 `[NoSuspend]`（含委托及值协议接口契约）静态+动态双重守护。运行时由 M:N Work-Stealing `WorkerPool`、弹性阻塞池与跨平台 PAL `IoReactor`（`epoll` / `kqueue` / `WSAPoll`）驱动，`z42.net` 全系网络 I/O 走非阻塞事件循环，`z42.core`（`File` / `Console`）与 `z42.io` 阻塞 I/O 通过 `NativeParkGuard` + 饥饿补偿线程避免拖死工作池。

⚠️ 线程与任务间**共享 GC 堆与静态字段**，**数据竞争由程序员负责**。「类型系统防竞争」不是当前状态。

→ [z42.threading](https://z42-lang.github.io/z42/reference/stdlib/threading.html)；
[异步与结构化并发](https://z42-lang.github.io/z42/reference/language/async.html)；
实现与后续设计见[并发与异步](runtime/concurrency.md)。

## 十、模块与产物

### 文件级 `namespace` + 文件级 `using`，另配两个逃生舱

每个文件声明一个 namespace（C# 10+ 文件作用域写法）。`using` 严格**文件级**生效。
两个逃生舱：`global using`（包级 prelude）、`using Id = T;`（文件级类型别名，不导出）。

**为什么是文件级而不是包级**：包级可见意味着「这个名字从哪来」不可局部判定——
删掉兄弟文件的一行 `using` 会让不相关的文件神秘编译失败。文件级与
C# / Rust / Python / Go / TS 一致；真正需要团队 prelude 的场景由 `global using` 显式承担，
而不是靠副作用。

命名空间跨包**不允许循环依赖**。

→ [命名空间与导入](https://z42-lang.github.io/z42/reference/language/namespaces.html)

### 两种产物，两个职责

| 产物 | 职责 |
|---|---|
| `.zbc` | 编译单元。自带命名空间头与元数据，可独立加载执行；也是增量构建的内容寻址缓存 |
| `.zbin` | 分发单元。indexed（开发期，索引 `dist/` 下散放的 `.zbc`）与 packed（发布期，内联模块字节码）两形态 |

**确定性 zbc**：`.zbc` 是「源内容 + 编译器版本」的纯函数。源哈希不变则重编产出逐字节相同——
内容寻址增量构建、跨机缓存、自举的 byte-identical 对账全都建立在这条上。

**为什么 packed 要做跨模块去重**：一个包里几十个模块共享大量字符串与签名。packed 形态把
全包字符串并成一个 zpkg 级池、把签名表上提，各模块条目只存池下标。类型表**没有**上提——
按模块内联，因为跨模块的类型描述重合度远不如字符串。

→ 格式规格见 [zbc 字节码格式](formats/zbc.md)、[zpkg 包格式](formats/zpkg.md)；
清单字段见[工程清单 z42.toml](https://z42-lang.github.io/z42/reference/toolchain/z42-toml.html)

## 十一、执行与部署

### 执行模式是产物属性，不是源码 attribute

三档 interp / JIT / AOT 见[设计哲学](philosophy.md)。落到实现上，执行模式是
**zbc 的每函数元数据字节**加 CLI 旗标，**不是**源码里的 attribute——编译器的内建 attribute 集
（`Suppress` / `Native` / `Deprecated` / `Record` + 测试族）里没有 `ExecMode`，IrGen 目前对所有
函数一律发 `Interp`。命名空间级模式声明是设计方向，尚无语法。

JIT 只在 cargo feature `jit` 打开且目标支持可执行页时可用；AOT 后端（`z42-aot`）基于 **cranelift-object**
（与 `z42-jit` 共享 `z42-codegen` 翻译层，不是 LLVM），支持桌面、Android 与 iOS（真机静态归档 / 模拟器）离线预编译和显式 `--mode aot` 装载执行。

→ [执行模型](runtime/execution-model.md)、[JIT 后端](runtime/jit-design.md)、[AOT 后端](runtime/aot.md)

### 单一命令入口

`z42` 是 SDK 的统一命令入口。`z42 package` 管理分发包和源码获取，`z42 publish` 可发布应用或类库。
编译、构建编排和运行分别由 `z42c`、`z42b` 和 `z42vm` 负责。

**为什么收成一个入口**：SDK 是单版本的，launcher 不管理多个运行时版本；
安装与更新由安装脚本负责，不占命令面。

→ [`z42` 命令面](https://z42-lang.github.io/z42/reference/toolchain/cli-z42.html)、
[z42c 与 z42b](https://z42-lang.github.io/z42/reference/toolchain/cli-z42c-z42b.html)

### 运行时行为由登记表驱动的旋钮控制

每个 `Z42_*` 旋钮在旋钮登记表里登记**一次**，CLI / 环境变量 / 两个配置文件层 / 查询命令 /
z42 脚本只读面全部由该表派生。设了一个本 build 不支持的旋钮会得到明确告知，而不是静默无效。

**为什么是登记表而不是各处分别解析**：旋钮有五个来源层，分散解析必然漂移——
某个层少支持一个旋钮、或者两个层语义不一致，都不会有任何东西报错。

→ 旋钮清单与取值语义见[运行时设置](https://z42-lang.github.io/z42/reference/toolchain/runtime-settings.html)；
五层如何归并见[运行时设置的实现](runtime/runtime-settings.md)

## 十二、标准库

### `Std.*` 是用户面，`Z42.*` 是工具链自用

两类库**已按物理位置分开**（用户 stdlib 在 `src/libraries/`、编译器域在 `src/compiler/`；
relocate-compiler-domain-libs）。包名一律 `z42.*`，用户面命名空间一律 `Std.*`
——两者不是一一对应（`z42.core` 一个包就导出 `Std` / `Std.IO` / `Std.Collections` /
`Std.Threading` / `Std.Time` / `Std.Reflection` / `Std.Runtime` / `Std.Net.Sockets` 八个）。

**为什么不把工具链库藏到别的目录**：它们跟 stdlib 走完全一样的编译、打包、测试路径，
分目录只会分叉构建逻辑。用命名空间区分，一眼可判，零机制成本。

### `z42.core` 是隐式 prelude，但「免 `using`」只有两个命名空间

编译器与 VM 无条件注入 `z42.core`——找不到它什么都跑不起来。但**免 `using` 的只有 `Std`
与 `Std.Runtime`**；同在这个包里的 `Std.IO` / `Std.Collections` 等仍要显式 `using`。

**为什么不把整个 core 都放进免 `using` 集**：prelude 的价值是「基础类型与协议随处可见」，
不是「所有名字随处可见」。`Console` 这种有命名空间归属的类型进了 prelude，
就等于宣布 `Std.IO` 这层划分没有意义。

### 借三家的长处

| 来源 | 借什么 |
|---|---|
| **C#** | 命名约定（`PascalCase`、`Console.WriteLine`）、BCL 结构、`IEquatable` / `IComparable` 协议、`StringBuilder` |
| **Rust** | 抽象边界的纪律、`impl` 块、迭代器链（方向）、零成本抽象作为设计目标 |
| **Python** | batteries included——常见任务不该需要第三方包；模块名可读且扁平；`assert` 是一等开发工具 |

### native 表面受预算约束

**runtime 提供 primitive，feature 一律脚本实现。** primitive = JIT 消不掉的硬能力
（syscall / libm / GC barrier / 类型元数据 / UTF-8 codepoint 访问 / 数值字面量 parse）；
feature（集合 / 算法 / 格式化 / Assert / Path 字符串操作 / 算术辅助）一律脚本。
「这样写更快」与「Rust 内部实现更好」都不是下沉的理由。

新增一个 `extern` 前必须回答「BCL / Rust 把它当 primitive 吗」——回答不出就拒绝。
起手先核对[实现分层与 native 预算](stdlib/architecture.md)与[包划分与依赖层级](stdlib/organization.md)（以及 `src/runtime/src/corelib/native_decl_tests.rs` 对账测试），第一选择是**消减**一个 extern，不是新增。

→ [实现分层与 native 预算](stdlib/architecture.md)、[包划分与依赖层级](stdlib/organization.md)、
[API 设计准则](stdlib/api-guidelines.md)

## 十三、几个 z42 独有的构造

这些在 C# / Rust 里都没有直接对应物，提案时容易被当成「多余的糖」——它们各自解决一个
z42 结构性问题。

### `available!()`：版本 skew 下的唯一显式豁免

**决策**：缺符号在用到那一刻抛可 catch 的 `Std.MissingSymbolException`；`available!()`
是这条规则的唯一豁免——被它保护的分支整块剪掉，其中的符号永不参与解析。

**为什么需要**：包 A 编译时依赖 B v2，部署时 `libs/` 里却是 B v1。没有豁免通道的话，
「先探测再降级」本身就会因为探测代码引用了不存在的符号而炸掉。

### `methodof`：与 `typeof` 对称

**决策**：`methodof` 求值为 `Std.Reflection.MethodInfo`，与 `typeof(T)` 指代类型对称。

**为什么需要**：没有它，拿一个 `MethodInfo` 只能 `typeof(X).GetMethods()` 再按字符串名筛——
重载筛不开，方法改名也不报错。`methodof` 把方法引用变成编译期检查的。

### 集合字面量：花括号归 List / Dictionary，方括号一律数组

**决策**：`[1, 2, 3]` / `[0; n]` / `[..a]` 一律是数组 `T[]`；`{}` 在表达式位置是
List / Dictionary 字面量。

**为什么两套括号**：数组是语言内建的连续存储，List / Dictionary 是 stdlib 类型——
让括号形状直接编码这个归属，读代码时不必回头看声明类型。

→ [`available!()`](https://z42-lang.github.io/z42/reference/language/available-macro.html)、
[`methodof`](https://z42-lang.github.io/z42/reference/language/methodof.html)、
[集合字面量](https://z42-lang.github.io/z42/reference/language/collection-literals.html)、
[数组](https://z42-lang.github.io/z42/reference/language/arrays.html)

## 十四、可裁剪性

三条正交的裁剪轴——VM 组件化、stdlib 树摇、语言特性开关——见[设计哲学 · 语言级可裁剪](philosophy.md)。
工程清单的 `[syntax]` 可以设置已有的语法特性开关。解析器通过特性检查报告禁用的语法。
具体配置和可用范围见下方语法定制说明。

→ [组件化运行时](runtime/componentized-runtime.md)、[语法定制：三层配置机制](compiler/syntax-customization.md)

---

## 还没有的东西

按尚未实施的原因分组。

**当前未提供的语言契约**

- 内建 `Option<T>`、`Result<T, E>` 和自动错误传播。用户可以定义同名联合，语言按普通联合处理。
- `Send` / `Sync` 类型层并发安全。
- 覆盖所有引用的非空保证。现有判空检查只作用于受检位置。

**纯人体工学，ROI 还不够**：

- 运行时局部变量的只读绑定
- 迭代器链 / LINQ 风格组合子
- 将已有的接口方差推断扩展到嵌套类型、随方差转换改变槽的父接口、关联类型和带约束的泛型方法等仍保守处理的形状。当前范围见[泛型与方差](compiler/generics.md)。

**方向已定、尚未实施**：

- 命名空间级执行模式声明（`[ExecMode]` 之类的语法）
- hot reload 的 VM 实现（设计页在，`src/` 里零命中）
- AOT 后端（cranelift-object）
- VM 组件化 / stdlib 树摇
- init-only 属性（`[Record]` 解构声明 `Point(x, y) = p` 与 `with` 非破坏性更新已落地，见语言参考）
