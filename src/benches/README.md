# src/benches/ — 整程序性能场景

## 职责

`xtask bench` 测量的整程序场景（VM 启动 + stdlib 加载 + 执行的 wall-clock），以及它的能力探针、
结果 schema 与判红逻辑自检 fixture。只计时、不判对错——正确性用例在 [src/tests/](../tests)；
单函数微基准跟着被测代码走（各库的 `benches/`、[src/runtime/benches/](../runtime/benches)）。

## 功能索引

| 功能 | 入口 / 文件 |
|------|-----------|
| 计时场景（头注释声明 `// tier: gate\|full`，可选 `// requires-caps:`） | `scenarios/<NN>_<name>.z42` |
| 能力探针：报告被测 VM 的 `Capabilities()` / `ExecModes()` | `probe/capabilities.z42` |
| 结果 JSON 的 schema（`xtask bench` 产出、`--diff` / `--ab` 消费） | `baseline-schema.json` |
| 判红逻辑自检 fixture（`bench-pr.yml` 在测量前先跑） | `testdata/*.json` |

## 基础用法

```bash
xtask bench                 # 全部场景，默认 jit
xtask bench --tier gate     # 只跑 PR 门禁那几条
xtask bench --quick         # 按 tier 和能力筛选后抽前 2 个场景，各采样 3 次
xtask bench --quick --file 18_closures_delegates.z42  # 按文件名点名，--file 可重复
```

## 如何测试验证

```bash
xtask test changed HEAD     # 编译并快速测量本地改动的场景
```

判红规则、阈值与「加一条 scenario」的步骤见[性能基准与回归门禁](../../docs/internals/src/devinfra/benchmarking.md)。

## Linux 大堆暂停诊断

手动运行 `probe/gc_schedule.z42`，与常规门禁分开。需要 Linux、taskset、可读的 procfs 和两个含配套动态库的发布 VM。沿用场景 13 的默认输入和校验和。以下从仓库根执行，先把 A、B 指向待测 VM，CPU 号按机器可用集合替换。

```bash
mkdir -p artifacts/gc1
export Z42_LIBS="$PWD/.z42/libs"
.z42/bin/z42c --emit-zbc src/benches/scenarios/13_gc_large_heap.z42 artifacts/gc1/13.zbc --opt-all
.z42/bin/z42c --emit-zbc src/benches/probe/gc_schedule.z42 artifacts/gc1/probe.zbc --opt-all
.z42/bin/z42c --emit-zbc src/benches/probe/gc_schedule_report.z42 artifacts/gc1/report.zbc --opt-all
taskset -c 2 .z42/bin/z42vm artifacts/gc1/probe.zbc Bench.GcSchedule.Main -- "$A" "$B" artifacts/gc1/13.zbc 3 artifacts/gc1/r1 ABBAABBAABBAABBA plain > artifacts/gc1/r1.log
taskset -c 2 .z42/bin/z42vm artifacts/gc1/probe.zbc Bench.GcSchedule.Main -- "$A" "$B" artifacts/gc1/13.zbc 3 artifacts/gc1/r2 BAABBAABBAABBAAB plain > artifacts/gc1/r2.log
taskset -c 2 .z42/bin/z42vm artifacts/gc1/probe.zbc Bench.GcSchedule.Main -- "$A" "$B" artifacts/gc1/13.zbc 3 artifacts/gc1/diag ABBABAAB trace > artifacts/gc1/diag.log
.z42/bin/z42vm artifacts/gc1/report.zbc Bench.GcScheduleReport.Main -- artifacts/gc1/result artifacts/gc1/r1.log artifacts/gc1/r2.log artifacts/gc1/diag.log
```

每次使用新前缀，避免覆盖。只比较 plain 的进程级 `count`、`p99_us`、`max_us`。另看 trace 的逐次暂停和阶段原文，用进程名、周期号关联 `*-cycles.csv`。该单线程场景在 `vm/suspend all` 和 `(cycle N)` 两行到达观察进程时读取子进程主线程 `schedstat`，输出观察间隔、CPU 执行、运行队列等待纳秒数及调度次数。暂停从挂起完成后开始，阶段计时可嵌套，不应累加。日志有取整、管道延迟和调度计数更新粒度，短暂停或观察间隔明显偏离时不能精确归因。缺失值留空，运行队列始终为零时须确认内核支持。进程级 `*-runs.csv` 同时列出 `/sys/fs/cgroup/cpu.stat` 在整个子进程前后的差值，含同组其他进程，不能直接从 GC 时间中扣除。

## 关联文档

- 判红语义与 CI 门禁：[性能基准与回归门禁](../../docs/internals/src/devinfra/benchmarking.md)
- 能力探针与 profile 矩阵：[执行 profile 矩阵](../../docs/internals/src/testing/exec-profile-matrix.md)
- 放在这里而不是 `src/tests/` 或 `src/runtime/` 的理由：[测试用例组织规范](../../docs/internals/src/devinfra/test-layout.md)
