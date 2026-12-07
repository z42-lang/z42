# z42 Runtime — Rust VM

## 职责

crate 类型：VM 模块的组合根。内部模块直接编译引用；独立执行组件通过 components 门面接入，独立运行时库通过自身或 native/interop 接口接入。

`src/lib.rs` 编译运行时库 `z42`。`src/main.rs` 是轻量进程入口，加载 native/ 下的 libz42。库内 cli feature 的私有实现读取参数、环境和相对路径，再交给 VM 加载和运行。Cargo 命令用 `-p z42` 选择运行时。

执行 z42 编译产物（`.zbc` / `.zpkg`）。后端：解释器（interp）+ Cranelift JIT（desktop 默认，惰性逐函数编译）；AOT 为桩。
不含编译器（在 `src/compiler/`）与标准库（在 `src/libraries/`）。

解释器与 JIT 分别属于独立的 z42-interp、z42-jit 库，单向依赖运行时；生产运行时不链接具体后端。host 将准备请求交给内部 `components::api`，组件层选择来源并注册引擎，每 VM 的 TierApi 归执行层，后端拥有编译器和代码页。

跨模块引用使用所属领域的稳定导出；实现文件移动不改变消费路径。C 声明由各模块维护，
native 安装器将其聚合成既有统一头，workload 不增加逐模块 include。
具体边界与公开面见[运行时模块边界](../../docs/internals/src/runtime/module-boundaries.md)，
分发过程见[打包机制](../../docs/internals/src/devinfra/packaging.md)。

## 目录结构与核心文件

顶层职责边界见 [`src/README.md`](src/README.md)。

### 运行时与宿主入口
| 文件 | 职责 |
|------|------|
| `main.rs` | 唯一 z42vm 启动器；按部署路径动态加载 Core 的 z42_main_v1 入口 |
| `cli.rs` | Core 的命令行进程入口、参数解析和启动环境（单文件私有模块），调用 VM 的文件启动入口 |
| `corelib/builtins.rs` | 核心库导出自身描述符，经 interop 的通用目录提供 builtin 查询与执行服务 |
| `corelib/mod.rs` | 核心库提供 GetType 和默认 ToString 的对象协议绑定；宿主将其注入 VM |
| `loader/decode.rs` | 门面在函数融合准备时读取进程配置，为公开加载入口与每 VM loader 提供同一惰性输入 |
| `vm/defaults.rs` | 默认配置、内置服务与扩展输入；Core 构造、线程加入和 Drop 机制由 vm/mod.rs 负责 |
| `vm/extensions.rs` | 创建前登记并冻结的核心库与 interop 每 VM 资源状态，逆序释放，所有构造入口共用 |
| `threads/state.rs` | `ThreadState` 拥有每 VM 线程注册、暂停握手与 fatal 状态，VmCore 组合持有 |
| `metadata/state.rs` | `RuntimeState` 组合入口 module 与运行时身份表，保留每 VM 链接隔离 |
| `loader/state.rs` | `LoaderState` 组合每 VM 加载上下文、初始化队列与 VFS |
| `metadata/statics/` / `exec/init.rs` | 静态存储/初始化事实与执行/等待的职责边界 |
| `vm/composition.rs` | 默认 VM 构造入口、扩展服务装配和程序配置 |
| `vm/app_state.rs` | 每 VM 的应用参数，经核心库服务接口提供快照 |
| `exec/thread_state.rs` | `ThreadExecState` 组合每线程帧、arena、异常槽和中立 JIT 头 |
| `exec/state.rs` | `ExecState` 组合每 VM 的引擎注册与代码寿命 |
| `config/vm_config.rs` | `VmConfig`：门面捕获的构造输入，包含堆策略、大对象门槛与采样设置 |
| `vm/extensions.rs` | `VmExtensions` 创建前登记与冻结的每 VM Rust 扩展状态，`VmContext::ext` 借用查询 |
| `host/session.rs` | Rust 与 C 共用的嵌入会话、句柄和应用启动入口 |
| `vm/program.rs` / `vm/assembly.rs` | 共享程序会话、首次调用准备与 VM 装配 |
| `loader/program.rs` | resolver、prelude 与依赖包准备 |
| `exec/call/entry.rs` | 入口参数与根保护、引擎调用、错误映射 |
| `lib.rs` | 库入口，re-export 公开 API |
| `tests/architecture.rs` | [架构检查]（集成测试）(../../docs/internals/src/runtime/module-boundaries.md#架构棘轮)，覆盖根目录布局、模块引用、深层路径、按名识别类型、`pub` 定义和子目录数 |
| `config/mod.rs` + `config/` | `RuntimeConfig`（每个 `Z42_*` 旋钮的单一登记处）：`config/mod.rs` 为 hub（Default / from_env / toml 加载 / 全局单例）；`config/knob_table.rs` 的 `KNOWN_KNOBS` 旋钮表、`knobs.rs`、`parse.rs`（各 `parse_*`）、`resolve.rs`（四层输入 + 默认的分层解析与 provenance）、`subsystem_inputs.rs`（转换为子系统拥有的 `GcConfig` / `JitConfig` / `VmConfig`）、`source.rs`（`Z42_CONFIG` / `Z42_APP_CONFIG` 文件层）、`cli.rs`（`--set key=value`）、`availability.rs`（旋钮可用性）、`render.rs`（`--info` / `--list-knobs` / `--show-config` 渲染）；单测在 `config/config_tests.rs` |
| `diagnostics/counters.rs` | `RuntimeCounters`：VM 可观测性原子计数器 |
| `diagnostics/observer.rs` | `RuntimeObserver`：非 GC 运行时事件的 push 流（与 `gc::GcObserver` 对称） |
| `diagnostics/crash_report.rs` / `diagnostics/exit_report.rs` | 致命信号栈报告、退出统计与采样刷盘 |

### 子模块
| 目录 | 职责 |
|------|------|
| `crates/z42-zpkg/src/` | 静态包信息、IR、映像与静态查询（见下） |
| `src/threads/` | mutator 暂停、safepoint 与 GC 根服务适配，见 [`src/threads/README.md`](src/threads/README.md) |
| `src/exec/` | 引擎共享的帧栈、寄存器池、arena、栈读取与标量指令语义，见 [`src/exec/README.md`](src/exec/README.md) |
| `src/loader/` | 包加载、惰性依赖、定位和加载上下文，见 [`src/loader/README.md`](src/loader/README.md) |
| `src/metadata/` | 每 VM 的身份、类型组装与链接缓存，见 [`src/metadata/README.md`](src/metadata/README.md) |
| `src/object/` | 值、类型形状、布局、对象头、句柄及存储原语，见 [`src/object/README.md`](src/object/README.md) |
| `src/exec/ops/object/` | 引擎无关的对象操作（字段 / 数组 / 静态字段 / struct 叶子的读写与错误通道），interp 与 JIT 共用，见 [`src/exec/ops/object/README.md`](src/exec/ops/object/README.md) |
| `crates/z42-interp/src/interp/` | 字节码解释器，见 [`crates/z42-interp/src/interp/README.md`](crates/z42-interp/src/interp/README.md) |
| `crates/z42-jit/src/jit/` | Cranelift JIT 后端，见 [`crates/z42-jit/src/jit/README.md`](crates/z42-jit/src/jit/README.md) |
| `src/diagnostics/` | VM 共享诊断状态：已结束线程的计数、运行时观察者、暂停分布、锁争用统计与采样器；`VmContext` 的观察 API 保持统一入口 |
| `crates/z42-repl/` | 独立终端模块的脚本注册与可选编辑器，见 [`README.md`](crates/z42-repl/README.md) |
| `crates/z42-compression/` | 独立压缩模块的脚本注册与算法，见 [`README.md`](crates/z42-compression/README.md) |
| `src/corelib/` | 内置函数（builtin）实现，统一入口 `invoke_builtin` 供 interp / JIT 调用（builtin ABI v2：`exec/call/builtin_abi/`），见 [`src/corelib/README.md`](src/corelib/README.md) |
| `src/gc/` | 具体 Heap 与分代 / STW / 增量 major 回收，见 [`src/gc/README.md`](src/gc/README.md) |
| `crates/z42-profiler/src/profiler/` | CPU 采样、堆摘要、V8 快照与保留链，见 [`crates/z42-profiler/README.md`](crates/z42-profiler/README.md) |
| `src/vm/mod.rs` | `VmContext`（通过 host 提供嵌入入口）：固定地址的每线程视图，组合 exec/runtime/diagnostics/threads 状态并共享 Arc<VmCore> |
| `src/interop/` | 原生提供方注册/查询与 Tier 1 C ABI 编组，见 [`src/interop/README.md`](src/interop/README.md) |
| `src/components/abi.rs` / `src/components/bridge.rs` | 独立组件共享的同构建协议及核心身份/布局桥，不经 host 转出 |
| `src/components/` | 内部能力门面、角色绑定、工厂加载、后端选择与每 VM 生命周期，见 [`src/components/README.md`](src/components/README.md) |
| `src/host/` | Rust 与 C 嵌入的加载、调用和应用服务。C ABI 位于 `host/ffi.rs`，见 [embedding.md](../../docs/internals/src/runtime/embedding.md) |
| `src/pal/` | 平台抽象层（OS 相关 `#[cfg]` 分支集中处），见 [`src/pal/README.md`](src/pal/README.md) |
| `src/exec/exception.rs` | 异常对象布局、传播模型与栈迹捕获 |

### crates/z42-zpkg/src/ — 静态包信息
| 文件 | 职责 |
|------|------|
| `format/` | `mod.rs` 的 magic 与依赖记录、`versions.rs` 的严格版本校验、`build_id.rs` 的符号配对标识 |
| `reader/` | zbc / zpkg 二进制解码：节目录、指令、签名、类型、包目录与 sidecar；输出 IR 与调试记录 |
| `ir/` | `module` / `class` / `function` / `instruction` / `insn` 的解码结构与 `reg_type` 寄存器类型；Module / Function 只含静态定义；`exec_mode` 提供执行策略枚举 |
| `image.rs` | `PackageImage`：可跨 VM 共享的不可变定义快照，持有模块数据与函数定义的 Arc；不持有类型表或运行期缓存 |
| `index/` | `name` 字段/vtable 名称索引、`type_names` 类型名操作、`well_known_names` 常量与 `type_param_markers` 静态标记替换 |
| `debug/` | `symbols` 的源位置 / 局部变量 / DBUG 记录，`frames` 的帧名与源文件查询；sidecar 定位及覆盖由 loader 执行 |


### src/object/ — 对象模型

| 目录 | 职责 |
|------|------|
| `value/` | `Value`、引用/闭包/pin 载荷、codec、原子 cells、引用字、型参单元和 struct blob |
| `types/` | `TypeDesc` 形状、字段、布局计算、元素类型及泛型实参句柄 |
| `header/` | 16 B 区块头、标记位、`VarGcRef` / `ObjRef` / `ArrRef` 与弱句柄 |
| `object/` | `ScriptObject` / `NativeData`、字段原语和堆外 `OwnedObject` |
| `array/` | 数组模式、描述符、元素访问、视图与排序 |
| `string/` | `Str` 与非 ASCII 字符索引 |

GC 的 chunk 分配、代数与弱句柄 epoch 校验仍由 `gc/var_region` 管理。

### src/loader/ — 包与加载上下文

| 目录 / 文件 | 职责 |
|------|------|
| `package/` | VFS 产物读取、模块合并和执行索引准备 |
| `locate/` | namespace 候选索引、依赖路径与 probing 目录展开 |
| `lazy/` | 按符号/namespace 路由的惰性依赖加载、注册与调试符号 |
| `contexts.rs` | 加载上下文和 assembly 身份、惰性卸载关联 |
| `availability.rs` | 加载期可用性折叠与不可达 CFG 剪枝 |

### src/metadata/ — 每 VM 的链接状态

| 目录 | 职责 |
|------|------|
| `ids/` | token 与函数、类型、字符串身份表，读无锁的分段存储 |
| `types/` | 类型注册表组装、继承补全及约束验证 |
| `resolve/` | 每函数 ResolvedTokens 的预链接 |
| `dispatch/` | VCall / Field IC、IsaCache、函数/接收者/类型的纯派发查询与原子发布 |


`Module` / `Function` 共享 `PackageImage` 的静态定义，分别持有类型注册表与 FnId、解析、初始化、转发和站点缓存。
链接期修改静态字段使用写时复制；`Module::image()` 生成当前定义快照，旧映像保持不变。
`VmContext::with_image` 为同一映像构建独立的类型表与缓存；`new_with_core` 继续共享同一 VM 的状态。

### crates/ — Rust workspace 子 crate
静态产物组件库、native interop 三层 ABI 的 Rust 侧公开接口与宿主 / native 扩展 crate；详见 [`crates/README.md`](crates/README.md)。

| 子 crate | 职责 | 状态 |
|---------|------|------|
| `crates/z42-interp/` | 基线解释器、Engine 与组件工厂 | 在用 |
| `crates/z42-profiler/` | 可选 CPU 采样、堆快照与保留图，按需装配 | 在用 |
| `crates/z42-jit/` | Cranelift、tier/OSR、代码页与组件工厂 | 在用 |
| `crates/z42-zpkg/` | 静态产物格式、解析、IR 与不可变包映像；无 VM 依赖 | 在用 |
| `crates/z42-abi/` | 类型与模块 C ABI 的 Rust `#[repr(C)]` 布局（`no_std`，无依赖） | 在用 |
| `crates/z42-rs/` | Rust 类型与模块编写辅助；不链接 VM | 在用（高层能力待 C5） |
| `crates/z42-macros/` | proc macro 入口（`methods`、`module!`；`Z42Type` derive / `trait_impl` 待 C5，现报 `compile_error!`） | 在用 |
| `crates/z42-compression/` | 压缩后端 cdylib（`z42.compression` 的 native 侧） | 在用 |
| `crates/z42-repl/` | REPL 脚本模块（Core 经 `repl` feature 静态链接）与 host-only 行编辑器 cdylib（`z42i`，被 `z42vm` 懒 dlopen） | 在用 |

> apphost 的**进程外**运行时解析在桌面 apphost 桩的 `hostrun` 模块
> （`src/toolchain/workload/desktop/platform/apphost/src/hostrun.rs`），不是本 workspace 的 crate。

全部 C 头统一位于 [`include/`](include)，`z42.h` 为聚合发布入口；`.z42abi` manifest schema 在 [`docs/internals/src/formats/manifest-schema.json`](../../docs/internals/src/formats/manifest-schema.json)。

## 构建与测试

`tests/` 存放跨模块集成测试（`zbc_compat.rs` / `native_interop_e2e.rs` / `signal_handler_e2e.rs` / GC loom 模型测试等）和两份入库基线
（`architecture_baseline.txt` 归架构棘轮，`export_baseline.txt` 归 `xtask check exports`）；`benches/` 见 [`benches/README.md`](benches/README.md)。

```bash
xtask build runtime                           # cargo build z42vm + libz42（--release）
(cd src/runtime && cargo test --workspace)   # 全部 Rust 单测与集成测试
(cd src/runtime && cargo test --test architecture)   # 运行时目录布局与架构棘轮
xtask test runtime                            # 同上（xtask 串行封装）
xtask check exports                           # 导出面对账（读 `build runtime` 的 release 产物；改导出面、升工具链后跑）
xtask test e2e                                # VM golden 端到端（interp + jit）
```

### Cargo features

`default = ["cli", "interp", "jit", "native-interop", "net", "tls", "repl"]`（桌面）。平台预设经
`--no-default-features --features <wasm|ios|android>` 裁剪。

| feature | 作用 |
|---------|------|
| `cli` | 共用 CLI 策略、参数解析和动态进程入口；嵌入式平台预设不启用 |
| `jit` | 启用运行时 JIT 契约；具体 Cranelift 实现由独立组件提供（desktop x64/arm64） |
| `component-loading` | PAL 动态库装载与通用 C 模块加载；不要求 libffi |
| `native-interop` | Tier 1 类型注册与 libffi 调用；启用 component-loading 与 SDK types |
| `net` | `Std.Net` socket（TCP / UDP / DNS，Rust 标准库 net 模块 + `socket2`）。关掉时网络 builtin 抛 `NetUnsupportedException` |
| `tls` | 在 `net` 之上加 rustls TLS 客户端（`ring` 后端 + `webpki-roots`）。关掉时 `__tls_*` 抛 `NetUnsupportedException` |
| `repl` | 静态链接 REPL 脚本模块（`z42_repl`，供 `z42i` 使用）；两个桌面预设启用，`ios` / `android` / `wasm` 不含 |
| `mimalloc-alloc` | 最终静态宿主 `z42vm_static` 选择 mimalloc；动态 SDK 使用共享 std 的 System 分配器 |

## 关联文档

- 用法与规则（参考手册）：[嵌入](../../docs/reference/src/embedding/README.md)
- 设计 / 机制（实现内幕）：[运行时](../../docs/internals/src/runtime/README.md) · [VM 总体架构](../../docs/internals/src/runtime/vm-architecture.md) · [产物格式](../../docs/internals/src/formats/README.md)

`xtask build runtime` 在同一 Cargo 图中构建动态运行时及独立后端。SDK 使用动态库；所有 runtime 包提供目标适用的独立静态组件归档，原生平台另提供动态库（iOS 为 Framework）；WASM 默认最终模块之外保留按需重链能力。`examples/z42.rs` 是本包的最终链接 target，启用 `static-embedding` 后生成统一命名的 C 静态库和动态库；iOS/Android 不再需要包装 Cargo 包。静态 Rust 宿主链接所需后端 rlib，并先调用 `components::abi::register_static_component`；最终 C 嵌入库先调用 `z42_linked_components_init`。不支持 JIT 的 target 不编译 Cranelift，请求不可用后端明确报错。详见[组件化运行时](../../docs/internals/src/runtime/componentized-runtime.md)。
