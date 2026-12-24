# z42 — AI 协作入口（AGENTS.md）

本仓库的 AI 协作规范与具体工具无关，统一在 [docs/agent/](docs/agent/README.md) 维护。
**本文件只做引用，外加一份提交流程速查**——要改规范，改 `docs/agent/`。

**每次会话先读**（完整清单与「什么时候读什么」见 [docs/agent/README.md](docs/agent/README.md)）：

- [docs/agent/README.md](docs/agent/README.md) — 规范索引与开工导航
- [docs/agent/rules/workflow.md](docs/agent/rules/workflow.md) — 流程主线（阶段 0–6、按改动范围的 GREEN、并行与合并顺序）
- [docs/agent/rules/philosophy.md](docs/agent/rules/philosophy.md) — 判断准则（最终方案优先、根因修复、不留兼容）

**动任何文档之前读** [docs/agent/rules/doc-system.md](docs/agent/rules/doc-system.md) — 文档归属矩阵、变更读写矩阵、三道门（`xtask check docs`）与防漂移。

## 提交流程速查

完整规则见 [workflow.md](docs/agent/rules/workflow.md)；本节只列触发条件 + 一行结论：

1. **按 CI 状态安排基线更新**：CI 运行期间不为追平 main 重新推送；冲突、须吸收上游依赖或验证已失效时才更新
   （见 [CI 期间的基线同步](docs/agent/rules/workflow.md#ci-期间的基线同步)）。
2. **PR 冲突自动解决**：保留双方有效意图、适配调用点与测试、重新验证并推送；仅未授权的设计取舍需要裁决
   （workflow.md 阶段 6）。
3. **验证按改动选范围，不默认全量**：开发中 `xtask test changed`，提交前 `xtask test changed origin/main --merge-base --gate`；
   完整 `xtask test` 只用于冷验证、改门禁自身等情况（见 [workflow.md 阶段 5](docs/agent/rules/workflow.md#阶段-5验证verify)）。
4. **没问题自动合并并清理**：并入最新 main 后按改动范围的 GREEN 全绿，即 squash 合并并清理本轮临时工作文件、
   分支与 worktree，无需等 User 确认（范围与保护条件见 workflow.md 阶段 6 第 5 步）。
5. **实现功能 / 修复 bug 必须带测试用例**：无测试 = 未完成（要求表见 workflow.md「测试要求」）。
6. **性能变更必须带性能用例和前后数据**：编译器优化[优先改善生成程序的运行时性能](docs/agent/rules/philosophy.md#编译器优化优先改善生成程序的运行时性能)，
   有实测收益时可接受合理的小幅编译开销，分开报告两者。被优化的路径要有 bench 覆盖，且 PR 描述记录优化前后的
   数据（同 runner A/B 均值与结论），防回归（判红规则见
   [性能基准与回归门禁](docs/internals/src/devinfra/benchmarking.md)）。
7. **迭代记录不进源码注释**：profile 数据、测量日期、热点归因这类一次性过程证据写进 PR 描述；
   源码注释只写代码自表达不了的不变量 / 约束（判据见 workflow.md「核心模型」）。
8. **持续迭代、持续发起 PR**：在 User 指定目标内逐轮实施、验证、开 PR、跟进至合并，再推进下一轮；
   不为每个 PR 重复索要「继续」（见 [持续迭代](docs/agent/rules/workflow.md#持续迭代与持续发起-pr)）。
9. **结果偏离预期就继续排查**：即使门禁通过，正确性或性能未达目标也要查明原因，修复相关实现问题并用原场景复验（见[验证结果与预期不符](docs/agent/rules/workflow.md#验证结果与预期不符)）。

## 跨会话记忆（memory）

不入库，放哪由所用工具的自带机制决定（本地家目录、不进仓库）。续推口令怎么写、写透到什么程度，
见 workflow.md 阶段 6 第 6 步；已授权工作直接继续，只在需要中断时交接。
