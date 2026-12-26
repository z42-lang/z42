---
name: pr-delivery
description: 开工建 worktree、撰写 PR 描述、按改动范围跑 GREEN 门禁、合并前文档同步、同步 main 解冲突、squash 合并与合并后清理。触发于准备提交代码、开 PR、处理 CI/冲突或收尾合并时。
---

# PR 交付、验证、合并与清理

> 本 skill 负责单个 PR 从开工到合并清理的执行步骤。原则边界、变更分类与越界防护见
> [workflow.md](../../rules/workflow.md)；提交格式见 [commit-log.md](../../rules/commit-log.md)；
> 持续多轮迭代与合批拆分见 [continuous-iteration](../continuous-iteration/SKILL.md)。

## 1. 开工：专属 worktree 与分支

**禁止在共享主树直接修改。** 先 `git fetch origin`，基于最新 `origin/main` 建树并按本树源码重建 `xtask`（供种配方见 [开发环境](../../../internals/src/devinfra/dev-setup.md)）：

```bash
git fetch origin
git worktree add -b <branch> ../wt/<branch> origin/main
```

- 分支名：动词开头的 `kebab-case`，≤ 5 词（如 `add-agent-skills`、`fix-jit-ic-guard`）。
- **完整模式（Spec-First）**：实施前先在 draft PR 写好目标、行为场景、方案与验证计划，并记录授权依据（可用空提交承载方案）。
- **最小模式**：直接实施，验证通过后开 PR；需要 CI 定位时可提前开 draft。

## 2. 撰写 PR 描述

**同一信息只写一次。** 目标简要概括，行为细节与完成条件集中写在「行为与验收」，实现取舍集中写在「方案与边界」。

### 完整模式模板

```markdown
## 背景与目标
[当前问题及其影响，本轮要达成的结果]

## 行为与验收
- WHEN <正常条件> THEN <结果>
- WHEN <边界 / 异常条件> THEN <结果>

## 方案与边界
[关键设计决定及理由，按逻辑改动说明职责变化与审查重点]
[lang / ir：IR Mapping 与受影响的 Pipeline Steps]
[排除项、Deferred、依赖或待裁决问题按需补充]
[需要跟踪分工、依赖顺序或独立交付时，加「实施步骤」清单]

## 验证与结果
base: <main sha>
head: <最终验证提交 sha，尚未提交时待补>
- [拟新增、更新或复用的用例及对应验收场景 → 实际命令、结果与证据]
```

### 最小模式模板

沿用 **背景与目标、验证与结果** 两段，关键变更、范围及适用的文档影响并入正文。

### 写法要点

- 在原验证条目直接补结果（如「跨包读取泛型实参（解释器、JIT）→ 均通过」）；性能对比按 [perf-optimization](../perf-optimization/SKILL.md) 记录。
- 「实施步骤」按可独立推进的工作项更新进度，有先后依赖时写明顺序。
- 文件变更说明按职责或行为归组，只在有助于定位时点名文件或模块；完整路径清单由 GitHub **Files changed** 提供。

## 3. 提交前验证（按改动范围的 GREEN）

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
4. 格式 bump 与自举链变更：另按 [bootstrap-format-change](../bootstrap-format-change/SKILL.md) 执行。

## 4. 合并前收尾：文档同步、定稿与提交

1. **同步文档**：按 [doc-system.md](../../rules/doc-system.md) 过一遍三问、变更读写矩阵与合并前 doc-check 清单；根 README 维护触发见 [readme-writing.md](../../rules/readme-writing.md)。协作流程变化更新 `docs/agent/`，延后事项更新对应机制页。文档与代码同 PR 落地，不在合并后补推 main。
2. **定稿描述**：记录最终目标、实际范围、关键决策、Deferred 与验证结果，合并后作为档案。
3. **提交**：只暂存本变更路径，按 [commit-log.md](../../rules/commit-log.md) 撰写提交信息，不用 `git add -A` 混入无关文件。

## 5. 同步 main、解冲突与合并

### CI 期间的基线同步策略

- PR 的 CI 排队或运行时，保留正在验证的提交，等本轮结束后再做合并前基线检查；**不为追平 main 重新推送**（会重启检查并浪费 CI jobs）。可随时 `git fetch origin` 观察主分支。
- **需要提前更新的情形**：出现合并冲突、必须吸收已合入的上游依赖、或已知实现改动使当前测试失败 / 验证结果失效。在 PR 中记录更新原因，推送修复后验证新提交，并取消仍在运行且已被取代的检查。

### 合并前同步与合并命令

未发布分支可 rebase，已发布分支默认 merge 后普通 push，避免改写远程历史：

```bash
git fetch origin
git merge --no-edit origin/main
./xtask test changed origin/main --merge-base --gate   # 纯文档等只选中静态检查的改动用 ./xtask test changed
git push origin <branch>
gh pr ready                                            # 仅 draft 需要
gh pr merge --squash --delete-branch --match-head-commit <验证head>
```

- **自动解决冲突**：保留双方有效意图，处理文件移动、编号碰撞与可由现有规范确定的语义适配，更新调用点与测试；不整片选 ours / theirs 丢弃另一方改动。解决后提交冲突修复、重跑 GREEN、推送并跟进 CI。
- **合并前提**：远端 head 与验证提交一致，所需 CI / 审查已通过；base、代码或产物前提变化使验证失效时重跑；最新 main 未变化且同一最终内容已通过按改动范围的 GREEN 时无需重复执行。合并前确认 main 未前进，不绕过分支保护。
- **squash 正文**：写 ≤ 10 行 Why / What 与关键决策，完整记录留 PR。

## 6. 多 PR 并行与合并顺序

- 先按 [continuous-iteration](../continuous-iteration/SKILL.md) 确认合批与拆分边界，再并行推进各条 PR。
- **先就绪先合，不预先排队。** 文本冲突在同步 main 时解决，语义耦合靠同步后按改动范围的 GREEN 验证；深度耦合的 PR 在描述中标明依赖，不能靠文件不重叠判断互不影响。
- 改动影响编译产物时，合并前至少一轮冷验证，避免热缓存掩盖错误。
- 测试工具若要拿新 runner 检查旧 base，所需源码修复须独立先合，避免本地新树全绿而旧 base 无法执行。
- 全局唯一编号按合并顺序让号：先入 main 者保留，后者更新登记与引用。诊断码见 [错误码全表](../../../reference/src/appendix/error-codes.md)；`diagcodes` 检查不替代同步 main 与重跑 GREEN。

## 7. 合并后清理（必做，默认授权）

确认 PR 已合并后，**先存后删、按归属清理**：必要决策与证据须在合并前写入 PR 或长期文档；只删确认属于本轮且无使用者的文件（含 worktree 外的临时脚本、补丁、日志、原始数据与构建产物），不误删未提交改动、他人文件或共用种子 / 缓存，不用强制删除掩盖遗漏。

```bash
git worktree remove <worktree-path>      # 有未提交改动时会拒绝——先确认没漏东西
git branch -d <branch>                   # 本地分支
git push origin --delete <branch>        # 远程分支（用 --delete-branch 合并时已删）
```

清理完成后简报清理结果与保留项。
