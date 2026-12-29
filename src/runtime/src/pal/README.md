# pal — Platform Abstraction Layer

## 职责

集中处理 `#[cfg(target_os)]` / `#[cfg(unix)]` / `#[cfg(windows)]` 分支，让
runtime 其余模块**零 cfg 调用** OS 服务。每个 concern 提供平台无关接口，
操作系统实现与编译期选择集中在 `sys/`。`sys/mod.rs` 选择当前后端，并列出所有后端都需提供的模块。新增平台只需实现同一份清单，上层继续使用原有的 `pal` 接口。跨 crate 仅公开 `fs` / `time` / `dynlib`，其余 OS 子模块保持 crate 内可见。

完整设计见 [`docs/internals/src/runtime/pal.md`](../../../../docs/internals/src/runtime/pal.md)。

## 核心文件

| 文件 | 职责 |
|------|------|
| `sys/` | `unix/`、`windows/`、`wasm/` 后端及保留原降级行为的 `fallback/`；`common/` 复用共享实现 |
| `system.rs` | `hostname()` / `os_version()` / `os_name()`、进程环境（`pid` / `current_dir` / `set_env` / `temp_dir`）、`OS_CAPS` |
| `fs/mod.rs` | `Vfs` trait（每台 VM 一个句柄，路径型文件操作全走它）/ `default_vfs()` / `glob_match()`；VFS 之外的 OS 调用 `make_executable()` / `symlink()` / `sync_before_rename()` / `is_name_too_long()` / `PATH_LIST_SEP` / `HAS_FS` |
| `fs/local.rs` / `fs/memory.rs` | `Vfs` 的实现：`LocalFs`（标准库 fs）、`MemoryFs`（实例自有的 `path → bytes`，`mount()` 挂文件）|
| `process.rs` | `exit_code()`、`own_process_group()`、`ProcessTree`（优雅 `SIGTERM` / 强制 `SIGKILL` 杀整棵进程树）、`find_executable()` |
| `random.rs` | `fill()` —— OS CSPRNG |
| `dynlib.rs` | 脚本扩展支持性、文件名/候选平台布局、同目录探测、映像地址查询及 `Library` 开库/符号 OS 原语；缓存和进程代码保活归 loader/code |
| `console.rs` | 区分有效 console 输入与交互终端（移动端、浏览器及无输入句柄的宿主不访问 stdin）；`HostSinks`：宿主重定向 `Console` 输出的 sink 单元，会话持有、每 VM 克隆 |
| `mem.rs` | 页大小、GC chunk 页的 `decommit` / `recommit` |
| `thread.rs` | 栈边界、`current_token()`、`run_with_stack()` |
| `time.rs` | `HAS_CLOCK`、`monotonic_us()` / `monotonic_ns()`、`wall_unix_ms()` / `wall_unix_ns()`、`process_cpu_ns()` |
| `net.rs` | socket 的 OS 部分：`wait_readable()`（可中断 accept 等待）/ `set_tcp_keepalive()`（`net` feature）；跨平台 errno ↔ Winsock 码映射已统一迁至 `z42_rs::socket_error` |
| `signal.rs` | fatal-signal 注册 + `install_interrupt_handler`（POSIX 自管道转发 `SIGINT`/`SIGTERM`、Windows `SetConsoleCtrlHandler`）+ `sigsafe` async-signal-safe write + `signal_name` + reset/reraise |

文件系统消费者统一从 `pal::fs::{Vfs, LocalFs, MemoryFs}` 导入；local/memory 是私有实现，不单独建立 vfs 消费入口。

`MemoryFs` 挂载默认使用 `/`。在 Windows 上，原生路径中的反斜杠会在文件系统边界转换为 `/`。
目录按完整路径段推导，`read_dir` 和 `glob` 都能列出直接子目录，非递归删除会拒绝有内容的目录。

测试：叶实现配套 `*_tests.rs`，文件系统契约与 OS 操作在 `fs/tests.rs`。

## 入口点

`pal::system::hostname()` — `Option<String>`，None 在 Windows / WASM
`pal::system::os_version()` — `String`，空字符串表示 syscall 失败
`pal::fs::make_executable(path)` — `io::Result<()>`，unix 加 u+x g+x o+x；非 unix no-op
`pal::fs::symlink(src, dst)` — `io::Result<()>`，unix 建符号链接；非 unix 报 `Unsupported`
`pal::net::wait_readable()` — `io::Result<bool>`，unix `poll` / windows `WSAPoll`；其他目标 `Unsupported`
`pal::fs::default_vfs()` — `Arc<dyn Vfs>`，有 OS 文件系统时是 `LocalFs`，否则一个新的空 `MemoryFs`
`MemoryFs::mount` — `(path, bytes)`，往这个内存 VFS 挂一个文件（宿主在创建 VM 前调）
`pal::signal::register_fatal_handlers(handler)` — 注册 5 fatal 信号；非 POSIX 平台返回 `false`
`pal::signal::install_interrupt_handler(callback)` — 注册跨平台优雅中断信号转发；不支持平台返回 `false`
`pal::signal::sigsafe::write_str(fd, bytes)` — async-signal-safe 写
`run_with_stack`（`pal::thread`）— 在指定栈大小的线程上跑闭包；不能起线程时就地跑
`pal::time::monotonic_us()` — 单调微秒；无时钟时为计数

## 不变量（必须遵守）

1. **OS-neutral surface**：pub fn signatures 不带 OS 类型（不 `libc::c_char` /
   `winapi::HANDLE` 等）
2. **平台边界**：生产代码的平台 cfg 与 `libc` 仅允许出现在 `pal/sys/`；上层 concern 和 consumer 都不选择操作系统。测试可直接验证 OS 行为
3. **graceful degrade**：未实现的平台返回 None / 空字符串而非 panic
4. **错误也 OS-neutral**：用 `Option<T>` / `Result<T, E>` 抽象，不暴露 errno

## 如何测试验证

```bash
(cd src/runtime && cargo test --lib pal)
```

## 依赖关系

依赖 `libc` (unix-only)；`net.rs` 的 `set_tcp_keepalive` 用 `socket2`（`net` feature）。其他 cargo feature 见
`docs/internals/src/runtime/pal.md` "platform feature gates" 节。

脚本 native 扩展的支持性同时取决于构建开关和 OS_CAPS.native_extensions。iOS、WASM 和未启用动态装载时返回 false，实际装载返回 Unsupported。loader/code 对可信运行时代码使用独立部署契约，不借脚本扩展权限判定；PAL 不保留组件管理或映像缓存。
