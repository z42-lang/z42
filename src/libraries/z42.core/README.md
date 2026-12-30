# z42.core — 核心库

## 职责

所有 z42 程序隐式依赖的基础类型（隐式 prelude 包，VM 启动时无条件加载，用户项目不声明依赖）。不含平台能力库（io / net / threading 等）。

## 功能索引

源码按子目录分组，逐项职责见 [src/README.md](src/README.md)；GC 控制与句柄见 [src/GC/README.md](src/GC/README.md)。

| 能力 | 入口 |
|------|------|
| Object / ValueType / Enum / String / 数值 primitive（`struct int` 等） | `src/Object.z42` / `src/ValueType.z42` / `src/Enum.z42` / `src/String*.z42` / `src/Primitives/` |
| 内存区间视图 `Span<T>` / `ReadOnlySpan<T>` 与显式字节序原语 `BinaryPrimitives`（namespace `Std.Buffers`） | `src/BufferViews.z42` / `src/Buffers/` |
| 硬件位运算 `BitOperations` 与 128 位可移植 SIMD `Vector128<T>`（namespace `Std.Numerics`） | `src/Numerics/` |
| 基础泛型集合 `List<T>` / `Dictionary<K,V>` / `HashSet<T>` / `ReadOnlyCollection<T>`（namespace `Std.Collections`） | `src/Collections/` |
| 接口契约（`IEquatable` / `IComparable` / `IEnumerable` / `IBoxedStorage` / `INumber` 等） | `src/Protocols/` |
| 标准异常族 | `src/Exceptions/` |
| 断言 `Assert`（全仓唯一，失败抛 `TestFailure`） | `src/Assert.z42` + `src/Failure.z42` |
| 时间 `DateTime` / `TimeSpan` / `Stopwatch`、墙钟、单调时钟和进程 CPU 时钟 | `src/Time/`、`src/Clock.z42` |
| 委托 / 多播 / 订阅 | `src/Delegates/` |
| 反射 / 动态加载 / 运行时配置 | `src/Reflection/` / `src/Runtime/` |
| 核心并发原语 `Task` / `TaskScope` / `Cancellation` / `Channel<T>` / `Mutex<T>` / `RwLock<T>` / `Semaphore` / `Atomic*` / `Selector` / `Thread` / `ThreadLocal<T>`（namespace `Std.Threading`） | `src/Threading/` |
| 控制台 / 文件 / 路径 / 环境（native 语义层，任务内文件与 stdin 读写自动非阻塞卸载） | `src/IO/` / `src/Native/` |

`Dictionary<TKey,TValue>.Clear` / `HashSet<T>.Clear` 保留容量并解除失效槽位中的引用，包含含引用的结构体。大表复用元素存储并重建索引；初始容量的小表重建存储。

`List<T>.Count` 是公开只读属性，当前元素数由列表的修改操作维护。
`ReadOnlyCollection<T>.Count` 也是公开只读属性，返回底层数组的固定长度。此前按字段访问该成员的字节码需要重编。

## 如何测试验证

```bash
xtask test stdlib z42.core                      # 本库全部 [Test] 单元
xtask test stdlib z42.core -k string_methods    # 只跑一个单元
xtask test e2e --file std_assert                # 本库的 Main-based golden 用例（按名 / 路径子串）
```

`tests/` 支持库 API 单测和通过 VM 入口运行的端到端用例。

| 形态 | 例子 | 说明 |
|------|------|------|
| `tests/<name>.z42`（`[Test]` 单元） | `string_methods.z42` | 绝大多数库 API 行为都写成这个。裸名 `Assert` = 唯一那份 `Std.Assert`（命名空间 `Std`、打包在 z42.harness，失败抛 `TestFailure`）|
| `tests/<name>/source.z42`（Main golden） | `std_assert/`、`math_constants/` | 经 VM 入口验证行为，优先用断言。仅在验证输出契约时附 `expected_output.txt`。`std_assert` 验证零 `using` 也能引用 `Assert`。 |

> String 的库行为（Length / ByteLength / Trim / Split / Join / Format / Object 协议…）
> 集中在 `tests/string_methods.z42` + `tests/string_bcl_augment.z42`。字符串**字面量语法**
> （raw string、插值、拼接）不在这里，归 [src/tests/strings/](../../tests/strings)。

## 关联文档

- 用法与规则（参考手册）：[标准库总览](../../../docs/reference/src/stdlib/README.md) · [字符串](https://z42-lang.github.io/z42/reference/stdlib/core.String.html) · [反射](https://z42-lang.github.io/z42/reference/stdlib/core.Type.html)
- 设计 / 机制（实现内幕）：[标准库三层架构](../../../docs/internals/src/stdlib/architecture.md) · [包划分与 interop 归属](../../../docs/internals/src/stdlib/organization.md) · [平台识别的脚本表面](../../../docs/internals/src/runtime/stdlib-platform.md) · [GC 句柄表](../../../docs/internals/src/runtime/gc-handle.md) · [委托与事件的实现](../../../docs/internals/src/runtime/delegates-events.md)

## 设计要点

- **集合的包位置与 namespace 解耦**：`List<T>` / `Dictionary<K,V>` / `HashSet<T>` 物理在 `z42.core/src/Collections/`（随 prelude 隐式加载），namespace 仍是 `Std.Collections`，用户写 `using Std.Collections;` 才能无限定访问；`Queue` / `Stack` 等次级集合在 [z42.collections](../z42.collections/README.md)。
- `Dictionary<TKey,TValue>.Count` 和 `HashSet<T>.Count` 是公开只读属性，返回当前存活元素数。此前按字段访问这两个成员的字节码需要重编。
- **`List<T>` 尺寸例外**：拆为 `List.z42`（核心）+ `List.Query.z42`（查询族）两个 partial 文件保文件可读；类型整体超出类型尺寸限，属有意的记录在案的例外（公开成员面本就庞大）。
- **`Dictionary<K,V>` 尺寸例外**：类型整体约 250 行（不计注释），超类型尺寸限，属有意的记录在案的例外——索引器读写 / `ContainsKey` 把 hash 规整、探测与追加就地展开（z42 的每层调用都要建帧，抽成方法插入路径慢约两成），扩容 / 压实要搬 `TKey` / `TValue` 数组也只能留在类里（抽成泛型方法会让调用方整函数退回解释器执行）。
- **`Dictionary` / `HashSet` 按插入顺序遍历**：CPython 式紧凑布局——稠密 entries 数组按插入顺序追加、删除留 tombstone，另有 `int[]` 索引表做开放寻址（首槽取 hash 低位、冲突后 perturb 探测）；布局、不变量与探测序列见 `src/Collections/HashIndex.z42` 头注释。
- **primitive 是 struct**：`int` / `long` / `double` / `float` / `bool` / `char` 等以 `struct <小写名>` 声明，运行时仍是 unboxed `Value::I64` / `Value::F64`；`string` 为 `class String`。`INumber` 的 `op_*` 为纯脚本 static abstract 实现，零 VM builtin（Script-First）。
- **String 只保留最小 extern 核**（`Length` / `ByteLength` / `CharAt` / `FromChars` / `CopyUtf8To` / `IndexOfAnyAscii` / `FromUtf8` / `Equals` / `CompareTo` / `GetHashCode` / `ToCharArray` / `Substring` / `ConcatParts` / `ConcatPartsUtf8`，以及 `Split(string)` / `Join` 的私有原语 `_splitRaw` / `_joinRaw`），其余方法为纯脚本；`Split` / `Join` / `Concat` / `Format` 在 `String.Split.z42`，`Insert` / `Remove` / `Pad*` 在 `String.Edit.z42`。
- **索引与 casing**：索引 / 长度 / 切片按 Unicode scalar（char）计数，UTF-8 字节区间通过 CopyUtf8To 复制、FromUtf8 严格构造，不暴露可变视图；`ToLower` / `ToUpper` 为 ASCII 规则，locale-sensitive 待 `CultureInfo`。

## 依赖关系
无依赖（隐式 prelude）；native 能力经 `src/` 内唯一声明点（`Clock` / `BitConverter` / `Entropy` / `Native/` / `IO/` 等）暴露给上层包。

## 待办
- `List<T>.ConvertAll<TOut>`：`List<>` 的类型约束要求 `TOut` 也满足 `IEquatable + IComparable`，需在方法级泛型上传播约束
- `List<T>.AsReadOnly()`：需决定快照 vs 活视图语义（`Array.AsReadOnly<T>` 已提供）
- `Dictionary<K,V>.ContainsValue(value)`：`TValue` 无约束，值相等需走 Object 协议，语义/性能待评估
