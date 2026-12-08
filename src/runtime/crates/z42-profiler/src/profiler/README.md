# profiler/

## 职责

CPU 采样、堆摘要、V8 堆快照与保留链诊断。GC 提供基础遍历与分配采样回调。

## 功能索引

| 文件 | 职责 |
|------|------|
| `cpu.rs` | safepoint 采样、栈聚合及 folded / trace 输出 |
| `heap/summary.rs` / `heap/types.rs` | 按类型聚合数量和字节及摘要数据 |
| `heap/snapshot.rs` | V8 图构建与 JSON 导出 |
| `heap/retention.rs` | 反向引用图、直接引用者与保留根查询 |

## 基础用法

`cpu::Sampler` 由 Core 经 `ProfilerApi` 在 safepoint 轮询并上报栈帧名；`heap/snapshot.rs` 的
`GraphSnapshotBuilder` 与 `heap/retention.rs` 的 `RetentionGraph` 为纯算法数据结构，
由 Core 侧 `components/profiler_cabi.rs` 在暂停期内经 `PausedHeap` 遍历喂入节点、边与分类根。

## 如何测试验证

```bash
(cd src/runtime && cargo test -p z42-profiler)
./xtask test
```

## 关联文档

[诊断与剖析](../../../../../../docs/internals/src/runtime/diagnostics.md)、
[堆保留诊断](../../../../../../docs/internals/src/runtime/heap-diagnostics.md)、
[GC](../../../../../../docs/internals/src/runtime/gc.md)。
