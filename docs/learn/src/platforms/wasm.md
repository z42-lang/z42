# 在浏览器中运行 z42

用 z42 SDK 将一个可执行工程导出为网页，再用浏览器打开。

## 导出网页

进入示例目录 `examples/platforms/wasm`。程序会输出 `Hello from the browser!`。

```z42
// examples/platforms/wasm/src/Main.z42
{{#include ../../../../examples/platforms/wasm/src/Main.z42}}
```

```sh
z42 export --rid browser-wasm --output web
```

这条命令构建工程并将网页写入 `web/`。首次缺少对应的 Wasm 组件时，导出会联网下载安装。

## 打开网页

```sh
z42d serve web
```

打开命令打印的网址，默认是 `http://127.0.0.1:8080/`。页面标题下应显示：

```text
{{#include ../../../../examples/platforms/wasm/run.console:output}}
```

按 `Ctrl+C` 停止预览。改完源码后，重新导出、启动预览，再刷新网页。发布时上传整个 `web/` 目录，保留其中的相对路径。

下一章将程序导出为 [iOS 与 Android 工程](mobile.md)。
