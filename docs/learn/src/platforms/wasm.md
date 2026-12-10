# 在浏览器中运行 z42

把一个 z42 可执行工程导出为网页，用浏览器里的 WebAssembly VM 运行包入口。你需要 z42 SDK。浏览器运行这一步还需要匹配 SDK 版本的 Wasm workload、本地 HTTP 服务器和支持 WebAssembly 的浏览器。

## 构建并导出

进入示例目录 `examples/platforms/wasm`。入口向标准输出写一行文字。

```z42
// examples/platforms/wasm/src/Main.z42
{{#include ../../../../examples/platforms/wasm/src/Main.z42}}
```

```toml
{{#include ../../../../examples/platforms/wasm/z42.toml}}
```

`[platform.wasm].title` 设置网页标题。`pack = true` 将应用打成可由浏览器加载的单文件包。

```console
{{#include ../../../../examples/platforms/wasm/run.console}}
```

`index.js` 初始化 VM、定位 `app.zpkg` 及 `libs/` 中的依赖，再把标准输出写入页面。上面的会话校验导出骨架与依赖清单。在没有 workload 的环境里，导出仍会生成这几个文件，并打印运行时缺失提示。

## 安装运行时并打开网页

下面以 nightly SDK 为例。其他版本把两处 `nightly` 换成与构建应用的 SDK 相同的版本。

```sh
z42 workload install wasm --version nightly
z42 export --rid browser-wasm --no-build --sdk-ver nightly --output web
python3 -m http.server 8080 --directory web
```

重新导出后，`web/` 应包含 `z42_wasm.js`、`z42_wasm_bg.wasm` 和 `stdlib-resolver.js`。通过 HTTP 打开 `http://localhost:8080/`，页面应在标题下显示 `Hello from the browser!`。发布时把整个 `web/` 目录放到静态站点，保留应用包和依赖文件的相对路径。

如果浏览器报告找不到这些文件，先检查 workload 版本并重新导出。修改 z42 源码后，用不带 `--no-build` 的导出命令重建应用。[导出参数](https://z42-lang.github.io/z42/reference/toolchain/cli-z42.html#z42-export---rid-rid-options-manifest)

下一章将同样的包入口装入 [iOS 与 Android 工程](mobile.md)。
