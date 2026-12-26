# 错误码体系

> **页型**: 参考页 ｜ **代码**: `src/compiler/z42c.core/src/`（`Diagnostic.z42` / `DiagnosticBag.z42` / `DiagnosticCodes.z42`）
> **相关**: [源代码编译流程](source-compile.md) · [架构总览](architecture.md)

## 概述

编译期问题以**诊断码**表达（`E####` 错误、`W####` 警告），按 pipeline 阶段分段编号，由编译器收集后统一报告。运行期错误不用码，而是抛出类型化异常（`Std.*Exception`），调用方按类 catch。

## 诊断结构

编译器用 `DiagnosticBag` 累积诊断，一次编译收集多条错误/警告再统一报告，而非首错即停。每条诊断是一个 `Diagnostic`：

| 字段 | 含义 |
|------|------|
| `Severity` | 级别：`Error` / `Warning` / `Info` |
| `Code` | 诊断码，如 `E0202` |
| `Message` | 人类可读描述 |
| `Span` | 源码位置 |

级别与码相互独立：码本身以 `E` / `W` 前缀区分错误与警告，`Severity` 决定是否阻断编译。

诊断行只有一种格式：`Diagnostic.Format()` = `file(line,col): CODE: message`（严重级别由码的前缀表达）。
每个文件的编译结果 `CompiledModule` 只经 `Add(Diagnostic)` / `AddAll(bag)` 收诊断——它按 `Format()` 渲染、
**只有 Error 级**计入 `ErrorCount`。文件级 `E0436`、全包 `W0607`、收集期诊断的按文件分发、analyzer 诊断都走这一个入口；
没有源码位置的诊断（如 `E0436` 指向 `(1,1)`）也是先造一个 `Span` 再进来，不手拼字符串。

## 错误码分段

码号按产生它的 pipeline 阶段分段：

| 段 | 阶段 | 示例 |
|----|------|------|
| `E01xx` | 词法 | `E0101` 字符串未闭合、`E0103` 非法数字字面量 |
| `E02xx` | 语法 | `E0201` 意外 token、`E0202` 期望某 token、`E0203` 意外 EOF |
| `E03xx` | 特性门控 | `E0301` 使用了当前阶段未启用的特性 |
| `E04xx` | 类型检查 | 类型不匹配、未定义标识符（`E0401`）、未定义类型（`E0443`）、重载歧义等（本段最密集） |
| `E05xx` | IR 生成；类型检查溢出段 | `E0501` 代码生成阶段错误。`E04xx` 已用尽（E0401–E0499），之后新增的类型检查 / 声明期码顺延到本段：`E0500` attribute 实参非常量、`E0502` 基类型成环。`E0503`（泛型实例化展不完）是 emission 层**唯一**的用户诊断：这个事实只在单态化展开时才存在，由 `SpecializationGuard` 在工作表超过上限时报 |
| `E06xx` | 包 / 导入解析 | `E0601` 跨包同全限定名、`E0606` 本包遮蔽导入（见下）；`W0603` / `W0604` 导入相关警告 |
| `E09xx` | Native / 测试 / 声明指令 | `[Native]` FFI 约束（含落点 `E0919`）；`[MethodImpl]` 形态（`E0918`）；`[StructLayout]` / `[FieldOffset]` 形态与布局语义（`E0921`/`E0922`）；`[Test]` 家族的位置 + 签名强制（`E0911`/`E0912`/`E0915`，见下） |
| `E10xx` | 调用实参绑定 | `E1001` / `E1002` 参数绑定错误；`E1005` 缺必填实参、`E1006` 实参过多（见下） |

> **`E0601` / `E0606`（跨包同全限定名）**：两个**不同的包**声明了同一个 FQN 时，写全限定名
> 也分不开它们（两者逐字相同），输的那一份在 z42 里**没有任何写法能指到**（C# 有 `extern alias`
> 作逃生口，z42 没有）——故两者都**报错**，修法只能是改名 / 换命名空间。
>
> 二者的差别只在**谁能修**：`E0601`（两个**依赖包**互撞）在**使用位**报（对标 C# CS0433），
> 未被引用则不报——那是两个第三方依赖打架，下游既没用到也无权修，不该挡死他；
> `E0606`（**本包**声明的类型遮蔽了导入包的同 FQN 类型）冲突的两份里有一份是本包自己写的，
> 改名随时可以 ⇒ 直接报错可行动。**注意 `E0606` 与 C# CS0436 的取舍不同**：C# 给 warning，
> z42 给 error，因为 z42 没有 `extern alias` 这类逃生口，"本地恒赢"下被遮蔽那份**永远调不到**，
> 失败形态退化成「no method X on Y」这种答非所问的诊断。
>
> 与 `E0456`（同短名跨 ns，限定写法即可消歧）、`E0458`（同包内重复声明）三者的分工见
> [source-compile.md](source-compile.md)。
>
> **同一组码也覆盖自由函数**（report-crosspkg-duplicate-function）：自由函数的符号表键是**裸名**、
> 连 FQN 视图都没有，且只有裸名一种调用形态 ⇒ 输的那份**永远指不到**，运行期还常常连 warn
> 都没有（输家因惰性加载不被载入）。同 ns 跨包 → `E0601`；同 ns 本包遮蔽导入 → `E0606`；
> 不同可见 ns → `E0456`。
>
> **`E1005` / `E1006`（普通调用实参个数）**：非 `params` 调用里，
> 实参多于形参 → `E1006`；少传且缺位形参**没有默认值** → `E1005`（同包看声明的默认值，跨包看导入签名的
> `$Default` / caller 宏；消息点名缺的形参——同包给名字、跨包给序号，导入签名不带形参名）。覆盖全部调用
> 形态：实例 / 类·基元关键字·ns 限定静态 / 同类无限定静态 / 自由函数 / `ns.func()` / 局部函数 / 跨包构造器
> （本地构造器由 `E0426` 管）。**静态形式调实例方法**（`Int32.ToString(n)`，接收者作首参）只接受
> 「形参数 + 1」个实参，否则同样报这两个码。
>
> **`E0911` / `E0912` / `E0915`（测试 attribute 强制）**：`[Test]` / `[Benchmark]` /
> `[Setup]` / `[Teardown]` 必须是**零接收者**（顶层自由函数或 `static` 方法）、**返回 `void`**、
> **无参数**、**非泛型**、**有方法体**。由
> [`TestAttrEnforcer._passTestAttrEnforce`](https://github.com/z42-lang/z42/blob/main/src/compiler/z42c.symbols/src/Declarations/TestAttrEnforcer.z42)
> 强制（纯语法，挂在 `SymbolCollector.CollectAll`，与 D8 后缀 pass 并列）。规则来源是 runner 的调用
> 契约——runner 反射发现后**无接收者**调用（`[Benchmark]` 另允许恰好一个 `Bencher` 形参，由 runner 传入），实例方法的 receiver 对不上。
> **实参语义**：`E0914`（`[Skip]` 的 `reason` 必填非空；`[Skip]`/`[Ignore]` 须与 kind attr 同贴）、
> `E0917`（`[Timeout]` 的 `milliseconds` 必填且为正）与位置/签名同 pass；`E0913`
> （`[ShouldThrow<E>]` 的 `E` 须派生 `Exception`）需符号表走基类链，落在相邻的语义相 pass
> `_passTestAttrSemantic`。`E` 在符号表中解析不到时**刻意不报**（跨包/表不完整会误伤）。

> `E0203`（意外 EOF）除标示语法错，还兼作 REPL **可恢复不完整**信号：parser 在「缺 token 且当前 token
> 为 EOF」时置 `DiagnosticBag.IncompleteAtEof` 并报此码，REPL 完整性探针 `Completeness.IsIncomplete`
> 据此判「输入没写完、需续读」。机制见 [REPL 输入完整性判定](../toolchain/repl.md)。

完整码表以 `DiagnosticCodes.z42` 的常量为准（每个码是一个命名常量，如 `ExpectedToken = "E0202"`）。

## 运行期错误

运行期错误**不用错误码**：VM 抛出类型化的 z42 异常（如 `Std.InvalidMarshalException`），调用方 `catch` 具体异常类后读 `Message` / `StackTrace`。这样运行期错误走语言自身的异常机制，与编译期诊断码是两套独立体系。

## 新增错误码

在 `DiagnosticCodes.z42` 对应阶段段内加一个命名常量（选段内下一个空号；类型检查段 `E04xx` 已满，顺延到 `E05xx` 的空号），产生诊断处引用该常量。错误用 `E` 前缀、警告用 `W`；`Severity` 按是否阻断编译选 `Error` / `Warning`。
