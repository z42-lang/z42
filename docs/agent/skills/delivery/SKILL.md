---
name: delivery
description: 交付单次变更或持续迭代，处理批量授权、继续与暂停、PR 合批拆分、建树、选测、CI、冲突、合并与清理。
---

# 变更交付与持续迭代

## 1. 确定目标与执行模式

收到暂停指令时直接转第 8 节。其他任务按[工作流](../../rules/workflow.md)同步基线并确认授权，检查同范围在制 PR（含草稿）。只要求分析时交付证据与建议，停在建树之前。

| 入口 | 下一步 |
|---|---|
| 单次变更 | 确认本轮验收条件，按第 2 节判断能否并入已有 PR |
| 批量授权 | 记录清单、依赖和授权依据。固定清单只覆盖该组，按依赖顺序交付 |
| 持续迭代 | 记录目标、范围与结束条件，从实现、测试和已有 PR 中选有证据且可验证的缺口 |
| 继续 | 核对本地 memory、当前 PR 的方案、验证状态和最新 main。简报状态和首个可执行项，从相应步骤恢复。无在制 PR 时按已授权目标选题 |
| 暂停 | 优先于其他步骤，立即停止自动推进，按第 8 节交接 |

只接续本任务拥有的 PR。每轮独立满足授权、测试与文档要求，已授权范围内的实施、提交、推送、开 PR、合并与清理无需重复确认。等 CI 时可推进无依赖项。

## 2. PR 合批与拆分

同一主题下能一起审查和验收的小改动，默认合在同一个 PR，复用同一组 CI jobs，减少 runner 占用。按共同的验收目标确定边界（例如数组不变性涉及编译器、运行时、反射和回归测试时，在同一 PR 交付；同一已授权迭代里的小范围修复、内部整理和文档补充能一起审查与验证时也可合批）。

- **合入已有 PR**：开新 PR 前检查当前任务已有的 PR；同一规则的新增修复优先补入已有 PR。已拆成多条时，先确认保留的 PR 包含全部应交付的改动和回归用例，再关闭多余 PR 并取消被取代提交仍在运行的 CI。
- **独立拆 PR**：有独立兼容性风险，或需要分阶段发布、单独审批、独立回滚的改动单独开 PR。完整模式仍按 Spec-First 记录本批方案与验证计划。
- **提交与重验**：实施提交按可审查的改动组织，便于合并前移出单项；移出未就绪项后，对新的组合重新取计划并验证，保留各项适用的回归或性能证据。

### 多 PR 并行与合并顺序

- **先就绪先合，不预先排队。** 文本冲突在同步 main 时解决，语义耦合靠同步后按改动范围的 GREEN 验证；深度耦合的 PR 在描述中标明依赖，不能靠文件不重叠判断互不影响。
- 改动影响编译产物时，合并前至少一轮冷验证，避免热缓存掩盖错误。
- 测试工具若要拿新 runner 检查旧 base，所需源码修复须独立先合，避免本地新树全绿而旧 base 无法执行。
- 全局唯一编号按合并顺序让号：先入 main 者保留，后者更新登记与引用。诊断码见 [错误码全表](../../../reference/src/appendix/error-codes.md)；`diagcodes` 检查不替代同步 main 与重跑 GREEN。

## 3. 开工：专属 worktree 与分支

**禁止在共享主树直接修改。** 先 `git fetch origin`，基于最新 `origin/main` 建树并按本树源码重建 `xtask`（供种配方见 [开发环境](../../../internals/src/devinfra/dev-setup.md)）：

```bash
git fetch origin
git worktree add -b <branch> ../wt/<branch> origin/main
```

- 分支名：动词开头的 `kebab-case`，≤ 5 词（如 `add-agent-skills`、`fix-jit-ic-guard`）。
- **完整模式（Spec-First）**：实施前先在 draft PR 写好目标、行为场景、方案与验证计划，并记录授权依据（可用空提交承载方案）。
- **最小模式**：直接实施，验证通过后开 PR；需要 CI 定位时可提前开 draft。

## 4. 实施与维护 PR 描述

**同一信息只写一次。** 目标简要概括，行为细节与完成条件集中写在「行为与验收」，实现取舍集中写在「方案与边界」。

按变更分类选择[完整或最小模式模板](references/pr-template.md)，在同一份描述中更新进度。

- 在原验证条目直接补结果（如「跨包读取泛型实参（解释器、JIT）→ 均通过」）；性能对比按 [investigation](../investigation/SKILL.md) 记录。
- 「实施步骤」按可独立推进的工作项更新进度，有先后依赖时写明顺序。
- 文件变更说明按职责或行为归组，只在有助于定位时点名文件或模块；完整路径清单由 GitHub **Files changed** 提供。

按实际结果汇报进展，范围内的调整更新到原 PR。验证前按[文档规则](../../rules/doc-system.md)过三问和变更矩阵，同步代码与文档。

## 5. 提交前验证（按改动范围的 GREEN）

本地与 CI 共用同一个规划器（命令细节与「改了 X 该验什么」见 [怎么跑测试](../../../internals/src/devinfra/testing.md)）：

- **开发中**：`./xtask test changed` 跑计划选中的窄命令及 GREEN 之外的义务（`test runtime`、`package sdk --verify`、`bench` 等）；最后一次相关改动后跑过即可，不因提交重跑。
- **提交 / 合并前**：`./xtask test changed origin/main --merge-base --gate` 合并执行本地命令与按改动范围的 GREEN（仅选中静态检查的改动跑 `./xtask test changed` 即可）。
- 发行版 / 跨平台 / 嵌入接口变更追加 `./xtask package sdk --verify`。
- 任一必跑项失败都不得标 ready 或合并；「验证与结果」写明验证命令与跳过的 stage。
- 发现某类改动的消费者未被规划器选中时，当轮补跑并在同一 PR 修复规划配置。
- 草稿 PR 可推送明确标为未完成的过程提交，用于 CI 定位和协作。

### 完整 `./xtask test` 的 4 种触发情形

1. 改动影响编译产物（编译器 / 清单解析 / 发现规则）：合并前清掉热产物冷跑一轮（见 [怎么跑测试](../../../internals/src/devinfra/testing.md)）。
2. 改了门禁与选测自身：`scripts/src/test/gate*.z42`、`scripts/src/test/changed*.z42`、`scripts/flows.toml`、`scripts/src/flow/`。
3. 规划器回退全量（未识别路径、读不到 base）：此时 `test changed --gate` 本身就是全量，不手工缩窄。
4. 格式 bump 与自举链变更：另按 [compiler-development](../compiler-development/SKILL.md) 执行。

## 6. 提交与 CI

1. **复核文档**：按合并前 doc-check 清单复核，根 README 维护触发见 [readme-writing.md](../../rules/readme-writing.md)。如需补改，回到第 5 节重验。
2. **定稿描述**：记录最终目标、实际范围、关键决策、Deferred 与验证结果，合并后作为档案。
3. **提交**：只暂存本变更路径，按 [commit-log.md](../../rules/commit-log.md) 撰写提交信息，不用 `git add -A` 混入无关文件。

### CI 期间的基线同步策略

- PR 的 CI 排队或运行时，保留正在验证的提交，等本轮结束后再做合并前基线检查；**不为追平 main 重新推送**（会重启检查并浪费 CI jobs）。可随时 `git fetch origin` 观察主分支。
- **需要提前更新的情形**：出现合并冲突、必须吸收已合入的上游依赖、或已知实现改动使当前测试失败 / 验证结果失效。在 PR 中记录更新原因，推送修复后验证新提交，并取消仍在运行且已被取代的检查。

## 7. 同步 main、合并与清理

未发布分支可 rebase，已发布分支默认 merge 后普通 push，避免改写远程历史：

```bash
git fetch origin
git merge --no-edit origin/main
./xtask test changed origin/main --merge-base --gate   # 纯文档等只选中静态检查的改动用 ./xtask test changed
git push origin <branch>
gh pr ready                                            # 仅 draft 需要
# 确认远端 head、所需 CI 和审查均满足下方合并前提后再执行
gh pr merge --squash --delete-branch --match-head-commit <验证head>
```

- **自动解决冲突**：保留双方有效意图，处理文件移动、编号碰撞与可由现有规范确定的语义适配，更新调用点与测试；不整片选 ours / theirs 丢弃另一方改动。解决后提交冲突修复、重跑 GREEN、推送并跟进 CI。
- **合并前提**：远端 head 与验证提交一致，所需 CI / 审查已通过；base、代码或产物前提变化使验证失效时重跑；最新 main 未变化且同一最终内容已通过按改动范围的 GREEN 时无需重复执行。合并前确认 main 未前进，不绕过分支保护。
- **squash 正文**：写 ≤ 10 行 Why / What 与关键决策，完整记录留 PR。

### 合并后清理

确认 PR 已合并后，**先存后删、按归属清理**：必要决策与证据须在合并前写入 PR 或长期文档；只删确认属于本轮且无使用者的文件（含 worktree 外的临时脚本、补丁、日志、原始数据与构建产物），不误删未提交改动、他人文件或共用种子 / 缓存，不用强制删除掩盖遗漏。

```bash
git worktree remove <worktree-path>      # 有未提交改动时会拒绝——先确认没漏东西
git branch -d <branch>                   # 本地分支
git push origin --delete <branch>        # 远程分支（用 --delete-branch 合并时已删）
```

清理完成后简报清理结果与保留项。

## 8. 继续或交接

- 单次交付完成后汇报结果。批量或持续任务仍有可执行项时直接回到第 1 节，不逐轮索要「继续」。
- 目标完成或没有有价值的可执行项时说明依据。遇未授权取舍按[越界防护](../../rules/workflow.md#越界防护)处理，继续不依赖该决策的工作。
- 仅需中断时保存本地 memory，不入库。记录目标与授权依据、已合入 PR 和决策、当前 PR 与阻塞、工作树及种子位置、验证方法、下一步和简短续推口令。
