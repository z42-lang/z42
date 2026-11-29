# 运行时模块边界

> 代码：`src/runtime/src/`、`src/runtime/crates/`
> 相关：[组件化运行时](componentized-runtime.md)、[VM 总体架构](vm-architecture.md)、[嵌入机制](embedding.md)
> 当前：普通 host 不暴露组件管理输入，VM 装配归 vm，原生来源许可归 loader；剩余低层上下文可达面与跨域编排见下表。

## 概述

目录已经分开，但可见性、状态所有权和访问入口仍跨越目录边界。组件管理属于 VM 内部设施；
普通宿主表达加载、执行模式和诊断请求，VM 使用统一能力接口，具体组件通过装配适配器接入。
文件名与这些职责对应，消费者不感知实现文件移动或组件改名。

## 设计目标与约束

区分三种接口：普通宿主契约、VM 内部访问门面、同构建组件间协议。它们的受众、版本约束与可见性不同。
`components::api` 是 crate 内部能力门面；同构建 C 协议位于 `components::abi`，核心身份/布局桥位于 `components::bridge`。
components 命名空间只公开同构建必需的 abi/bridge 子模块，内部 api 和管理子模块不对 crate 外开放，host 不转出协议符号。
独立 interp/JIT/profiler crate 所需的最小协议仍需跨 crate 可见，但不通过 host 提供，也不包含通用组件管理实现。

收口保持 GC 根、写屏障、暂停协议、
代码租约、VM/worker 身份及明确请求失败的行为；不靠静默降级、兼容别名或逐指令动态查询消除表面引用。

## 方案与决策

### 已封闭的访问边界

VM 程序准备、执行角色查询和分析请求通过内部 `components::api`。基线/优化角色绑定由每 VM 的组件注册表保存，
先验证提供方存在、角色唯一及接口版本/大小/对齐，再创建实例；消费者不传 interp/JIT 的组件 ID。
附着返回成功但未登记所需引擎仍失败。执行循环继续使用准备时注册的引擎，不逐指令查询组件表。
引擎注册表及共享执行状态仅在 Runtime crate 内可见。解释器、JIT 通过同构建桥登记引擎和 tier，桥要求后端代码覆盖 VM 的使用期。
`exec::invoke_mode` 按当前上下文取引擎。托管平台能力通过 `components::api` 查询注册和来源状态。

支持性查询只核对目标能力，候选查询只读路径与已装入映像缓存；Android 未知的裸库名不会因查询触发装入。
显式准备仍可交给系统加载器按名称装入并校验。独立后端对核心模块使用私有导入，不再通过自身批量再导出。

对象协议定义在 object/protocol.rs，以不透明的上下文/错误类型参数连接提供方，不引用 exec/context 实现。
每 VM 的协议表由 Core 保存，worker 借用同一份不可变服务；exec 只保留托管 ToString 调用、异常与字符串物化。
独立执行组件经同构建 bridge 读取服务，协议表不拥有 VM/托管值，也不增加逐指令注册表查询。

通用代码映像由 loader/code 装入、缓存与保活，组件和独立 native 库共用，不解释消费者 ABI。
默认 native 路径归 loader/native_paths，host 为独立库提供路径时不再经过 components。
PAL 保留底层开库与符号原语；组件层只持有 loader 代码句柄和组件契约/实例依赖。

main.rs 只依赖 std/libloading，加载 libz42 的 z42_main_v1。命令行参数和环境由 Core 中 cli feature 下的私有 main_command/main_startup 处理，再经 VM 的 LoadedProgram 运行程序。入口无 Rust 参数，由库读取本进程 OS 参数并返回退出码。SDK 只有 bin/z42vm，native 不安装额外 exe。
Rust 和 C 的一次性宿主入口通过会话的 FileResolver 按逻辑文件名提供应用、配置与依赖。
CLI 和隔离运行由来源适配层解析路径和目录，经 VM 的内部文件启动入口传给加载器。公开 `LoadOptions` 通过 `FileResolver` 接收托管包依赖。VM 负责执行与退出报告。

领域根提供稳定消费契约：`exec::{invoke, invoke_mode, Engine, Initialization, TierBackend}`、
`diagnostics::{RuntimeCounters, CounterSnapshot, RuntimeEvent}`、`object::ObjectProtocol`。
engine/init、counters/observer、protocol 实现模块私有；实现文件移动只需调整所属模块的声明与显式导出。
模块内的实现引用不做机械改写，也不建立总括所有领域的 prelude。正向 doctest 与私有路径 compile_fail 验证这条边界。

宿主启动入口通过 `LoadedProgram` 设置应用参数、调用入口和报告退出。打包组件与 JIT 验证通过
`components::bridge::verification_context` 借用程序的上下文，以检查实际装配的后端、隔离状态和生命周期。

配置门面把大对象分配门槛交给 `GcConfig`。每个堆构造时固定门槛，TLAB 和加锁分配共用该堆的块分类，
字符串元数据缓存查询所属堆的策略。

gc / object / metadata 的实现子模块可见性棘轮第一档：零 crate 外消费者的子模块（gc×12——heap 内部/
epoch/footprint/tlab/var_region/side_bits/soft_registry/trace/types/mode/to_vm/config，metadata 的 types/
reflection_types，object 的 types/header）收 `pub(crate)`，跨引擎词汇（gc 的 walk/satb 与根再导出、
metadata 的 ids/dispatch/resolve/statics/builtins、object 的 value/string/array 与根再导出）保持公开；
三域各加 compile_fail doctest 门，后续新增 pub 子模块须先证明外部消费者。

exec 的激活与调用机制词汇从根导出：`exec::{frames, stack_alloc,
args, outcome, forward, indirect_return, type_param_env, builtin_abi, builtins}` 为稳定消费契约
（`call` 目录收 `pub(crate)`，engine_guards 等实现文件不再转出）；后端与集成测试的深路径
`exec::call::*` 全部迁移，compile_fail doctest 锁定。帧栈的读写保留在执行层，采样器通过同构建桥读取所属线程的帧名，崩溃处理器通过内部入口读取所属帧或其他线程的发布深度。
解释器和 JIT 经执行状态领用、归还寄存器文件。执行层封装池实现，帧退出根栈后才能归还寄存器。
栈对象、栈数组、值 struct 和帧内临时值的 arena 归执行层。解释器和共享指令操作经执行状态分配，GC 经执行状态扫描引用根。
后端通过类型化入口创建和查询 ref、原生缓冲视图和 struct 数组元素描述符。arena 长度与分配在同一把锁下更新。

loader 与 interop 的双向引用已收口为单向：装载事务（Tier 1 类型库 `load_library` 与自描述模块
`load_native_module`：开库 → 校验描述符 → 注册 → 记入每 VM 映像缓存）整体归 `interop::install`，
loader/native 只留纯代码来源服务（开库、路径策略、映像缓存、符号解析），不再引用 interop；
Interop 向 `loader::native::resolve_symbol` 提供当前 VM 的原生策略，并按需借出映像缓存和候选路径服务。
Loader 先处理已链接来源。只有运行时装入获得许可后才借用缓存，缓存未命中时才取得候选路径。

对象表示的两条反向边已收口：环境堆附着（HeapGuard / current_heap / epoch）归 `gc::ambient`——它是 GC 分配服务
的线程级形态；载荷身份词汇 `ContextId` / `AssemblyId` 由 `object::identity` 拥有，loader 经再导出保持注册表路径。
`TypeDesc.id` 的 TypeId 仍指 metadata（见缺口表）。

进程级 `runtime_config()` 的消费面已分类钉死：CLI/启动与 host 运行策略（进程语义）、config 自身、
loader 的融合输入与 native 路径默认（文档钦定的进程装载策略）、corelib 的 `__cfg_*` / 应用属性
（托管查询面）为合法进程级读取；`vm/defaults` 默认构造按进程快照捕获（每 VM 模型的正确形态）；
后端生产读取为零。原最后一个裸读取点（worker 线程栈尺寸在 spawn 时查进程配置）改为 `VmConfig`
构造时捕获进 `VmCore::vm_thread_stack_size`，spawn 只读快照。

token 家族已整族下移 object：`define_token!` 家族（TypeId / FnId / StaticFieldId / BuiltinId /
TypeKeyCell / `alloc_type_id_block`，零 crate 依赖）从 `metadata/ids/tokens.rs` 迁至
`object/tokens.rs`——身份原语归表示层，与 `object::identity` 的 ContextId / AssemblyId 汇成完整的
跨域身份词汇家；`metadata::ids::tokens` 以模块再导出保活铸造/注册侧路径（全仓引用零改动）。
对象表示对 metadata 的身份依赖就此归零，缺口表清空。

C 适配归能力所有者转长期留档：C 适配五文件已拍平回 host 根（与 Rust 宿主面同层，单一 C 面、集中可发现）；
分域搬移的触发条件为出现第二个 C 面（per-domain 头文件）或适配规模显著超出五文件，届时随真实
能力边界分域，不预做分散。

协议内依赖身份已收口：`RuntimeApi::query_component` 的按 ID 查询在生产构建回答 UNAVAILABLE——
组件依赖一律经描述符的依赖闭包由管理层解析（`get_service` 按语义服务获取不变）；真实现仅内部
测试构建注册。另清三处可见性收口遗留的孤儿再导出（object/header 的 marks glob、gc 的
loh_bytes/VarChunkReclaim 测试专用项转 cfg(test) 门控）。
会话内 zpkg 定义共享已落地（C# ALC「已加载即共享」规则）：`loader::ImageCache` 以内容哈希为键，
`loader::program::prepare_startup` 的三个装载点（resolver 命中、prelude、依赖文件队列）与 C 会话的入口字节都经
它解码-or-共享——同一 zpkg（标准库居首）在会话内只解码一次，函数 IR 与定义数据经 `PackageImage`
的 Arc 跨程序共享（`Module::from_image` 浅包装）；类型表/静态/派发缓存仍每 VM 独立（实例化状态，
对应不同 ALC 各自的 RuntimeTypes）。Rust 宿主的 `load_file/load_bytes` 保持无缓存路径不变，
`load_bytes_with_cache` 为带会话的入口。

初始化层级已钉为契约：会话 = 进程配置/输出/共享解码缓存；每次 load_zbc = 独立加载单元
（依赖闭包合并、独占 VM，类型表/静态互不可见；依赖 zpkg 按内容共享定义——ALC 规则）；invoke =
每模块一次性托管初始化、失败终态。C initialize 不等于任何模块已初始化；一个模块的 fatal 只终结
该模块。文本见 embedding.md「为什么是这个形状」与 z42_host.h 头注。

元数据解析已按最小视图运行：`metadata::resolve::ResolveServices` 只暴露函数/builtin/静态字段身份查询与
类型加载查询/结算，`vm::VmResolveServices` 提供实现并拥有入队与排空时序（「可观察的已解析函数其类型已登记」
次序保持不变）；独立后端经 `components::bridge::resolve_function_tokens` 装配视图，resolve 模块不再接收 VmContext。

组件静态装配协议由 components 所有：Rust 最终组合根使用 `components::abi::register_static_component`，C 使用 `z42_component_register_static`。
登记只保存进程寿命工厂，空指针/冲突以组件状态返回，不依赖 host 会话或错误槽。
C 声明统一维护在 `include/`（宿主声明 `z42_host.h`、组件链接 `z42_components.h`）；`include/z42.h` 是 native 的统一聚合入口。
打包将只聚合、不单独安装的声明内联进伞头，输出平铺的 `native/include/z42.h`；workload 的 include 与 modulemap 不随实现目录变化。
这个发布聚合入口不等于 Rust host 的组件管理 API。

### 架构棘轮

`src/arch_scan.rs` 把 `src/` 与三个后端 crate 的生产代码解析成语法树（测试文件与 `cfg(test)` 项不计），
统计两类数字并对照 `src/arch_scan_baseline.txt`：

- `cell <owner> <target>`：owner 下有多少个生产文件通过 crate 路径命名 target 模块。
- `byname <owner> <kind>`：按名字识别类型的次数，即 `try_lookup_type` / `try_lookup_function` 调用、
  `x.name ==` / `!=` 比较，以及 `type_names::*` / `type_param_markers::*` 的使用。

任一记录只许下降。新增跨模块引用或按名查找时，先把它移到所属模块；确属下表未收口的债务时，
在同一改动里至少移除等量的同类引用。基线随代码一起提交；在 `src/runtime` 下用
`Z42_ARCH_BASELINE_WRITE=1 cargo test --lib arch_scan` 重新生成，产出的差异按代码审查。

### 当前可核对的缺口

vm/mod.rs 只负责共享 Core 与线程视图的组合、布局、构造和生命周期。缺符号裁决已归 exec/exception，
异常交接直接归 ThreadExecState，静态默认值物化归对象执行层；不能将托管异常/GC 分配搬入纯 metadata。
加载查询、帧/GC 暂停协作和计数聚合已分别归 loader、exec/threads 与 diagnostics。组合层通过所属服务调用，
不把带有完整 VmContext 的 impl 块分散到其它目录当作解耦完成。

| 缺口 | 代码证据 | 影响与目标 |
|---|---|---|
| 两后端各写一份同一语义，且已漂移 | JIT 分配不判严格 OOM，闭包环境分配失败走 `unreachable!`（`crates/z42-jit/src/jit/helpers/object.rs`、`closure.rs`），解释器抛 `OutOfMemoryException`；JIT helper 把内部错误降成可捕获的字符串异常（`jit/helpers/mod.rs` 的 `raise`）；歧义判定只在解释器回落路径（`jit/helpers/call.rs`） | JIT 下 OOM 与内部错误的行为不同于解释器。目标：共用实现归 `exec::ops`，两后端只做寄存器适配，helper 状态能表达内部错误 |
| 逐包注册体有两份 | `loader/lazy/registry.rs` 的 `load_zpkg_file` 与 `register_loaded_program`；`seed_impls` 与继承补全不收敛的告警只在前者 | `ModuleLoader.Load`、REPL 加载的模块上 `GetInterfaces` 看不到跨包接口。目标：一个 `register_decoded` |
| 包初始化器的归属判定有两个谓词 | `metadata/statics/cctor.rs`：`pending_module_owns` 精确包含，`failed_module_owning` 走 `module_owns_symbol` | 同一静态字段对两处答案不同。目标：统一用 `module_owns_symbol` |
| 类型名到描述符的映射有三份 | `Module::type_registry`、`LazyLoader::type_registry`、`TypeTable`；消费点先查入口模块、再查 loader、再按 `base_unmerged` 复查（`exec/ops/obj_new.rs`、`exec/ops/cast.rs` 等） | 继承补全只修 loader 那份，漏复查就读到旧 vtable。目标：loader 注册表是唯一的名字到描述符映射 |
| 解码带副作用，依赖包经映像缓存丢失融合尾 | `prepare_module` 在 `loader/package/decode.rs` 与 `loader/program.rs` 各调一次；`loader/image_cache.rs` 命中只恢复 `type_registry` | 入口模块重复分配 TypeId；会话缓存下依赖包没有超级指令。目标：解码纯化，单一 prepare 漏斗 |
| 一个包的注册编排分散 | `loader/package`、`loader/program.rs`、`vm/assembly.rs`、`loader/runtime_modules.rs`、`loader/lazy`、`metadata/state.rs`、`exec/init.rs`（`register_cctor_of`） | 注册次序没有单一所有者。目标：一个注册漏斗，cctor 登记随描述符 |
| 内联缓存有三个所有者 | 声明在 `metadata/state.rs`，填充在 `exec/ops`，清空在 `loader/runtime_modules.rs` | 目标：`ThreadRuntimeState::invalidate_all()`，loader 不再逐个清缓存 |
| 托管异常走旁路通道 | 反射与原生调用先 `exec().set_pending_thrown(..)` 再 `bail!` 魔法串（`corelib/core/reflection/invoke.rs`、`interop/native_call.rs`、`exec/ops/stringify.rs`）；`BuiltinError::Legacy` 把内部错误降成 `Std.Exception` | 隐式的线程局部通道横跨三个模块。目标：`Err(BuiltinError::Thrown(..))`，退役 `Legacy` 与 `reentry` |
| 组合根分散且成环 | `composition.rs`、`vm/defaults.rs`、`vm/mod.rs`、`vm/wiring.rs`、`vm/assembly.rs` 各有一段构造；`vm` 反向引用 `composition`；每次 load 都调 `init_runtime_config` 并丢弃错误 | 构造与析构次序没有单一所有者。目标：构造入口归 vm，进程配置在会话建立时安装一次 |
| 活 VM 注册表在诊断里 | `diagnostics/crash_report.rs` 的 `VM_CORES`，由 `vm/wiring.rs` 登记 | diagnostics 因此依赖 vm、gc、threads。目标：注册表归 vm，崩溃报告只留信号处理 |
| mutator 挂接没有 RAII | `vm/mod.rs` 里 `register_context` 与 `attach_mutator` 是两次调用；`threads/state.rs` 的 `VmContextPtr` 手写 `Send` / `Sync` | 目标：一个守卫完成注册、挂接与撤销 |
| 宿主输出契约在内置库里 | `corelib/io/mod.rs` 的 `HostSinks` 与线程局部 `HOST_SINK_ACTIVE`，只有调用宿主入口的线程置位 | worker 线程的 `Console` 输出绕过宿主 sink。目标：每 VM 属性，归 host |
| Monitor 的数据与行为分离 | 数据在 `object/monitor.rs`，`impl Monitor` 在 `threads/monitor.rs` 并引用 `VmContext`、`Blocking` | 目标：状态机回 object，阻塞适配留 corelib |
| 编译器发射的 VM 语义 builtin 住在 corelib | `corelib/core/union_frame.rs`、`corelib/core/convert.rs` 里的 `__union_*`、`__box_*` 转发回 `exec::ops` | 调用路径多绕一层 builtin 表。目标：归 exec 自有的描述符模块 |
| 测试门面进入生产代码 | 解释器经 `#[path]` 编进核心 crate（`lib.rs`），`z42_test_facade`；`components/backends.rs` 的 `cfg(test)` 枚举变体与 `registry()` 预注册 | 单测走的不是生产装配路径。目标：解释器采用 JIT 的测试配方后删除门面 |
| CLI 与 AOT | `config/cli.rs`、`config/render.rs` 在所有构建里公开；AOT 在 CLI、C ABI、平台能力上报可用但未实现（`components/backends.rs`、`exec/engine.rs`） | 目标：CLI 模块随 `cli` feature 私有；AOT 停止广告 |
| 泛型在运行期按名字识别 | 导入的泛型实例化没有 TypeId，`is` / `as` 首次判定仍走字符串比较与名字链遍历，之后按 (定义, 实参条目, 目标) 记忆（`exec/ops/cast.rs`）；类型实参是 `String`（`object/types/type_args.rs`）；标记靠字符串替换（`exec/call/type_param_env.rs`）；泛型祖先是属性里的字符串模板（`object/types/type_desc.rs`） | 目标：实例化惰性物化身份，类型实参改成驻留的结构化句柄 |
| 对外面没有区分宿主与后端 | 领域根全部 `pub mod`，`#[doc(hidden)]` 只标组件与测试钩子 | 目标：后端所需事实集中到 bridge，其余按模块收 `pub(crate)` |

这些是源码中的具体依赖，不是 Cargo 生产依赖环的证明。生产 core 不依赖具体后端，测试 dev-dependency 和
测试门面的内联路径另行统计。模块引用与按名识别类型由架构棘轮守住；可见性与实际消费者仍靠评审。

### 目标访问关系（未全部实施）

```mermaid
flowchart TD
    H[host：宿主请求与结果] --> V[VM 装配与程序会话]
    V --> A[components::api：内部能力门面]
    E[VM 服务准备与诊断请求] --> A
    A --> M[组件管理：能力绑定与实例]
    M --> L[loader：代码来源/依赖/符号/保活]
    M --> P[最小同构建协议与适配器]
    P --> I[interp / JIT / profiler 实现]
    V --> N[interop：描述符/编组/原生实例]
    N --> L
    V --> C[Core 与子系统状态]
```

图中的箭头表示准备/访问流程；具体组件通过协议回调注册能力，不表示 core 在 Cargo 中链接具体实现。
执行热路径在准备阶段获得 Engine 等能力，后续直接调用已绑定接口。组件门面不成为转出全部 VM 类型的新总括模块。

仅将 `backends::attach` 换成 `api::attach(INTERP_COMPONENT)` 仍会泄露具体实现身份，不能达到实现透明。
目标接口按执行角色、堆快照、CPU 采样等稳定能力请求服务；管理层将其绑定到选定提供方与版本，
再在内部使用组件 ID 构造依赖闭包和实例。基线与优化引擎属于不同语义角色，即使接口形状相同也不会混选。
未配置的多提供方歧义与能力缺失均显式报错；能力查询仍不触发绑定、装库或创建实例。

组件实例间的语义依赖决定创建/销毁顺序；代码/外部依赖的装载由 loader 处理。普通 Rust/Cargo 依赖已在构建时组合，
不因拆成 crate 而增加运行时加载。三类 crate 的实际接入关系见[组件化运行时](componentized-runtime.md#1-库边界)。

### 宿主输入与初始化分工

main.rs 动态加载共享 Core 的进程入口；Core 的 cli feature 下解析参数、环境和相对路径，C 绑定和其它平台也消费同一 VM 服务契约。
同构建 Rust 宿主使用 Rust 接口；需要 C 互操作的边界才使用版本化 C 布局/回调，不跨 C ABI 传 Rust trait 对象。
VM 组合层提供单一准备流程，平台适配只转换输入，不复制模块初始化和包加载实现：

```text
CLI/C/Rust 输入 → 功能请求与配置快照 → 入口 zpkg/依赖解析及验证
→ Core/环境服务 → 元数据链接 → loader 准备代码 → components 绑定/实例
→ 发布已加载程序 → 首次调用的一次性托管初始化 → invoke
```

C initialize 当前建立进程单例宿主会话，不等于创建一个承载所有顶层模块的 Core；每个 LoadedProgram 仍拥有自己的 VM。
上述收口保留这一隔离行为和初始化失败终态，后续若改变生命周期需单独定义行为契约。句柄表由共享嵌入会话持有，值编组由 Rust 和 C 复用，C 线程错误通道归 C 适配，
参数来源/进程退出/hooks 归 CLI 宿主，Core 构造与服务/模块准备归 VM。C 导出及 .h 随实际能力所有者维护，SDK include 只聚合分发。

### 状态与协议归属

| 所有者 | 保存/提供 | 消费者需要什么 |
|---|---|---|
| host | VM 宿主功能请求与环境服务契约 | 功能级请求与结果，不是组件注册表、CLI 实现或 C 句柄表 |
| VM 装配层 | 构造输入、启动顺序和失败发布边界 | 接受显式配置及服务，产生可调用程序 |
| components 管理实现 | 能力到提供方的绑定、工厂缓存、实例依赖闭包、每 VM 实例及 loader 代码句柄 | 内部 api 的准备/能力查询；不让消费者传实现 ID，不返回可修改的 OnceLock，不保存映像缓存 |
| exec / diagnostics | 引擎与观察/采样的消费契约 | 装配时绑定的接口；不决定组件库路径或具体实现 |
| 同构建协议层 | 描述符、版本、身份、接口表及最小桥接 | 仅给 VM 与组件适配器；不是普通宿主 SDK 扩展面 |
| loader / interop | loader 拥有代码来源/装载依赖/符号/保活；interop 拥有描述符/编组/原生实例 | 窄接口与 VM 装配连接，不互相承担完整装入事务 |
| object / GC / threads | 表示、屏障、分配、暂停与根协议 | 共享必要数据契约，通过回调适配，逐步减少实现穿透 |

## 实现

### 文件命名与职责映射

模块有多个实现和测试时按所有者集中到目录，根目录不以 vm_* 等前缀代替模块组织；短小入口测试可以内联。具体实现移动通过模块声明和显式导出吸收，C 句柄从 host 根导入，不将 entry.rs/module.rs 等文件名公开为依赖路径。

同名并不自动等于重复实现：PAL 的 unix/windows/wasm 文件是同一契约的平台镜像，保留对称命名。
下表是职责收口后的候选名，未改名的文件仍在左列路径；最终名称随对应抽象同轮确认，不先制造兼容转发层。

| 当前文件/文件组 | 实际职责 | 候选名称/拆分方向 |
|---|---|---|
| host/abi_config.rs、corelib/core/config.rs、gc/config.rs、JIT config.rs | C 宿主配置、托管查询、GC 输入、JIT 输入 | 宿主配置命名已收口；其余候选为 runtime_config_builtins.rs、gc_config.rs、jit_config.rs |
| host/session.rs、interop/state.rs | Rust/C 嵌入会话；原生模块/类型/buffer 状态 | 宿主会话命名已收口；interop 候选为 native_resources.rs |
| threads/state.rs、loader/state.rs、exec/state.rs、metadata/state.rs | mutator、加载、执行、链接状态 | mutator_state.rs、loader_state.rs、execution_state.rs、link_state.rs |
| 四处 builtins.rs | 组装提供方、声明导出、名称目录、执行派发 | builtin_registry_builder.rs、core_builtin_descriptors.rs、builtin_symbol_catalog.rs、builtin_dispatch.rs |
| components/backends.rs | 来源选择、平台发现、初始引擎注册表 | source/discovery 按职责拆分；装配协调由内部 api 拥有，同构建协议位于 components::abi |
| loader/native.rs、exec/native.rs | 原生库装入/注册；native 调用服务 | native_library_loader.rs、native_module_registration.rs、native_call_services.rs |
| host/mod.rs、diagnostics/mod.rs、diagnostics/exit_report.rs、components/profiling.rs | 功能级诊断请求、退出报告与 profiler 装配 | host 导出功能入口，diagnostics 负责观察与输出，components 负责能力绑定 |
| object/protocol.rs、exec/ops/stringify.rs | 对象能力契约；托管调用/默认文本物化 | 定义与执行桥已按所有者分开；继续检查 exec/ops 中布局/存储事实与执行编排的混合 |
| host/mod.rs、vm/program.rs、vm/assembly.rs、loader/program.rs | 宿主接口、程序会话与装配、产物准备 | host 导出加载与调用入口，vm 持有会话和装配顺序，loader 准备产物 |
| vm/ | Core、线程视图、布局、默认服务与装配 | 多个实现按共同所有者集中；crate::vm 的类型和组件 bridge 消费路径不随物理布局变化 |

`*_config`、`*_policy`、`*_registry` 等后缀表达不同职责。目录本身已足够限定的局部文件不为全仓唯一名机械改名；
对外引用面收口后，具体实现文件重命名只影响其模块声明、适配器和同目录测试。

### 对象相关文件的归属判定

相似文件名需要按实际执行职责判断，不能把带 object/struct 名称的代码整体归入表示层：

| 实际入口 | 源码中的职责 | 整理方向 |
|---|---|---|
| `object/protocol.rs` | 不拥有状态的四个能力回调 | 已归 object；Core 持有绑定，corelib 提供实现，exec 消费 |
| `exec/ops/object/field.rs` | 槽/名称读取、派发缓存、pin 视图和带屏障写入 | 缓存与执行视图留在 exec；堆写入和屏障使用 object::store_field_access/store_field_slot |
| `exec/ops/object/array.rs` | 数组读取/写入、类型实参解析、帧 arena 分配 | 元素编码、带屏障写入及存储地址查询归 object；泛型解析、arena 和执行错误保留 exec |
| `exec/ops/object/struct_leaf.rs` | 布局查询、快照、装箱分配和写屏障 | 布局、装箱、快照和堆叶子写入归 object；类型加载、命名字段编排与帧句柄解析留在 exec |
| `exec/ops/structs.rs` | 当前帧 struct 分配、拆箱、复制及布局解析 | arena 生命周期与 frame_id 校验归 exec；布局事实通过只读查询提供 |
| `exec/ops/object/error.rs` | OpError 到托管异常的物化 | 保留执行层；对象存储层返回自己的错误事实，不构造 VM 异常 |
| `exec/ops/scalar.rs` | 算术、比较、转换和指令错误判据 | 保留执行语义；输入是 Value 并不足以证明属于 object |

object 堆访问接口只接收 Heap、对象/数组句柄、字段位置或已解析的 TypeDesc，不依赖 VmContext、帧、OpError 或 IL。
实现通过 object 根导出，反射和异常栈迹直接使用对象写入接口；普通存储操作不需要动态注册查询。
SATB 删除屏障留在底层存储原语，插入屏障由对象写入接口补齐；struct 数组跟踪实际引用叶子，不能拿来源盒子代替。

`objops` 别名已退役：`lib.rs` 不再转出 `exec/ops/object`，全部消费者（后端、corelib、exec 内部、
集成测试）迁移到 `exec::ops::object` 直达路径，测试文件随改名 object_ops_tests.rs。

## 边界与限制

本页描述当前缺口和目标，不表示公开面已被封闭；架构棘轮只覆盖模块引用与按名查找，可见性层面尚无检查。当前 host、组件模块和后端仍有上表所列公开路径。
普通宿主 API 收口涉及 Rust 签名、C 静态装配头、launcher/workload 胶水与真实 SDK 消费者，需同轮迁移和验证。
GC/对象、线程/执行及元数据共享的数据契约需要单独建模，不能通过把全部目录改为私有或抽一个万能 trait 修复。

核心 builtin/provider 描述归 corelib，通用不可变目录归 interop，host 不再拥有 builtins 登记表。独立模块在首次限定调用时才经 loader 解析自描述入口，interop 校验并登记；lib.rs 的已链接入口清单仅表达链接事实，不在初始化时执行。动态 Core 不依赖 compression 的声明 crate，loader 的静态登记接受任意有效逻辑名，不写死库名单。

VM 组合和装配集中在 vm/，context 目录已删除。帧/arena/异常使用 ThreadExecState，包加载查找使用不持有 VmContext 的 RuntimeLoader，静态存储使用 StaticFields，初始化执行使用 Initialization。DiagnosticsState 汇总计数，ThreadState 管理上下文注册表和锁内访问；vm/mod.rs 提供组合、生命周期和借用。

组件消费 VM 上下文和布局事实的稳定位置为 components::bridge，interp/jit/profiler 不引用 vm 实现路径。bridge 只列出实际类型与常量，不把整个实现模块改名导出。静态初始化失败沿 exec 屏障的异常结果传递，不另设无人写入的全局错误槽；构造缓存纪元直接由 metadata 提供，不经过 loader 的空转发。

普通 host 不公开组件管理配置或查询。默认服务在运行时组合根装配，VM 接收服务工厂并保留原有构造顺序；host 将加载请求转换成内部装配输入并在装配成功后创建 LoadedProgram，assembly 不依赖宿主程序类型。loader 拥有产物入口、native 来源许可、路径与代码缓存。ProfilingState 拥有分析来源/实例，diagnostics 只持有后端能力和注入的准备回调。

## 领域内部目录与稳定入口

对象存储、字段访问、堆外对象、Monitor 和反射载荷直接由 object 拥有，私有叶实现经 object 根导出稳定词汇，不再重复嵌套 object 目录。TLS 与 TCP/UDP 集中到 corelib/net，复用网络错误处理与测试辅助，TLS 仍独立受 feature 控制。文件系统接口和 LocalFs/MemoryFs 实现在 pal/fs 内聚合，Rust 与 Wasm 消费者只引用 pal::fs；物理文件位置不成为新的消费契约。
