# 发布到别人的机器上

`z42 run` 在开发机器上运行工程。`z42 publish` 把工程打成可交付的应用目录。先做一次桌面发布，再看如何随应用一起提供运行时。

| 动词 | 产出 | 给谁 |
|---|---|---|
| `z42 publish` | 桌面应用目录：可执行文件 + 你的 `.zpkg` + 依赖库 | 装有配套 z42 SDK 的 macOS / Linux / Windows 用户 |
| `z42 export --rid <rid>` | 原生 IDE 工程（Xcode / Gradle / 网页） | iOS / Android / 浏览器——交给平台自己的工具链去编 |

> 熟悉 C# 的读者请注意：`publish` 的默认形态与 `--self-contained` 对应 .NET 的 framework-dependent
> 与 self-contained；手机和浏览器不走 `publish`，而是 `export` 出原生工程交给平台工具链。

从仓库根目录进入 `examples/practice/publishing/`。里面的 `greet/` 已经配置好桌面发布，`plain/` 用来观察项目缺少发布配置时的诊断。问候程序保存在 `greet/src/Main.z42`。

```z42
// examples/practice/publishing/greet/src/Main.z42
{{#include ../../../../examples/practice/publishing/greet/src/Main.z42}}
```

```console
{{#include ../../../../examples/practice/publishing/run.console:run}}
```

## 第一步：在清单里声明「我要发布桌面应用」

`z42 publish` 要给可执行文件配一个**宿主**（apphost）——一个小小的原生程序，负责把 z42 运行时拉起来、
装载你的 `.zpkg`。清单里不说要它，`publish` 不会猜：

```console
{{#include ../../../../examples/practice/publishing/run.console:plain}}
```

照它说的，在 `z42.toml` 里加一段 `[platform.desktop]`：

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

把整个 `publish/` 目录交给使用者。目录中包含可执行文件、`app.zpkg` 和应用需要的其他文件。目标 RID 默认与当前机器一致，运行它的机器需要配套 SDK 提供的 `z42vm` 和标准库。

在 macOS 或 Linux 上运行 `./publish/greet`，在 Windows PowerShell 里运行 `.\publish\greet.exe`。这个示例输出「你好，世界！」。

### 随应用交付运行时

要让未安装 z42 的机器运行应用，使用 `--self-contained`。发布前需要准备目标 RID 的嵌入式 apphost 和同版本标准库；选用动态链接时还要准备运行时动态库。将这些产物通过构建钩子或环境变量交给发布命令。[自包含发布配置](https://z42-lang.github.io/z42/reference/toolchain/cli-z42.html#z42-publish-options-manifest)

应用带有运行时配置时，发布器会复制 `app.runtimeconfig.toml`。下一章演示怎样[设置和覆盖运行时配置](runtime-config.md)。

**目前只有桌面 RID 能 `publish`**（`macos-*` / `linux-*` / `windows-*`）。手机和浏览器走下一节。

## 手机与浏览器导出

`z42 export --rid <rid>` 默认先做 release 增量构建，再生成平台工程。已有 release 产物时可以用 `--no-build`。动手步骤见 [在浏览器中运行 z42](../platforms/wasm.md) 和 [导出 iOS 与 Android 工程](../platforms/mobile.md)。

## 小结

- 两个动词：桌面用 `publish`（可执行目录），手机 / 浏览器用 `export --rid`（原生工程）。
- `publish` 前在清单中声明 `[platform.desktop] apphost = true`，并安装与 SDK 版本配套的 desktop workload。
- 默认形态依赖目标机器上的 z42 SDK。`--self-contained` 静态链接运行时，或随目录带上运行时动态库，取决于清单里的链接方式。

旗标全表与清单字段见[语言参考 · `z42 publish`](https://z42-lang.github.io/z42/reference/toolchain/cli-z42.html#z42-publish-options-manifest)
与 [`z42.toml` 的 `[platform.*]`](https://z42-lang.github.io/z42/reference/toolchain/z42-toml.html)。
