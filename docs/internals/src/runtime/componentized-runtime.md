# 组件化运行时（Componentized Runtime）

运行时主库组合直接编译引用的 VM 模块；解释器、JIT、profiler 和 debugger 是 VM component，压缩/终端等是独立运行时库。
VM 能力经 components 内部门面消费，通用 native 库经自身或 interop 接口消费。profiler 和 debugger 按需准备。

## 1. 库边界与四层制品分层（Tier 0–4）

运行时相关 crate 按职责和交付分层划分为五级（Tier 0–4）：

| 层级 | 职责类别 | crate / 制品 | 允许依赖 | 导出与交付约束 |
|---|---|---|---|---|
| **Tier 0 基础设施** | 协议、SDK、格式解码与零 Cranelift 原生执行基底 | `z42-abi`（纯 C ABI）、`z42-rs`（含内嵌 `macros/`、`engine` 与 `native-rt` 103 项单态化 helper）、`z42-zpkg` | 零 Core 依赖、零 Cranelift 依赖 | 纯 Rust/C 布局、解码与原生帧基底，不反向依赖 Core |
| **Tier 1 核心运行时** | VM 组合根、解释器帧与指令适配、GC/对象/元数据/加载/基础 corelib/宿主 API | `z42`（`libz42.{so,dylib,dll,a}`） | Tier 0 + 轻量基础库（禁重协议/CLI 耦合） | 纯 `cdylib` / `rlib`；仅导出 `z42_*` 公开 C ABI、零 `.rustc`、零共享 `libstd`；目标体积 ≤ 5.0 MB |
| **Tier 2 组件** | VM 基线引擎、优化/AOT 引擎与观测后端 | `z42-interp`、`z42-jit`（在线 JIT + 桌面 SDK 宿主 `aot-compiler`）、`z42-aot`（零 Cranelift 纯 AOT 运行时）、`z42-debugger`、`z42-profiler`（全部纯 C ABI） | 仅依赖 Tier 0（`z42-abi`、`z42-rs` `engine`/`native-rt`；**严禁依赖 `z42` Core**） | `rlib` / `cdylib`；单入口 `z42_<name>_init`，`CABI_COMPONENT_BUILD_ID` 校验，禁止泄露辅助 `no_mangle` |
| **Tier 3 独立原生模块** | 可脱离 VM 的纯 C ABI 能力库 | `z42-compression`、`z42-crypto`、`z42-repl`（及第三方模块） | Tier 0（**严禁依赖 `z42` Core**） | `cdylib` / `staticlib`；单一自注册入口 `z42_<short>_module`，符号须带 `z42_<short>_` 前缀 |
| **Tier 4 宿主与启动器** | CLI、平台适配与最终静态宿主 | `z42vm`、iOS/Android/WASM 平台壳 | CLI 专属重依赖（`clap`/`tracing`/`serde_json`）归启动器，不进嵌入式库 | 桌面唯一 `bin/z42vm`，`native/` 只放库与嵌入头 |

- **动态库终态（`cdylib` + 体积预算）**：所有对外交付动态库统一采用纯 `cdylib`（由 Cargo/rustc 原生仅导出 `#[unsafe(no_mangle)]` `z42_*` 符号、零 `.rustc` 元数据、不再随包分发 `libstd-*` / `std-*.dll` / `z42_std.framework`）。

crate 类别描述职责与消费者，链接形态描述代码如何进入进程，两者相互独立。普通 Rust 依赖由 Cargo/链接器处理；
运行时需要装入的是 zpkg、原生库等产物，不能把 rlib 或每个内部模块都当作可激活组件。
独立运行时库可作为普通 Rust 依赖复用，也可通过 native 模块描述符接入 VM，其业务实现不携带 VM 具体类型。

### 代码加载与组件实例分工

loader 统一拥有代码来源、路径/符号、装载依赖与映像保活；静态、链接共享库、运行时装入分别记录来源并检查允许策略。
components 通过 loader 请求已准备的代码，验证组件契约、绑定能力、创建并释放每 VM 实例。组件实例间的语义依赖顺序
与二进制/包的装载依赖是不同的图；保留前者不意味着组件层还要维护另一套开库和代码缓存。
interop 验证通用 native 描述符并管理编组/实例，独立运行时库不为此绕入 components 的 VM 工厂协议。

通用原生映像装入、缓存与进程保活归 `loader/code.rs`，默认原生路径归 `loader/native_paths.rs`。
`components/catalog.rs` 经 Loader 装入运行时组件并校验组件描述符。通用 native 库的装载事务由
`interop/install.rs` 编排。依赖关系见[模块边界](module-boundaries.md)。

VM 主实现属于 z42 这一个 Cargo 包，runtime/src 内的目录是它的模块；工作区另有上述独立 crate。
主库提供 rlib/dylib，后端各自提供 rlib/cdylib 和 init 入口。最终静态嵌入示例通过 dev-dependency 链接独立后端的 rlib。Runtime 集成测试装配真实后端。JIT 白盒测试通过 Runtime 测试夹具登记基线组件，基线调用经 Core 的执行接口。运行时测试校验执行后端的直接 Cargo 依赖。

main.rs 是轻量 dlopen/LoadLibrary 入口，加载 Core 后调用 z42_main_v1；Core 中 cli feature 的私有命令行实现通过 host 加载和执行 zpkg。静态示例 z42vm_static 复用命令行实现。非 cli 平台不编译参数解析或日志策略。组件和独立库仍支持三种接入形态。

普通嵌入功能从 `z42::host` 提供，CLI 也调用相同宿主服务。VM 消费者通过内部 `components::api` 请求
准备、执行角色及分析服务。同构建组件协议由 `components::abi` 提供，链接集成所用的 C 组件声明由
`z42_components.h` 维护，随 SDK 的统一头发布。

组件框架集中在 `runtime/src/components/`：api 提供内部能力访问，execution_roles 保存不可变角色绑定，catalog 加载和校验工厂，options 接收装配输入，instance 管理每 VM 实例和租约，backends 选择执行来源与发现候选，linked 管理静态链接与共享链接工厂。
components::abi 定义同构建跨库 C 协议，components::bridge 检查核心映像与布局。components 只公开同构建 abi/bridge 子模块，内部 api 和管理子模块不对 crate 外开放。

GC 与值/对象布局仍属于 core，不能运行中切换；它们位于分配、屏障和 safepoint 热路径，机器码使用固定布局。解析符号和崩溃栈定位是基础能力，不依赖可选调试器。

### 组件三种使用形态

三种形态使用同一能力、版本、依赖和每 VM 生命周期契约。静态链接和共享链接各有登记入口，
`Registration::Linked` 保留相应的 `NativeOrigin`。运行时装入由 `Registration::Runtime` 保存库路径和入口符号。
装配在访问工厂缓存前检查每 VM 的 `NativeLoading`。普通能力消费者经已绑定的角色调用组件。

| 形态 | 代码/入口来源 | 准备与检查 |
|---|---|---|
| 静态链接 | 实现归档链接进最终宿主/运行时；装配胶水保持工厂入口可达 | 核对构建清单、显式登记与运行时启用策略；不依赖全局构造器隐式登记 |
| 共享链接 | 组件共享库是宿主/运行时的链接依赖，由系统链接/装载机制提供入口 | 核对链接清单、已绑定实现映像与运行时策略；保留依赖映像及回调寿命；不再按库名当作运行时加载来源搜索 |
| 运行时装入 | 明确请求后由 loader 统一请求 PAL 使用 dlopen/LoadLibrary 装库并取得入口 | loader 在开库前检查允许策略、平台能力、来源与依赖；能力适配器校验协议/核心身份，再创建实例与发布 |

“动态链接”不是运行时 `open_library` 的别名，构建 profile 的 release/debug 也不表示使用形态。
实际来源由构建/部署清单与装配适配器声明并核对，不能仅凭一个函数指针、文件存在或 Dynamic 名称推断。
运行时设置表达允许的来源形态、所需能力/角色及禁用项；这些是功能策略，不是向普通宿主暴露组件工厂、描述符或租约。

准备流程是：捕获运行时策略 → 核对构建/部署与平台能力 → 选择被允许的提供方/来源 → 获取入口 →
校验 ABI、构建/核心映像身份与接口版本 → 展开依赖闭包 → 按依赖创建实例 → 绑定能力并发布。
缺失、歧义、被禁用、不支持的形态及协议/依赖不匹配均显式失败，不回落到被禁止的来源或静默换执行模式。
同一 VM 可组合不同来源的组件，但共享核心身份与依赖契约保持一致；每个工厂的来源和代码保活信息随登记保存。

静态和链接动态代码可能先于 VM 配置解析进入进程，运行时禁用只能控制登记使用、实例化与能力启用；
要保证实现不被链接/装入，依靠构建与分发裁剪。链接动态库缺失时也可能由系统在 VM 启动前报告部署错误。
运行时装入可在调用 OS 装载前拒绝策略不允许的来源；原生库初始代码可能在装库时执行，仍要求来源可信。
iOS/WASM 等平台按可信运行时组件的实际装载能力判定，不能套用脚本 native 扩展的权限开关，也不能承诺所有平台三种形态均可用。

`xtask package runtime --verify` 使用真实产物验证静态链接、共享链接和运行时装入，具体组合取决于目标平台。
共享链接用例在禁用静态链接和运行时装入的配置下执行，并验证单独禁用共享链接会被拒绝。
组件测试另覆盖角色歧义、ABI 校验、失败回滚、只读查询和 worker 租约。

## 2. 引擎注册与选择

Core 按执行角色选择组件，检查基线引擎的 `BaselineEngineApi`、优化引擎的 `OptimizingEngineApi` 与 AOT 引擎的 `AotEngineApi`（桌面离线编译另经 `AotCompilerApi`）。
静态与动态组件遵循同一接口契约。绑定时核对提供方和接口规格，取得接口时再检查返回的表头。
每台 VM 单独持有引擎实例，组件通过 `ServiceLocator` 获取所需的域服务。

三个执行引擎共享 `z42-abi` 的组件协议和 `z42-rs` 的 `engine` 功能，包括扁平 IR、布局、标量运算与服务表；`z42-jit` 与 `z42-aot` 进一步共享 `z42-rs`（`native-rt`）的原生帧与 103 项单态化运行时 helper，Cranelift 翻译层与宿主离线 AOT 编译器统一收口于 `z42-jit`。
基线解释器独立维护指令融合与线程局部计划缓存。调用帧的寄存器存储见[VM 总体架构](vm-architecture.md#寄存器池引擎入口-guardframe_id)。

普通执行、断点调试和基线续体恢复共用基线引擎；AOT 原生帧挂起后优先通过 `AotEngineApi::resume_fn` 原生恢复入口（`AsyncResume`）恢复执行。解释器通过派发服务尝试分层调用和循环回边升级；
优化引擎与 AOT 引擎按运行模式（`aot-jit` / `aot-interp`）经 Core 组合层回落到 JIT 或基线引擎，`full-aot` 模式下禁止任何回退。三个引擎组件之间无需相互链接。

LoadOptions.mode 表达执行模式，native 表达搜索目录与静态/共享链接/运行时装入许可，allow_profiling 控制可选分析能力。私有装配优先使用允许的已链接提供方，再按允许策略搜索运行时库；JIT 与 AOT 请求均同时需要基线解释器，缺失或不支持时明确报错。

原生库搜索共用 loader/native_paths：显式配置（含 Z42_NATIVE_PATH）、可执行文件旁 native/、../native/、可执行文件目录和已加载核心所在目录。程序按名请求的库在这些目录都找不到时，再查入口程序所在目录（程序私有 native 随入口 zpkg 平铺，由程序加载入口经 NativeLoading 登记）；运行时组件不从程序目录解析。iOS 也查询相邻 Framework 与应用的 Frameworks 目录；Android 最后交给系统加载器按库名查询，以支持 APK 内未解压的原生库。VM 在冻结的搜索目录中按固定候选顺序查询，来源许可在探测或复用代码之前检查。可用性查询只读候选文件及 loader/code 的已装入映像缓存，不打开库或调用工厂；Android 未知裸库名在显式准备时才交给系统加载器。
C 宿主初始化核对 JIT 与 AOT 的构建/目标支持，不探测来源；缺库、入口与 ABI 错误由程序准备报告。真正装配仍须完成库加载和接口校验。

### 构建矩阵

| 构建 | 后端可用集 | 运行时选择 |
|---|---|---|
| 桌面 SDK / xtask build runtime | 动态解释器（`z42_interp`）、动态 JIT（`z42_jit`）与含离线编译器的动态 AOT（`z42_aot`） | 解释器必需，JIT / AOT 模式按需加载对应组件，`--compile-aot` 经 `z42_aot` 生成 `.o` / `.a` / `.aot.*` |
| Rust 静态宿主 / C 静态归档 | 独立静态归档 `libz42_interp.a`，可选链接 `libz42_jit.a`、`libz42_aot.a` | `z42_component_init_linked` 或显式 `z42_component_register_static` 登记；静态 AOT 包镜像经 `z42_aot_register_static` 登记 |
| iOS 真机 runtime 包 | 独立 `z42_interp` + `z42_aot`（静态归档与 Framework，无 Cranelift 依赖） | 不编入 JIT（请求时报错）；显式请求 AOT 模式时执行已静态登记的 AOT 镜像并回退解释器 |
| iOS simulator runtime 包 | 独立 `z42_interp` + `z42_jit` + `z42_aot`（静态归档与 Framework） | 默认 interp，可显式选择 JIT 或 AOT |
| Android arm64/x64 runtime 包 | 独立 `z42_interp` + `z42_jit` + `z42_aot`（静态归档与 `.so`） | 默认 interp，显式选择 JIT 或 AOT 时加载对应组件 |
| browser-wasm runtime 包 | 最终 WASM 静态链接 `libz42_interp.a`，另提供独立静态归档 | 链接时选择组件 |

JIT 的依赖仅在 Linux/macOS/Windows/Android 的 x64/arm64 target 与 iOS simulator（target_abi=sim）选择；AOT 运行时引擎支持上述全部原生目标及 iOS 真机（`x64`/`arm64`），且移动/静态构建仅启用 `z42-aot/aot` 而不引入 Cranelift。iOS 的 Core 和各动态组件分别封装为 Framework。WASM 没有原生 dlopen，只提供最终模块和可重链静态库。

`z42-interp`、`z42-jit` 与 `z42-aot` 均作为纯 C ABI 外部组件独立交付，不作为 Core 的生产依赖；`portable-static` 在同一份 Core 中提供调试钩子，调试器工厂来自同级的 `libz42_debugger.a`。只有显式登记组件并配置断点的宿主才启用调试会话。原生宿主与 Web 都通过同步回调接收断点，桌面调试控制器仍保留停驻与恢复协议。

### 跨平台编译与链接模型

模块自己拥有脚本接口描述、注册入口和实现。静态链接由宿主调用登记入口，动态装入由 loader 找到同一入口后登记；interop 负责校验和查询，不维护各模块的函数清单。链接形态不改变每 VM 状态、调用契约与资源所有权。

| 平台 | 静态编译 / 链接 | 动态形态与边界 |
|---|---|---|
| Linux / macOS / Windows | Rust 宿主链接 rlib，C 宿主链接目标平台的静态归档，再显式登记模块 | 系统动态库 `.so` / `.dylib` / `.dll`；loader 经 PAL 装入并校验登记入口 |
| Android | 将目标架构静态归档链接进宿主或 JNI 库，显式登记模块 | 使用随应用部署的 `.so`；动态能力取决于 PAL 和宿主提供的装载环境 |
| iOS | 静态链接所需模块并登记；压缩使用独立模块的静态归档 | 应用预先部署的可信运行时 Framework 与脚本请求的 native 扩展是两类契约；后者禁止，不能以组件装载绕过 |
| Browser WASM | 为 `wasm32-unknown-unknown` 编译 Rust 库或包含 WASM 对象的 `.a`，链接生成生产 release `.wasm`；需要额外能力时用静态库重新链接 | 默认产品只带运行所需模块，不包含 profiler/debug 等开发组件；独立动态 WASM 模块加载尚未实现 |

WASM 的 `.a` 是供链接器消费的归档，不能由浏览器实例化；`.rlib` 是 Rust 构建输入，也不能当作对外 C 静态库。静态链接的最终交付物仍是 `.wasm`，所需 core、解释器和模块代码已在链接期确定。JS 宿主 加最终 `.wasm` 包，不表示运行时已经支持独立动态库。LLVM 的 [WASM 链接器说明](https://lld.llvm.org/WebAssembly.html)区分了对象链接、imports/exports 与实验性的动态链接约定。

WASM 最终产品的默认发布契约是**最小生产 release**：只链接应用运行必需的 core、选定执行后端和所需库。profiler、debugger、开发测试宿主等能力不进入默认依赖闭包，也不通过导出或注册入口意外保活。`--release` 只选择构建优化配置，不能代替组件裁剪；把开发组件链接进去后仅关闭运行期开关，不满足这一契约。

有诊断或调试需求时，使用对应目标的静态库重新链接，显式选入所需组件并登记，生成专用 `.wasm`。这是同一份模块源码与注册协议的另一种最终链接配置，默认产品不必预留全部开发实现，也不要求先实现动态 WASM 加载。静态库是重链接的支持产物，与默认浏览器产品分开交付；profiler 提供同批静态归档用于堆分析；浏览器 CPU 定时采样不支持。debugger 尚未独立提供归档。

发行验证应分别检查默认 release 和按需重链接配置：前者的依赖、导出和注册集合不含开发组件，后者只增加显式选入的能力，并验证注册、执行和资源释放。不能只凭 profile 名称或文件后缀判断裁剪完成。

独立动态 WASM 模块的目标模型是：模块单独编译为 `.wasm`，由 JS 或其他 WASM 宿主读取、校验、补齐 imports 并实例化，再通过 exports 取得注册入口，把能力接入已有 VM。模块通过导入的宿主服务访问运行时，不重复创建一份 core、GC 或类型身份系统。WebAssembly 的 [JS API](https://webassembly.org/getting-started/js-api/)提供实例化和 import/export 连接机制；这些机制与操作系统 dlopen 不同。

动态 WASM 的逻辑注册契约与静态模块一致，跨实例传输需要独立适配：各实例拥有自己的线性内存时，通过复制缓冲、句柄和宿主 trampoline 交互，不能直接传递另一实例的地址或函数表下标。如果采用共享 memory/table，则必须先定义并验证重定位、分配器、表索引和生命周期约定，不能仅凭导出函数同名就复用原生 C 指针布局。Rust `cdylib` 产出 `.wasm` 本身不保证这些条件成立。

因此，当前 PAL 报告 WASM 不支持 native 动态库，禁止的是 OS native 装载路径；未来的 WASM 模块加载由宿主适配层提供独立能力，不能把该开关改成 true 后继续调用 dlopen。Repl 的终端编辑和用户历史仍属于 tier1 桌面模块，WASM 编译/求值与静态 compression 不依赖这些能力。

## 3. 描述符、身份与边界

ComponentOptions 将启用根与提供方来源分别保存。现有 with_static / with_dynamic 同时登记来源并启用；with_static_provider / with_dynamic_provider 只登记来源。Catalog 先检查全部 ID 重复，再从启用根按稳定 ID 顺序递归加载所需工厂；未使用的提供方不调用 init 或打开动态库。来源只来自显式配置，不额外扫描或改变后端策略。接口查询读取冻结注册表，不触发组件加载。

组件 init 返回不可变 ComponentDescriptor；其头检查协议版本、结构大小、构建身份和预期 ID。依赖先排序，拒绝重复、缺依赖和环；接口表检查版本、大小与对齐。组件全部创建成功后才发布注册表，失败按依赖反序回滚。

纯 C ABI 组件统一使用 `CABI_COMPONENT_BUILD_ID` 与 `InterfaceSpec`（版本/尺寸/对齐）核对二进制契约，不共享同构建 Rust 内部 ABI。通用协议只传 C 布局、函数指针与不透明句柄，不跨边界传 Rust 容器所有权或 unwind；`z42-interp`、`z42-jit` 与 `z42-aot` 分别经 `BaselineEngineApi`、`OptimizingEngineApi` 与 `AotEngineApi`（及离线 `AotCompilerApi`）向 Core 暴露执行与编译能力，并通过 `ServiceLocator::get_service` 获取 6 张无状态域服务表与 `VmLayout`。身份校验不能使不可信原生代码安全，原生工厂与静态 AOT 镜像注册入口为 unsafe。

## 4. 单份核心与动态构建

Core 提供 Rust 宿主使用的 rlib 和动态发行使用的 cdylib。Core 在执行前通过 `BaselineEngineApi` 装配 `z42_interp`（动态发现或静态登记），校验组件标识、接口版本和表布局，并随 VM 持有代码。普通运行、JIT/AOT 回退、断点调试与基线续体恢复共享同一套基线引擎。JIT、AOT、profiler 和 debugger 同样通过各自的纯 C ABI 入口装配。动态组件静态链接 Rust std，发行时无需共享 libstd。静态归档提供 `z42_component_init_linked`，自定义组合可通过 `z42_component_register_static` 登记实际链接的后端。静态登记只保留进程寿命工厂。

桌面 SDK 的 native/ 包含 Core、解释器、调试器、JIT、AOT、profiler、compression 和 crypto。嵌入 runtime 包按目标平台提供动态库或静态归档与 C 头文件，Windows 另含导入库。
桌面 SDK 只安装 bin/z42vm[.exe]，它使用静态 std，native/ 不包含另一个 z42vm。显式 Z42_RUNTIME_LIBRARY 优先，否则定位可执行文件相对 native/ 或同目录 Core；不查 cwd/artifacts。Windows 以 DLL_LOAD_DIR 和 DEFAULT_DIRS 解析库旁依赖。Core 保活至进程退出，不创建转发子进程。Windows runtime 导入库仍供嵌入者动态链接使用。

### 按需压缩与 WASM 组合

compression 不属于核心的必需依赖。原生包中的独立动态库在首次调用压缩内置函数时才加载；单纯初始化 VM 或执行其他代码不会装载它。静态宿主链接 libz42_compression.a 后，通过 z42_native_register_static("z42_compression", z42_compression_module) 登记模块入口；内部登记实现归 loader::linked_modules。未链接或未部署时，实际压缩调用返回明确的组件不可用错误。

browser-wasm 默认最终模块显式链接 `libz42_interp.a` 与 `libz42_compression.a`，保持现成 JavaScript 门面的能力。最终 WASM 的 Cargo 输出与静态组件图隔离，避免不同 workspace 的 LTO / bitcode 产物相互覆盖。随包提供的 `libz42.a`、`libz42_interp.a`、`libz42_profiler.a`、`libz42_compression.a` 则用于项目自行组合：选择需要的库，在最终链接阶段登记组件，生成另一份 .wasm。运行时开关只能选择已链接能力，不能凭空加载未链接的原生库。每个组件的原生链接参数记录在包内 manifest.toml 的 [components.<stem>].link_flags（静态链接配方含 init 调用与归档顺序）；静态库必须使用同一批发布产物。

生产与开发使用相同组合方式：开发构建可以显式加入 profiler 或 debugger。profiler 提供 rlib、cdylib 和发布用静态归档。debugger 提供独立的 rlib 和 cdylib，`z42-interp` 在进入或恢复帧时按是否已安装调试器选择普通或调试循环，普通循环在编译期消除逐指令探针。

桌面构建通过单次 `cargo z42-dynamic` 统一生成 Core 与全部独立组件（`z42_interp`、`z42_jit`、`z42_aot`、`z42_debugger`、`z42_profiler`、`z42_compression`、`z42_crypto`）。由于 Core 生产依赖中不包含任何具体执行后端，不会产生 Cargo 特性合并导致的入口符号泄漏。日常构建由 `xtask build runtime` 驱动。

## 5. 每 VM 生命周期

工厂可在克隆的选项间共享缓存，每个 VM 的实例、JIT 状态和堆保持独立。create_vm 接收借用 ServiceLocator 和 VmHandle；执行域服务（FrameService/ObjectService/ArrayService/StructService/DispatchService/CodegenService）仅向执行组件按最小权限开放，依赖接口查询只允许已声明的依赖。注册表锁不跨组件回调持有，成功的无状态组件允许空实例。
JIT 在创建 VM 实例时通过 `CodegenService` 获取布局，核对版本和大小后才复制完整布局。原生辅助函数由 JIT 自行绑定，Core 无需向组件提供函数地址表。

worker 加入同一 Core，不重建组件或扩展。ComponentLease 保留 Core、实例、工厂和库，最后租约释放后才能销毁 VM。EngineRegistry 单独保留不反向持有 Core 的代码租约，避免循环引用；后端状态和代码页先于它们借用的模块/堆释放，代码租约最后释放。

动态代码映像统一由 loader/code 按规范化路径在共享 core 中缓存，组件和独立 native 库共用，保留到进程结束；重复装配复用同一原生句柄。Rust 或依赖库的 TLS 析构回调可能在线程退出时才执行，因此最后一个 VM/接口租约释放后仍不能卸载代码映像。即使描述符校验失败，已加载映像也须保留，因为库初始化器可能已注册 TLS。此缓存只保留代码，不保留 VM、堆或 JIT 实例，不解释消费者 ABI。开库和释放并发产生的冗余 OS 句柄均在缓存锁外执行。

正常销毁和失败回滚均按依赖反序调用 destroy_vm。组件必须停止任务并释放资源，销毁不执行托管代码。服务与依赖在清理回调期间仍有效；禁止运行中切换实现或热卸载。

## 6. 配置与装配

vm_assembly 统一程序发布顺序，vm_defaults 和 vm_services 提供默认 VM 输入，loader/artifact 拥有产物入口与 LazyLoader 构造。host 负责功能请求和 resolver 适配，worker 共享已有 Core。

BuiltinCatalog 只含名称/ID 与折叠属性，callable 表属于 exec，provider 由门面装配。纯派发缓存归 runtime/dispatch，加载、初始化、等待与异常物化编排归 exec/ops。监视器机制与争用探针属于 core，标准库适配属于 corelib。

LOH 覆盖、native 扩展加载、固定地址登记和 TLAB/SATB 顺序保持原契约。核心库隔离应用执行与退出报告通过冻结的服务函数指针接回 host；采样器实现由门面提供，关闭时保留原快路。

## 7. 验证与后续组件

```bash
./xtask test
./xtask package sdk --verify
./xtask package runtime --profile debug --verify
./xtask package runtime --rid iossim-arm64 --profile debug --verify
./xtask package runtime --linkage dynamic --profile debug --verify
./xtask package runtime --linkage dynamic --profile release --verify
```

动态包 verify 将库搬移到独立目录，清除动态链接搜索环境，执行实际生产依赖图的 engine_components 集成测试，覆盖解释/JIT、worker/GC/异常、VM 隔离、缺库/来源禁用、worker 在宿主释放后的执行及正常释放，以及从 host 动态库调用 C 嵌入接口。测试必须实际执行，零用例不算通过。通用静态/动态 ABI 夹具另覆盖描述符拒绝、依赖、回滚与库保活。

profiler 的算法与线程位于 z42-profiler，diagnostics 只持有中立契约和按需 provider。关闭采样时不实例化 Sampler；开启时在托管执行前加载并检查身份，堆分析在首次请求时加载。组件装配校验 Core 身份并保留代码，再调用附着回调。profiler 通过 `components::bridge::install_profiler_backend` 登记后端，采样状态由 diagnostics 持有。每 VM 的 provider 先于其组件代码租约释放，租约不反向持有 Core。

启用 `debugger-hooks` 的 Rust 宿主通过 `LoadedProgram::prepare_debugger` 显式请求调试。Core 验证组件 ABI 并保留组件代码后装配。解释器只在已装配调试会话的 VM 使用带停点的执行循环。桌面 SDK 只有一份 Core。`z42d dbg --dap` 通过这份 Core 按需加载 `native/` 中的 `z42_debugger`。发行验证通过 SDK 入口运行断点、单步、输出和断开夹具。

## Deferred

### runtime-future-wasm-module-loading：独立 WASM 模块加载

- **来源**：原生模块自注册与跨平台链接设计（PR #1736）。
- **触发原因**：当前浏览器运行时采用最终单模块链接，没有独立模块的装载、注册与跨实例传输实现。
- **前置依赖**：版本化模块注册协议、宿主 import/export 适配、明确的内存/函数引用及状态寿命契约。
- **触发条件**：需要不重链接宿主即可按需分发 compression 等 WASM 能力时实施，并覆盖重复装载、ABI 拒绝、多 VM 隔离和释放。
- **当前 workaround**：将所需模块静态链接到最终 `.wasm`，实例化后显式登记。

## 关联文档

- [VM 总体架构](vm-architecture.md)
- [嵌入机制](embedding.md)
- [分层执行与 OSR](tiered-execution.md)
- [运行时/包分发](../toolchain/workload-distribution.md)
- [诊断与跟踪](diagnostics.md)

跨库组件协议由 z42::components::abi 定义，包含描述符、C 布局接口和执行注册；core build.rs 生成共享构建身份。
z42::components::bridge 提供最小核心身份/布局校验及只读对象服务借用，不包含组件管理。对象协议定义归 object，bridge 只将 Core 的已绑定服务交给经过同核心校验的执行组件，不做组件表查询。host 不再转出组件管理类型。生产执行库单向依赖 core，
通用 ABI 夹具只使用协议值和回调，实际执行组件仍链接同一份共享核心。
