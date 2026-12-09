# z42 VM 内部实现原理

> 代码：`src/runtime/src/host/`、`src/runtime/src/vm/`、`src/runtime/src/components/`、`src/runtime/src/exec/`
>
> **目的**：记录 Rust VM 的内部数据结构、算法、加载策略与关键设计决策。
> 让新接手者不必阅读大量源码即可理解"为什么这样设计"。
> 面向 VM 开发者，不面向 z42 语言使用者。
>
> 使用者视角请看 `docs/internals/src/formats/ir.md`、`docs/internals/src/runtime/execution-model.md`。

---

## 模块依赖总览

下图表示主要的**服务依赖**：实线从使用方指向提供方，虚线表示装配、注册或注入，
不是执行顺序，也不是全部 Rust `use` 的枚举。`vm` 是组合根，负责连接各域的状态与服务；
它不替代各域的算法实现。现有跨域耦合与尚未收口的接口见[运行时模块边界](module-boundaries.md)。

```mermaid
flowchart TB
    entry["CLI / Rust / C 宿主"] --> host["host：加载与调用接口"]
    host --> loader["loader：包与原生代码加载"]
    host --> vm["vm：Core / Context 与装配"]
    vm --> config["config：设置与快照"]
    vm -.-> comp["components::api：内部能力门面"]
    vm -.-> exec["exec：执行与初始化屏障"]
    vm -.-> services["corelib / threads / diagnostics：服务与观察"]
    comp --> loader
    comp -.-> backend["interp / JIT 执行组件"]
    backend -.-> exec
    host --> exec
    exec --> loader
    exec --> metadata["metadata：每 VM 链接身份与查询"]
    loader --> metadata
    loader --> pkg["z42-zpkg：不可变包定义与解码"]
    loader --> pal["pal：文件系统与动态库原语"]
```

装配从 config 获取设置并转换为各子系统的显式输入。
组件装配先选择来源、校验契约并创建每 VM 实例，再把执行引擎或诊断服务接入 Core。
装配在附着前保留代码租约，解释器和 JIT 经同构建桥登记引擎。实际执行使用 VM 内已绑定的引擎。
`z42-zpkg` 是直接包含的独立模块，不需要组件实例；compression 等独立运行时库通过
loader/interop 按需加载，不进入执行组件依赖闭包。

执行期间的数据与服务关系如下。虚线仍表示注入或回调连接；GC 暂停与根扫描是协议交互，
不能把这张图理解为互不回调的单向分层。

```mermaid
flowchart TB
    exec["exec / 已绑定执行引擎"] --> metadata["metadata：类型、函数与分发缓存"]
    exec --> object["object：Value、对象布局与存储"]
    exec --> gc["gc：分配、屏障与回收"]
    exec --> corelib["corelib：托管内建实现"]
    exec --> interop["interop：原生描述符、实例与调用编组"]
    interop --> loader["loader：来源许可、符号与代码寿命"]
    interop -. "脚本回调" .-> exec
    corelib --> pal["pal：OS 原语"]
    loader --> pal
    gc --> object
    threads["threads：注册、安全点与暂停适配"] -. "暂停与根扫描" .-> gc
    vm["vm：共享 Core 与线程 Context"] -.-> threads
    corelib -. "提供对象协议回调，由 VM 注入" .-> object
    exec --> diagnostics["diagnostics：计数、事件与采样协议"]
    profiler["profiler 组件"] -. "安装观察与分析服务" .-> diagnostics
```

`VmCore` 持有共享堆、元数据、加载器、执行引擎和组件；`VmContext` 持有线程执行视图，
worker 只注册自己的上下文和根，不重新装配组件。object 的字段、数组与 struct 堆写入接口统一执行插入屏障，只接收显式 Heap 与存储描述；
exec 负责 IL、类型解析和帧适配。装箱与快照归 object，具体消费契约见[运行时模块边界](module-boundaries.md)。
`object` 定义通用对象协议，corelib 提供
回调，VM 注入服务；托管调用与异常仍归 exec。`threads` 负责暂停及根适配，gc 决定回收策略。
目录职责索引见 [runtime 源码说明](https://github.com/z42-lang/z42/blob/main/src/runtime/src/README.md)。

## 引擎注册与调用边界

共享运行时位于统一 z42 包，解释器和 JIT 分别位于 z42-interp/z42-jit，互不依赖实现。host 经内部 components::api 请求程序准备，组件层按执行模式选择来源并绑定 Baseline/Optimizing 角色，经同构建 components::abi::ExecutionApi 装配基线 Engine 和 JIT Engine；低层构造的测试默认引擎由 `components::api::engine_registry` 提供，生产宿主显式装配所选组件。`VmCore.exec.engines` 持有每 VM 注册表与一次发布的 TierApi。Engine 接收连续值、寄存器索引或带接收者的借用视图，并返回共享 ExecOutcome。JIT 冷回落经此接口进入解释器原有帧构造；VM 与两个后端不需要彼此的具体帧类型。

TierApi 拥有后端实现并缓存 OSR 阈值。编译槽、编译器、OSR 入口和代码页由 JIT 自己持有；所有 worker 共享所属 core 的注册结果，其他 VM 独立。竞争安装保留首个发布实例，失败候选安全释放；所属模块校验仍由后端执行。

`JitHead.jit` 缓存中立 header 指针。`current_tier` 和 `refresh_tier` 都接收当前 `VmContext`，由它取得缓存槽和所属 Core 的注册表。发布使用 Release，读取使用 Acquire。构造、安装和已有线程进入栈底帧时更新缓存。`exec::push_frame` 通过同一个上下文访问帧栈、安装活动 VM 和堆，并刷新 tier。OSR 后跳计数和阈值比较内联，实际交接才调用注册方法；ref/out 拒绝、frame_id、已有双帧记录和 jit_native_from_interp 增长条件保持。

共享 Call/FnRef 的加载绑定在 `exec/ops/call.rs`；ToString 在 `exec/ops/stringify.rs` 并通过 Engine 执行；加载期 fusion 识别器及缓存形态在 `metadata/fusion.rs`。

对象能力契约位于 `object/protocol.rs`。`ObjectProtocol<Context, Error>` 只保存四个函数指针，
上下文和错误类型由装配者选择，不引用具体 VM 或执行层。corelib 提供 GetType、默认文本和 Type 构造回调，
VM 装配注入 Core；worker 共享所属 Core 的不可变表，不存入 ExecState。
独立解释器/JIT 通过同构建 `components::bridge::object_protocol` 借用已绑定服务，不进行组件注册表查询。
默认文本仍以 Rust String 返回，调用者负责 GC 字符串物化；覆盖 ToString 的托管调用与异常仍由 exec 承接。

## 初始化阶段与所有者

宿主会话、VM 装配和托管初始化有不同寿命。`z42_host_initialize` 只校验宿主配置、
探测可用 corelib 并发布 C 宿主会话；每次 `LoadedProgram::load_file/load_bytes` 才创建该程序的 VM。

| 阶段 | 所有者 | 完成条件 |
|---|---|---|
| 产物准备 | `loader/program.rs` | 宿主解析请求并提供 VFS 和 resolver，Loader 准备入口模块与依赖 |
| 可用性裁剪 | `loader/program.rs` | 由 VM 装配发起，在模块进入 Core 和 token 解析前裁剪并重建受影响索引 |
| Core 构造 | `vm/mod.rs` | 创建堆和各子系统状态，由 `vm/wiring.rs` 连接根扫描、暂停请求与加载上下文回收服务 |
| 主线程注册 | `vm/mod.rs` | 上下文地址固定、登记根扫描地址、启用 TLAB 并绑定 SATB |
| 加载与执行准备 | `vm/assembly.rs`、`RuntimeLoader`、`metadata/resolve` | 登记 cctor、安装并播种惰性加载器、准备 token |
| 组件装配 | `components`、`vm/assembly.rs` | 创建组件、连接执行后端，之后发布 LoadedProgram |
| 调用准备 | `vm/program.rs`、`exec/call/entry.rs` | 参数钉根，首次调用清理静态存储并排空待加载类型队列 |
| 托管初始化 | `exec/init.rs` | 执行访问屏障保证包和类型初始化的执行、等待与失败传播 |

`drain_pending_type_loads` 和 `enqueue_type_load` 处理的是静态字段属主的类型加载队列，
不执行托管初始化器。加载会登记初始化事实，真正执行发生在包/类型的访问屏障。
主线程和 worker 均通过 `vm/mod.rs` 的 `new_with_core` 注册线程上下文。
主线程在 Core 服务连接完成后加入；worker 加入已有 Core，不重建堆、服务或组件；
加入时由 `ThreadState` 按 GC 阶段锁、注册表锁的顺序登记，遇到 Marking 时先等待。

宿主拥有公开的 `LoadOptions` 和 `LoadedProgram`。它将输入转换为内部 `ProgramInputs` 与
`AssemblyOptions`，接收装配完成的固定地址 Context，再包装成可调用程序。VFS、包输入、原生加载许可、
JIT 配置和扩展接线由装配输入传递。程序经过 token 准备与组件附着后才向宿主发布。

### 注册与销毁的约束

- Core 接线只借用弱引用接入根扫描、暂停请求和上下文回收。固定 Context 地址后才登记可借用的线程根。
- Context 销毁先归还活跃和已暂停的 TLAB，再解除 SATB 绑定并注销线程根。注册表同步保证扫描窗口内上下文地址有效。
- 组件实例在堆和执行引擎释放前销毁。代码租约覆盖组件回调的生命周期，扩展资源在堆和引擎之后释放。
- JIT 的 `VM_CONTEXT_*_OFFSET` 按实际 Rust 布局计算。同一构建的后端与 Core 共用该契约，
  并经组件桥校验身份和布局。GC 暂停、写屏障和对象表示由各领域机制维护。

## 每 VM 扩展状态

`vm/extensions.rs` 的 `VmExtensions` 在 VM 创建前按 Rust `TypeId` 登记拥有所有权的状态；重复类型报错并保留原项。
`VmContext::with_extensions` 消耗登记容器，复用模块链接清理和 VFS 注入，再把冻结的 `ExtensionState` 交给 `VmCore.ext_state`。
索引使用 `FxHashMap<TypeId, usize>`，值由按登记顺序排列的 `Box<dyn Any + Send + Sync>` 数组持有；创建后不增删或替换类型，
`ext::<T>() -> Option<&T>` 查询不增加锁。状态内部的同步和可变性由该状态自己管理，冻结不禁止已有资源表的受锁保护更新。
门面在用户状态前登记核心库私有状态；用户登记顺序保持不变，逆序销毁时先释放用户状态，再释放服务状态。
默认状态类型冲突属于内部装配错误；宿主的普通重复登记仍返回错误并保留原项。

worker context 共享同一个 core 的状态；不同 core 拥有各自的登记容器，不用进程级类型→状态缓存。
扩展字段的析构位置在 heap 和引擎之后，使资源提供方在堆及代码页回收期间仍存活；值显式按登记逆序释放，
未用于创建 VM 的登记容器也使用相同顺序。查询只返回随 context 借用的引用，不能在创建后注册新类型。
容器不自动枚举其中的托管值；原生状态持有 z42 值仍须遵循 [原生代码与 GC](native-gc-contract.md) 的根管理约定。

## 包数据、静态查询与运行期链接

产物格式常量与严格版本校验在 `z42-zpkg/src/format`；`z42-zpkg/src/reader` 将字节解码为
`z42-zpkg/src/ir` 的模块、签名与指令。名称索引、类型名拆分与型参标记替换由 `z42-zpkg/src/index`
直接提供，不需要 VM 上下文，也不触发加载或执行。

源位置、局部变量和 DBUG 函数记录位于 `z42-zpkg/src/debug`，帧名格式化与无分配的分片输出也由它提供。
sidecar 的定位、build-id 配对及数据覆盖仍由加载器编排，加载时机见下文「Sidecar 调试符号加载」。

`z42_zpkg::ir::{Module, Function}` 只保存解码后的静态定义。`z42_zpkg::image::PackageImage` 将模块名、
字符串池、类签名、函数索引与函数定义封装为只读映像；函数定义包含指令、签名、调试信息及由它们推导的
控制流/帧信息。映像没有 FnId、TypeDesc、GC 值或可变缓存，可以通过 Arc 跨 VM 共享。

`metadata::{Module, Function}` 是每 VM 的链接对象：Module 拥有类型注册表，Function 拥有 FnId、
ResolvedTokens、类型初始化属主、Native 转发判定与融合执行计划；`sites` 的 OnceLock 侧表保存每个
is/as/catch 目标键及数组元素/对象泛型实参的驻留句柄。侧表首次使用时建立，此前指令已完整解码；JIT 烘焙
这些 VM 侧单元的稳定地址，不把 VM 状态放回映像。

身份与 token 定义位于 `metadata/ids`，类型注册表组装与约束验证位于 `metadata/types`；
`metadata/resolve` 建立每函数预链接，`metadata/dispatch/ic` 定义缓存和发布原语。
`metadata/dispatch` 的 receiver、functions、vcall、ctor、isa 查询只接受已注册表、描述符和值，不拿 VmContext，不执行 z42、物化异常、加载包或等待初始化。
可能触发加载、初始化和异常的层级遍历及绑定编排由 `exec/ops/{vcall,obj_new,cast}` 按原顺序执行；缓存未命中不预加载整张继承图。

包定位位于 `loader/locate`，VFS 读取、合并与执行准备位于 `loader/package`；
惰性路由与注册位于 `loader/lazy`，加载上下文与 assembly 关联由 `loader/contexts.rs` 持有。

常规加载仍按原有顺序解码、合并、构建类型表、验证约束与准备索引；链接对象持有静态定义的 Arc，链接时
改写字面量索引、裁剪 CFG 或覆盖调试信息使用写时复制。普通定义修改清除派生索引、帧信息和链接缓存；
仅重映射字符串 id 保留控制流与融合计划。`Module::image()` 捕获当前定义，后续改写不会影响旧映像。
`VmContext::with_image` 为映像构建新的类型注册表、身份和缓存；跨 VM 不复用已登记的链接函数。
解码/包加载时机与字节码格式保持不变，没有全局映像缓存或按需解码。

对象表示集中在 `object/{value,types,header,storage,fields,array,string}`：Value、类型形状与布局、区块头和
句柄、对象/数组存储及字符串索引。`gc/var_region` 管理分配、回收和弱句柄的 chunk epoch 校验；
静态 PackageImage 不持有这些对象表示或 GC 状态。对象与字段的内存契约见 [object-abi.md](object-abi.md)。
泛型数组分配从声明类型或方法实参解析元素。绑定到值 struct 时使用连续零值布局。
擦除泛型的元素读取返回装箱快照，具体 struct 的字段访问仍可原地读写。
旧字节码缺少寄存器类型时，VM 依据结构体指令识别原地元素访问，其余读取返回快照。
旧泛型代码把未装箱的默认值写入连续 struct 槽时重置其基元字节和引用叶子。

字符串的线程局部缓存记录 Unicode 标量计数，非 ASCII 字符串首次需要按标量索引时才构建字节偏移表。

## VmContext / VmCore —— 运行时状态归口

宿主代码运行 VM 的标准流程：

```rust
let program = z42::host::LoadedProgram::load_file(path, options)?;
program.run_entry(hint)?;
```

上述装配（`available!` 折叠 → 显式构造 Core → cctor 登记 → `install_lazy_loader_with_deps` → 种入 lazy loader 的类型/impl）在 `src/runtime/src/vm/assembly.rs::build` 完成。路径加载和嵌入加载通过 `LoadedProgram` 共用这一步。

`Std.Runtime.ModuleSearch.Dirs` 通过 `RuntimeLoader` 在读锁下取得当前搜索目录的快照，释放锁后构造托管数组。
桌面 CLI 和隔离运行交付初始目录，Rust 和 C 嵌入通过 `FileResolver` 提供托管包依赖。worker 共享所属 VM 的目录快照。
文件目录模式下，显式加载包新增的同址目录会出现在后续快照中。查询目录不会触发加载。

### VmContext 构造入口

| 方法 | 用途 | 备注 |
|------|------|------|
| `VmContext::with_module(module: Module) -> Pin<Box<Self>>` | 底层构造入口；创建 Core 和主线程，装入 `Arc<Module>` | `__thread_spawn` worker 需要 `VmCore.module = Some` 来 dispatch；test 路径若不需要 module 走 `new()` |
| `VmContext::with_image(image: Arc<PackageImage>) -> Result<Pin<Box<Self>>>` | 复用不可变定义，构造新 VM 的类型表并验证约束 | 不复用另一 VM 的 FnId 或缓存；`with_image_and_vfs` 指定后续文件系统 |
| `VmContext::new() -> Pin<Box<Self>>` | 测试入口；构造新 VmCore + `module = None` | 单测大量用（heap / 静态字段 / corelib 单测均不需要真 Module） |
| `VmContext::new_with_core(core: Arc<VmCore>) -> Pin<Box<Self>>` | spawn 入口；**复用现有 VmCore**，仅构造 per-thread 字段 + register self 到 `vm_contexts` | `__thread_spawn` worker 通过此构造，让 worker 看见父 VmCore 的 statics / heap / lazy_loader / native_libs |

`__thread_spawn`（[corelib/core/threading.rs](https://github.com/z42-lang/z42/blob/main/src/runtime/src/corelib/core/threading.rs)）流程：拿到调用者 `ctx.core` 的 `Arc::clone` → `std::thread::spawn` → worker 内 `VmContext::new_with_core(core)` 构造 worker ctx → `interp::run::exec_function` dispatch。worker 的 per-thread 字段（pending_exception / call_stack）私有；通过 `vm_contexts` 注册让 GC scanner 看见 worker 自己的 roots。

VM 装了 JIT（`--mode jit`）时 worker 一样跑原生码：`VmCore.exec.engines` 是全 VM 共用的 JIT（槽表、编译器、OSR 缓存），worker 的解释器帧经混合模式分流路由到已编译函数、自己计数升层、到阈值就在 worker 线程上编译；原生码与 helper 的上下文参数就是 worker 自己的 `VmContext`（见 [jit.md](jit.md)「数据结构」「线程安全」）。

### VmCore：跨线程共享状态

`VmCore` 持有 **VM 级**的状态，通过 `Arc<VmCore>` 让多个 `VmContext`（每个 OS 线程一个）共享：

共享 `VmCore` 由 `threads`、`heap`、`runtime`、`loader`、`diagnostics`、`exec` 与 `ext_state` 七项组成。
`exec` 内联持有引擎注册表。应用参数由门面 `app/state.rs` 拥有，核心库从装配的 `ProgramArgs` 服务取得快照；
服务不持有 core，worker 共享同一应用数据，其他 VM 隔离。

- `runtime.statics: StaticTable` — 用户类 static 字段（`metadata/statics/table.rs`）：每个 `StaticFieldId` 一个地址稳定的 16 B 单元
  （型参单元协议，读写无锁，单元旁缓存类型初始化屏障的属主判定），外加 FQN → id 的登记表（首次用到才分配，解析期才走它的锁）。
  布局与内存序见 [object-abi.md](object-abi.md)「字段单元的内存序」
- `loader.lazy_loader: RwLock<Option<LazyLoader>>` — 按需 zpkg 加载器（**RwLock**：符号查找稳态下是纯读，只有真正加载 zpkg 才取写锁）
- `heap: Box<Heap>` — GC 子系统接口（后端 `Heap`）
- `runtime.module: Option<Arc<Module>>` — 用户编译后的 Module，跨线程共享；测试路径 `None`，生产路径 `Some(Arc::new(module))`
- `runtime.funcs: Arc<FuncTable>` — VM 级函数身份表（`metadata/ids/func_table.rs`）：每个函数一个 `FnId`（u32，本 VmCore 内稠密、永不复用、只存在于运行期），`get(id)` 无锁。入口模块的函数在构造 VmCore 时整块登记为 `0..n`，**等于 `module.functions` 下标**（槽位借用 `module`，表里持有同一个 `Arc`）；惰性包的函数在 `LazyLoader::insert_function` 入表时逐个追加（槽位持有 `Arc<Function>`），重名 first-wins、不分配新 id。`Function.id` 记录登记得到的 id。名字反查 `id_of` 是冷路径：先查入口模块的 `func_index`，再查惰性函数的 `by_name`。`by_name` 同时就是 lazy loader 的函数名表（加载器自己不另存一份，`probe_function` / `resolve_function` 都经 `FuncTable::lazy_fn` 读它）；惰性函数与入口函数同名时仍各有 id，`id_of` 答入口那个。再次安装 lazy loader（只有测试会）用 `reset_lazy_names` 清空名字空间，槽位与 id 保留。底层是 `metadata/ids/seg_vec.rs` 的 `SegVec`：倍增分段（首段 1024 项）、段永不移动，追加持写者锁并以 Release 发布长度，读侧 Acquire 读长度。消费方：`Call` 站点 token（见下文「Call 站点 token：FnId」）、VCall PIC 载荷、ObjNew 站点的 ctor、`LoadFn` / `MkClos` 站点 token 与 `FuncRef` / 闭包值里的目标（见下文「闭包 dispatch」），以及 JIT 的槽位表——全都存同一个 `FnId`。
- `runtime.types: Arc<TypeTable>` — VM 级类型身份表（`metadata/ids/type_table.rs`）：`TypeId` → 该类型**最新版本**的描述符，`get(id)` 无锁（Acquire 读槽指针）。`TypeId` 是**进程级**的（`tokens::alloc_type_id_block` 在构建模块类型注册表时整块分配，见下「TypeId 的作用域」），一个 VM 只看到其中稀疏的一部分，所以底层是按裸 id 下标的 `SparseSegTable`（段在首次触碰时分配）。登记：入口模块的 `type_registry` 在构造 VmCore 时整体登记；lazy loader 在每个改动自己类型表的步骤之后调 `LazyLoader::publish_types` 把整张表发布一遍——包加载（继承 fixup 跑完之后，此时新描述符仍独占，fixup 原地改）、`seed_types_for_lookup`、`ensure_base_chain_loaded` 的 fixup。fixup 写时复制出的合并副本与原描述符同 id 同名，发布时槽位改指新副本；发布过的每个版本都留在表里直到表析构，借出的 `&TypeDesc` 不会悬空。同一 id 下名字不同的描述符被拒（first-wins，记 error 日志；只有发号器不变量被破坏才会发生）。重名类型由加载器 first-wins，输家从不发布。**不登记**：按对象现建的回落描述符、corelib 原生句柄单例（两者 `id == UNRESOLVED`）、只由 load context 持有的模块的类型。名字查找仍走 `Module.type_registry` 与加载器的 `type_registry`（两张名字表尚未并入本表）。另外为**类型判定的目标名**保留键（`name_key`，见 [interp-jit-semantics.md](interp-jit-semantics.md)「类型判定的缓存键」）。消费方：`isa_cache` 的键。
- `runtime.strings: Arc<StrTable>` — VM 级字符串字面量身份表（`metadata/ids/str_table.rs`）：每个 `ConstStr` 操作数都是本 VM 一个稠密、只追加、永不复用的**字符串 id**，槽位存字面量文本与驻留的 GC 字符串。入口模块的 `string_pool` 在构造 VmCore 时整块登记为 `0..n`（槽位不复制文本，从 `module` 读）；惰性包注册时加载器把它的整个池追加进来（`StrTable::append` 返回首个 id，`remap_const_str` 把包内 `ConstStr.idx` 加上它）。再次安装 lazy loader（只有测试会）接着往后编号，旧加载器的函数仍读得到自己的字面量；加载器的 `main_pool_len` 以下、表里没有文本的 id 用空槽占位（`reserve`）。驻留与 GC 根见下「ConstStr：每 VM 的字符串表」。
- 静态初始化与加载准备：`runtime.cctors: Arc<CctorRegistry>`（有静态构造器的类型的初始化状态，见 [static-ctor-init.md](static-ctor-init.md)）/ `pending_type_loads` / `pending_type_load_count` / `type_load_batch_inflight`
- `loader.context_registry: Mutex<ContextRegistry>` — load context / assembly 注册表（见 [load-context.md](load-context.md)）
- `threads: ThreadState`（`threads/state.rs`）— context 注册表、fatal 标记及 GC safepoint 的 `gc_phase` / `gc_phase_cv` / `parked_count` / `collector_active` / `needs_auto_collect`；每 VM 一份，worker 共享（见 [safepoint-design.md](safepoint-design.md)）
- 观测：`counters`（`RuntimeCounters`，只累计已销毁 `VmContext` 的计数；各线程在自己的 `VmContext.diagnostics.counters` 上计，`counters_snapshot()` 汇总）/ `runtime_observers` / `park_histogram`（safepoint park 时长分布）/ `lock_contentions` + `lock_wait_us`（仅 `profile-contention` feature 写入）/ `sampler`（`Z42_SAMPLE_HZ` 开启的采样 profiler）

核心库的进程、线程、文件、TCP socket/listener 与 UDP 六张资源表分别归对应模块的 `State`，
这些状态在所有 VM 构造入口登记到扩展状态（`vm/extensions.rs`）中；worker 共享同一个 core 的状态。
VM 的泛型存储不依赖这些资源类型。网络状态保持 `net` feature 边界，TLS 会话状态由独立原生模块 `z42-crypto` 按 VM 隔离持有。

`interop/state.rs` 持有 native 类型表、库句柄、已尝试扩展库集合与 owned pin buffer。
门面先登记 interop 状态，其他模块与宿主状态后登记；逆序释放使库句柄晚于 heap、引擎和其他扩展销毁。
interop 状态内部先释放类型和 buffer，最后释放库句柄。buffer 始终存在，native 表与加载器仍受 `native-interop` 约束。
Rust 查询/注册/pin 操作经 interop 模块函数访问冻结扩展状态，内部缺失通过 `Result` 报错。

`corelib/resource_registry.rs` 提供 `ResourceRegistry<T>`：原有的表锁、单调计数器与取出/克隆语义组合在一起。
每个 VM 的每类槽号从 1 开始、永不复用。阻塞 I/O 只在表锁下克隆 `Arc`，释放锁后再做系统调用；
关闭操作移除槽项并按所属模块协议唤醒等待者。必需状态缺失走 `BuiltinError::Internal`。

VM 组合与装配集中在 `vm/`：`mod.rs` 持有 Core/线程视图、布局偏移、核心注册表和生命周期；`assembly.rs` 负责程序准备，`defaults.rs` 捕获默认输入，`services.rs` 组合服务，`extensions.rs` 冻结扩展状态。消费者仍使用 `crate::vm`，不引用实现文件路径。
帧栈归 `exec/call/frame_stack.rs`，异常交接归 `exec/thread_state.rs`，缺符号裁决归 `exec/symbol_resolution.rs`；静态状态归 `metadata/statics/`，初始化执行与等待归 `exec/init.rs`，零值物化归 `exec/ops/object/static_defaults.rs`。不在 VM 目录重建已拆除的 frames/statics/lookup 转发层。

`VmCore.loader` 是 `loader/state.rs` 的 `LoaderState`，持有惰性加载器、加载上下文、待初始化类型队列、
队列长度镜像、批处理 in-flight 计数与注入的 VFS。队列空值判定、批处理窗口和原有锁/内存序保持一致；
heap 先释放，之后才释放 loader 状态，VFS 在其加载器与上下文之后释放。

`VmCore.runtime` 是 `metadata/state.rs` 的 `RuntimeState`，拥有入口 module、三张身份表、静态存储与初始化事实。
构造仍依次创建 FuncTable、TypeTable、StrTable；worker 共享状态，其他 VM 各自链接；heap 先于该身份状态销毁。

`VmCore` 满足 `Send + Sync`（编译期 assertion 在 `src/runtime/src/gc/heap_tests/send_sync.rs`）。

### VmContext：per-thread 视图

每个 OS 线程拿一个固定地址的 `VmContext`，它内联组合：

- `core: Arc<VmCore>`：VM 共享状态。
- `exec: ThreadExecState`：JIT 和回调各自的异常交接槽、FrameStack、寄存器池、激活 guard、三个 arena 及其发布长度、frame id 来源与中立 JitHead。
- `runtime: ThreadRuntimeState`：subclass_memo / IsaCache、泛型实例判定与 `new T[n]` 元素类型的记忆、类型和函数前置缓存；仅缓存完整答案，显式模块重载时一同清空。
- `diagnostics: ThreadDiagnosticsState`：独立的 RuntimeCounters 分片，销毁时在注册表锁下转入共享总数。
- `threads: ThreadLocalState`：parked TLAB 槽与 safepoint 节流计数；collector 只在原有暂停协议下访问。

这些组合不增加锁或堆分配。每个上下文保留 PhantomPinned，注册到 Core 后地址稳定；生成码的栈下限、cctor 指针和节流偏移使用嵌套 offset_of!，随实际 Rust 布局计算。销毁仍先退休 TLAB/SATB，再在注册表锁下转移计数和注销，最后唤醒等待 collector。

帧记录归 `exec/call/frames.rs`，冻结快照、格式化和寄存器根遍历归 `exec/stack.rs`。
它们读取同一条 FrameStack；每线程仍由 VmContext 持有栈、池和 arena，所属线程与 GC 暂停约束不变。

每个 `VmFrame` 只有 40 B：`func`（`*const Function`）、`regs` 指针、`pc: Cell<u32>`，
以及四个 arena（stack 对象 / stack 数组 / struct / transient）的截断 base（`u32`）。GC root scanner 扫
regs，interp `RefKind::Stack` 跨帧 deref 通过 `frame.regs`。

- **`pc`** 只存当前位点的打包代码偏移 `Function::linear_offset(block, instr)` = `block << 16 | instr`，
  `u32::MAX` = 尚未戳过。两个后端在 Call / VCall / CallIndirect 之前、以及 throw 时把它戳到栈顶帧
  （`VmContext::set_top_frame_pc`；JIT helper 收的是 codegen 烘焙的常量偏移）。throw 位点用块尾槽
  `(block, instructions.len())`。
- **名字、文件、行列号在生成栈回溯时现算**（`VmFrame::snapshot`，经 `snapshot_call_stack` 生成
  `FrameSnapshot`）：名字 / 文件取 `func.frame_meta`（加载时预算好的 `Arc<str>`，手搭的测试函数为
  `None` 时现场 `format_frame_name` / `frame_file`），行列号 = `resolve_line(func.line_table(), pc>>16, pc&0xffff)`，
  `pc` 本身就是无行号时打印的 `+0x<offset>`。调用路径上没有二分、没有引用计数。
- **`func` 的寿命**：interp 帧指向调用方借给 `exec_function` 的 `&Function`；原生帧指向 `FnEntry.func`——
  合并模块里的函数归模块所有，惰性加载的函数由它的 `LazySlot` 持 `Arc<Function>` 保活，与 `FnEntry` 同寿。
- **读帧的地方**：异常 `StackTrace`、栈溢出致命报告（`stack_guard`）、采样器（只取名字）、
  崩溃信号转储（`diagnostics/crash_report.rs` 的 `write_frame`：直接写 `frame_meta` 的字节，没有时用
  `for_each_frame_name_piece` 分段写，行列号是一次二分——全程不分配）。前三者都在所属线程上；
  跨线程的读者只有 GC root scanner，见下一节。

### 帧栈的归属：所属线程独占，别的线程只在它 park 时读

`call_stack` 是 `FrameStack`（`exec/call/frame_stack.rs`）：`UnsafeCell<Vec<VmFrame>>` 加两个原子
（发布深度 `depth`、栈底帧压栈线程 `owner`）。**谁能碰、什么时候碰**：

| 读写者 | 线程 | 入口 | 条件 |
|---|---|---|---|
| 调用序列（`enter_frame` / `enter_compiled`） | 所属线程 | `exec::push_frame` / `pop_frame` / `set_top_frame_pc` | 无锁，执行层处理栈底激活和退出清理 |
| 异常回溯、栈溢出报告、`RefKind::Stack` 解引用、`LoadLocalAddr` | 所属线程 | 通过执行层捕获栈迹或读取帧状态 | 无锁 |
| 采样器 | 所属线程 | `components::bridge::sample_frame_names` | 栈底到栈顶的帧名，其他线程无法读取该栈的帧名 |
| GC root scanner（标记用的、retention 诊断用的分类版） | collector | `ThreadExecState::scan_frames_parked`（`unsafe`） | 调用方是所属线程，或所属线程已 park |
| 崩溃信号处理器 | 崩溃线程 | `ThreadExecState::inspect_crash_frames` | 本线程读帧，其他线程只读发布的深度，回调限于读栈 |

**跨线程读为什么安全**（`scan_parked` 的前提，全部在 `threads/safepoint.rs` 与 `vm/mod.rs`）：

- mutator park 时先 `parked_count.fetch_add(AcqRel)`，再拿 `gc_phase` 锁（`park_until_idle`；阻塞型
  native 调用的 `native_park_incr` 同理）。park 期间不 push / pop：safepoint park 本身阻塞在条件变量上；
  `NativeParkGuard` 区间由 debug 断言 `debug_assert_frame_change_not_parked` 把守（`FrameStack::push` / `pop` 调用）。
- collector 在 `request_gc_pause` 里以 `Acquire` 读到 `parked_count` 达标后才切到 `Marking`。
  `parked_count` 只经 RMW 改变，这次读与此前每个 park 的 `fetch_add` 都同步，所属线程最后一次 push / pop
  因此先于扫描。
- 恢复时 mutator 等 phase 回到 `Idle`（collector 放手后、在锁内设置）才在锁内 `fetch_sub`、继续执行，
  扫描因此先于它下一次 push / pop。
- `Marking` 期间新线程不能注册（`VmContext::new_with_core` 在 `gc_phase` 锁下等），scanner 不会遇到没 park 的新来者。

所有调用 scanner 的路径都持停顿：`collect_cycles_with_vm` 的 STW / 分代两条分支都先
`request_gc_pause`（增量 major 只在开周期的切片里快照根，之后的切片不再扫栈），`GC.ForceCollect` 同样；
`maybe_auto_collect` 在接了 VmCore 时只置 safepoint 请求、由 safepoint 上的 collector 执行。
`scan_frames_parked` 的 debug 断言检查「深度为 0 / 本线程拥有 / `collector_active`」三者之一。

`owner` 在压入栈底帧（深度 0→1）时写、随后以 `Release` 发布深度 1，于是读到深度 > 0（`Acquire`）的线程
也看得到对应的 `owner`；同一个 `VmContext` 先后被不同线程驱动（宿主 invoke）时，所有权随新的栈底帧转移。

**帧的登记只有两处**，改帧布局 / 登记方式只动这两处：

- **interp 帧**：`interp::run::exec_support::enter_frame`（由 `exec_function_body` 调用）——`push_frame`、
  建 `FrameGuard`（任何退出路径都先 pop，再经执行状态归还寄存器），再做栈深检查。
- **原生帧**：`jit::runtime::invoke::enter_compiled`——`push_frame` → 运行编译码 → `pop_frame` → 经执行状态归还寄存器，
  返回 `NativeOutcome`（`Returned(ret)` / `Threw`，异常仍挂在 `VmContext` 上）。JIT 入口 `run_fn`、
  各调用 helper（`jit_call` / `jit_vcall` / `jit_call_indirect` / `jit_obj_new` / `jit_to_str`）与 interp 的
  混合模式分流（`try_native_exec` / OSR / `try_native_static_call` / `try_native_method_call`）都经它；
  各处只保留自己不同的部分：怎么填 callee 帧、返回值写到哪、异常留在上下文（JIT helper 返回 `1`）
  还是取走（interp 侧转成 `ExecOutcome::Thrown`）。

两处共同的约束：建好 callee 帧到 `push_frame` 之间不能有可能触发回收的代码（此前参数只被 callee 帧持有，
它还不是根，见 [gc-tuning.md](gc-tuning.md)）；栈深检查在 push 之后（致命报告含当前帧）。

### 寄存器池、引擎入口 guard、frame_id

一次调用除了 push / pop 之外的固定开销都收在 `VmContext` 上，调用路径上不碰 thread-local、不做 RMW：

- **寄存器池**由 `ThreadExecState` 私有持有。解释器和 JIT 通过 `take_registers` 领用寄存器文件，
  `FrameGuard` / `enter_compiled` 在 pop **之后**用 `recycle_registers` 归还。池里的 `Vec` 长度为 0；
  `take` 用 `resize(need, Null)` 把每个槽写一遍 `Null`（每次调用恰好一遍，不能省——帧一 push，GC 就扫
  `regs[0..len)`，此前每个槽都必须是合法值）；`give` 只 `clear()`（`Value` 是 `Copy`，只改长度），容量以外的
  旧位无人读取——池里的 `Vec` 不是根。上限 512 个。没进入过 `enter_frame` 的 `Frame`（入口拷参失败）直接释放。
- **引擎入口 guard**（`exec/call/engine_guards.rs`）：两个 thread-local 要在 z42 代码运行期间指向当前 VM——
  `exec::ambient` 的堆（`Str::new` / `.into()` 从它分配，`str_meta` 缓存按它的 epoch 作用域）和
  `native-interop` 下 `exec::VmGuard` 管理的 `CURRENT_VM`（`z42_*` 导出函数经 `current_vm()` 找 VM）。
  它们在一条活动链内不变，所以只在**栈底帧** push 时安装（`push_frame` 里 `FrameStack::push` 报告深度 0→1，
  一次 load 一次分支），栈再次变空时（`pop_frame` 后深度为 0）恢复原值。嵌套帧不碰 thread-local。
  - 同一 ctx 上的嵌套引擎入口——反射 invoke、静态构造器、`ToString` 分派、REPL、JIT ↔ interp 分流、OSR——
    都跑在栈底帧之上，沿用已装好的 guard。
  - VM 线程有自己的 ctx，worker 入口 push 的就是它的栈底帧。
  - 同一线程上**别的 VM 的代码**插进来的唯一途径是宿主重入（native 回调里 `z42_host_invoke`）：A → native →
    B → native → A 时，A 的栈非空、thread-local 却指着 B。所以 `exec::invoke_entry` **无条件**安装两者；
    每个 guard 恢复它进来时看到的值（已是同一 VM 时为 no-op），嵌套按序退栈。
  - `jit::run_fn` 在入口 push 之前另装一个堆 guard，覆盖入口函数的惰性编译。
  - 栈底帧 push 时还把**驱动本 ctx 的线程**的栈下限（`exec::stack_guard::limit()`）写进 `jit_head.stack_limit`，
    JIT 序言比较的就是它；同一 ctx 换线程驱动时随新的栈底帧更新。
- **frame_id 惰性分配**：帧的 id 只用来给它在 arena 里分配的槽打标签（栈分配对象 / 数组、`Ref`、`PinnedView`、
  值 struct），句柄带着它，帧 truncate 后的悬垂访问由 id 不符拦下。interp `Frame::frame_id(ctx)` 与 JIT
  `struct_ops::frame_id_of` 都在**第一次用到**时取号，`0` 表示尚未取；大多数帧从不取。`next_frame_id` 只由所属
  线程读写（load + store，不是 RMW），跳过 `0`。OSR 原样继承 interp 帧的 id（含 `0`）。

### Send-safety 与 GC scanner 设计

`Heap` 要求 `Send + Sync`。GC scanner closure（mark 阶段被调用）也要求 `Send + Sync`，进而所有 closure 捕获都必须 Send + Sync —— 这是 per-thread 字段用 `Arc<Mutex<>>` 而非 `Rc<RefCell<>>` 的根因。帧栈例外：它在调用热路径上，靠「别的线程只在所属线程 park 时读」的协议免锁（`FrameStack` 为此 `unsafe impl Sync`，见上「帧栈的归属」）。

Scanner closure 通过 `Weak<VmCore>` 捕获 VmCore（避免 `VmCore → heap → scanner → Arc<VmCore>` 循环引用），upgrade 失败时 silent skip。

`ThreadState` 持有上下文注册表。`VmContext` 在 `Pin<Box<_>>` 固定地址后登记，Drop 在同一把注册表锁下汇总计数并移除上下文。
GC 扫描通过 `visit_contexts` 在回调内借用上下文，再经执行层枚举异常交接槽、暂停中的帧和帧内 arena。
崩溃报告用 `try_visit_contexts` 非阻塞地遍历上下文。

API 方法都用 `&self`（内部 Mutex/RwLock）。详见 [`object-protocol-dispatch.md`](object-protocol-dispatch.md)、[`native-abi.md`](native-abi.md)、[`concurrency.md`](concurrency.md)。

### 帧 arena 的锁瘦身：发布长度原子

`VmContext` 持三个 per-thread arena —— `stack_arena`（逃逸对象/数组）、`struct_arena`（值 struct
blob）、`transient_arena`（`Ref`/`PinnedView`/`StructRefHeap` 的 payload）——均 `Arc<Mutex<>>`，
因为 **GC scanner 跨线程读它们**（见上「Send-safety」：不能退成 `Rc<RefCell<>>`）。每个函数调用的
`push_frame` 要戳记三个 arena 的当前长度作 truncation base，`pop_frame` 要 LIFO-truncate 回去 —— 若朴素实现则是**每调用 6 把 arena 锁**（push 3 + pop 3）。call-heavy workload（z42c 自编译）下这是
仅次于 dispatch 的第二大桶，纯锁开销（实测跳过全部 6 个 arena 锁 = 3.9% faster）。

**关键观察：这三个 arena 只有 mutator 线程写，GC 线程只读。** 于是给每个 arena 加一个**发布长度**
`AtomicUsize`（挂 `VmContext`、在 `Mutex` 之外；`stack_arena` 两个 Vec → 两个原子）：

- **单写者**：mutator 在 arena 的分配与退出截断时持锁发布长度。临时 arena 的三种类型化分配入口共用同一发布操作。
  GC 在 `Mutex` 下扫描 arena 数据。发布长度只用于所属线程的帧进出，由该线程按程序序读写，使用 `Relaxed`。
- **push_frame** 从原子 `Relaxed` load 取 base（**无锁**），不锁三个 arena；`call_stack` 本身是所属线程独占的，也不加锁。
- **pop_frame** 对每个 arena **仅当本帧确实增长过**（发布长度 ≠ 戳记 base）才加锁 truncate + 重发布；
  常态帧在这三个 arena 上分配为零 → 三个比较全短路 → 一次调用不加任何锁。

分配必须更新发布长度，供 `pop_frame` 判断是否需要截断。三个 arena 及对应长度都由 `ThreadExecState` 私有持有。
执行状态返回分配后的句柄，并为 GC 提供根扫描入口。回收后的句柄由槽索引和帧号校验拒绝。

**GC race**：pop 的 skip 分支对 arena 零操作 → 与 GC 扫描一致；truncate 分支在 arena `Mutex` 内 → 与
`scan_roots` 互斥，GC 要么扫到待释放槽（仍合法存活 `Value`）要么扫到已释放，皆安全。

实测：前端 typecheck 4.757→4.617s = **2.9%**，`--dump-bound` 逐字节一致，`push_frame` 197→125 /
`pop_frame` 151→110 samples，无格式/wire/语义变更。

**Native interop 入口**：`interop::register_native_type(ctx, Arc<RegisteredType>)` /
`resolve_native_type(ctx, module, name)` / `loader::load_library(ctx, path)`；后者打开 `.dylib`
/`.so`/`.dll` 并调用其 `<basename>_register` 入口（约定）让 native 库通过
`z42_register_type` 把类型推入 `native_types`。栈底帧 push 时安装 thread-local
`CURRENT_VM`（见上「寄存器池、引擎入口 guard、frame_id」）让 native callback 能找回 VM；详见 `exec::VmGuard`。

---

## 原生栈预算：栈溢出是致命错误

两个引擎都在原生栈上递归（每个 z42 调用至少一个 Rust / 机器码帧），所以递归深度受线程栈限制。
`stack_guard`（`src/runtime/src/exec/stack_guard.rs`）在**每个 z42 帧入口**比较栈指针与本线程的下限：

- 下限 = 栈底 + 余量，余量为栈大小的 1/8、夹在 256 KiB–1 MiB（给两次检查之间的原生工作：builtin、
  一次惰性 JIT 编译、生成报告）。栈边界来自 `pal::thread`，线程首次进入时算一次，存 TLS。
- interp：`enter_frame` 在 `push_frame` 之后检查（报告里含这一帧），越界返回内部错误。
- JIT：函数 prologue 内联 `get_stack_pointer` 与上下文参数的 `jit_head.stack_limit` 比较（运行线程自己的
  `VmContext`，值在栈底帧 push 时按该线程写入），越界调 `jit_stack_overflow` 后返回「已抛出」。每条线程（含 worker）
  都按自己的栈检查。

越界时记下 z42 调用栈、置 `VmCore.threads.fatal`（每个 VM 一份，同一 VM 的所有线程共享）。之后：

- interp 的 `find_handler` 与 JIT 的 catch 分发（`jit_fatal_pending`）一律不进 handler，`finally` 也不跑；
- builtin 错误不再转成 `Std.Exception`（`exec_call::builtin`）；
- 于是错误一路退到最外层入口：`z42vm` 打印报告、以退出码 3 结束；`z42_host_run_app` 返回 3；
  `z42_host_invoke` 返回 `Z42_HOST_ERR_FATAL`。

不支持 catch 的理由与决策见 [reference：栈溢出是致命错误](https://z42-lang.github.io/z42/reference/language/exceptions.html)。
VM 创建的线程（`Std.Threading.Thread`、`z42_host_run_app` 的运行线程）栈大小来自 `thread-stack-bytes`
（默认 16 MiB）。

## VM 启动流程

CLI 启动分为加载 Core、准备程序、调用入口三个阶段。嵌入宿主从 host 接口进入，
跳过 CLI 参数和进程环境处理；C 宿主会话初始化不等于创建程序 VM。

```mermaid
sequenceDiagram
    participant CLI as z42vm / Core 入口
    participant Host as host
    participant Loader as loader
    participant VM as vm
    participant Components as components
    CLI->>CLI: 装入 Core，调用 z42_main_v1
    CLI->>CLI: 解析配置与搜索路径
    CLI->>Host: 加载程序
    Host->>Loader: 读取入口、corelib 与依赖
    Loader-->>Host: 合并模块与索引
    Host->>VM: assembly::build
    VM->>VM: 裁剪、构造 Core、注册主线程
    VM->>VM: 登记初始化事实
    VM->>Loader: 安装并播种 LazyLoader
    VM->>VM: 配置来源策略，准备 token
    VM->>Components: api::prepare_program
    Components->>Loader: 获取获准的组件代码
    Components->>Components: 校验与绑定，再创建实例
    Components->>VM: 附着引擎、保留代码租约
    VM-->>Host: 重放事件，发布 LoadedProgram
    Host->>VM: 经 exec::invoke_mode 调用入口
    VM-->>Host: 结果或异常
    Host-->>CLI: 执行结果与退出报告
    CLI->>CLI: 返回退出码
```

`main.rs` 只保留一个 `z42vm` 启动器，通过 `Z42_RUNTIME_LIBRARY` 或部署相对路径定位 Core，
将映像保活至进程退出。Core 的私有 `cli.rs` 定义进程入口并处理参数与启动。
`cli::startup::resolve_libs_dir` 使用显式配置或可执行文件旁的 `../libs`，不搜索仓库 artifacts；
开发产物路径由 xtask 通过环境传入。CLI 将搜索目录交给 host，普通 host 不替 CLI 推断路径。

`loader/program.rs` 组织入口、prelude 和依赖准备，使用 loader 的读取与索引机制。
interp/JIT 的声明依赖保留为惰性候选，JIT 编译也按函数触发；显式 eager 策略会预加载依赖闭包。
代码中的 AOT 模式分支不代表已有可执行 AOT 后端。sidecar 调试信息在产物加载时配对，见下文。

`vm/assembly.rs::build` 在 token 准备前完成可用性裁剪和加载器播种，组件附着成功后才发布程序。
任何准备错误向宿主返回，不能发布一个缺少所需执行引擎的 `LoadedProgram`。
登记 cctor 或排空类型加载队列不执行托管初始化器；真正执行由访问屏障触发。

### 调用、惰性加载与原生库执行

```mermaid
flowchart TD
    invoke["LoadedProgram::invoke / run_entry"] --> roots["校验参数、建立执行 guard、钉住参数根"]
    roots --> first["首次调用：清理静态存储、排空待加载类型队列"]
    first --> engine["exec::invoke_mode 按模式分发"]
    engine --> barrier["exec 初始化屏障：包 / 类型初始化、等待或失败传播"]
    barrier --> body["执行函数体"]
    body --> kind{"调用目标"}
    kind -->|托管函数| lookup["查询 token / 已链接函数"]
    lookup --> hit{"已解析？"}
    hit -->|是| managedCall["经已绑定引擎调用"]
    hit -->|否| lazy["loader 按候选加载 zpkg"]
    lazy --> link["注册 metadata、登记初始化事实、解析并发布 token"]
    link --> managedCall
    managedCall --> barrier
    kind -->|核心 builtin| builtin["corelib 提供方执行"]
    kind -->|独立原生模块| native{"interop 已登记目标？"}
    native -->|否| code["loader 检查来源许可并解析模块入口"]
    code --> register["interop 校验描述符、登记导出、按需创建 VM 实例"]
    register --> abi["编组参数并调用原生函数"]
    native -->|是| abi
    builtin --> result["返回值或异常，继续调用方"]
    abi --> result
```

图中循环表示嵌套托管调用；初始化屏障只在需要时执行初始化器，已完成的初始化不会重复运行。
异常沿执行结果返回，宿主入口最终解除参数根；token miss、类型加载队列与初始化器执行是三个不同阶段。
具体指令的解析与屏障先后由 `exec/ops` 保证，图中省略了其缓存快路径。
JIT 的冷回落和热点提升通过已注册的基线引擎 / `TierApi` 交接，不重新加载组件；
编译缓存、OSR 入口与代码页由 JIT 组件持有，详见 [JIT](jit.md)。

原生模块首次调用先查询注册表，缺失时由 loader 解析已链接入口或动态库入口，interop 才解释 ABI
并创建实例。`z42-compression` 不因启动 VM 或纯查询而装入；脚本未使用它就不调用其描述入口或创建实例。
来源许可覆盖静态链接、共享链接和运行时装入；这些来源的代码获取都归 loader。
组件的来源选择与角色装配仍有目标契约尚待完善，见[组件化运行时](componentized-runtime.md)，
不能将普通原生库的按需登记等同于组件管理。profiler 也只在启用采样或显式分析请求时准备。

### `$Z42_LIBS` 的交接规则：两个组件、同一条规则

`$Z42_LIBS` 有**两个**写入方，两边都只填「未设/为空」：

| 写入方 | 函数 | 写什么 |
|---|---|---|
| z42vm 自己 | `libs_env_to_publish`（`cli.rs`）| `resolve_libs_dir()` 的结果，给**进程内**运行的程序看 |
| apphost | `libs_env_for_child`（`hostrun.rs`）| 它定位到的 `<runtime>/libs`，给它 exec 的**子** z42vm 看 |

⚠️ **apphost 那格不能简化成「不设」**：安装布局下 z42vm 在 `<dir>/z42vm`，VM 自己的第 ②
档探的是 `<binary-dir>/../libs` = `<dir>/../libs`，**不是** apphost 找到的 `<dir>/libs`。
删掉这次 set，安装布局就定位不到 stdlib 了。

🔴 **apphost 不能无条件覆写 `Z42_LIBS`**，否则显式值被静默丢弃。影响面远不止
已发布的 app：**SDK 自己的 `bin/z42c` 就是一个 apphost**（见
[packaging.md](../devinfra/packaging.md) 的 `kind = apphost`），所以拿装好的工具链跑
`Z42_LIBS=… z42c build …` 在无条件覆写时是**完全无效**的——不报警、不报错，就是没生效。`Z42_LIBS` 在
`knob_table.rs` 里标着 `PUBLIC`、在 [runtime-settings.md](https://z42-lang.github.io/z42/reference/toolchain/runtime-settings.html)
是有名有姓的一行，实测口径（一个把收到的
`Z42_LIBS` 回显出来的 `z42vm` 桩）：

| `Z42_LIBS` | 无条件覆写时子进程看到 | 现行为 |
|---|---|---|
| 未设 | `<runtime>/libs` | `<runtime>/libs` |
| `/my/explicit/libs` | `<runtime>/libs` ← **被吞** | `/my/explicit/libs` |
| 空串 | `<runtime>/libs` | `<runtime>/libs`（空串等同未设）|

### 依赖同址搜索

依赖 zpkg 按文件名在 `search_dirs` 列表里**按序**解析，而非单一 `libs_dir`。z42vm CLI
组装 `search_dirs = [入口 zpkg 所在目录, probing-paths 展开结果, stdlib libs 目录]`
（去重、顺序固定 → 解析确定性；入口目录优先）。**动机**：apphost 把 payload 与它的包依赖放在一起发布——
`bin/z42c`(apphost) → `programs/z42c/z42c.driver.zpkg`，其兄弟 `z42c.core.zpkg` 等也在
`programs/z42c/`，**不在 stdlib `libs/`**。同址搜索让 driver 既能找到同址的 `z42c.*`，
又能从 `libs/` 找 `z42.*`，无需把两者拍平到一个目录。

中间那一档由 `probing::expand_probing_paths` 展开：
相对项按 entry 目录解析、`*`/`**` 展开成目录、不存在的静默跳过，另外认一个 `${Z42_HOME}` 占位符
（侧车随产物分发，不能烤具体路径；候选根 = `$Z42_HOME` →
`$Z42_PORTABLE_VM` 反推 → 正在跑的 z42vm 自己的位置）。规则全表见
[runtime-settings.md](https://z42-lang.github.io/z42/reference/toolchain/runtime-settings.html)。
桌面启动适配层把探测目录和未解析的 SDK 路径提示一起交给程序加载入口。
提示在启动时固定在所属 VM 的加载状态中，供主线程和 worker 在报告缺失符号时读取。

落点：`LazyLoader.search_dirs: Vec<PathBuf>`；transitive unfold
用 `ZpkgCandidate::build_in_dirs(dirs, file)`（首个含该文件的目录胜出）。eager BFS 与
`build_declared_candidates` 同样遍历 search_dirs。嵌入式启动通过 `FileResolver` 按文件名取得托管依赖。

---

## Sidecar 调试符号加载

### 加载策略：eager + 同步

`loader::decode_program_file`（zbc / zpkg 两条路径）加载主 artifact 完成后**立即**探测同目录 `<basename>.zsym` 并按 BLID 校验合并。设计选择：

| 选项 | 选择 | 理由 |
|------|------|------|
| eager vs lazy | **eager** | 异常路径（trace 构造）必须零 IO；startup 开销可控（典型 sidecar < 100KB） |
| sidecar 路径 | `<basename>.zsym` 同目录 | 不需要 search path 概念；CI/CD 部署单一目录即可 |
| BLID 算法 | MurmurHash3 x86_128 + payload 零填 hash | 只做配对识别、runtime 从不重算 ⇒ 不需密码学强度；解释执行下比 BLAKE3 快 15×。payload 零填使 sidecar 与 main 字节同步 |
| BLID 不匹配 | warn + ignore，加载继续 | 调试符号缺失不应让程序无法启动 |

### 合并机制：直接在已加载的 `Module` 上 mutate

主 zpkg/zbc 解析返回 `Vec<(Module, namespace, TestEntry[])>` 后立刻 mutate per-module Function：

```rust
for ((module, ns, _tidx), (sym_ns, fns)) in module_pairs.iter_mut().zip(sidecar.modules) {
    for (i, fb) in fns.into_iter().enumerate() {
        if !fb.line_table.is_empty() { module.functions[i].cold_mut().line_table = fb.line_table.into_boxed_slice(); }
        if !fb.local_vars.is_empty() { module.functions[i].cold_mut().local_vars = fb.local_vars.into_boxed_slice(); }
    }
}
```

不用 `RefCell` / `OnceCell` 包装 `line_table` / `local_vars` — sidecar merge 发生在 `merge_modules` 之前的可变所有权窗口内。这避免引入运行期 borrow check 开销。

### 与 `merge_modules` 的顺序

`load_zpkg_bytes_with_sidecar`（`loader/package/decode.rs`）调用顺序：

1. `ZpkgReader` 校验主包并读取元数据和模块。这些读取共享段目录和 STRS。
2. `apply_zpkg_sidecar(&mut module_pairs, raw, sym, sym_path)` — 把 sidecar DBUG 合入 per-module funcs
3. 同一 reader 读取 IMPL 后释放字符串池。`assemble_zpkg_program` 调用 `merge_modules(modules)`（命名空间扁平化 + 函数表合并）
4. `build_type_registry` / `verify_constraints` / `build_block_indices` / `build_func_index`

Indexed 包的元数据、FILE 和 IMPL 也共享同一份段目录和 STRS。读取 STRS 时，单片段条目
借用包中已验证的 UTF-8 字节，多片段条目拼接一次。各段解码器共享这些条目，输出模块拥有运行时
需要保留的名称和签名。

Packed 包按 MODS 成员从 SIGS 字节读签名。解码器在模块之间复用临时签名数组，最终函数接管已解码的
元数据。签名行的字节偏移只在解码期间存活，用于重访被多个成员引用的行及倒序范围。结束前校验未被
成员引用的行。参数默认值或特性整列为空时省略该列。有内容的列按 SIGS 的参数位置对齐。

为什么 sidecar 在 merge 之前：sidecar 的 MDBG section 按 module namespace 索引，merge 后 namespace 信息丢失到扁平化 IR；提前 merge 会让 sidecar 的"按 ns 配对"丢失对应关系。

### 容错路径

| 情况 | 行为 |
|------|------|
| sidecar 文件不存在 | 静默继续；trace 退化为 `at <FQN>(<sig>)` |
| sidecar 文件 magic 错 / 缺 BLID | `tracing::warn` + 忽略，加载继续 |
| BLID 不匹配 | `tracing::warn` 显示 `main=<8hex>` / `sidecar=<8hex>` + 忽略 |
| sidecar module 数 ≠ main module 数 | warn + 忽略 |
| 单个 module 内 function 数不一致 | warn + 跳过该 module，其他 module 仍合并 |
| Module 加载主 zbc / zpkg 被发现 `SymOnly` flag | `bail!` —— sidecar 不可作为主模块加载 |

> **实现位置**：[src/runtime/src/loader/](https://github.com/z42-lang/z42/tree/main/src/runtime/src/loader) `apply_zbc_sidecar` / `apply_zpkg_sidecar`；解析在 [reader/](https://github.com/z42-lang/z42/tree/main/src/runtime/crates/z42-zpkg/src/reader)（`sidecar.rs`）`parse_zbc_sidecar` / `parse_zpkg_sidecar`。

## Embedding Entry

> **本节边界**：从 VM 内部视角描述 `crate::host` 模块如何融入 VM 架构（数据归属、状态管理、与 `crate::interop` 的边界）。**API 形态、Host C ABI 函数签名、宿主使用模式**归 [`embedding.md`](embedding.md)，不在本文重复。

`src/runtime/src/host/` 是 z42 VM 的**宿主嵌入入口**：与上方 `z42vm` CLI 启动流程并列，存在于另一条进入 VM 的路径。

```
host application (iOS / Android / IDE 插件 / 其他 native)
   │
   │ z42_host_initialize(&cfg, &handle)
   ▼
host::session（进程级嵌入会话）
   │
   │ z42_host_load_bytes(handle, NULL, bytes, len, &mod)
   │ z42_host_resolve_entry(handle, mod, fqn, &entry)
   │ z42_host_invoke(entry, args, n, &result)
   ▼
LoadedProgram::invoke_index → exec::invoke_mode（按宿主选择的执行模式分发）
```

### 模块边界与 VM 全局状态

| 关系 | 说明 |
|------|------|
| host 模块 ↔ `VmContext` | `host::session` 持有宿主会话配置与句柄注册表；每个模块句柄拥有一个 `LoadedProgram` 及其独立 `VmContext`。`SessionConfig::load_options` 传入 VFS、resolver、预加载策略与执行模式，经 `LoadedProgram::load_bytes` → `load::prepare` → `program_builder::build` 完成装配。首次调用准备与执行访问屏障由程序调用入口统一负责，实际后端由 `exec::invoke_mode` 按加载时选定的模式分发 |
| stdout / stderr | C 函数指针或 Rust 闭包装进会话持有的 `pal::console::HostSinks`，会话加载的每个 `VmCore` 克隆同一单元；`corelib/io` 按 VM 取 sink 路由输出，运行该 VM 的任何线程都写同一组回调，`set_*_sink` 替换槽位即对已加载程序生效 |
| panic 隔离 | 每个 `extern "C"` 入口经 `host::guard()` `catch_unwind` 兜底，panic → `Z42_HOST_ERR_INTERNAL` |
| 错误诊断 | 宿主 C 适配层维护本线程的错误槽，消费入口为 `host::z42_host_last_error`。Tier 1 原生调用通过 `z42_last_error` 读取自己的错误槽。 |

### 与 `crate::interop` 的边界

| 方向 | 模块 | 解决问题 |
|------|------|---------|
| native 代码 → 注册类型/方法 | `crate::interop` (`z42_register_type` 等) | 扩展语言（CPython C 扩展类比） |
| 宿主 app → 启动 VM | `crate::host` (`z42_host_initialize` 等) | 嵌入运行时（CoreCLR `coreclrhost.h` 类比） |

两者复用 `z42_abi::Z42Value` / `Z42Args` / `Z42Error` 类型，互不调用对方。

### 单实例 vs 多实例

当前单实例：`HOST: RwLock<Option<HostState>>`。`Z42HostRef` 是一个 sentinel pointer（`0x1`），所有 host API 调用读 `HOST` 验证活跃。

多实例 / ALC-like 上下文进 [embedding.md §12 Deferred](embedding.md)。届时 `RwLock<Option<...>>` 升级为 `Slab<HostState>`，`Z42HostRef` 编码 `(idx, gen)`，VM 全局状态（GC heap、JIT cache、type registry）必须 per-handle 化。zpkg 重载/卸载/回收的完整设计（含保留根诊断、内部缓存回收）见 [load-context.md](load-context.md)。

详见 [docs/internals/src/runtime/embedding.md](embedding.md)。

---

## LazyLoader 与依赖解析

zpkg-based 依赖懒加载、`LazyLoader` 核心数据结构以及 `resolve_namespace` / `resolve_dependency` 的分工，详见独立机制页：[LazyLoader：zpkg 依赖懒加载与命名空间解析](lazy-loader.md)。

---

## ConstStr：每 VM 的字符串表

`ConstStr { dst, idx }` 的 `idx` 是本 VM `StrTable`（`VmCore.strings`，`metadata/ids/str_table.rs`）里的
字符串 id（编号见上文 `strings` 与「ConstStr 索引重映射」）。interp `exec_value::const_str` 与 JIT
helper `jit_const_str` 都调同一个 `VmContext::const_str(module, idx)`：

```text
const_str(module, idx):
  if strings.is_entry(module):        # 生产路径恒成立：惰性函数也对着入口模块跑
    slot = strings.slots[idx]         # SegVec：Acquire 读长度 + 定位段，无锁
    if slot.gc 已设 → 返回它           # OnceLock 的 Acquire 读：不拿锁、不哈希
    s = heap.alloc_str(slot 的文本)    # 文本：包的槽位自带；入口 id 读 entry.string_pool[idx]
    lock roots:                       # 先分配再拿锁：分配器可能拿堆锁，根扫描在回收中拿 roots
      slot.gc 已被别的线程设 → 返回赢家的（s 成为垃圾）
      slot.gc = s; roots.push(s)
    return s
  else:                               # 非入口模块：裸 VmContext 上跑手搭模块的单测
    idx 落在模块自己的池里 → 每次现分配、不缓存；超出 → 按表 id 驻留
```

- **每 VM 一张，线程共享**。GC 字符串属于某一个堆，所以表挂在 VmCore 上，不放进多个 VM 可能共享的
  元数据。同一 VM 的各线程对同一 id 拿到同一个字符串，两个 VM 永不共享。字符串身份对 z42 程序不可见
  （`ReferenceEquals` 对字符串恒为假，字符串也取不了身份哈希、做不了弱引用），所以线程间共享不改变
  任何可观察行为。
- **按 id 的稠密表，不做站点 cell**。`idx` 本来就是 VM 内稠密的整数，一张表覆盖全部站点（z42c 里
  6000 多个），同一字面量出现在多个站点也只驻留一次。站点 cell 只能放在共享的指令上，要么把某个
  VM 的堆句柄写进共享元数据，要么每次命中先校验 VM。
- **GC 根**：驻留串在指令执行完之后只活在表里，`roots` 列表由 external root scanner 扫描（紧跟 static
  fields；retention 分类扫描器记作 `StaticField`），驻留串与 VM 同寿。分配与发布在同一条指令内完成，
  中间没有 safepoint，回收插不进来；增量 major 期间新分配的对象是 allocate-black。
- **id 永不复用**：包的池整块追加，再次安装 lazy loader 也接着编号，所以槽位不需要失效。


---

## 方法派发、JIT 桥接与内建调用

`ObjNew` / `VCall` / 接口槽派发、闭包 `Closure` / `FuncRef` dispatch、interp vs JIT 分发边界、JIT↔VM 元数据契约、Method token 系统与 builtin 查询调用，详见独立机制页：[方法派发、JIT 桥接与内建调用](dispatch-and-jit-bridge.md)。

---

## 关键设计权衡

### Value 的表示：16B `Copy` + GC 句柄

- **GC 模型**：z42 是 GC 语言，对象/数组/字符串/闭包都在自有 GC 堆（`gc/`）里；`Value` 里只放 8B 句柄
  （`ObjRef` / `ArrRef` 标记指针、`Str` 细指针、`VarGcRef`），无引用计数、无运行时 borrow check。
- **`Value` 是 `Copy` 的 16B POD**（`#[repr(C, u8)]`，tag + 8B payload，`size_of::<Value>() == 16` 编译期断言）：
  clone = memcpy，`Vec<Value>` 无 Drop glue。瞬态变体（`Ref` / `PinnedView` / `StructRefHeap`）
  只带 `{idx, frame_id}` 句柄，载荷在 per-thread `transient_arena`。
- **跨线程**：`Value` 与 `VmCore.runtime` 是 `metadata/state.rs` 的 `RuntimeState`，拥有入口 module、三张身份表、静态存储与初始化事实。
构造仍依次创建 FuncTable、TypeTable、StrTable；worker 共享状态，其他 VM 各自链接；heap 先于该身份状态销毁。

`VmCore` 满足 `Send + Sync`（`gc/heap_tests/send_sync.rs` 编译期断言）。

表示细节、JIT 共享布局与 ABI 约束见 [object-abi.md](object-abi.md)。

### 为什么懒加载归 VmContext 持有

若用 thread_local `STATE` + `install` / `uninstall` /
`try_lookup_*` 自由函数集合：

- 同一进程跑多个 VM 实例时 STATE 互串（多 VM-per-process 卖点失效）
- 测试间状态污染靠手动 `uninstall`，遗漏即漂移
- 与「多线程共享一个 VM、GC 安全」的设计目标矛盾

故：`VmCore.loader.lazy_loader: RwLock<Option<LazyLoader>>` 持有（同一 core 上的各线程 `VmContext` 共享），
`ctx.install_lazy_loader_with_deps(...)` / `ctx.try_lookup_function(name)` /
`ctx.declared_namespaces()` 等方法委托到 `LazyLoader` struct。
两个独立 `VmContext::new()`（各自一份 `VmCore`）的 lazy_loader 完全隔离，跨 ctx 切换不污染。

同样归 VmContext 的还有：

| 状态 | 归属 |
|------|------|
| 用户类静态字段 | `VmCore.runtime.statics`（经 `ctx.core`） |
| Pending exception (interp) | 无 thread_local —— interp 全程走 `ExecOutcome::Thrown(Value)` |
| Pending exception / 静态字段 (JIT) | `ctx.pending_exception` / `VmCore.runtime.statics`，无同步桥接 |

> JIT 端所有 extern "C" helper 签名都带 `ctx: *const VmContext` 第 2 参——**运行线程自己的**上下文，
> 即编译码被调用时收到的那个（`jit::runtime::invoke::enter_compiled` 传入）；Cranelift translate 在调用点插入 `ctx_val`。
> helper 用 `vm_ctx_ref(ctx)` 直接解引用，共享的 JIT 状态经 `ctx.jit()`（缓存的 `&TierApi`，`jit_rt(ctx)`）取。
>
> 寄存器池由 `VmContext` 的执行状态持有。`VmContext` 是所有 runtime-mutable 状态的唯一规范来源；
> 仍是 thread-local 的只有引擎入口 guard 维护的 `CURRENT_VM` 与 ambient 堆指针（供拿不到 ctx 的
> `z42_*` 导出函数与 `Str::new` 使用）。

### 为什么不预加载所有 stdlib

保留懒加载，按需加载。原因：
- 启动更快（stdlib 可能扩到几十个 zpkg，一次全加载浪费）
- lazy_loader 状态机虽然复杂，但代码已存在，维护成本可接受
- 失败模式一致：miss 时才真正报错，符合语言用户直觉

### 为什么 ConstStr 要重映射索引

主模块的 IR 在编译期生成时已经基于其 string pool；懒加载的 Function 的
ConstStr 索引相对自己 pool。合并时若不重映射，懒加载函数里的 `ConstStr(3)`
会引用主模块 pool[3] 而不是它自己的 pool[3]。`remap_const_str` 加上包在
`StrTable` 里的首个 id，把懒加载索引变成 VM 级字符串 id。

---

## GC 子系统 —— Heap

详细 GC 设计（接口形状、phase 路线、`GcMode` opt-in 模式、增量 major、自定义
allocator、分代 GC、记忆集、finalizer 契约、迭代规划等）已抽取到独立文档：

- 📄 [`docs/internals/src/runtime/gc.md`](gc.md)

简要状态：

- **具体堆类型**：[`crate::gc::Heap`](https://github.com/z42-lang/z42/blob/main/src/runtime/src/gc/heap.rs) ——
  对齐 [MMTk](https://www.mmtk.io/) `VMBinding` porting contract
- **Backing**：[`VarRegion`](https://github.com/z42-lang/z42/blob/main/src/runtime/src/gc/var_region.rs) 变长块
  allocator（对象、数组、字符串、闭包各是一块）+ 8B 句柄（`ObjRef` / `ArrRef` / `VarGcRef`，标记指针指向块头）
- **两种 mode 可选**（`GcMode` enum + `Z42_GC_MODE` / `--set gc-mode=`）:
  - `GenerationalMarkSweep` (default) — minor GC 扫 young + 记忆集
    (~4× faster minor pause vs full STW)；major GC 全堆扫描，默认拆成增量切片
  - `StwMarkSweep` (opt-in，`stw`) — stop-the-world mark + sweep
- **Write barriers**：interp + JIT 5 个 FieldSet / ArraySet 写入点全 wired；
  call-site 通过 `Value::is_heap_ref()` 过滤 primitive；write barrier 由
  generational 模式实现（老属主进记忆集）；SATB 删除屏障在写原语里
- **Finalizer**：sweep 时触发 + `Std.GC.Finalize(x)` 显式 API
  
- **Safepoint**：counter-throttled fast path + multi-collector arbitration
  + interp + JIT 全 instrumented

剩余 backlog 见
[gc.md "GC 后续迭代规划"](gc.md#gc-后续迭代规划)。


## Deferred

### runtime-package-miss-io: 惰性加载的读包与发布

`RuntimeLoader` 在读锁下回答已登记符号及已知未命中项。需要解析的新缺失符号在写锁内走包读取和解码，
发布后释放锁，随后排空待加载类型并发送加载事件。将读包和解码移到锁外需要保留并发请求去重、
类型继承补全与符号可见顺序。出现可复现的冷加载锁争用时可单独评估。现有会话映像缓存可复用不可变定义。

## 延伸阅读

- `docs/internals/src/runtime/gc.md` — GC 子系统完整设计（接口、phases、modes、benchmarks、迭代规划）
- `docs/internals/src/formats/ir.md` — IR 指令集、zbc 二进制格式
- `docs/internals/src/runtime/jit-design.md` — Cranelift JIT 后端设计
- `docs/internals/src/runtime/execution-model.md` — ExecMode 注解、interp/JIT/AOT 切换语义
- `docs/internals/src/stdlib/architecture.md` — stdlib 三层架构（intrinsics / HAL / script BCL）


组合入口为 vm/mod.rs，默认服务与程序准备由 vm/ 下的所属子模块维护。ctx.exec()、ctx.loader()、ctx.statics()、ctx.initialization() 分别提供执行、加载、静态存储和初始化执行服务；DiagnosticsState.snapshot 在注册表锁内汇总所有线程。旧 context 模块和目录不保留。
