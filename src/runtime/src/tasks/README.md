# tasks/

## 职责

承载 z42 异步任务运行时：双层协作式任务调度器（`task_sched/`）、平台非阻塞 I/O 反应器（`io_reactor.rs`）与调用侧续体捕获/恢复桥接（`async_cont.rs`）。与 `exec/` 解耦为独立顶层域，共享相同的分层约束（不反向依赖 `diagnostics`、`corelib`、`components`、`host`、`interop`、`loader` 或 `cli`）。

## 功能索引

| 入口 | 职责 |
|---|---|
| `mod.rs` | 域入口。启用 `interp` 时，其他域通过 `crate::tasks` 使用 `TaskRuntime`、`WaitMode`、`BlockingJob` 等调度契约，`task_sched` 及其子模块保持私有 |
| `task_sched/` | 任务记录、就绪队列、工作窃取 worker pool、blocking pool、定时器、取消令牌、结构化作用域与等待槽 |
| `io_reactor.rs` | 平台 I/O 多路复用反应器与任务唤醒器注册（`IoReactor` / `IoRegistration` / `IoTaskWaker`） |
| `async_cont.rs` | 异步挂起帧 `Continuation` 按需捕获、`O(1)` 内层循环恢复与 `block_on_continuation` 同步桥接 |

## 如何测试验证

仓库根运行 `./xtask test runtime`。定向验证：

```bash
cargo test --locked -p z42 --lib -- tasks::
cargo test --locked -p z42 --test architecture
```

## 关联文档

并发与调度语义见 [并发与任务调度](../../../../docs/internals/src/runtime/concurrency.md)，模块边界见 [模块边界](../../../../docs/internals/src/runtime/module-boundaries.md)。
