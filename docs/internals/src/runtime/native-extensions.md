# 原生模块注册与调用

> 代码：`src/runtime/src/interop/`、`src/runtime/src/loader/native_library.rs`、`src/runtime/crates/z42-abi/src/module.rs`、`src/runtime/crates/z42-rs/src/module.rs`

## 职责与装配

interop 校验、注册和查询 native 描述符，并负责脚本值与 C 值之间的转换；loader 定位并装入代码、保留库寿命；PAL 实现动态库 OS 原语。corelib 只实现核心脚本 API。Repl、compression 与 crypto 的脚本接口描述、调用入口与资源状态由各自 crate 拥有，host 选择默认注册集合。

| 提供方 | 实现 | 注册方式 |
|---|---|---|
| `z42.core` | `src/corelib/` | `NativeProvider` 提交内部 `BuiltinDesc` |
| `z42_repl` | `crates/z42-repl/src/registration.rs` | `z42_repl_module` 返回 C 描述符；Core 经 `repl` feature 静态链接（桌面预设启用） |
| `z42_compression` | `crates/z42-compression/src/registration.rs` | `z42_compression_module` 返回 C 描述符 |
| `z42_crypto` | `crates/z42-crypto/src/registration.rs` | `z42_crypto_module` 返回 C 描述符（桌面/移动运行时随包提供；WASM 不含该模块） |

`RegistryBuilder` 在发布前校验整个提供方，拒绝空名、重复提供方和同一提供方内重复函数。`freeze` 产生不可变快照，同时生成内部 builtin 执行表及 metadata 名称/ID 目录。不同提供方可以导出同名函数，裸名歧义不会按注册顺序选择胜者。BuiltinId 只在当前执行实例内有效，字节码仍保存名称。

内部 builtin 保留按 ID 直接调用寄存器入口的路径。独立 native 模块走通用调用桥，不在 corelib 或 interop 中维护模块专用 wrapper 清单。默认描述符跨 VM 共享；有状态模块的 opaque 状态按 VM 创建、由模块自己的 destroy 回收，worker 共享所属 VM 的实例；无状态模块直接调用，不创建空实例。构造器与竞争失败实例的析构器均在注册表锁外执行。

## 同一入口：静态注册与动态加载

`z42_native.h` 与 `z42_abi::module` 定义相同的 C 布局。每个原生模块只导出单一自注册入口 `z42_<short>_module`（`z42_` 前缀去重，例如 `z42_compression` → `z42_compression_module`、`foo` → `z42_foo_module`），返回 `Z42NativeModule`：ABI 版本/大小、逻辑名称、函数签名与调用指针，以及成对的可选状态构造/析构入口。静态/共享链接经 `loader::linked_modules::register_{static,shared}_module` 或 C 的 `z42_native_register_{static,shared}` 直接登记该入口指针（登记期不调用）；动态加载由 `loader::native_library::resolve_module_entry`（或 `interop::install::load_native_module`）打开动态库后查找 `z42_<short>_module`，再统一提交给 `register_native_module`。校验失败不发布任何导出；同一 VM 的相同模块接口重复注册幂等，冲突接口拒绝替换。

已登记入口与返回的描述符及回调必须保留到进程退出。loader 优先返回已登记的静态/共享入口（并先校验来源策略），未登记时才进入动态加载；入口调用不持有注册表锁。

compression 关闭算法 feature 时只提供没有调用指针的接口声明。首次调用由 interop 经 loader 找到模块入口，检查完整实现是否与声明的名称和全部签名匹配，再按 VM 发布实现；失败不改变声明。后续调用直接进入已注册实现，没有模块专用转发函数。显式 bundled 构建直接注册完整入口。声明和实现视图从同一份脚本签名生成。Repl 的注册代码提供通用输入和配置，桌面编辑器通过 C 接口按需解析。两者无需依赖运行时 crate。

## C 值、错误与回调

ABI 支持整数、浮点、布尔、UTF-8 字符串、可空字符串、字节数组和字符串数组；void 与 null 分开表示。指针和长度只在同步调用期间借用，接收方立即复制。Rust 容器、VmContext、托管地址和跨镜像 Rust trait 不经过 C 边界。

`HostApi` 提供参数读取、返回值复制、异常报告、脚本回调和逻辑库符号查询。native 状态仅由所属模块解释，运行时不解引用。Rust SDK 的 `dispatch` 捕获 panic，避免展开穿过 C 边界。返回值在 native 等待区间结束后才转换为托管值，错误类名和消息也复制保存。

函数显式声明 `BLOCKING` 与 `REENTERS`。阻塞调用前 park mutator；回调脚本前临时 unpark，并在执行期间固定转换后的托管参数根，返回后恢复 park。回调结果复制到当前调用的 arena；脚本抛出通过 `THROWN` 和当前调用帧持有的独立根传播，嵌套调用各自释放自己的根。Repl 编辑回调按原契约把错误转为无动作；显式 completion probe 保留脚本异常。

## 平台能力与代码寿命

PAL 的 `dynlib::is_supported()` 汇合构建开关和 OS 能力。iOS、WASM 及关闭 component-loading 的构建拒绝脚本 native 动态库加载，返回 `Unsupported`；静态解析器不受此限制。`HostApi.resolve_symbol` 查询宿主预先部署的实现库，沿 host 注入的可信候选策略使用独立的 component-loading 契约，保留 iOS 签名 Framework 和 Android loader namespace 的支持；它不是脚本任意路径装载入口。按路径打开的模块代码由 PAL 进程缓存保留，覆盖 VM 状态析构及线程本地析构入口。

Repl 区分 console 输入与交互终端。PAL 每次调用检查平台和标准输入句柄，终端还要求 stdin/stdout/stderr 为 tty，不读取输入或初始化编辑器。桌面重定向输入可使用 plain 行读取，但没有编辑和历史；iOS、Android、Browser WASM、缺少有效输入句柄的宿主不直接读取 stdin，`ReadLine` 返回 `NotSupportedException`，由宿主收集 UI 输入后调用独立的脚本求值接口。

`SupportsConsoleInput`、`SupportsTerminalEditor`、`SupportsHistory` 分别查询这三类条件，历史还要求文件系统；查询不探测编辑库是否安装。只有 console 输入可用时，缺库或编辑器初始化失败才退回 plain 输入。持久历史属于桌面终端后端。补全、键位回调名称和关键词配置按 VM 隔离。静态值成员查询属于核心反射，与终端模块无关。

## 当前边界与验证

带 `lib` 但不带 `type` 的脚本声明生成 `CallNative(module=lib, type="", symbol=entry)`。interp 与 JIT 通过共享执行入口按 `(provider, export)` 查询：指定提供方不存在或未导出该函数时抛 `MissingSymbolException`，不回落 core 或其他模块的同名函数。已有模块声明仍经 loader 惰性物化；查询和调用不枚举其他动态库。模块函数不依赖 typed FFI，静态 WASM 同样可用。diagnostics 与 harness 的内部描述符由 host 分别注册到 `z42_diagnostics` / `z42_harness`，模块不必为限定查询改用另一套 ABI。无 lib 的 core 声明继续生成索引派发的 Builtin。已有 typed native 声明继续通过 Tier 1 的类型描述符、`CallNative` 和 libffi 调用。通用模块通过 `Z42NativeHostApi.invoke_script` 同步调用脚本。

模块注册/调用由 `interop/providers_tests.rs`、`interop/module_tests.rs` 覆盖；真实动态镜像由 `loader/native_library_tests.rs` 覆盖；静态解析由 `loader/linked_modules_tests.rs` 覆盖；Repl 会话与 SDK 编组分别在各自 crate 测试。完整验证使用 `xtask test` 和 `xtask package sdk --verify`。布局与搜索策略见[原生库布局](native-libraries.md)，跨平台产物及 WASM 链接模型见[组件化运行时](componentized-runtime.md)。

## Deferred

### runtime-tier1-registration-table: Tier 1 注册函数表

`interop::install::load_library` 调用无参数的注册入口。Tier 1 类型库在该入口中调用核心导出的
`z42_register_type`。未向库提供这组符号的宿主可使用自描述模块协议交付兼容的功能。
若需支持这种宿主的 Tier 1 类型注册，应先定义可供扩展调用的版本化注册函数表，验证库与宿主的
符号边界、错误传播和注册上下文，并覆盖现有库的兼容路径。
