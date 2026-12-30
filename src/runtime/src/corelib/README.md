# corelib/

## 职责

z42 VM 的**原生 builtin 层**：为 z42 标准库（`Std.*`）里那些无法用纯 z42 表达、
必须落到 Rust 的能力（IO、文件系统、反射、进程/线程/网络、加密、GC 控制…）提供
native 实现。builtin 一律写成类型化 Rust 函数（builtin ABI v2，`#[builtin]`，见下「加一个
builtin」），由 `corelib/builtin_registry.rs` 拼接核心库描述符，再通过 interop 注册为 `z42.core` 提供方；诊断与测试 IO 支持分别注册为 `z42_diagnostics` / `z42_harness`，
由解释器 `Instruction::Builtin`、JIT `jit_builtin` 和 `[Native]` 包装函数的折叠调用经
`invoke_builtin` 调用——实参原地从调用方寄存器读。

**不做**：语言语义（在 `interp` / `jit`）、静态产物定义（在 `z42-zpkg`）与运行时链接状态（在 `metadata`）、
GC 堆本身（在 `gc`）。终端脚本适配属于 `crates/z42-repl`，压缩脚本适配属于 `crates/z42-compression`，TLS 与原生加密后端属于 `crates/z42-crypto`。凡能用纯 z42 写的（StringBuilder / List / Assert 等）都已从
这里下沉到 stdlib 脚本，corelib 只保留真正需要 Rust 的最小面。

纯值格式化和盒装值哈希由 object/value 定义；corelib 保留 builtin 调用、参数检查与装箱编排，原公开格式化路径直接再导出同一实现。

对象 GetType、默认 ToString、按名称与泛型实参构造 Type 的实现由门面登记进 VM 对象协议。VM 执行层经自身私有协议服务调用，核心库仍负责反射对象物化；默认 ToString 仍返回 Rust String，由执行调用方在原位置分配托管字符串并映射错误。

反射调用、attribute factory 和线程 action 经 `exec::engine` 的每 VM 注册槽回调脚本；
调用参数、类型实参与 `ExecOutcome` 由 VM 调用协议承接。

平台查询中的后端可用性经 `application.rs` 由 VM 装配层注入，corelib 不直接依赖 `components`。诊断与 GC 内建调用 diagnostics 的堆分析操作，将结果转换为托管值与异常。

## 功能索引

| 功能 | 入口 / 文件 |
|------|-----------|
| 隔离应用执行 / 退出报告 / 后端可用性 | `application.rs` 私有服务，由 VM 装配层注入，worker 复制函数指针 |
| builtin 实现与登记 | 各功能模块生成 DESCS；`corelib/builtin_registry.rs` 只拼接核心库；VM 装配层将 corelib provider 交给 interop 通用注册器冻结。名称/ID 查询在 `metadata/builtin_catalog.rs`，分发在 `exec/call/builtin_dispatch.rs` |
| builtin ABI v2：类型化实参 / 返回值、`BuiltinError` 与异常类、`blocking` | **`exec/call/builtin_abi/`**（`args.rs` / `ret.rs` / `error.rs`；宏在 `crates/z42-rs/macros/src/builtins_attr.rs`） |
| 值转换 / 解析（`Parse` / `TryParse`）/ to-string / Murmur3 | `core/convert.rs`（`typed` 模块，ABI v2）；纯值格式化从 object/value 直接再导出；编译器发射的装箱/接口投影/值等值/异步桥接内建归 `exec/ops/semantic_builtins.rs` |
| 控制台 IO（print / readline：`typed` 模块，ABI v2；有宿主 sink 就交付它，否则写进程 stdout / stderr，读 stdin 与写进程流都 park）/ TestIO 捕获（sink 栈）；sink 本身归 `pal::console`，经 VM 取得 | `io/mod.rs` |
| 字符串操作 / 字符（含 UTF-8 存储探测 `__str_index_of_any_ascii` 与 bulk 原语 `__str_copy_utf8` / `__str_from_utf8` / `__str_to_chars` / `__str_substring` / `__str_concat_parts` / `__str_concat_parts_utf8` / `__str_split` / `__str_join`：Substring / StringBuilder.ToString / Join / Concat / Split 的底座，一次拷贝取代逐字符 builtin 派发）| `core/string.rs` / `str_meta.rs` / `core/char.rs` |
| 数学（含 `FusedMultiplyAdd` 与 64×64→128 高位乘 `BigMulHigh`） | `core/math.rs` |
| 硬件位运算 / 显式字节序非对齐读写 / 128 位 SIMD 原语（`BitOperations` / `BinaryPrimitives` / `Vector128`） | `core/bitops.rs` / `core/simd128.rs` |
| 文件系统 / FileStream 句柄 / env / 时间（`typed` 模块，ABI v2：.NET 口径的 IO 异常 `fs_error`、文件 I/O 一律 park、句柄表锁外做系统调用；路径型操作走本 VM 的 `pal::fs::Vfs` 句柄 `VmContext::vfs`，返回 `io::Error`） | `io/fs.rs` |
| 文件、子进程管道、TCP/UDP、TLS 共用的 byte[] 参数检查与拷贝 | `io/buffer.rs` |
| 对象内建（GetType / RefEq / HashCode） | `core/object.rs` |
| **反射**（`Std.Type` / `Std.Reflection.*`：枚举成员、attribute、反射调用、Activator、模块加载） | **`core/reflection/`**（子目录，见下「核心文件」） |
| 值类型 struct 字段布局复现（反射读写内联/装箱 struct） | `object/types/named_struct_layout.rs` |
| 程序集加载上下文（`AssemblyLoadContext`） | `core/assemblyloadcontext.rs` |
| 运行时诊断 / 计数器 / profile | `core/diagnostics.rs`，host 单独注册为 `z42_diagnostics` |
| 运行时设置只读查询 / 应用自定义属性 | `core/config.rs`（`Std.Runtime.RuntimeConfig`）/ `core/appprops.rs`（`Std.Runtime.AppProperties`） |
| `available!(X)` 运行期回落 | `core/symavail.rs` |
| 数组内建（含基元与字符串区间查找） | `core/array.rs` |
| GC 控制（collect / 阈值 / 快照） | `core/gc.rs` |
| 基准计时 | `core/bench.rs` |
| 子进程（`typed` 模块，ABI v2：并发排空三路管道、取消树杀、等子进程一律 park）/ 优雅中断信号（`InterruptHub`）/ 平台 / 系统信息 | `os/process.rs` / `os/signals.rs` / `os/platform.rs` / `os/system.rs` |
| 线程 / 同步原语底座 Monitor（不含值，Mutex/RwLock/Channel 由 z42 写在其上；`typed` 模块，ABI v2：误用抛 `LockRecursionException` / `SynchronizationLockException`，争用时的等待 park）/ 锁争用探针 | `core/threading.rs` / `core/monitor.rs`（含可 park 的阻塞适配与争用探针）；机制见 [sync-primitives.md](../../../../docs/internals/src/runtime/sync-primitives.md) |
| 网络（ABI v2：`__tcp_*` / `__udp_*` / `__dns_lookup`，.NET 口径的 `SocketException` 等从 Rust 抛、会阻塞的一律 park） | `net/mod.rs`（hub）+ `net/{tcp, udp, error, listener, unsupported}.rs` |
| 操作系统熵源（`__crypto_random_bytes`） | `core/crypto.rs`（TLS/证书与原生密码学后端位于独立 Tier 3 模块 `crates/z42-crypto`） |
| 测试宿主（隔离跑 golden） | `tests.rs`（+ `core/reflection/module_load.rs` 的 `__run_goldens_isolated`）|

Monitor 的状态与所有权转换（取得、释放、等信号后重新持有）定义在 `object/monitor.rs`；`core/monitor.rs` 把它们包成可 park 的阻塞操作、映射托管异常，并接上争用探针与 builtin。

## 基础用法

**加一个 builtin**（新增一条需要 Rust 的 native 能力）——一律用 builtin ABI v2：

1. 在对应类别文件的 `#[z42_rs::builtins]` 模块里写一个**类型化函数**（没有就建一个 `pub(crate) mod typed`）：

   ```rust
   #[z42_rs::builtins]
   pub(crate) mod typed {
       use crate::exec::builtin_abi::BuiltinError;
       #[builtin(name = "__foo_bar", pure)]
       pub(crate) fn foo_bar(s: &str, n: i64) -> Result<String, BuiltinError> { … }
   }
   ```

   实参类型（`&str` / `i64` / `f64` / `bool` / `char` / `Option<&str>` / `&Value` / `RefArg` …）由宏生成的包装器
   直接从调用方寄存器读，null / 类型不符报类型化异常；失败返回 `BuiltinError` 的对应种类（→ .NET 同名异常类），
   **VM 自身的缺陷**才用 `BuiltinError::Internal`（致命，不可 catch）。会阻塞的 builtin 加 `blocking`
   （整段 park 运行，只收发纯 Rust 数据）或返回 `Blocking::new(..)`；会执行 z42 代码的加 `reenters`。
   完整约定见 internals「native ABI §6」。
2. 新建的 `#[builtins]` 模块在 `corelib/builtin_registry.rs` 的 `TYPED` 里加**一行**（模块的 `DESCS`）——之后模块里每加一个
   `#[builtin]` 函数就自动登记，无需再碰表。
3. z42 侧用 `[Native("__foo_bar")]` 声明对应外部函数（stdlib）。

**改语义要换名字**：已发布种子的 stdlib 会跑在新 VM 上，同名 builtin 的签名与返回形状必须兼容
（只把抛出的异常换成更具体的子类是兼容的）。z42.core 里被别的包调用的 `[Native]` 包装（`ProcessNative`、
`TcpSocketNative` / `UdpSocketNative` / `TlsSocketNative` / `DnsNative`）同理——加新方法 / 新类，不改旧方法的形状；
种子不再声明旧名后，core 侧声明与运行时表项、legacy 实现一并删除（native ABI §6.5）。

**lenient 约定**：类型/反射类 builtin 对「无 handle 的合成 Type（数组 `T[]`，及 z42.core
未加载时的 primitive 兜底）」或非预期入参一律返回空数组 / null，不 `bail!`。primitive 正常解析为真 `Std.*` 句柄（`typeof(int)` ≡ `(5).GetType()`）。

## 如何测试验证

```bash
# corelib Rust 单元测试（各 <mod>_tests.rs，含 reflection/reflection_tests.rs）
(cd src/runtime && cargo test --lib)

# [Native("__x")] 声明 ↔ BUILTINS 双向对账（native_decl_tests.rs）：
#   扫 src/libraries/**/*.z42；声明了但表里没有 → 红；表里有但未声明且不在 UNDECLARED_ALLOWLIST → 红。
#   加 builtin 时：要么在 stdlib 声明，要么进 allowlist 并写明原因（编译器直接发射 / VM 内部 / host-only）。
(cd src/runtime && cargo test --lib native_decl)

# builtin ABI v2 本身：宏生成的读参 / 错误映射 / blocking（abi_tests）与 [Native] 桩折叠（interp/forward_tests，含 JIT 对照）
(cd src/runtime && cargo test --lib -- abi_tests forward_tests)

# 反射等端到端 golden（src/tests/reflection/ 等）
xtask test e2e

# stdlib [Test] dogfood（Std.Reflection / Std.IO / … 真实调用 builtin）
xtask test stdlib
```

## 关联文档

- 设计/机制（深入层）：[反射机制](https://z42-lang.github.io/z42/reference/stdlib/core.Type.html)、
  [运行时 IR](../../../../docs/internals/src/formats/ir.md)
- 反射能力的引入/演进：`git log -- src/runtime/src/corelib/`（需求↔迭代可追溯）

进程、线程、文件及启用的 TCP/UDP/TLS 资源表由各自模块的 `State` 持有，经 `VmContext::ext` 查询。
文件 builtin 的应用参数来自 `ProgramArgs` 服务，门面实现该服务并注入，核心库不持有门面类型。
这些状态在创建 VM 时登记进扩展状态（`vm/extensions.rs`），worker 共享同一状态。隔离应用执行和退出报告也消费 `application.rs` 服务。装配层提供加载输入，VM 负责入口和退出报告，核心库保留输出捕获、并行 join 的 park 以及 report-before-exit 顺序。新增资源类别无需向 VmCore 添加具体字段。

## 核心文件

`mod.rs::object_protocol` 提供 `object::protocol::ObjectProtocol` 的具体回调，由 VM 装配注入 Core；契约归 object，托管调用与返回文本的 GC 物化归执行层。

| 文件 | 职责 |
| `resource_registry.rs` | 模块资源表的锁、单调槽号与必需扩展状态查询；阻塞 I/O 的锁边界由调用模块维护 |
|------|------|
| `mod.rs` | 名称↔`BuiltinId` 解析 + `invoke_builtin` / `exec_builtin` 分发 |
| `../exec/call/builtin_abi/` | builtin ABI v2：`BuiltinDesc` / `FromArg` / `IntoRet` / `Blocking` / `BuiltinError` + `raise`（两引擎共用的失败出口）；`test_builtins.rs` 是 `cfg(test)` 的测试用 builtin |
| `corelib/builtin_registry.rs` | 核心库 `DESCS`；corelib 声明核心 provider，interop 冻结目录后生成 BuiltinId |
| `core/reflection/mod.rs` | 具名导出反射操作。核心库注册表从 `reflection::DESCS` 读取按既有顺序编排的内建函数描述符 |
| `core/reflection/type_object/` | `Std.Type` 对象构造、分配和类型身份投影 |
| `core/reflection/type_query.rs` | 类型查询谓词（base / interfaces / members / nested / is_abstract·sealed·value·record·interface·class·primitive·generic / assignable_from / visibility）|
| `core/reflection/fields.rs` | 字段枚举（`__type_fields` + `FieldInfo` 构造，含继承静态字段）|
| `core/reflection/methods.rs` | 方法/构造函数枚举（`__type_methods` / `__type_constructors` + `MethodInfo`/`ParameterInfo` 构造 + 签名解析）|
| `core/reflection/properties.rs` | 属性枚举（`get_`/`set_` 访问器归并为 `PropertyInfo`）|
| `core/reflection/attributes.rs` | custom-attribute 反射（type/method/field/property/param → 调工厂函数实例化）|
| `core/reflection/generics.rs` | 运行期泛型实例化（`MakeGenericType` + `where` 约束校验）|
| `core/reflection/enums.rs` | 枚举反射（names/values/name/parse/is_defined/underlying）|
| `core/reflection/invoke.rs` | 反射调用（`MethodInfo.Invoke` / `MakeGenericMethod` / `Activator.CreateInstance` / `ConstructorInfo.Invoke` / `__invoke_static`） |
| `core/reflection/accessors.rs` | 反射读写字段/属性值（含内联/装箱 struct 的 byte-region 读写 + 写屏障）|
| `core/reflection/methodof.rs` | `methodof(Type.Member(sig))` 运行期支持（编译期已绑定重载，运行期按签名取 `MethodInfo`） |
| `core/reflection/module_load.rs` | 运行期加载模块/字节码（REPL、test 宿主）+ `__run_goldens_isolated` |
| `core/convert.rs` / `io/mod.rs` / `io/fs.rs` / `core/string.rs` / `core/math.rs` / `core/bitops.rs` / `core/simd128.rs` | 各类别 builtin 实现（见「功能索引」）|
| `object/types/named_struct_layout.rs` | 值类型 struct 字段布局复现（供 `core/reflection/accessors.rs` 读写内联/装箱 struct）|
| `<mod>_tests.rs` | 各模块 Rust 单元测试（`reflection` 的在 `core/reflection/reflection_tests.rs`）|
