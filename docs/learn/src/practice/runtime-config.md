# 运行时配置

这一章给应用设置一句问候语，并在同一次运行中查看生效的 GC 模式。问候语是应用属性，GC 模式是运行时设置。

## 给工程设默认值

在 `z42.toml` 中写入两个构建 profile 的属性。debug 使用顶层的问候语，release 覆盖同名属性。debug profile 还把 GC 模式写入随应用生成的配置文件。

```toml
{{#include ../../../../examples/practice/runtime-config/z42.toml}}
```

在 `src/Main.z42` 中通过 `AppProperties` 读取问候语，通过 `RuntimeConfig` 查询生效的运行时设置。两个 API 都允许在查不到键时提供默认值。

```z42
// examples/practice/runtime-config/src/Main.z42
{{#include ../../../../examples/practice/runtime-config/src/Main.z42}}
```

以下命令在工程目录运行。`--mode interp` 选择本次运行的解释器，执行模式由宿主选择。支持 JIT 的 SDK 上可以改成 `--mode jit`。

```console
{{#include ../../../../examples/practice/runtime-config/run.console:profile}}
```

## 覆盖一次运行的设置

另建 `local.toml`，把 GC 模式改成分代回收：

```toml
{{#include ../../../../examples/practice/runtime-config/local.toml}}
```

`--config` 读取这个文件。对同一个键，`--set` 的优先级更高。两次运行的问候语保持为 debug profile 的应用属性。

```console
{{#include ../../../../examples/practice/runtime-config/run.console:override}}
```

[运行时设置参考](https://z42-lang.github.io/z42/reference/toolchain/runtime-settings.html)列出其余来源、优先级和可用选项。完整工程见 [examples/practice/runtime-config](https://github.com/z42-lang/z42/tree/main/examples/practice/runtime-config)。
