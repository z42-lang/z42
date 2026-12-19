# z42-debugger

## 职责

crate 类型为纯 C ABI VM component（仅依赖 Tier 0 `z42-abi`，生产代码不依赖 `z42` Core 或 `z42-zpkg`），拥有源码行断点和每 VM 调试会话。启用 `debugger-hooks` 的 Rust 宿主在解释器模式下调用 `LoadedProgram::prepare_debugger`，经组件目录按需装配并通过 `DebuggerApi` 纯 C ABI 能力表（由 `CABI_COMPONENT_BUILD_ID` + `InterfaceSpec` 版本与尺寸校验）接入 Core。静态宿主登记 `DEBUGGER_COMPONENT` 与 `z42_debugger_init`。动态宿主通过现有原生库搜索路径发现独立 `cdylib` 共享库。默认运行时构建不链接本 crate，也不编译调试钩子。

浏览器调试版静态链接本组件，由启用调试探针的 Core 调用组件断点匹配接口。Web 宿主同步交付停止事件，避免在单线程中等待桌面控制器。默认浏览器模块不包含组件或探针。

调用方应传入行表中的源码身份。工程源码使用包名与包相对路径，独立源码片段可记录文件名。

断点在指定文件和行号上精确绑定。同一基本块中连续属于同一源码行的指令只绑定首个位置。跨基本块保留各自的绑定位置，以覆盖不同控制流路径。无匹配符号时返回空结果。

VM 装配调试组件后，解释器在进入函数时选择带停点的执行循环，并在指令和终结指令前询问后端。普通执行循环不做逐指令调试检查。命中时复制当前线程调用栈，再进入 GC 可扫描的停驻状态，直到后端返回继续执行。该桥提供单线程停驻。全 VM 暂停的协调由后续会话实现负责。

工具通过 `wait_for_stop` 获取带有独立栈快照的 `DebugStop`。显式恢复或释放该对象会唤醒对应线程。释放会话会清除断点并恢复所有已停驻的线程，包括尚未交付给工具的停点。

`DebugStop::registers` 返回最内层解释器帧停点处的只读字节码寄存器快照。快照记录寄存器总数，最多复制前 256 项。标量按原始运行时表示复制，字符串最多复制 256 字节并保留 UTF-8 边界及截断标记。对象、数组和其他引用只显示为不透明项。快照可以在 GC 和会话断开后读取。源码局部变量名仍需编译器提供可见范围和寄存器活跃区间，当前 API 按寄存器编号查询。

`DebugStop::thread_id` 返回稳定的 VM 上下文 ID。`DebugSession::threads` 列出当前解释执行或停驻的线程。`request_thread_pause` 只在指定线程到达字节码边界时停驻它，重复请求会合并，已结束或未知的线程会返回失败。启用 `debugger-hooks` 的构建为每个 VM 上下文分配身份，未附加调试器时不记录停点。

`request_pause_all` 让当前和随后进入的解释器线程在字节码边界停驻。`wait_until_all_paused` 等待当前线程全部停驻或退出，正处于原生调用的线程要等它回到解释器。请求保持有效，直到 `resume_all` 或断开会话。期间释放单个停点或尝试单步都不会恢复该线程。批量恢复会清除待交付停点和未消费的暂停请求，断点设置继续有效。

`DebugSession::request_pause` 请求在下一条到达字节码边界的解释器线程上暂停，包括缺少源码映射的位置。未消费的请求合并为一次。若同一位置也命中断点或单步，主动暂停优先。通过 `DebugStop::reason` 可区分主动暂停、断点与单步。主动暂停只停驻命中请求的线程。

`DebugStop::step` 恢复当前线程，并根据 `z42::host::DebugStepMode` 选择下一处源码停点。进入允许停在被调函数，越过等待当前帧或更外层帧，跳出等待更外层帧。没有源码映射的指令会跳过。命中常规断点会结束这次单步，线程执行结束或会话断开时也会清理计划。

## 功能索引

| 功能 | 入口 / 文件 |
|---|---|
| 纯 C ABI 组件入口 | `z42_debugger_init`（`src/component.rs`） |
| [远程调试](#远程调试) | 原生 TCP 会话（`src/transport.rs`）与浏览器 WebSocket 接入 |
| 断点绑定与调试会话 | `DebugSession` / `DebugStop`（行断点、单步 `DebugStepMode`、单线程与全线程暂停、寄存器与栈快照） |

## 远程调试

用 `openssl rand -hex 32` 生成一次性令牌。通过环境变量 `Z42_DEBUG_TOKEN` 传给 IDE，通过调试宿主自己的私密配置传给设备。勿将令牌写入源码。适配器仅监听开发机的 IPv4 回环地址，TCP 和 WebSocket 明文仅用于本机或受信任的加密隧道。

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

运行时包提供 `native/z42.debugger.mjs`。启用调试组件的 Web 导出会复制此文件。手工部署时将 `native/` 放在导出的 `z42.js` 旁，确保服务器用 JavaScript MIME 类型提供模块。普通执行和本地断点无需加载此文件。

用 `--debugger` 链接 WASM，保留行表，允许 CSP 创建同源子 Worker 并连接适配器端口。页面需在安全上下文中启用跨源隔离（`Cross-Origin-Opener-Policy: same-origin` 和 `Cross-Origin-Embedder-Policy: require-corp`）。通信 Worker 使用共享内存唤醒执行 Worker，暂停期间仍可回复心跳。网页与适配器位于同一台开发机，网页源必须与 `browserOrigin` 完全相同。在独立 Worker 内执行以下代码，`token`、`fileResolver` 和已初始化的 `Z42VM` 由应用提供。

```js
const vm = await Z42VM.create({
    fileResolver,
    debug: {transport: 'websocket', port: 4711, token, timeoutMs: 15000}
});
try {
    vm.runApp('demo.zpkg', undefined, []);
} finally {
    vm.dispose();
}
```

通信 Worker 的启动需要事件循环，因此远程连接使用异步工厂。普通构造器和同步断点回调保持原用法。远程配置与本地 `breakpoints`、`onBreakpoint` 互斥。

### 原生宿主

桌面调试版运行 `z42vm app.zpkg --debug --debug-transport tcp --debug-port 4711 --debug-timeout-ms 15000`。命令从环境变量 `Z42_DEBUG_TOKEN` 读取令牌，使用解释器。端口默认 4711，读写超时默认 15000 毫秒，可设置为 3000 至 120000 毫秒。

移动端和嵌入式宿主使用支持 TCP 和线程的 `portable-static` 调试构建。定义 `Z42_STATIC_DEBUG` 后包含 `z42.h`，登记解释器与调试组件，初始化解释模式宿主。加载应用前调用一次：

```c
if (z42_host_debug_connect(host, 4711, 15000, token) != Z42_HOST_OK) {
    z42_host_shutdown(host);
    return 1;
}
```

宿主从自己的启动参数或私密配置提供端口、超时与令牌。连接在加载时建立。每个调试会话对应一个应用，宿主关闭或应用退出时释放连接。原生接收线程独立于停驻的解释器线程。单独继续按停点 ID 唤醒，连接断开会释放全部等待。远程会话支持当前帧，暂不提供单步与完整栈。

Android 调试应用需要网络权限，运行 `adb reverse tcp:4711 tcp:4711`。iOS 模拟器可直接使用开发机回环地址。真机或嵌入式宿主需将设备端回环端口反向转发到开发机。默认移动端发布包不提供静态调试入口。


## 如何测试验证

在 `src/runtime` 运行 `cargo test -p z42-debugger`。

使用真实共享库验证动态加载时，在 `src/runtime` 运行：

```sh
cargo build -p z42-debugger --lib
Z42_TEST_DYNAMIC_DEBUGGER=1 Z42_NATIVE_PATH="$(realpath ../../artifacts/build/runtime/debug)" \
  cargo test -p z42-debugger --features z42/native-interop --test interpreter_stop
```

## 关联文档

- [组件化运行时](../../../../docs/internals/src/runtime/componentized-runtime.md) · [运行时模块边界](../../../../docs/internals/src/runtime/module-boundaries.md) · [诊断与性能分析](../../../../docs/internals/src/runtime/diagnostics.md)
