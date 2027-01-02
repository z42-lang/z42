# AOT 离线编译与运行时装载

> 代码：`src/runtime/crates/z42-rs/src/engine/native/`、`src/runtime/crates/z42-jit/src/aot_compiler.rs`、`src/runtime/crates/z42-aot/`、`src/runtime/src/vm/aot_compile.rs`、`src/runtime/src/components/aot.rs`、`src/runtime/src/exec/ir_lower/offline.rs`、`src/runtime/src/exec/engine/aot.rs`、`src/runtime/src/exec/services/aot_sites.rs`
> 相关：[JIT 后端（Cranelift）](jit-design.md) · [组件化运行时](componentized-runtime.md) · [执行模型](execution-model.md) · [嵌入宿主](embedding.md)

## 问题与目标

AOT（Ahead-of-Time）机制将 `.zbin` 或 `.zbc` 包在离线阶段预编译为目标架构的原生机器码，并在运行时按需挂载到 `ExecMode::Aot` 虚拟机中直接执行：

1. **零运行时代码生成目标的原生执行**：iOS 真机等禁止运行时 `mmap(PROT_EXEC)` 的平台无法启用 JIT；离线交叉编译产出的静态 AOT 归档与解释器组合，使无 JIT 平台仍具备原生机器码吞吐。
2. **桌面与 Android 零预热启动**：离线产出的侧车动态库随 `.zbin` 部署，启动期直接完成指针表绑定而无需逐函数 Cranelift 编译，且不急切解码 `.zbin` 中惰性存储的 ZBC 函数体字节。
3. **单一翻译真相源**：AOT 与 JIT 共享同一套 `IrFunction → Cranelift CLIF` 翻译器与原生运行时辅助函数实现，避免维护两套语义容易漂移的后端。
4. **严格产物一致性与显式运行模式**：仅在显式请求 AOT 相关模式（`full-aot` / `aot`、`aot-jit`、`aot-interp`）时探测并装载 AOT 镜像；一旦发现镜像，必须严格校验魔数、ABI 版本、VM 内存布局版本、目标架构/OS 以及包文件的 128-bit BLAKE3 内容哈希——任何失配或损坏立即报错终止，绝不静默回退执行过期机器码；`full-aot` 完全严格禁止回退，缺失镜像或未编译函数直接报错；`aot-jit` 与 `aot-interp` 分别显式允许未编译代码回退到 JIT 或解释器。

---

## 设计与实现

### 1. Tier 0 `z42-rs`（`native-rt`）、Tier 2 `z42-jit`（JIT + 宿主 AOT 编译器）与纯运行时 `z42-aot`

为严格遵守[组件化运行时](componentized-runtime.md)分层（Core 不依赖任何执行引擎，后端组件互不依赖且不依赖 Core）：

```mermaid
flowchart TB
    abi["z42-abi + z42-rs (engine + native-rt)\nNativeEngineRuntime · ServiceBundle · Frame · IC\n103 monomorphized extern 'C' helpers (零 Cranelift)"]
    jit["z42-jit (Tier 2)\nfeature 'jit': cranelift-jit (OptimizingEngineApi)\nfeature 'aot-compiler' (SDK host): cranelift-object (AotCompilerApi)"]
    aot["z42-aot (Tier 2, 零 Cranelift)\nAotEngineApi (镜像校验 · helper 表绑定 · 原生调度)"]
    core["z42 Core (Tier 1)\nir_lower/offline · aot_sites · AotTier / CompositeTier"]

    abi --> jit
    abi --> aot
    abi --> core
```

- **`z42-rs`（`feature = "native-rt"`，零 Cranelift）**：提供 `NativeEngineRuntime` trait（包含 `const IS_AOT: bool` 编译期常量，以区分 `vm.jit_engine` 与 `vm.aot_engine` 槽位及跨包回退派发）、`ServiceBundle`、`JitFrame` 激活帧管理、`ref_args`（`ref` 实参 `CopyIn`/`WriteBack`）、IC 描述符以及全部 103 个按 `R: NativeEngineRuntime` 单态化的 `extern "C"` 运行时 helper。`z42-interp` 与 `browser-wasm` 不启用该 feature。
- **`z42-jit`（双 feature 门控）**：保留全部 Cranelift IR 翻译器（`translate/`、`imports.rs`、`rodata.rs`）：
  - `feature = "jit"`（桌面 / Android / iOS 模拟器）：在线 `JITModule` 优化引擎（`OptimizingEngineApi`）。
  - `feature = "aot-compiler"`（**仅桌面 SDK host 启用**）：在 `jit` 基础上引入 `cranelift-object` 与跨架构 ISA（`x86_64` + `aarch64`），经 `z42_jit_init` 的 `query_interface` 暴露无状态 `AotCompilerApi`，供 `z42vm --compile-aot` 离线跨目标编译（`linux-*`、`macos-arm64`、`windows-x64`、`android-*`、`ios-arm64`、`iossim-arm64`）。
- **`z42-aot`（纯粹的 AOT 运行时，零 Cranelift）**：所有目标平台（Desktop / Android / iOS）形态完全一致，仅实现 `AotEngineApi`（镜像校验、103 项 helper 指针表一次性绑定、原生调用与异步续体恢复入口），不引入任何 Cranelift 依赖，供 iOS/Android 与静态嵌入归档保持极小体积。

### 2. 零外部未定义符号对象（PIC Helper 跳板表）

离线编译出的 `.o` 若直接生成对 103 个运行时 helper 的未定义外部符号引用，在 Windows PE/COFF（无 `-undefined dynamic_lookup`）、Linux/Android 独立 `cdylib` 以及多宿主静态链接场景下会产生符号导出与重定位耦合。

`z42-jit::imports::declare_aot_trampolines` 与 `z42-jit::aot_compiler` 采用**镜像内局部函数指针表 + 本地跳板**消除一切外部符号依赖：

1. 每个 AOT 对象在 `.bss` / 可写数据段内定义私有的 `__z42_aot_helpers: [*const (); 103]` 与 `__z42_aot_helpers_state: AtomicU8`。
2. 对每个被调用的 helper 槽位 `i`，在对象内部发射 `Linkage::Local` 的短跳板函数，从 `__z42_aot_helpers[i]` 加载函数指针并尾调用（间接跳转）。
3. 对象导出的只读 `Z42AotImageDescriptor` 将 `helpers_ptr` 与 `helpers_state_ptr` 指向上述私有表；运行时 `AotRuntime::attach_image` 通过原子状态机（`0 = 未初始化 → 1 = 写入中 → 2 = 就绪`）一次性填入 `z42_rs::engine::native::helpers::helper_table::<AotRuntime>()` 的 103 个真实函数地址。多台 VM 并发挂载同一镜像时幂等共享同一份已绑定代码页，每台 VM 的托管状态仍经参数传入的 `ThreadHandle`（`*mut VmContext`）完全隔离。

### 3. 离线 IR 降级与奇数标记站点 Cookie（`AOT_SITE_TAG_BIT`）

JIT 在线降级（`exec::ir_lower`）运行于活的 `VmContext` 内，可直接将进程内元数据指针（`FieldIc`、`VCallIc`、`CallSite` token、`TypeKeyCell`、`ObjNewSite`、`StructTypeCell`、`.rodata` 泛型类型实参切片等）烤入扁平 `IrFunction`。离线编译无活 VM，且生成的 `.rodata` 不能携带进程相关的堆地址：

- **只读常量池去重（`AotRodataPool`）**：所有字符串字面量、字段名、类型签名与 `u16` 寄存器列表在离线编译期汇总去重，发射为对象内的 `Linkage::Local` `.rodata` 数据节，由重定位直接绑定进机器码常量加载指令。
- **数组元素标签表**。数组读取的快速路径通过翻译上下文获取引用和基本类型的标签映射表。离线编译使用镜像内的表符号，在线 JIT 使用当前 VM 的布局指针。跨进程测试在依赖库内构造和读取字符串数组，验证安装后的侧车能独立解析元素。
- **奇数标记站点 Cookie（`encode_aot_site`）**：`exec::ir_lower::offline::lower_function_for_aot` 将所有原本指向进程内可变缓存槽的指针编码为最低位（bit 0）置 1 的整数 Cookie：`((block_idx << 17) | (insn_idx << 1) | 1)`。由于所有真实元数据缓存与切片指针至少按 2 字节（通常 4–8 字节）对齐，最低位恒为 `0`，Core 的 6 张域服务表（`exec::services::aot_sites`）只需检测 `ptr & 1 != 0`，即可在慢路径中从当前栈顶帧的 `*const Function` 按 `(block_idx, insn_idx)` 一步定位到该 `Function` 自身的缓存槽（且仅在慢路径首次触发时按需解码该函数的惰性 ZBC 体）。
- **包内字符串池基址重定位（`ConstStr`）**：离线编译保留包内局部字符串下标 `local_idx`；运行时 `ObjectService::const_str` 检测栈顶帧所属函数若由 `AotRuntime` 执行，加上 `func.const_str_base`（入口包为 `0`，懒加载或预加载依赖包为其合并偏移）后再索引 VM 字符串池。
- **异步挂起站点与局部存活根表（`AOT_LOCAL_STR_BIT`）**：离线降级为异步 `Call` / `Builtin` 挂起点的 `local_idx` 打上最高位标记 `AOT_LOCAL_STR_BIT`，并将挂起点的 `(block_idx, insn_idx)` 与活跃引用寄存器掩码写入 `Z42AotImageDescriptor.suspend_sites_ptr`。挂起时 `DispatchService` 据此还原帧的恢复位置；恢复时 `TierBackend::try_resume_frame` 调用镜像内生成的 `AsyncResume` 原生入口（`BrTable` 直接跳回对应挂起恢复块），与挂起期间的 GC 根扫描无缝衔接。

### 4. 双形态产物与跨宿主离线编译流水线

`z42vm --compile-aot <in.zbin|in.zbc> [-o <out>] [--target <rid|triple>] [--emit <shared|staticlib|obj>]` 驱动 `vm::aot_compile::compile_aot_package`：

| `--emit` | 默认输出命名 | 导出描述符符号 | 适用平台与装载路径 |
|---|---|---|---|
| `shared`（默认） | `<stem>.aot.{so,dylib,dll}`（紧邻输入包） | `z42_aot_image_v1` + `z42_aot_image_<slug>_v1` | 桌面 / Android：链接为独立侧车动态库，运行时经 `loader::code`（遵守 `NativeOrigin::RuntimeLoad` 策略）按需装载 |
| `staticlib` | `lib<slug>_aot.a`（Windows 为 `<slug>_aot.lib`） | `z42_aot_image_<slug>_v1` | iOS 真机 / C·Rust 静态嵌入宿主：打包静态库并链接进宿主可执行文件，初始化前调用 `z42_aot_register_static`（或 Rust `register_static_aot_image`，遵守 `NativeOrigin::StaticLink` 策略）登记 |
| `obj` | `<stem>.o`（Windows 为 `<stem>.obj`） | `z42_aot_image_<slug>_v1` | 任意宿主均可零外部工具依赖地跨目标发射可重定位对象文件，供外部构建系统消费 |

跨目标链接器与归档器自动探测顺序（均可通过 `aot-cc` / `$CC` 与 `aot-ar` / `$AR` 覆盖）：

| 目标平台 | 支持宿主（`shared` / `staticlib`） | `shared` 链接器探测顺序 | `staticlib` 归档器探测顺序 |
|---|---|---|---|
| Linux（`linux-x64`, `linux-arm64`） | 对应 Linux 宿主（或跨目标 `clang`） | `cc` → `clang` → `gcc`（`-shared`） | `ar` → `llvm-ar` |
| macOS（`macos-arm64`） | `macos-arm64` | `cc` → `clang`（`-dynamiclib`） | `ar` → `llvm-ar` |
| Windows（`windows-x64`） | `windows-x64` | `cl.exe`（`/LD /link /EXPORT:...,DATA`）→ `clang`（`-shared -fms-runtime-lib=dll -Wl,msvcrt.lib -Wl,/EXPORT:...,DATA`）→ `lld-link`（`/DLL /NOENTRY`）→ `gcc` | `lib.exe` → `llvm-lib` → `llvm-ar` → `ar` |
| Android（`android-arm64`, `android-x64`） | Linux / macOS / Windows 全宿主 | Android NDK `clang`（`-Wl,-z,max-page-size=16384`）→ `clang --target=... -fuse-ld=lld -nostdlib` → `ld.lld` → `rust-lld` | Android NDK `llvm-ar` → `llvm-ar` → `ar` |
| iOS（`ios-arm64`, `iossim-arm64`） | `macos-arm64`（非 macOS 宿主仅支持 `--emit obj`） | `xcrun --sdk iphoneos\|iphonesimulator clang -dynamiclib` | `xcrun ar crs` |

### 5. `Z42AotImageDescriptor` 校验契约与五种运行模式

每个 AOT 镜像导出的 `Z42AotImageDescriptor`（定义于 `crates/z42-abi/src/component.rs` 与 `include/z42_components.h`）携带：
- `magic = *b"ZAOT"`、`abi_version = Z42_AOT_IMAGE_ABI_VERSION`、`vm_layout_version = VM_LAYOUT_VERSION`；
- `arch_id`（`x86_64` / `aarch64`）、`os_id`（`linux` / `macos` / `windows` / `android` / `ios`）、`flags`；
- `pkg_hash: [u8; 16]`（源 `.zbin` 或 `.zbc` 原始字节的 128-bit BLAKE3 摘要）；
- `funcs_ptr` / `funcs_len`（每个条目记录 `local_fn_idx`、UTF-8 函数全名、`FnEntry` 与可选 `ResumeEntry` 指针）。

运行时支持五种显式执行模式（CLI `--mode` / `Z42_MODE` / `ExecMode` / `Z42_EXEC_MODE_*`）：

1. **非 AOT 模式隔离**：默认模式、`full-interp`（别名 `interp`）与 `full-jit`（别名 `jit`）**绝不**扫描或打开磁盘上的 `.aot.{so,dylib,dll}` 侧车，也忽略静态登记的 AOT 镜像。
2. **找到即严验**：在 `full-aot`（别名 `aot`）、`aot-jit`、`aot-interp` 下，每当入口包或依赖包注册进 VM 时，`components::api` 先按包源路径查找同目录 `<stem>.aot.{so,dylib,dll}` 侧车，未命中再查进程静态 AOT 注册表。一旦找到镜像，先核对魔数、ABI 版本、`VM_LAYOUT_VERSION`、架构/OS 与 16 字节 BLAKE3 `pkg_hash`，随后逐函数核对 `local_fn_idx` 与函数名；任一字段失配或侧车损坏均立即返回明确错误，**禁止回退执行**。
3. **三类 AOT 模式的回退边界**：
   - **`full-aot`**（`ExecMode::Aot` / `Z42_EXEC_MODE_AOT`）：**完全严格**。不加载 JIT，入口包缺失 AOT 镜像或运行期任意被调用函数/异步续体未命中 AOT 机器码均立即报错终止，绝不回退到 JIT 或解释器（亦支持不含 `interp` 特征的极简静态构建）。
   - **`aot-jit`**（`ExecMode::AotJit` / `Z42_EXEC_MODE_AOT_JIT`）：装配 `CompositeTier`（`AotTier` + `OptimizingTier`），AOT 优先，缺失 AOT 镜像的包或未编译函数交由 JIT 即时编译执行（仍不支持的冷路径落回基线解释器）。
   - **`aot-interp`**（`ExecMode::AotInterp` / `Z42_EXEC_MODE_AOT_INTERP`）：仅装配非严格 `AotTier` + 基线解释器，**不加载 JIT**；缺失 AOT 镜像的包或未编译函数回退到解释器执行（适用于 iOS 或禁用 JIT 但允许动态加载 `.zbin` 的场景）。

---

### 原生函数选择

`vm/aot_trim.rs` 在离线降级前计算每个原始函数槽是否生成机器码。应用入口、显式全名和消费包调用形成根集合，额外保留静态初始化函数。消费包可能是开放的类库，因而扫描其全部函数体。工作队列对 Call、LoadFn、MkClos 求包内闭包。遇到 VCall 时保守扩展到所有实例方法。静态推导遗漏的间接调用、反射及泛型实例仍可从字节码回退。选择器只影响生成哪些机器码，不会删除可观察成员。

镜像保留稀疏的原始 local_fn_idx，不能使用过滤后的顺序编号。完整镜像覆盖检查在写入对象文件前拒绝不可降级的函数。原有宿主编译 API 继续使用全包策略。

## 问题与后续

### Deferred

#### aot-future-toolchain-integration: 顶层 `z42 build` / `z42 publish` / `z42 export ios` 自动编排离线 AOT

- **来源**：AOT 机制职责边界
- **触发原因**：运行时宿主提供完整的 `z42vm --compile-aot` 离线编译能力、`compile_aot_package` Rust API 与动态侧车/静态归档双形态装载，保持顶层托管工具链命令面最小化
- **前置依赖**：`z42vm --compile-aot` 与 `z42_aot_register_static` 跨平台稳定运行
- **触发条件**：为 `z42 export ios`、`z42 export android` 或桌面发布管线接入一键预编译全部应用与标准库 `.zbin` 并自动生成 `z42_aot_register_static` 胶水代码时实施
- **当前 workaround**：构建 `.zbin` 后调用 `z42vm --compile-aot <pkg.zbin> [--target <rid>] [--emit shared|staticlib|obj]` 生成侧车或静态库，静态宿主在初始化前调用 `z42_aot_register_static` 登记

#### aot-future-wasm: `wasm32` 目标的用户字节码离线 AOT

- **来源**：跨平台后端规划
- **触发原因**：Cranelift `ObjectModule` 生成原生 ELF/Mach-O/COFF 机器码，不产 `.wasm` 模块；`browser-wasm` 目标下 VM 本身已编译为优化后的 WebAssembly 执行基线解释器
- **前置依赖**：独立的 `.zbc → wasm` 翻译后端（`wasm-encoder` + 32-bit `VmLayout`）与 `rust-lld -flavor wasm` 静态链接管线
- **触发条件**：WebAssembly 端解释执行成为实测吞吐瓶颈时评估
- **当前 workaround**：`browser-wasm` 平台继续使用静态链接的 `z42_interp` 基线解释引擎
