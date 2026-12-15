# 在浏览器中运行 z42

在本地运行一个 z42 网页，再生成可以部署的静态网站。先[安装 z42](../getting-started/install.md)，准备一个支持 WebAssembly 的浏览器。首次下载 Wasm 组件时需要联网。

## 准备工程

从仓库根目录进入 `examples/platforms/wasm`。自己创建工程时，把 `z42.toml` 放在工程根目录，把下面的入口保存为 `src/Main.z42`。

```toml
{{#include ../../../../examples/platforms/wasm/z42.toml}}
```

`kind = "exe"` 声明可执行工程。发布时编译器自动生成 Packed 应用包。可选的 `title` 设置网页标题。

```z42
// examples/platforms/wasm/src/Main.z42
{{#include ../../../../examples/platforms/wasm/src/Main.z42}}
```

## 本地运行

在 `z42.toml` 所在目录运行以下命令。

```sh
z42 run --rid browser-wasm
```

可以在工程清单的 `[run.browser-wasm]` 下设置 `port = 8081` 和 `args = ["hello"]`，用 `z42 run --rid browser-wasm -- "hello web"` 临时替换参数。也可以用 `--set run.port=0` 让系统为这次运行选择空闲端口。

打开命令打印的网址，默认是 `http://127.0.0.1:8080/`。页面标题下应显示：

```text
{{#include ../../../../examples/platforms/wasm/run.console:output}}
```

按 `Ctrl+C` 停止预览。

## 发布静态网站

```sh
z42 publish --rid browser-wasm -o web
z42d serve web
```

上传 `web/` 中的网站文件，保留 `index.html`、`index.js`、`app.zpkg`、`z42.js`、`z42.wasm`、`stdlib-resolver.js` 和 `libs/` 的相对路径。若有 `app.runtimeconfig.toml` 也请上传。`libs/files.json` 列出本次应用需要加载的包。以 `.z42-platform-` 开头的文件用于本地重复发布，可在上传时排除。
需要自行修改 HTML 和启动脚本时，用 `z42 export --rid browser-wasm -o web-project` 生成可编辑工程。
再次导出时，工具会更新未手改的 `index.html` 和 `index.js`。如果你改过启动脚本，请在切换入口或增删运行配置后检查脚本中的入口和配置加载选项。

请将编辑中的工程与发布目录分开。默认导出到 `projects/browser-wasm/`。如果每次都用相同的目录，可以在清单已有的 `[platform.wasm]` 表里加上这两行，之后省略 `-o`。

```toml
export_dir = "projects/browser-wasm"
publish_dir = "web"
```

## 可选的本地堆分析

默认的 `z42.wasm` 包含解释器和压缩组件。需要堆分析时，在导出的工程中运行以下命令。将 `NATIVE` 设置为同一 SDK 版本的 `runtimes/browser-wasm/<版本>/native` 目录。默认重链接路径需要 Node.js、Rust 和 `wasm32-unknown-unknown` 目标。使用已构建的模块无需安装 Rust 或 emsdk。

```sh
rustup target add wasm32-unknown-unknown
node link/link.mjs "$NATIVE" z42.wasm --profiler
```

去掉 `--profiler` 重新运行即可恢复默认组件。再次导出会更新运行时文件。发布命令使用 SDK 默认模块。

## 用 C 入口重链接

普通运行只需预链接模块。要用 C 入口重链，请先准备 Python 3 和 Node.js，然后运行 `z42 toolchain install --rid browser-wasm` 和 `z42 toolchain doctor`。如果已经激活自己的 emsdk，可直接用 `emcc --version` 检查环境，跳过托管安装。下面的命令编译 `link/components.c`，复用 SDK 的 C 头和静态库，选择独立解释器分派库。

```sh
node link/link.mjs "$NATIVE" z42.wasm --emcc --interp
```

`--interp` 用于验证或定制静态组件组合。省略它时，Core 仍提供解释执行。可以按需加上 `--profiler` 或 `--debugger`。只改脚本时可以复用原有模块。这里使用 z42 的 JS 宿主，自定义入口需要的额外系统导入必须先由宿主支持。

## 在浏览器里设置源码断点

普通运行与断点调试共用 `native/libz42.a`。调试时额外链接同目录的 `libz42_debugger.a`。先用 Debug 配置导出应用，保留脚本行号。沿用上面的 `NATIVE` 目录，在示例根目录执行以下命令。

```sh
z42 export --rid browser-wasm --debug -o debug-web
cd debug-web
node link/link.mjs "$NATIVE" z42.wasm --debugger
```

打开 `index.js`，把创建虚拟机的那行改成下面的代码。

```js
const vm = new Z42VM({
  fileResolver, stdoutHandler,
  breakpoints: [{ file: "hello-web:/src/Main.z42", line: 3 }],
  onBreakpoint(stop) {
    console.log(stop.functionName, stop.file, stop.line, stop.column);
    debugger;
  }
});
```

运行 `z42d serve .`，打开浏览器开发者工具并刷新页面。程序执行到示例中的 `Console.WriteLine` 时会在 JavaScript 回调里暂停。查看 `stop` 后继续执行，页面就会显示问候语。文件名使用包名、`:/` 和相对工程目录的源码路径，行号从 1 开始。

需要同时分析堆时，可以把 `--profiler` 和 `--debugger` 一起传给链接脚本。重导出会更新未改动的链接脚本，之后需重新链接。旧工程没有脚本指纹时会保留原文件，升级前请先备份并移走 `link/`，再重新导出。正式发布仍使用默认模块。

下一章将程序导出为 [iOS 与 Android 工程](mobile.md)。
