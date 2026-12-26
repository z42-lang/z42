# z42 — AI 协作入口（AGENTS.md）

本仓库的 AI 协作规范（`rules/`）与按任务触发的执行流程（`skills/`）统一在 [docs/agent/](docs/agent/README.md) 维护，
与具体工具无关。**本文件只做入口指针**——要改规范或技能，改 `docs/agent/`。

## 每次会话必读

- [docs/agent/README.md](docs/agent/README.md) — 开工导航、Skills 与 Rules 总索引
- [docs/agent/rules/workflow.md](docs/agent/rules/workflow.md) — 流程主线（阶段 0–6、变更分类、越界防护、测试要求）
- [docs/agent/rules/philosophy.md](docs/agent/rules/philosophy.md) — 判断准则（最终方案优先、根因修复、不留兼容、三层委派）

动任何文档之前先读 [docs/agent/rules/doc-system.md](docs/agent/rules/doc-system.md)。

## 常用 Skills（按任务加载）

- **建树、验证、合并与清理**：[pr-delivery](docs/agent/skills/pr-delivery/SKILL.md)（按改动范围跑 `xtask test changed`，CI 期间不追平 main，冲突自动解决，全绿后直接 squash 合并并清理）
- **持续迭代、合批与「继续」恢复**：[continuous-iteration](docs/agent/skills/continuous-iteration/SKILL.md)（已授权目标内持续推进 PR，不逐轮索要「继续」；中断时本地 memory 交接，不入库）
- **性能优化与 A/B 基准**：[perf-optimization](docs/agent/skills/perf-optimization/SKILL.md)（运行时性能优先，分报编译/运行耗时，带 bench 与同 runner A/B 数据进 PR，不进源码注释）
- **自举链与格式 bump**：[bootstrap-format-change](docs/agent/skills/bootstrap-format-change/SKILL.md)（种子替代、`support → use` 分步、自举边界校验、`.zbc`/`.zpkg` strict-pin bump）
- **学习手册与 `examples/`**：[learn-chapter](docs/agent/skills/learn-chapter/SKILL.md)（`ANCHOR` include、`.console` 会话门禁与 `--bless` 校验）
