# Platform Abstraction Layer (PAL)

> single home for every `#[cfg(target_os)]` /
> `#[cfg(unix)]` / `#[cfg(windows)]` split in the runtime.
> 待办：Windows 实现、wasm32-wasi 见下文。

## 设计目标

让 runtime 其余模块**零 cfg 调用** OS 服务。OS-specific 实现集中在
`src/runtime/src/pal/sys/`，`pal/<concern>.rs` 保留接口和共享策略，公开 surface 返回 OS-neutral 类型
(`Option<String>` / `Result<T, E>`)。

## CoreCLR 对照

CoreCLR `src/coreclr/pal/` 含 ~50 个文件抽象：

| Concern | CoreCLR pal/ 文件 | z42 pal/ 计划 | Status |
|---|---|---|---|
| Thread / stack | thread.cpp | `pal/thread.rs` | Done |
| File I/O | file.cpp / path.cpp | `pal/fs/mod.rs` | Done |
| Signal / exceptions | signal.cpp | `pal/signal.rs`（仅 OS 原语；z42 reporter 归 diagnostics/crash_report.rs） | Done |
| Memory / pages | virtual.cpp | `pal/mem.rs` | Done |
| Process / environ | process.cpp / environ.cpp | `pal/process.rs`、`pal/system.rs` | Done |
| Sockets | —（.NET 放在 System.Native 的 pal_networking） | `pal/net.rs` | Done |
| Clock / time | time.cpp | `pal/time.rs` | Done |
| Entropy | random.cpp | `pal/random.rs` | Done |
| Dynamic libraries | loader.cpp | `pal/dynlib.rs` | Done |

z42 不抄 CoreCLR 的 PAL 内部分层（CoreCLR 还有 `pal/src/<arch>/` per-arch
ASM）—— Cranelift / Rust 已经兜底 arch 差异。z42 PAL 只关心 **OS 差异**。

## z42 现状

`src/runtime/src/pal/`:

```
pal/
├── mod.rs               — 模块入口 + 子模块 re-exports
├── README.md            — 快速 orientation
├── sys/                 — 编译期后端选择；unix/、windows/、wasm/、fallback/ 和 common/
├── system.rs            — hostname / os_version / os_name、进程环境（pid / cwd / env / temp）、OS_CAPS
├── fs.rs                — Vfs trait / default_vfs / glob_match；make_executable / symlink / sync_before_rename / PATH_LIST_SEP
├── vfs/                 — Vfs 的实现：local.rs（LocalFs，std::fs）、memory.rs（MemoryFs，path → bytes）
├── process.rs           — 退出码解码、进程树 kill（进程组 / job object）、PATH 查找
├── random.rs            — OS CSPRNG
├── dynlib.rs            — 动态库文件名、打开、取符号（native 扩展、压缩库、REPL 编辑器共用）
├── mem.rs               — 页大小、GC chunk 页的 decommit / recommit
├── thread.rs            — 栈边界、线程 token、在大栈线程上运行
├── time.rs              — 单调时钟与墙钟（wasm32 单调钟使用计数器，Web 宿主提供墙钟）
├── net.rs               — socket 的 OS 部分：errno → Winsock 码、可中断 accept 等待、TCP keep-alive
├── signal.rs            — fatal 信号原语（非 POSIX 平台注册返回 false、写入为空操作）
└── *_tests.rs           — 单元测试
```

`pal::system` surface：

```rust
pub fn hostname() -> Option<String>;
pub fn os_version() -> String;
pub fn os_name() -> &'static str;                  // wasm32 统一为 "wasm"
pub fn pid() -> u32;                               // 以下在 wasm32 上返回固定值 / 空操作
pub fn current_exe() -> Option<PathBuf>;
pub fn current_dir() -> io::Result<PathBuf>;
pub fn set_current_dir(path: &str) -> io::Result<()>;
pub fn temp_dir() -> PathBuf;
pub fn set_env(name: &str, value: Option<&str>);
pub const OS_CAPS: OsCaps;                         // Std.Platform.Capabilities() 的 OS 部分
```

`#[cfg(unix)]` 走 libc::gethostname / libc::uname；`#[cfg(target_arch =
"wasm32")]` 返回 None / "wasm"；其他 (Windows-without-impl) 返回 None / 空
字符串。**所有平台 cfg 切分都在 `pal/sys/` 内部** —— `corelib/os/system.rs`
零 cfg。

## 不变量（必须遵守）

1. **OS-neutral surface**：pub fn signatures 不带 OS 类型（不暴露
   `libc::c_char` / `winapi::HANDLE` 等）
2. **每个 concern 一个接口**：`pal/<concern>.rs` 不含操作系统选择；`sys/mod.rs` 选择后端，后端实现集中在 `sys/`。`pal/sys/` 外现存的平台 cfg 与
   `libc::` 是欠账，由 GREEN 的 `layers` stage 按组件计数、只减不增（见[测试门禁](../devinfra/test-gate.md)）
3. **graceful degrade**：未实现的平台返回 `None` / `""` / `Err` 而非 panic
4. **错误 OS-neutral**：`Option<T>` / `Result<T, E>` 抽象，不暴露 errno
5. **每个 pal 子模块必须有 unit tests**：smoke test 覆盖 unix 路径 + non-unix
   sentinel return

## 编译期后端边界

`sys/mod.rs` 按目标选择 Unix、Windows、wasm32；其他目标进入 fallback，保持已有的降级返回值。
Unix 后端包含 Apple、Linux/Android 等子分支。共享的宿主实现和不支持操作的哨兵放在 common，
只在所选后端需要时编译。模块选择不产生运行期虚调用；每 VM 的 VFS 句柄保持原有抽象。

平台 cfg 和 libc 的生产代码只放在 `pal/sys/`，通过代码 review 维护这个边界。
feature 裁剪和测试代码维持各自原有规则。

## 各 concern 与待办

### `pal/fs/` — 文件系统

`pal::fs` 是唯一消费入口，统一导出 `Vfs`、`VfsFile`、`OpenMode`、`LocalFs`、`MemoryFs` 及文件系统 OS 操作。接口与实现同目录，local/memory 实现模块私有；调用方不依赖实现文件路径。

**每台 VM 一个 `Vfs` 句柄。** 路径型文件操作（`File.*` / `Directory.*` / `Path.Glob` 的 builtin）、包加载
（`loader`、`namespace_index`、惰性加载器）与 CLI 按路径加载都使用调用方交给 VM 的
`Arc<dyn Vfs>`，没有进程级的「当前后端」开关：

```rust
// pal/fs/mod.rs
pub trait Vfs: Send + Sync {
    fn open(&self, path: &str, mode: OpenMode) -> Result<Arc<dyn VfsFile>>;
    fn parent_exists(&self, path: &str) -> bool;
    fn read_to_string / read / write / append / exists / is_dir / remove_file / remove_dir
       / copy / rename / create_dir_all / modified_ms / file_len / read_dir / glob / write_atomic;
    fn local_path<'a>(&self, path: &'a str) -> Option<&'a Path> { None }  // 能力：是否真文件系统
}
pub fn default_vfs() -> Arc<dyn Vfs>;     // HAS_FS ? LocalFs : 新的空 MemoryFs
pub fn glob_match(pattern, text) -> bool; // Vfs::glob 的 `*` / `?` 语言

// pal/fs/
pub struct LocalFs;                       // std::fs；write_atomic = tmp + sync_before_rename + rename
pub struct MemoryFs;                      // 实例自有 path → bytes；mount(path, bytes)；挂载目录由前缀推出，Web VM 还保留显式目录
```

- **谁给句柄**：创建 VM 的一方，包括 `VmContext::with_vfs` / `with_module_and_vfs`、`host::LoadOptions::vfs`、
  嵌入 API 的 `HostConfig::vfs`（Tier 2 经 `host::install_vfs` 装入）。不给就是 `default_vfs()`。
  `__run_goldens_isolated` 起的子 VM 沿用父 VM 的句柄。wasm 宿主（`workload/wasm/platform`）持有一个
  页级 `MemoryFs`，`mountFile` / `mountAsset` 写进去，再交给它创建的每台 VM。
- **隔离**：两台 VM 拿两个 `MemoryFs` 就互不可见（`vm_context_tests` 的
  `two_vms_with_separate_memory_fs_do_not_see_each_others_files`）；共享同一个 `Arc` 才共享文件。
- **路径错误**：`parent_exists` 检查显式目录和挂载前缀，区分缺失文件与缺失父目录。Web 程序写、追加、复制和移动文件都要求目标父目录存在。
  宿主挂载资源仍可引入隐式目录。`MemoryFs::new()` 保留扁平命名空间，`with_directories()` 为 Web 提供临时目录根 `/tmp`。
  Web 查询缺失文件的修改时间会报错。挂载资源在首次写入前以及仅用于挂载的扁平存储仍返回纪元时间。只有 `local_path` 可用时才按文件大小和修改时间缓存 NSPC。
- **临时路径**：文件和目录都在 VM 的 VFS 创建。Web 的可写内存文件系统在同一把锁下维护文件与显式目录，
  `CreateTempDir` 返回的空目录可立即枚举，移除最后一个文件后仍存在。只通过挂载文件推导的目录仍随最后一个文件消失。
  Web 不提供权限位或持久化，仍不声明完整的 `fs` 能力。
- **文件修改时间**：Web 创建或改写文件时，在内容锁内记录 UTC 毫秒。移动时保留时间，流写入会更新同一文件的时间。原子替换创建新文件，旧句柄的后续写入不会改变新文件的内容或时间。
- **文件流**：`Vfs::open` 返回共享句柄 `Arc<dyn VfsFile>`，未实现此操作的后端返回 Unsupported。
  本地文件使用 OS 句柄。内存文件每次打开都有独立位置，读写与整文件 API 共享内容。追加写在内容锁内确定末尾。
  改名或删除路径不会关闭已有句柄，原子替换后已有句柄继续访问原文件。句柄表只负责查找与关闭，读写在表锁外执行。
- **不走 VFS 的**：硬链接 / 符号链接、权限位、`Stdio.ToFile`——它们是
  OS 操作，直接用标准库的文件 API / 下面的 OS 调用。

PAL 为 `corelib/io/fs.rs` 提供 VFS 之外的两个 OS 操作。

```rust
// pal/fs/mod.rs
pub fn make_executable(path: &str) -> Result<()>;  // unix: mode|0o111；非 unix no-op
pub fn symlink(src: &str, dst: &str) -> Result<()>; // unix symlink；非 unix bail
```

`corelib/io/fs.rs` 的 `typed::file_make_executable` 和 `typed::file_symlink` 调用 `crate::pal::fs`。

> `read_permissions` / `set_permissions` 是 make_executable 的 building
> block——当前无独立 consumer，按 YAGNI 折进 `make_executable`（read+modify+set 一体），
> 单独 split 留待有 consumer 时（不做 speculative API）。

### `pal/signal.rs` — POSIX signal 原语

> **边界裁决**：`diagnostics/crash_report.rs` **不整文件**迁入 PAL，
> 否则与「OS-neutral surface」不变量冲突——该文件混了 OS 原语**和** z42 崩溃 reporter
> （`write_call_stacks` 遍历诊断模块登记的 Core 和线程上下文）。整文件
> 搬会把 VM 内部知识塞进 `pal/`。故**只抽 OS 原语**，z42 崩溃逻辑归 `diagnostics/crash_report.rs`。

抽到 `pal/signal.rs`（async-signal-safe）。接口在所有目标上都存在：没有 POSIX 信号的目标（Windows、wasm）上
注册返回 `false`，写入与 reset 是空操作，所以 `diagnostics/crash_report.rs` 不需要平台 cfg：

```rust
// pal/signal.rs
pub const STDERR_FD: i32;
pub fn register_fatal_handlers(handler: extern "C" fn(i32)) -> bool; // 5 fatal 信号注册
pub fn install_interrupt_handler(callback: fn(i32)) -> bool;         // SIGINT / SIGTERM 自管道转发（Windows 为控制台中断回调）
pub fn leak_fd(file: std::fs::File) -> Option<i32>;                // Z42_CRASH_DIR 文件交给 sigsafe 写
pub fn signal_name(sig: i32) -> &'static [u8];
pub fn reset_default_and_reraise(sig: i32);                         // SIG_DFL + raise
pub mod sigsafe { pub fn write_str / write_dec_u32 / write_hex_u64 }
```

`register_fatal_handlers` 注册后给每个信号补上 `SA_ONSTACK`：`signal-hook-registry` 注册时不带它，
原生代码撞上栈的 guard page 时 SIGSEGV handler 就跑在已经耗尽的栈上，进程无声死亡。带上后 handler
跑在线程的备用信号栈上（Rust 运行时为主线程和每个 `std::thread` 都建了一个）。

`pal/thread.rs` 的 `current_thread_stack() -> Option<(low, high)>`：macOS / iOS 用
`pthread_get_stackaddr_np` + `pthread_get_stacksize_np`，Linux / Android 用 `pthread_getattr_np`，
Windows 用 `GetCurrentThreadStackLimits`；其他平台返回 `None`，栈检查对该线程关闭。

`diagnostics/crash_report.rs` 负责输出 z42 崩溃报告：遍历 `vm/registry.rs` 持有的进程级 Core 注册表（只 `try_lock`），再读各 Core 登记的上下文。
通过 `crate::pal::signal` 安装和恢复信号处理，报告也通过该模块的文件描述符写入操作输出。Windows VEH 仍待实现。

### `pal/net.rs` — socket 的 OS 部分

socket 的平台分支归 `pal/net.rs`。`corelib/net` 负责 builtin 参数、.NET 异常映射、句柄表和 park。

```rust
// pal/net.rs
pub fn winsock_code(raw: i32) -> Option<i32>;                  // OS 错误 → Winsock 码（= .NET SocketError）
pub fn timed_out_error() -> Option<io::Error>;                 // OS 自己的 ETIMEDOUT / WSAETIMEDOUT
pub fn wait_readable(l: &TcpListener, timeout_ms: i32) -> io::Result<bool>; // unix poll / windows WSAPoll
#[cfg(feature = "net")]
pub fn set_tcp_keepalive(s: &TcpStream, idle: Duration, interval: Duration, retries: u32) -> io::Result<()>;
```

Unix 用 .NET `SocketErrorPal` 的 errno 表；Windows 的 OS 错误本身就是 Winsock 码；其他目标（wasm32）
没有映射（`None`），`wait_readable` 报 `Unsupported`。`set_tcp_keepalive` 经 `socket2`，只在 `net`
feature 下存在；`interval` / `retries` 只在 OS 提供对应 knob 时生效。

### `pal/thread.rs` — 线程

```rust
// pal/thread.rs
pub const CAN_SPAWN: bool;                                  // wasm32 为 false
pub fn run_with_stack<R>(name, stack_bytes, f) -> Result<R, RunError>; // 不能起线程时在当前线程跑
pub fn current_token() -> usize;                            // unix 为 pthread_self，信号处理中可用
pub fn current_thread_stack() -> Option<(usize, usize)>;
```

`run_with_stack` 供嵌入入口（`host`）在大栈线程上跑 VM；`current_token` 供帧栈记录归属线程。

### `pal/mem.rs` — 页

```rust
// pal/mem.rs
pub(crate) const CAN_DECOMMIT: bool;                        // macOS / iOS / Linux / Android
pub(crate) fn page_size() -> usize;
pub(crate) fn inner_pages(start, end) -> Option<(usize, usize)>;
pub(crate) unsafe fn decommit(addr, len);                   // MADV_FREE_REUSABLE / MADV_FREE
pub(crate) unsafe fn recommit(addr, len);
```

GC 的 chunk 池用它把多余空 chunk 的物理页还给 OS（见 [GC TLAB](gc-tlab.md)）。

### `pal/process.rs` — 子进程

```rust
// pal/process.rs
pub fn exit_code(status: ExitStatus) -> i64;                 // unix 被信号杀 → 128 + 信号
pub fn own_process_group(cmd: &mut Command);                 // unix：子进程自成进程组
pub struct ProcessTree;                                      // attach(child, own_group) / terminate(child, force) / kill(child)
pub fn find_executable(name: &str) -> Option<String>;        // POSIX `command -v` / Windows `where`
```

超时或取消终止连孙进程一起杀：unix 按进程组发 `SIGTERM`（`force = false`）或 `SIGKILL`（`force = true`），Windows 把子进程放进 job object 后 `TerminateJobObject`。

### `pal/dynlib.rs` — 动态库

```rust
// pal/dynlib.rs
pub const fn is_supported() -> bool;
pub fn require_supported() -> io::Result<()>;
pub fn file_name(stem: &str) -> String;                      // lib<stem>.dylib / .so、<stem>.dll
pub struct Library;                                          // feature native-interop；drop 即卸载
impl Library {
    pub unsafe fn open(path: &Path) -> io::Result<Self>;     // 错误信息带路径
    pub unsafe fn symbol<T: Copy>(&self, name: &str) -> io::Result<T>;
}
```

运行时只在这里 dlopen：用户 native 扩展（`loader/native`）、`libz42_compression`（`compression`）、REPL 编辑器
`libz42_repl`（`crates/z42-repl/src/registration.rs`），提供方均通过 loader 请求装入。脚本扩展在 iOS/WASM 或关闭动态装载时拒绝；可信运行时代码由 loader/code 使用独立部署契约请求底层开库。
PAL 的 Library 只拥有一个 OS 引用，drop 会释放该引用；loader/code 统一按规范路径缓存 CodeImage 并保活到进程退出，
避免组件或独立 native 库的 TLS 析构回调失效。PAL 不解释组件/native 描述符，也不保存运行时映像缓存。

### `pal/random.rs` — 熵

`fill(buf) -> io::Result<()>`；Web 宿主在初始化时探测 `crypto.getRandomValues`，每次最多填充 65536 字节。未注册安全随机源时返回 `Unsupported`（`Std.Crypto` 映射为 NotSupportedException）。

### `pal/time.rs` — 时钟

```rust
// pal/time.rs
pub const HAS_CLOCK: bool;                                  // wasm32-unknown-unknown 为 false
pub fn monotonic_us() -> u64;                               // 无时钟时每次调用返回下一个计数
pub fn monotonic_ns() -> u64;
pub fn wall_unix_ms() -> i64;                               // 无时钟时为 0
pub fn wall_unix_ns() -> u64;
pub(crate) fn process_cpu_ns() -> std::io::Result<i64>;
```

进程 CPU 时钟累计当前进程所有线程的用户态和内核态执行时间。Linux、Android 和 Apple 平台使用 `clock_gettime(CLOCK_PROCESS_CPUTIME_ID)`，Windows 将 `GetProcessTimes` 的两个 CPU 计数相加。返回值用纳秒表示，分辨率由操作系统决定。Wasm 等缺少该时钟的目标返回 `Unsupported`，由 `Clock.ProcessCpuNanos()` 抛出 `NotSupportedException`。

Web 宿主在 z42_web_init 中注册 `wall_ms` 回调，通过 JavaScript 的 `Date.now()` 获取 Unix 毫秒，并报告 `clock` 能力。未注册回调的裸 wasm 模块仍返回 0。墙钟可因系统校时而跳变，不能用于测量 GC 停顿。

GC 的停顿计时用 `monotonic_us`；增量 GC 的分片预算与停顿自适应在 `HAS_CLOCK` 为 `false` 时改按工作量计。

## Platform feature gates

Cargo.toml 的 `wasm` / `ios` / `android` preset feature 与 PAL 互补：

| Feature | PAL 行为 |
|---|---|
| 默认（无 preset） | 完整 unix / windows 实现 |
| `wasm` | 所有 PAL fn 走 `cfg(target_arch = "wasm32")` 分支 |
| `ios` / `android` | 走 unix 分支（mobile 仍是 POSIX）；个别 syscall 受 sandbox 约束 |

PAL **不** 是 Cargo feature；它是 cfg-based static dispatch。Feature gate
的角色是关掉某些 module（如 `jit`），PAL 始终在。wasm 的功能裁剪用 feature 表达而不是
`cfg(target_arch = "wasm32")`：网络是 `net`（`default` 与 ios / android preset 开，`wasm`
preset 不开；TLS 已独立为 `z42-crypto` 原生模块，wasm 不含该模块），关掉时 `corelib/net/unsupported.rs` 的桩抛 `NetUnsupportedException`，任何目标上都一样。

## Deferred / Future Work

- **Windows system queries / symlink** — 主机名、系统版本查询与符号链接仍保留降级行为；
  进程 job、线程栈边界和 socket 等已有实现不受此限制。
- **wasm32-wasi** — 目前 wasm32 全 stub，wasi 有 fs / network syscall 可
  实装；视用户需求引入。
- **PAL trait 化** — 目前 PAL 是 free functions + cfg dispatch。若未来需要
  runtime-injectable PAL（测试 mock / 仿真平台），可加 `trait Pal` + Vtable，
  保持 cfg-based 实现是默认。
