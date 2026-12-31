# 发布到别人的机器上

`z42 run` 在开发机器上运行工程。本章对可执行工程使用 `z42 publish`，先做一次桌面发布，再看如何随应用一起提供运行时。要发布供其他工程引用的 `.zbin`，见[发布和使用类库](packages.md)。

`z42 export` 生成可编辑的宿主工程。`z42 publish` 生成桌面应用目录、移动平台安装包或归档、静态网站。

从仓库根目录进入 `examples/practice/publishing/`。里面的 `greet/` 已经配置好桌面发布，`plain/` 使用默认桌面配置。问候程序保存在 `greet/src/Main.z42`。

```z42
// examples/practice/publishing/greet/src/Main.z42
{{#include ../../../../examples/practice/publishing/greet/src/Main.z42}}
```

```console
{{#include ../../../../examples/practice/publishing/run.console:run}}
```

## 第一步：检查应用类型

`kind = "exe"` 的工程默认启用桌面启动器。它会定位运行时，加载同目录的应用包。示例也可以显式声明这个选择。

```console
{{#include ../../../../examples/practice/publishing/run.console:toml}}
```

## 第二步：装一次 desktop workload

apphost 随 **desktop workload** 提供。组件缺失时，`publish` 会提示需要安装哪种 workload：

```console
{{#include ../../../../examples/practice/publishing/run.console:publish}}
```

`z42 workload list` 看本机装了哪些；一台机器装一次就够：

```console
{{#include ../../../../examples/practice/publishing/run.console:list}}
```

```sh
z42 workload install desktop --version nightly
```

上面的命令用于 nightly SDK。其他发行版将 `nightly` 改为所用的版本号。联网安装时要写出版本。

## 第三步：`z42 publish`

装好之后，在 `greet/z42.toml` 所在目录运行：

```sh
z42 publish --output publish
```

把整个 `publish/` 目录交给使用者。目录中包含可执行文件、`greet.zpkg` 和应用需要的其他文件。目标 RID 默认与当前机器一致，运行它的机器需要配套 SDK 提供的 `z42vm` 和标准库。

在 macOS 或 Linux 上运行 `./publish/greet`，在 Windows PowerShell 里运行 `.\publish\greet.exe`。这个示例输出「你好，世界！」。

### 随应用交付运行时

要随应用提供运行时，先按参考配置嵌入式宿主和标准库，再使用 `--self-contained`。[自包含发布配置](https://z42-lang.github.io/z42/reference/toolchain/cli-z42.html#z42-publish-options-manifest)

应用带有运行时配置时，发布器会复制 `app.runtimeconfig.toml`。下一章演示怎样[设置和覆盖运行时配置](runtime-config.md)。

## 手机与浏览器

平台工程用 `export` 导出，发布用 `publish`。具体步骤见[在浏览器中运行 z42](../platforms/wasm.md) 和[导出 iOS 与 Android 工程](../platforms/mobile.md)。

旗标全表与清单字段见[语言参考 · `z42 publish`](https://z42-lang.github.io/z42/reference/toolchain/cli-z42.html#z42-publish-options-manifest)
与 [`z42.toml` 的 `[platform.*]`](https://z42-lang.github.io/z42/reference/toolchain/z42-toml.html)。
