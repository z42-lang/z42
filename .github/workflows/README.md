# GitHub Actions 工作流

## 职责

工作流负责事件、runner、矩阵、权限和产物传递。构建、测试、打包和发布通过 [xtask](../../scripts/README.md) 调用 SDK 工具。共享步骤见 [actions](../actions/)，CI 命令入口见 [xtask 启动脚本](../ci/xtask)。

## 功能索引

| 工作流 | 触发事件 | 结果与发布范围 | 失败时先查 |
|---|---|---|---|
| [ci.yml](ci.yml) | 面向 main 的 PR、main 推送、每日定时、手动 | 验证计划、测试结果和 SDK 包。仅 main 推送或在 main 手动运行时可发布 nightly | `changes` 的 `ci-plan` 和 `ci-ok` 列出的失败 job |
| [retry-ci-runner.yml](retry-ci-runner.yml) | PR 或 main 推送的 CI 请求、失败，PR 重跑结束，PR 关闭/合并，手动指定 run ID | 清理过期/已关闭 PR 运行与已必败的旧 main 运行，仅重试未取得托管 runner 的故障，无直接发布 | `retry` 的判断和原运行的步骤记录 |
| [bench-pr.yml](bench-pr.yml) | 命中路径的 main 目标 PR 或 main 推送、每周定时、手动 | PR 按需生成 A/B 报告与 Criterion 结果，其他事件预热缓存，无发布 | `bench-scope` 的选测与格式代差，再看 `bench-regression` 或 `bench-vm-criterion` |
| [deploy-book.yml](deploy-book.yml) | 命中路径的 PR 或 main 推送、手动 | 构建文档站点，PR 只构建，其他事件发布到 Pages | `build` 的生成与链接检查，再看 `deploy` |
| [release.yml](release.yml) | 版本标签推送、手动指定版本 | 发布各平台的 SDK 归档与 `SHA256SUMS` | `verify` 核对版本，再查对应的 `package` 和 `publish` |
| [jit-fixpoint-check.yml](jit-fixpoint-check.yml) | 仅手动 | 逐平台比较 JIT 和解释器自举产物，无发布 | `jit-fixpoint` 对应平台的字节差异 |

`ci-ok` 汇总 `ci.yml` 的直接依赖，接受 `success` 和 `skipped`。唯一的取消例外是 `publish-nightly`，
因为较新的运行可能接替排队中的发布。遇到该例外时，请检查[接替运行和 nightly 资产](../../docs/internals/src/devinfra/ci.md#main-的累计验证与资产替换)。
PR 自动重试获准后，`CI runner retry` 显示等待状态、轮次和原运行链接。重试完成后仍看 `ci-ok` 判断能否合并。
性能门禁和文档站点各有独立的运行结果。

## 如何测试验证

在仓库根目录用 `./xtask flow plan` 查看选测原因。只改本目录的 Markdown 时运行 `./xtask check docs`；
改动工作流 YAML 时运行 `./xtask check xtask`。混合改动用 `./xtask test changed` 覆盖两类检查。
提交前运行 `./xtask test changed origin/main --merge-base --gate`，在 PR 上核对各工作流实际执行与跳过的任务。

## 关联文档

- [CI 拓扑、job 条件与本地复现](../../docs/internals/src/devinfra/ci.md)
- [流程规划与选测](../../docs/internals/src/devinfra/flows.md) · [测试用例组织](../../docs/internals/src/devinfra/test-layout.md)
- [性能门禁与复测](../../docs/internals/src/devinfra/benchmarking.md)
- [发版流程与包验证](../../docs/internals/src/devinfra/release.md)
