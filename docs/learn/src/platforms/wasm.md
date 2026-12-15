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

默认的 `z42.wasm` 包含解释器和压缩组件。需要堆分析时，在导出的工程中运行以下命令。将 `NATIVE` 设置为同一 SDK 版本的 `runtimes/browser-wasm/<版本>/native` 目录。重链接需要 Node.js 18 或更高版本、Rust 和 `wasm32-unknown-unknown` 目标。

```sh
rustup target add wasm32-unknown-unknown
node link/link.mjs "$NATIVE" z42.wasm --profiler
```

去掉 `--profiler` 重新运行即可恢复默认组件。再次导出会更新运行时文件。发布命令使用 SDK 默认模块。

下一章将程序导出为 [iOS 与 Android 工程](mobile.md)。
