# 在浏览器中运行 z42

将一个 z42 工程导出成网页。先[安装 z42](../getting-started/install.md)，准备一个支持 WebAssembly 的浏览器。首次下载 Wasm 组件时需要联网。

## 准备工程

从仓库根目录进入 `examples/platforms/wasm`。自己创建工程时，把 `z42.toml` 放在工程根目录，把下面的入口保存为 `src/Main.z42`。

```toml
{{#include ../../../../examples/platforms/wasm/z42.toml}}
```

`kind = "exe"` 声明可执行工程，`pack = true` 让构建产出浏览器可加载的单文件 `.zpkg`。`[platform.wasm].title` 是可选的网页标题。
程序会输出 `Hello from the browser!`。

```z42
// examples/platforms/wasm/src/Main.z42
{{#include ../../../../examples/platforms/wasm/src/Main.z42}}
```

## 导出网页

在 `z42.toml` 所在目录运行：

```sh
z42 export --rid browser-wasm --output web
```

命令会构建发布版应用，将网页和应用包写入 `web/`。缺少与 SDK 配套的 Wasm 组件时，导出会自动下载安装。
完成后可以在 `web/` 找到 `index.html`、`app.zpkg` 和 `z42_wasm_bg.wasm`。

## 打开网页

```sh
z42d serve web
```

打开命令打印的网址，默认是 `http://127.0.0.1:8080/`。页面标题下应显示：

```text
{{#include ../../../../examples/platforms/wasm/run.console:output}}
```

按 `Ctrl+C` 停止预览。改完源码后，重新导出、启动预览，再刷新网页。发布时上传整个 `web/` 目录，保留其中的相对路径。

更多清单字段和旗标见[平台配置](https://z42-lang.github.io/z42/reference/toolchain/platform-manifest.html#platformwasm)和[导出命令参考](https://z42-lang.github.io/z42/reference/toolchain/cli-z42.html#z42-export---rid-rid-options-manifest)。

下一章将程序导出为 [iOS 与 Android 工程](mobile.md)。
