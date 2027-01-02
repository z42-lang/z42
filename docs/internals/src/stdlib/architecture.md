# 标准库的实现分层与 native 预算

> 代码：`src/libraries/`（z42 源）、`src/runtime/src/corelib/`（builtin 实现）、
> `src/compiler/z42c.emission/src/IRBuilder/Generation/StubEmitter.z42`（`[Native]` 分流）
>
> 包怎么划分、新包怎么开 → [包划分与依赖层级](organization.md)。
> builtin 表结构 / `BuiltinId` 不变式 / typed native 通路 → [native ABI](../runtime/native-abi.md)。
> 用户怎么调这些 API → 语言参考 [标准库](https://z42-lang.github.io/z42/reference/stdlib/index.html)。

本页写**一个 stdlib 方法该落在哪一层实现**、全仓 native 表面今天有多大、以及新增一个 builtin 要改哪几处。

## 1. 实际只有两层半

```
┌──────────────────────────────────────────────────────────┐
│  脚本层   src/libraries/*.z42                            │
│  绝大多数 stdlib 逻辑；编译成 .zbin，与用户代码同等对待   │
├──────────────────────────────────────────────────────────┤
│  codegen 特化   z42c.emission/{Operator,Expr}Emitter     │
│  primitive 算子直降 IR 指令，既不过 VM dispatch 也不占    │
│  builtin 名额（`+` → Add，`<` → cmp + jmp）              │
├──────────────────────────────────────────────────────────┤
│  VM builtin   src/runtime/src/corelib/                   │
│  Rust 函数；`[Native("__x")]` 按名字在调用期解析          │
└──────────────────────────────────────────────────────────┘
```

**没有独立的「Platform HAL」层。** 仓里不存在 `Platform` trait，也没有 `NativePlatform` /
`WasmPlatform` 实现——builtin 直接调 `std::`。平台差异由两个更窄的机制承担，各自只覆盖自己的
concern：

| 机制 | 覆盖 | 位置 |
|---|---|---|
| **PAL** | OS 差异（`#[cfg(target_os)]` 的唯一归集地），按 concern 分阶段迁入 | `src/runtime/src/pal/`，见 [PAL](../runtime/pal.md) |
| **VFS** | 每台 VM 一个文件系统句柄：本地文件系统或内存 VFS（wasm），由创建 VM 的一方选 | `pal/fs/mod.rs`（`Vfs` trait）+ `pal/fs/{local,memory}.rs` |

其余 builtin（`__net_*` / `__thread_*` / `__math_*` …）没有抽象层，直接落在 `corelib/<area>.rs`
里用 `std::` 或第三方 crate 实现。要加平台时是逐 concern 往 PAL 搬，不是补一个统一 HAL。

## 2. 落点决策：Script-First

新增一个 stdlib 方法时按顺序试：

1. **脚本实现**（`.z42`）—— 默认答案，即使当下不够快。
2. **codegen 特化** —— 调用能直接映射到既有 IR 指令（算术、比较、短路、字符串拼接）时，在
   IrGen 识别并替换，**不新增 builtin**。
3. **VM builtin** —— 只在满足以下之一时：
   - 必须访问 OS / native 资源（syscall、libm、时钟、熵、线程、socket）；
   - VM 元数据依赖（类型对象、反射、GC 内省、装箱布局）；
   - 有实测依据的热点，且第 2 条无法覆盖。

判据可以压成一句：**runtime 提供 primitive，feature 一律脚本实现。**

| | primitive（可以是 builtin） | feature（必须脚本） |
|---|---|---|
| 定义 | JIT 消不掉的硬能力 | 能用已有 primitive 组合出来的逻辑 |
| 例 | syscall、libm FPU、GC barrier、类型元数据、UTF-8 codepoint 访问、数值字面量 parse | 集合算法、格式化、Assert、字符串拆分拼接、Path 字符串操作、abs/max/min |

性能优化从有代表性的负载和可复现的基线开始。先在 `.z42` 内改进算法、数据布局和分配。
如果瓶颈来自表达或执行能力，再评估通用改进，例如位运算、SIMD、codegen 和 JIT 优化。
通过同条件前后对照确认收益，并用同一组测试保持结果一致。纯计算热点只有在这些方式仍无法达到
明确的性能目标时，才考虑增加最小的 native 原语，接口和编排逻辑留在脚本层。

**「Rust 内部优化」也不是理由。** `StringBuilder` 用 Rust 可变 `String` 加速属于内部优化，不是
native 库依赖；它已是纯脚本（`z42.text`，基于 `List<string>` + `String.FromChars`）。

字符串内部为 UTF-8。`String.AsUtf8Bytes` 在不可变字符串存储上构造零拷贝只读 `ReadOnlySpan<byte>` 视图，`String.CopyUtf8To` 复制现有存储字节，`String.FromUtf8` 从独立快照严格构造合法字符串；
它们属于存储边界，供纯脚本编解码与解析器组合使用，绝不暴露可变字符串字节视图。可变 `byte[]` 经区间原语与 `BinaryPrimitives` / `Vector128` 边界校验加载存储原语读写，
不能对并发数组直接执行无校验的裸指针别名拷贝。构造时校验与发布使用同一份快照，避免校验后再次读取可变数组。

落点判断的若干实例：

| 调用 | 落点 | 理由 |
|---|---|---|
| `x + y`（int/long/double/string） | codegen 特化 | IR 已有指令，对 primitive 零开销 |
| `x.CompareTo(y)`（primitive） | 脚本 | `if (this < other) …` 走 IR cmp+jmp，与 Rust `partial_cmp` 等价 |
| `Math.Abs / Max / Min` | 脚本 | 三元判断，BCL/Rust 同样不是 intrinsic |
| `Math.Sqrt / Sin / Exp` | builtin | libm 精度 |
| `Path.Join / GetExtension` | 脚本 | 纯字符串操作 |
| `File.ReadAllText` | builtin | syscall |
| `"abc".CharAt(1)` | builtin | UTF-8 codepoint 访问 |
| `new List<T>().Add(x)` | 脚本 | `T[]` 之上可表达 |
| `Array.Snapshot(source, start, length)` | builtin | 在分配时确定实际元素布局，最多分两段复制源区间。擦除型参缓冲区中的装箱联合按已注册布局写入内联数组，完成后执行范围写屏障 |
| `Array.GrowCopy(source, count, newLength)` | builtin（internal） | 复用源数组 `ArrayDesc` 与 `StructTypeLayout` 一次分配新长度数组并复制前缀 `[0..count)`，省去容器扩容时的泛型类型解析与两次原生分派 |
| `Array.MayContainReferences(array)` | builtin | 只读数组存储模式；打包基元返回 false，其余布局保守返回 true，不扫描元素或构造反射对象 |

数组引用探针读取不可变的 `ArrayMode`，不分配、不写堆，也不调用脚本。REF/MIXED/STRUCT/FROZEN
均保守返回 true，包括空引用数组和没有引用字段的 struct 数组；不能把“当前元素都是 null”当成无引用布局。
容器可在创建 backing array 后缓存结果，跳过基元废弃槽的无用写入；非基元的清槽和 GC 写屏障仍由既有数组赋值承接。

`StringBuilder` 的片段数组在逻辑范围外不持有废弃引用。Clear 清空已用片段并保留数组容量。
编辑收敛为单段时清除旧尾槽。此前返回的字符串快照继续有效。

`JsonWriter` 保存格式配置。每次 Write 的片段数组与缩进深度由该次遍历的内部缓冲持有。
`JsonValue.Stringify` 和 `StringifyPretty` 直接创建内部缓冲。

脚本层同样负责临时数据的持有周期。Regex 在活跃匹配期间绑定输入和字符缓冲，Find / FindAll 的
finally 在正常返回、未匹配和异常路径都解除这两个引用；捕获位置的整数缓冲继续复用。
返回的 Match 独立持有输入字符串与捕获位置快照，清理 Regex 不会使结果失效，也不会保留仅用于扫描的字符副本。
解析后的组、分支和重复体共享显式续接指令。失败时回溯栈恢复位置和捕获槽，普通单字符量词用一个位置区间表示备选终点。

内存字符源 `StringReader` 保留一次物化的 `char[]` 作为标量游标；批量读取的源/目标区间均以 Unicode 标量元素计数，
脚本层处理区间检查、EOF 与游标提交，实际搬移调用 `Array.CopyRange`。不把字符偏移解释成 UTF-8 字节偏移，
也不绕过数组存储原语的原子元素访问契约。

### 惰性查询与枚举器生命周期

`Std.Collections.Sequence<T>` 保存创建枚举器的委托。每次遍历分别创建筛选、转换和限量操作的状态。
`Take` 在请求上游元素之前检查剩余数量，数量为零时连源枚举器也不获取。对文件来说这能避免打开文件，
对通道来说则避免多消费一个值或等待下一次发送。

每层操作持有一个上游枚举器。耗尽或推进抛错时，该层释放上游。提前退出由终结操作或 `foreach` 的清理路径触发释放。
释放前先断开上游引用并清空当前值，避免重复释放。查询本身不保存遍历进度，是否能从头再读取决于数据源。

对原始数组及其 `Take` 前缀，`Any()` 直接检查前缀长度，`Any(predicate)` 按索引读取到首次命中。
经过 `Select` 的序列即使长度已知也要推进枚举器，确保转换函数的副作用和异常仍可观察。
对一般来源，带谓词的查询直接遍历当前序列，不额外创建 `Where` 层。

### 文本流的有限缓冲

`StreamReader` 继承 `TextReader` 的单字符核心和生命周期接口，自有批量与按行读取路径。
固定 4096 字节缓冲中的完整标量序列经 `Encoding.GetString` 严格解码，最多三个尾字节留给下一块。
UTF-8 检查多字节前缀，UTF-16 保留奇数字节和末尾高代理，UTF-32 保留不足四字节的尾部。
显式开启 BOM 探测时，只有起始字节仍可能匹配标记才继续等待。UTF-32LE 和 UTF-16LE
共享前两个字节，四字节标记优先。当前块的不可变字符串用于按块输出，按行读取从 Unicode 标量游标直接搜索 CR/LF。
逐字符和字符数组入口使用同一游标，按需补齐本块的字符数组。Peek/Read/ReadLine 已取得完整字符便返回，
不等待缓冲填满或源 EOF。ReadToEnd 在同一固定缓冲内合并短读再解码，直接消费解码字符串。
源异常时保留本块已经成功取得的字节，正常解码后最多保留三个尾字节。
跨块 CRLF 的 LF 延迟到下一次操作跳过，避免首行额外等待。

EOF 永久化并解除源和工作缓冲引用，Close/Dispose 同样解除引用而不关闭源；预读内容不回退底层位置。
解码失败进入不可继续读取状态；抛异常的那次源 Read 不提交字节，此前成功返回的字节与尾前缀保持可重试。
内部工作缓冲固定有界，ReadToEnd 和跨块长行的输出空间仍与结果长度成比例。

包装流的持有周期与底层流的打开状态分开管理。`StreamWriter` 默认从 `ArrayPools.Bytes` 租用内部字节缓冲，在其中直接通过 `String.CopyUtf8To` 批量组装 UTF-8 文本与 `WriteLine` 尾随 LF（默认构造下遇到大块写入可按需在 64 KB 上限内升级池化缓冲，超出时使用一次性池化租约写出；`AutoFlush = true` 时每次写入后立即刷出缓冲并调用底层 `Flush()`）。`StreamWriter.Close` 成功刷新后按 `leaveOpen`（默认 `true`）决定是否关闭底层流，随后归还池化缓冲、清空切片暂存并解除目标流与编码引用；刷新失败时保持 writer 打开并保留目标与未写出缓冲，允许修复源错误后重试；重复 Close 或关闭后的 Flush 不再访问目标。

写入 UTF-16 或 UTF-32 时，每块最多编码 1024 个 Unicode 标量，换行与正文使用相同字节序。
`StringReader` 和 `StringWriter` 也实现字符流基类的单字符读、字符串写及关闭操作。
`Std.IO.Csv` 在字符流上按逻辑记录处理引号与换行，不预先读取下一行，也不负责关闭输入输出。
`CsvReader.ReadRows()` 和 `foreach` 枚举器复用同一个读取器的 `ReadRow()`。记录号、跨记录的 CRLF 状态和
格式错误状态归读取器所有。释放枚举器后，调用方仍能从同一读取器继续处理未读记录。

JSON 流输出在遍历完成后通过 `String.ConcatPartsUtf8` 拼接 UTF-8。运行时逐槽读取选定的字符串片段，
以同一组句柄计算长度并填充尚未发布的 packed byte[]。流入口一次写入完整文档，成功后刷新，由调用方管理底层流。

## 3. `[Native]` 的两种形态

`StubEmitter._emitNativeStub` 根据 `lib` 和 `type` 选择指令。两种指令的字段见 [zbc 指令表](../formats/zbc.md)。

| 声明 | 指令 | 调用目标 |
|---|---|---|
| `[Native("__str_length")]` | `BuiltinInstr` | 按名称查找，能解析时使用当前 VM 的 `BuiltinId` |
| `[Native(lib = "z42_compression", entry = "__zstd_compress")]` | `CallNativeInstr`，类型名为空 | 只查指定模块的导出。缺失时抛出 `Std.MissingSymbolException`，即使其他模块提供同名函数 |
| 同时指定 `lib`、`type` 和 `entry` | `CallNativeInstr`，类型名非空 | 通过已注册的原生类型描述符调用对应方法 |

标准库使用前两种声明。字节码保存名称，`BuiltinId` 由运行时解析。模块函数与原生类型方法的调用约定见 [native ABI](../runtime/native-abi.md)。

方法体必须省略（`;` 结尾），`extern` 关键字与 `[Native]` 同时写：

```z42
[Native("__thread_spawn")]
private static extern long _spawn(object action);
```

实例方法与属性也支持——`Std.Type` 的 `FullName` / `IsEnum` 等都是 `public extern … { get; }`。

编译器检查声明形式，不核对运行时注册表。未解析的名称可保留到调用时。新增入口时应同时验证声明与注册表，并实际调用该入口。

## 4. 新增一个 builtin 要改哪里

1. `src/runtime/src/corelib/<area>.rs` —— 在该文件的 `#[z42_rs::builtins]` 模块里写一个类型化函数
   `#[builtin(name = "__…")] fn f(…) -> Result<T, BuiltinError>`（新模块要在 `corelib/builtin_registry.rs` 的 `TYPED`
   里加一行；签名约定、错误类型、`blocking` 见 [native ABI §6.2](../runtime/native-abi.md)）。
2. `src/libraries/z42.core/src/…` —— 写 `[Native("__…")] public static extern` 声明；归属见
   [包划分](organization.md)。声明只能落在 core，或写了 `lib=` 的运行时非必需独立库
   （[extern 落点](organization.md#extern-落点只有两处)）。

z42c 不维护运行时 builtin 签名表。新增入口时还要检查参数类型、个数和返回值约定，见 [native ABI](../runtime/native-abi.md)。

## 5. native 表面与对账

VM 注册表由各 `#[builtins]` 模块的 `DESCS` 组合，实际数量随构建 feature 变化。
`corelib/native_decl_tests.rs` 双向核对声明、注册符号和豁免项，并检查返回值是否为 `void`。
在 `src/runtime/` 运行 `cargo test -p z42 --lib -- native_decl_tests qualified_call_tests`，还可验证同名导出的模块隔离和缺失符号行为。

| 包 | native 归属 | 性质 |
|---|---|---|
| `z42.core` | 执行基座、平台语义层及字符串/数组/类型元数据存储原语 | 语义汇聚核 |
| `z42.harness` | `lib = "z42_harness"` | 测试 IO 描述符，单独注册提供方 |
| `z42.diagnostics` | `lib = "z42_diagnostics"` | 运行时诊断描述符，单独注册提供方 |
| `z42.compression` | `lib = "z42_compression"` 的 `entry` | 独立 C 模块 |

压缩模块支持动态装入和静态注册，见 [Compression 原生模块](../runtime/native-ext-loader.md)。
其余能力库保持零 extern，需要存储或平台能力时经 core 或独立能力库公开接口调用；具体落点见
[包划分规则](organization.md#extern-落点只有两处)。

### 表里没有 stdlib 声明的条目

编译器直接发射的 `__box_prim`、`__methodof`、`__class_type_arg` 等入口，以及为已发布种子保留的旧入口，
由 `corelib/native_decl_tests.rs` 的 `UNDECLARED_ALLOWLIST` 记录原因。REPL 的 `__repl_readline` 等声明
位于工具链的 `src/toolchain/interactive/repl/src/Repl.z42`，按 `z42_repl` 模块名调用。

> 审计时注意：`grep "extern"` 会大量命中注释——`z42.io` / `z42.net` / `z42.json` / `z42.text` 里
> 提到 extern 的行全是「本文件不自带 extern，已上移 core」这类说明。要数真实声明必须匹配
> `[Native(` 或带修饰符的 `extern` 声明行。

## 6. 加载与可见性

**包可用性与短名可见性分别判断。** `DepScan.IsPrelude` 只认 `z42.core`，VM 启动时加载这个包。
编译器通过 `Prelude.Namespaces()` 默认导入 `Std` 和 `Std.Runtime`。例如，`Console` 定义在
`src/libraries/z42.core/src/IO/Console.z42`，属于 `Std.IO`。在其他命名空间中可以导入 `Std.IO`
后使用短名，也可以直接写 `Std.IO.Console`。

**标准库与 SDK 编译器库的可见性不同。** 工程默认可引用 SDK 的标准库。普通 exe 和 lib 工程
要使用 `z42.project` 等编译器库，需要在清单中按名声明。仅凭 `z42.` 前缀无法区分两者。

- `ManifestChecks.WarnStdlibDeps` 按实际解析目录及包提供的 `Std` 或 `Std.*` 命名空间判断是否提示 `W0610`。
  指定路径、要求复制部署或属于工作区成员的依赖跳过这项检查。
- `WorkspaceMemberDeps.RedundantDepWarnings` 检查同一工作区内的按名依赖。未指定 `path` 或 `deploy`
  时提示 `WS032`，这项检查不依赖标准库包名。

VM 找 stdlib zpkg 的顺序（`src/runtime/src/cli.rs::resolve_libs_dir`）：

1. `libs` 旋钮（`Z42_LIBS` / `--set libs=` / `[runtime].libs`）
2. `<binary-dir>/../libs/`（packages 布局）

明确配置的路径即使不存在也不切换到另一份 SDK。开发树运行由 xtask 通过 `Z42_LIBS` 注入对应扁平视图；
main 不探测 cwd 或 artifacts 布局。

每个目录都是**扁平视图**：`<包名>.zbin`（或 `.zbc`）平铺，无 namespace 索引——VM 与嵌入宿主读每个
zpkg 的 `NSPC` 段自行建映射。

## 7. 为什么 native 声明集中不影响裁剪

`[Native]` 被降解成**按名字（字符串池下标）**的引用，native 实现在**调用期**按名解析。因此
**extern 声明在哪个 zpkg，与 native 实现模块何时加载，完全解耦**。声明集中到 `z42.core` 换来单一、
可审计的 native ABI 面，同时不牺牲按需加载。

同理，zpkg 里没有任何 target / arch / 位宽 / 字节序信息，stdlib 源码零条件编译——**所有 stdlib
zpkg（含 core）跨平台字节相同**，且**缺 builtin 的 zpkg 仍能正常加载**，调用到才报运行期错。wasm
构建把 native-interop builtin 编译掉正属此情形。

**代价**：extern 全在 core 之后，「按包有没有 extern 判定平台纯度」这个包级静态信号就没了（core
声明全部平台原语）。需要表达「这段代码零平台依赖」时改用能力清单 / 方法级标注，不靠包边界。

## 问题与后续

### Deferred

#### sequence-first-default：首项查询未命中时的泛型默认值

- **来源**　`Sequence<T>.FromArray` 的首项查询验证。
- **触发原因**　静态工厂创建的实例可能丢失类级类型实参。以 `int` 数组为例，未命中时 `default(T)` 会写入 `null`，违反集合查询的零值约定。
- **前置依赖**　数组入口和派生查询能保留[类级类型实参](../compiler/generics.md)，从而正确求出 `default(T)`。
- **触发条件**　解释器和 JIT 都能在数组、`Take` 与 `Where` 上正确区分命中零值、命中空引用和未命中时，再加入 `TryFirst`。
- **当前用法**　只判断是否命中时用 `Any`。需要取值时可用 `foreach` 在首次命中后退出。
