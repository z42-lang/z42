# 在 C 或 Rust 宿主中嵌入 z42

让现有原生程序在进程内执行一个 z42 包。本章先构建同一个包，再分别从 C ABI 和 Rust 宿主 API 调用。C 示例使用 macOS 或 Linux 的 C 编译器和匹配 SDK 的 Runtime 包。Rust 示例需要 Rust 工具链和 z42 源码 checkout。

## 构建供宿主调用的包

进入 `examples/platforms/embedding`。应用入口写入标准输出，项目清单将它打成单文件包。

```z42
// examples/platforms/embedding/src/Main.z42
{{#include ../../../../examples/platforms/embedding/src/Main.z42}}
```

```console
{{#include ../../../../examples/platforms/embedding/run.console}}
```

宿主以逻辑文件名请求应用和依赖。两份示例把 `hello-host.zpkg` 绑定到刚构建的文件，把 `z42.core.zpkg` 绑定到 SDK 同版本的标准库。

## 从 C 调用

`Z42HostConfig` 带 ABI 版本、结构大小和解析回调。`z42_host_run_app` 读取包入口并运行，回调为 VM 提供文件字节。调用完毕后关闭宿主会话。

```c
{{#include ../../../../examples/platforms/embedding/host.c}}
```

在示例目录下设置 `runtime` 为解压后的桌面 Runtime 包绝对路径，`sdk` 为构建应用所用 SDK 的绝对路径。Runtime 包的 `native/include/` 提供头文件，`native/` 提供动态库。

```sh
cc -std=c11 -I "$runtime/native/include" host.c -L "$runtime/native" \
  -Wl,-rpath,"$runtime/native" -lz42 -o embed-c
./embed-c dist/hello-host.zpkg "$sdk/libs/z42.core.zpkg"
```

看到 `Hello from the host!` 表示包入口已在 C 宿主内运行。初始化或执行失败时，程序会在关闭会话前读取本线程的错误。[嵌入 C ABI](https://z42-lang.github.io/z42/reference/embedding/c-abi.html)

## 从 Rust 调用

Rust 示例的 Cargo 清单从源码 checkout 引入 `z42`，启用解释器。它用 `MapResolver` 提供同样两个文件，`Host` 离开作用域时关闭会话。

```rust
{{#include ../../../../examples/platforms/embedding/rust-host/src/main.rs}}
```

从同一个示例目录运行。

```sh
cargo run --manifest-path rust-host/Cargo.toml -- \
  dist/hello-host.zpkg "$sdk/libs/z42.core.zpkg"
```

Rust 源码与应用包须使用相同的字节码版本。如果 SDK 的格式校验失败，改用与源码 checkout 匹配的 SDK 重建包。

实际应用还可以由 resolver 提供其他依赖和 `app.runtimeconfig.toml`，或将 VM 的输出接到宿主日志。[文件解析回调与输出重定向](https://z42-lang.github.io/z42/reference/embedding/c-abi.html)
