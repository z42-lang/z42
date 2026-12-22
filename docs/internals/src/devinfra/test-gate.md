# 测试门禁（GREEN gate）

> 代码：`scripts/src/test/gate.z42`（gate 编排 + 需要构建产物的 stage 清单）、`scripts/src/test/check/registry.z42`（静态检查与契约回归的登记表）、`scripts/src/test/` 下按被测对象分的子目录（各 stage）
>
> 怎么写 `[Test]`、`z42 test` 怎么用 → 语言参考；本页写 gate 的编排机制、各类检查的职责与 CI 分工。

裸 `xtask test` 串联全部 stage，任一失败即停；`test changed [base] [--merge-base] [--head <ref>] --gate` 按改动跳过用不到的
重 stage，是日常提交前跑的那一次（[怎么跑测试 §4](testing.md#4-缩窄迭代范围)）。

## 1. 查看完整 gate 的 stage 流水

```bash
xtask test --list
```

按执行顺序打印每个 stage 的名称和 `--skip` 键；`(required)` 表示不可跳过。
该命令只读 stage 元数据，不构建、不运行测试，也不要求构建树已有产物。
先备工具链与基线（build wave），再依序跑其余验证 stage；任一步失败立即终止。

## 2. 登记与执行共用一张表

`scripts/src/test/gate.z42` 的 `_gateStages` 登记基础阶段：完整测试、`--list` 与 `test changed --gate` 都消费这张表，
文档只描述机制，不维护另一份完整名单。它由两段拼成：

- **需要构建产物的 stage** 直接登记在 `_gateStages`：每条 `GateStage` 携带名称、skip 键、改动分流类别与执行函数。
- **秒级的静态检查与只依赖种子 SDK 的 xtask 契约回归**不在这里重复登记，由 `_checkStages` 从检查登记表
  `scripts/src/test/check/registry.z42` 组合：登记表里标了 stage 的叶子各占一条，契约回归合成恒跑的
  `xtask-contracts`。`xtask check <name>`、`check docs` / `check xtask` 两个聚合与 GREEN 读的是同一张表，
  所以一个检查只登记一次，skip 键就是 `xtask check` 的子命令名。

加、删、改名或调整顺序只改对应的那张表；若改变了某类检查的职责，同步本页对应说明。
自检需要构建产物时随构建它的 stage 跑（manifest targets 的 z42b 冒烟），否则进契约回归——每个自检只有一个挂载点。

改动分流类别决定 `test changed --gate` 能否跳过该 stage：不标 = 恒跑（构建波、goldens、全部静态检查）；
`rust` = 只随 Rust 运行时改动；`z42` = 执行 z42 代码，编译器 / stdlib / 运行时的改动都会选中它。

`_runGateStages` 在任何构建或测试开始前校验 `--skip`，未知键直接报错；随后按表顺序执行，
成功的 stage 记录耗时，第一个非零退出码原样向上传播，后续 stage 不执行。

## 3. 顺序里的两条硬约束

**debug z42vm 必须先于 regen 构建。** golden regen 用 `_activeVm(root, "debug")` 解析 debug vm 去
编译各 golden；若 regen 先跑而 debug vm 陈旧（早于某个新增的 VM builtin），会在 regen 阶段
panic「unknown builtin」→ 全体 golden 假失败，且 regen 返回 1 早退，使 debug vm 那一步永远跑不到。
故 `_gateBuildWave` / `_testE2eCore` 把 `_buildDebugVmAndCompression()` 排在 `_regenForTest()` 之前。

**cross-zpkg 的 fixture 编译走 release z42vm、运行走 debug z42vm。** 每个夹具独立按
`target` → 可选 `oldtarget` → 可选 `ext` → `main` 编译，随后立即执行。工作线程完成一个夹具后可领取下一个，
并发上限由 `Z42_XPKG_JOBS` 指定，默认取 8 和 CPU 数的较大值。临时 libs 按进程隔离，按夹具名汇总结果。
debug VM 的 overflow-checks 与 debug assertion 覆盖保留在实际执行阶段。
`--toolchain` 消费路径只带 release VM，编译与运行同为它。

## 4. 检查职责

| 类别 | 检查内容 |
|---|---|
| 语言与运行时 | golden（interp）、cross-zpkg、multi-exe；JIT 由 CI 专腿覆盖 |
| 库与工具链 | stdlib / toolchain 单元、benchmark 语料可运行（`Z42_BENCH_SMOKE=1` 单次采样）、manifest targets、学习手册会话 |
| 编译器 | 自举不动点与单元 / CLI 夹具；真实编译负载下的 GC 模式验证 |
| 静态一致性 | VSCode grammar 与 Lexer、CI shell 变量顺序、子进程环境入口、测试布局 / 能力、版本投影 |
| 文档 | 相对链接与文档结构；stdlib 文档注释的 W08xx 检查 |
| 诊断码 | 登记唯一性、字面量与常量引用有效、码表集合与活性状态一致、活码有测试按码断言 |

静态检查实现归 `scripts/src/test/check/`，登记在同一目录的 `registry.z42`：`xtask check <name>` 单跑一个叶子，
完整测试按执行表调用同一个处理函数；`check docs` / `check xtask` 是聚合，裸 `check` 把每个叶子各跑一次。
诊断码直接读取登记表、源码、文档与测试面；允许已登记的字面量发码用于种子过渡，不维护站点白名单、
计数快照或到期日期。测试面中的代码注释不算断言，检查器自身也不算覆盖来源。

文档符号引用用 `z42 doc --page <页>` 逐页查看（原 `check doc-refs` 报告已在引用清零后退役——#1749）。运行时的分层设计由
[运行时模块边界](../runtime/module-boundaries.md)描述，根目录布局、分层禁止边与 C ABI 导出由集成测试 `src/runtime/tests/architecture.rs` 守住。

完整 Rust 测试的 signal-crash helper 不进入本地常跑门禁；完整版本由 CI 独立步骤与 `xtask test runtime` 覆盖。
GREEN 中保留 lib 单测、架构集成测试与全部测试 target 的编译检查。两种入口及 GC 模式回归归属
`scripts/src/test/runtime/runner.z42`，共用同一执行器：一次 Cargo 图编出 target，把共享 Rust std 拷到组件旁，
再带组件 / deps / std 的库搜索路径运行 harness（组件测试会 dlopen 现编的探针库，直接 `cargo test` 在 Linux 上加载失败）；
Cargo workspace、feature 与 manifest 配置由同一 helper 提供。
CI 的 `vm` 过滤也包含此执行器文件，执行器改动由完整 Runtime 测试覆盖。

## 5. `--skip`：只改「在哪跑」，不改 gate 的组成

除 build wave 与 `e2e goldens` 外，其余 stage 都可经 `--skip <csv>` 下放到独立 CI job。
skip 键与 `xtask check` 的子命令名是同一个；完整键表用 `xtask test --list` 查询。
逗号或空格均可分隔，未知键在构建前报错。skip 只影响在哪跑，不改变完整 stage 表。

`test changed [base] [--merge-base] [--head <ref>] --gate` 按流程的阶段映射，把所选范围内的改动**用不到**的
重 stage（§2 里标了改动分流类别的那些）追加进 skip；范围的三种写法见[怎么跑测试 §4](testing.md#4-缩窄迭代范围)。build wave、`e2e goldens` 与全部静态检查恒跑（后者守全仓不变量，秒级）；
任一文件判成 full、base 不可解析或 Git 读取失败 ⇒ 一个都不跳。判定打印在开头（`[test-changed] …`）。
`test changed --gate` / `--plan` 还把 `stdlib`、`bench` 两个 stage 收窄到计划点名的包及其反向依赖（`[test scope] …`），
没点名时跑全集。CI 的
`test-host` 消费共享计划中的已验证基线与 stage 选择；PR 与 main 的基线来源见[流程规划](flows.md)。无法取得基线时全跑，
schedule / dispatch 保留全量。测试差异基线不替代 nightly 发布的累计 SDK 差异判定。

`--no-build` 复用已有 z42c / stdlib；完整 `test` 仍确保本地 debug VM 并重生 golden。
指定 `Z42_HOME` 或 `--toolchain` 时，构建波用指定工具链重生 golden。编译器单测读取工作树的
成员包，因此完整门禁和 `test changed --gate` 选中 `compiler` 时会先从当前源码构建编译器。
跳过该阶段或显式传入 `--no-build` 时不补建。单个 CLI 夹具沿用独立的编译器构建步骤。

专项 e2e 在指定 `--toolchain <sdk>` 时直接使用该工具链的 VM。examples stage 实际执行时仍负责构建 apphost、
组装当前开发 SDK（已有 z42c / stdlib 不重建）；`--toolchain <sdk>` 则直接在指定 SDK 上重放，不准备开发 SDK。
显式 skip、改动分流跳过 examples 或只列 stage 时，均不准备 SDK。
GREEN 的口径是「这一次执行到的 stage 全部通过」：被 `--skip` / `test changed --gate` 跳过的 stage 不在其中，
完整 stage 表的覆盖来自不带 skip 的 `xtask test`（冷验证、改门禁自身）与 CI 的定期全量。

## 6. stage 耗时归因（无条件输出）

每个 stage 结束时打印自身墙钟，gate 末尾再给一张**降序**表 + 占比：

```
── stage wall-clock (降序) ──
  build wave (debug vm + regen)                   2m47s  (47%)
  stdlib [Test]                                   1m23s  (23%)
  compiler                                        51.7s  (14%)
  ...
  TOTAL                                           5m52s
```

**为什么无条件打印**（而不是挂在 `-v diagnostic` 下）：`_procStart` / `_procEnd` 的耗时只在
verbosity ≥ 4 才输出，而 CI 跑的是默认 verbosity——于是 `xtask test` 在 CI 日志里是个黑盒，只有一个
总时长；想知道「哪个 stage 吃掉了墙钟」必须本地复现或调高 verbosity 重跑一次。stage 数量有限、
边界天然清晰，多打 N 行的成本远低于「排查 CI 变慢得先重跑一次」的成本。
**构建波也计入**——它常是最大的一块，不计的话各 stage 之和对不上 TOTAL，反而误导。

实现：`StageLogZ` + `_stageStart` / `_stageEnd` / `_stageSummary`，时长格式化 `_fmtDur`
（`scripts/src/common/logging.z42`）。

## 7. 按改动挑测试

`test changed [base]` 与 `flow plan` 共用改动检测，默认比到工作区（含未跟踪文件）。
`--merge-base` 从分叉点算，`--head <ref>` 只比两个提交。默认生成窄命令，加 `--gate` 时由 `_changedStages` 合并门禁和本地命令。
完整 E2E 复用门禁的 goldens 和夹具并补跑 JIT。完整 Rust harness 覆盖单元与集成测试，门禁单独保留 Cargo 契约。
额外命令接在门禁后，共用首败退出和执行记录。`--dry-run` 按当前模式预览。
目录归属、影响传播和执行前提的唯一配置是
`scripts/flows.toml`，完整用法见[按改动规划流程](flows.md)。

重命名计算旧、新路径。workspace 成员通过实际清单发现，使用声明的工程名；被删除、排除或未知的归属回退全量。
`test changed` 读取 Git 失败时返回 2；`test changed --gate` 保留全部 stage 并打印回退原因。按提交区间（`--head`）选出的
范围只对应那个提交：`HEAD` 不是 `<head>` 或工作区不干净时两种模式都拒绝执行，与 `flow run` 是同一条前提。
完整 `test` 未覆盖的 SDK 验证、完整 Rust harness 和整程序 benchmark 义务仍保留，不能被 GREEN 吞掉。
本地命令以参数数组重入 CLI，首败短路。普通文档选择真实的文档校验，学习手册与示例保留会话重放。

CI 的宿主 job 经 `xtask ci test-host --plan artifacts/ci-plan.json` 消费 detect-changes 的同一份、经过提交与配置校验的计划；
`xtask test --plan <计划>` 是同一份计划的本地入口。
`flows` 是完整 GREEN 的必跑 stage，执行配置、Git、计划及 CI 控制回归。

**选测执行记录**

`test changed` 的两种模式开始执行有效计划时会打印本次记录路径
`artifacts/reports/tests/changed/<id>.jsonl`。首行保存解析后的 base、HEAD、工作区摘要或干净提交区间标记、
配置摘要、SDK 路径及可定位的 VM、driver、xtask 入口文件散列。命令记录参数数组，gate 记录本次执行的阶段和跳过设置。
`--dry-run`、没有改动而直接返回、无法规划而回退的全量 gate 不生成选测执行记录。

首行的步骤按执行顺序编号，从 0 开始，初始状态为 `not_started`。后续行按 `step` 记录 `running` 和
`passed` 或 `failed`。只有不带 `step` 的末行才是本次汇总。中断导致缺少汇总时，重新运行原命令；
新一轮重新规划并单独写入记录，不从旧记录执行命令或复用成功状态。

汇总前再次核对 HEAD、工作区和入口工具。输入变化或无法复核时记作 `inputs_changed`，原先成功的执行返回 2，
已有失败保留其退出码。步骤未完成不能汇总为通过。前后两次核对无法发现中途修改后又完全还原的输入，
也不校验运行中生成的全部忽略产物。选测通过的范围只包括本轮实际列出的命令或阶段。

### 7.1 确认基准实际跑到了哪一步

同一个 `host_session_bench.z42` 有两个编译入口。独立清单
`src/compiler/z42c.pipeline/benches/z42c.pipeline.bench.host-session.z42.toml` 构建可执行探针，
用 `Main` 接收 `stages` 或 `lifetime`。父工程的 `[benches]` 则派生出 `host_session_bench` 目标。
派生目标继承父工程的 `[lints]`，其中 `style.fnLinesHard` 按错误处理。独立清单没有这项设置，因此探针运行成功仍可能在父工程编译时报错。

以 [#2372](https://github.com/z42-lang/z42/pull/2372) 为例，在两个干净工作树中分别检出 `8bfd1b5` 和 `78c4ee4`，
保留 `src/compiler/z42.workspace.toml`，按[开发环境](dev-setup.md)准备对应工具链。从仓库根目录核对以下四层证据。

1. **计划**。在修复提交运行 `./xtask test changed 8bfd1b5 --dry-run`。两个提交间仅改了基准文件，
   计划应列出 `bench stdlib z42c.pipeline`。退出 0 只说明规划成功，未编译或运行任何基准。
2. **编译**。用 [bench 命令](https://z42-lang.github.io/z42/reference/toolchain/cli-z42.html)
   在两个工作树中分别编译父工程目标。旧提交应在 `generations` 报 `style.fnLinesHard`（74 行，硬限 60 行）并退出 1。
   修复提交应退出 0。`--build-only` 不运行基准。
   `--name` 找不到目标会退出 2。若出现缺包或其他诊断，请记录提交、SDK 版本、依赖搜索路径和首条错误，不能据此判定复现成功。

   ```bash
   .z42/z42 bench src/compiler/z42c.pipeline --name host_session_bench --build-only
   ```

3. **执行**。修复后运行 `./xtask bench stdlib z42c.pipeline`，核对父工程各目标的结果与退出码。
   在上述修复提交上应有 4 个目标、13 项通过，退出 0。若改了探针输出，另用独立清单构建后分别传入
   `stages`、`lifetime`，各核对 0 到 100 共 101 条数据行。涉及共享编译逻辑或其他工程时，
   按[选测范围](testing.md#4-缩窄迭代范围)执行全部选中命令与提交前检查，单包结果只覆盖该包。
4. **远端合并态**。在 [CI](ci.md) 中核对本轮 PR 合并提交、实际运行的宿主和平台作业及 `ci-ok` 结论。
   更新提交后重新核对，旧运行、排队和跳过的作业都不能证明新提交上对应测试已通过。

## 8. 反射 runner 的输出格式（`z42b test` / `z42b bench`）

stdlib 与 compiler stage 驱动的 `Std.Harness.Runner` 支持两种输出，经 `--format` 选择（默认 `pretty`）：

- **pretty**：逐条 `PASS` / `FAIL` / `SKIP` + `Result:` 汇总，供人眼与 gate 退出码判定。
- **json**：单个 `TestReport` 对象 `{tool, module, summary{total,passed,failed,skipped}, results[]}`；
  每条 result 带 `is_benchmark`，benchmark 还带
  `bench_stats{label, min_ns, median_ns, max_ns, samples}`。

**bench 结构化数据流**：benchmark 经 `Bencher.printSummary` 打出一行
`bench[<label>] min=… median=… max=…` → json 模式下 `Runner` 用 `TestIO.captureStdout` 捕获该
benchmark 的 stdout → `BenchStats.parse` 解析为结构化字段（malformed → `null`，不降级 sentinel）
→ 汇入 `TestReport`（手写 JSON，因为 `z42.harness` 是基础库、刻意不依赖 `z42.json`）。
格式契约的两端——产出端 `Bencher.printSummary` ↔ 消费端 `BenchStats.parse`，同住
`src/libraries/z42.harness/`——改格式须同提交，`tests/bench_stats.z42` 兜底防漂移。
pretty 模式不捕获、逐字节不变。

## 9. 边界与限制

- 单 stage / `--no-build` / `test changed` 都不跑完整 stage 表；`test changed --gate` 跳过的 stage 不计入 GREEN，
  完整覆盖靠不带 skip 的 `xtask test` 与 CI 定期全量。
- `test changed` 使用显式目录与契约图，不代替编译器语义依赖分析；未知输入保守全量。
- JIT 一致性不在本地默认路径内，由 CI 专腿覆盖（本地可 `test e2e --mode jit` 手动跑）。
- stage 全串行；无依赖的 stage（compiler ∥ stdlib 等）并发执行尚未实施。
