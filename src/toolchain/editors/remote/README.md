# 远程源码调试

## 职责

把调试版 VM 的同步断点回调接到 IDE 的 DAP 会话。支持带行表的解释执行包，提供源码行断点、当前帧、独立继续、全部继续和断开。一次会话对应一次宿主加载。每次停点显示一个临时线程，宿主恢复后该线程和帧 ID 失效。

## 功能索引

| 入口 | 用途 |
|---|---|
| [remote-dap.js](../vscode/remote-dap.js) | 任意 stdio DAP 客户端可通过 Node.js 22 启动 |
| [browser.mjs](browser.mjs) | 浏览器独立 Worker 内的 WASM 调试回调 |
| [portable.hpp](portable.hpp) | Android NDK、iOS 和提供 POSIX 套接字的嵌入式 C++17 调试宿主 |

## 基础用法

用 `openssl rand -hex 32` 生成一次性令牌。通过环境变量 `Z42_DEBUG_TOKEN` 传给 IDE，通过调试宿主自己的私密配置传给设备。勿将令牌写入源码。适配器仅监听开发机的 IPv4 回环地址，HTTP 明文仅用于本机或受信任的加密隧道。

在 VS Code 的 `launch.json` 中加入以下配置，替换包名和源码根目录。非浏览器目标删去 `browserOrigin`。

```json
{
  "name": "z42 remote",
  "type": "z42",
  "request": "attach",
  "port": 4711,
  "packageName": "demo",
  "sourceRoot": "${workspaceFolder}",
  "token": "${env:Z42_DEBUG_TOKEN}",
  "browserOrigin": "http://localhost:8080"
}
```

先设置断点并启动 IDE 调试会话。等待客户端完成 `configurationDone` 再启动应用。宿主加载前一次性取得断点，首次命中后 IDE 才显示为已验证。修改断点后重启双方。断点所在执行线程会等待 IDE 恢复，避免在应用 UI 线程上运行 VM。结束调试后关闭端口转发。

### Browser

用 `--debugger` 链接 WASM，保留行表，允许 Worker 的 CSP 连接适配器端口。网页与适配器位于同一台开发机，网页源必须与 `browserOrigin` 完全相同。在独立 Worker 内执行以下代码，`token`、`fileResolver` 和已初始化的 `Z42VM` 由应用提供。

```js
import { remoteDebugger } from './browser.mjs';
const debug = remoteDebugger(4711, token);
try {
    const vm = new Z42VM({ fileResolver, ...debug.options });
    vm.runApp('demo.zpkg', undefined, []);
} finally {
    debug.close();
}
```

### Android、iOS 和嵌入式

使用 `portable-static` 核心并登记解释器与调试组件，开启 `Z42_STATIC_DEBUG` 头文件声明。默认移动端发布包缺少该静态调试入口。Android 调试应用需要网络权限，运行 `adb reverse tcp:4711 tcp:4711`。iOS 模拟器可直接使用开发机回环地址。真机或嵌入式宿主需要将设备端回环端口反向转发到开发机，支持 SSH 的目标可以从开发机运行 `ssh -N -R 127.0.0.1:4711:127.0.0.1:4711 device`。

```cpp
#define Z42_STATIC_DEBUG
#include "portable.hpp"

// Initialize the interpreter host before attaching.
z42::RemoteDebugger debug(4711, token);
if (!debug.attach(host)) {
    z42_host_shutdown(host);
    return 1;
}
// Load the module, invoke it, and join its workers here.
z42_host_shutdown(host);
debug.finish();
```

保证调试对象存活至全部调用结束并关闭宿主。调试回调不会重入 VM。断线后回调返回，执行继续。

## 如何测试验证

在仓库根执行 `node --test src/toolchain/editors/vscode/tests/remote-dap.js`。设备验收时在两个线程同时会到达的位置下断点，分别检查源码位置、单线程继续、断开释放和进程退出。

## 关联文档

- [编辑器集成](../../../../docs/internals/src/toolchain/editor-integration.md)
- [嵌入 C ABI](../../../../docs/reference/src/embedding/c-abi.md)
