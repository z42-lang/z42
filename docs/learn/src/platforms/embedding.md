# 在 C 或 Rust 宿主中嵌入 z42

让现有原生程序在进程内执行一个 z42 包。本章先构建应用包，再分别从 C 和 Rust 宿主调用。

## 构建供宿主调用的包

从仓库根目录进入 `examples/platforms/embedding/`。工程根目录的 `z42.toml` 用 `kind = "exe"` 声明应用，用 `pack = true` 打出宿主可加载的单文件包。

```toml
{{#include ../../../../examples/platforms/embedding/z42.toml}}
```

应用入口放在 `src/Main.z42`，向标准输出写一行文字。

```z42
// examples/platforms/embedding/src/Main.z42
{{#include ../../../../examples/platforms/embedding/src/Main.z42}}
```

```console
{{#include ../../../../examples/platforms/embedding/run.console}}
```

接下来的两个宿主都需要刚构建的 `dist/hello-host.zpkg`，以及同一 SDK 的标准库 `libs/z42.core.zpkg`。在示例目录的终端设置 SDK 路径。若 SDK 装在其他目录，把 `sdk` 设为实际路径。

```sh
sdk="${Z42_HOME:-$HOME/.z42}"
```

## 从 C 调用

准备 macOS 或 Linux 的 C 编译器。从安装 SDK 的同一发行版下载相同宿主架构的 Runtime 包，例如 macOS arm64 夜间版的 `z42-runtime-nightly-macos-arm64.tar.gz`，并解压到独立目录。[发行包下载](https://github.com/z42-lang/z42/releases)

`Z42HostConfig` 带 ABI 版本、结构大小和解析回调。`z42_host_run_app` 读取包入口并运行，回调为 VM 提供文件字节。调用完毕后关闭宿主会话。

```c
{{#include ../../../../examples/platforms/embedding/host.c}}
```

仍在示例目录下，将 `runtime` 改为解压后包含 `native/` 的目录。编译时从 `native/include/` 取头文件，从 `native/` 链接运行时库。

```sh
runtime="/path/to/extracted-runtime"
cc -std=c11 -I "$runtime/native/include" host.c -L "$runtime/native" \
  -Wl,-rpath,"$runtime/native" -lz42 -o embed-c
./embed-c dist/hello-host.zpkg "$sdk/libs/z42.core.zpkg"
```

看到 `Hello from the host!` 表示包入口已在 C 宿主内运行。初始化或执行失败时，程序会在关闭会话前读取本线程的错误。[嵌入 C ABI](https://z42-lang.github.io/z42/reference/embedding/c-abi.html)

## 从 Rust 调用

准备 Rust 工具链和与 SDK 同版本的 z42 源码，保留示例在仓库中的目录位置。下面的 `rust-host/Cargo.toml` 通过相对路径引用 `src/runtime`，并启用解释器。

```toml
{{#include ../../../../examples/platforms/embedding/rust-host/Cargo.toml}}
```

在 `rust-host/src/main.rs` 中用 `MapResolver` 提供应用包和核心库。

```rust
{{#include ../../../../examples/platforms/embedding/rust-host/src/main.rs}}
```

从同一个示例目录运行。

```sh
cargo run --manifest-path rust-host/Cargo.toml -- \
  dist/hello-host.zpkg "$sdk/libs/z42.core.zpkg"
```

看到 `Hello from the host!` 表示包入口已在 Rust 宿主内运行。若报错提示字节码版本不匹配，用与当前源码匹配的 SDK 重建应用包。

实际应用还可以由 resolver 提供其他依赖和 `app.runtimeconfig.toml`，或将 VM 的输出接到宿主日志。[文件解析回调与输出重定向](https://z42-lang.github.io/z42/reference/embedding/c-abi.html)
