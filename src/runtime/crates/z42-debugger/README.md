# z42-debugger

## 职责

crate 类型为纯 C ABI VM component（仅依赖 Tier 0 `z42-abi` 与 `z42-zpkg`，生产代码不依赖 `z42` Core），拥有源码行断点和每 VM 调试会话。启用 `debugger-hooks` 的 Rust 宿主在解释器模式下调用 `LoadedProgram::prepare_debugger`，经组件目录按需装配并通过 `DebuggerApi` 纯 C ABI 能力表（由 `CABI_COMPONENT_BUILD_ID` + `InterfaceSpec` 版本与尺寸校验）接入 Core。静态宿主登记 `DEBUGGER_COMPONENT` 与 `z42_debugger_init`。动态宿主通过现有原生库搜索路径发现独立 `cdylib` 共享库。默认运行时构建不链接本 crate，也不编译调试钩子。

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
| [远程宿主](remote/README.md) | 原生 TCP 与浏览器 WebSocket 接入，复用静态宿主断点回调 |
| 断点绑定与调试会话 | `DebugSession` / `DebugStop`（行断点、单步 `DebugStepMode`、单线程与全线程暂停、寄存器与栈快照） |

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
