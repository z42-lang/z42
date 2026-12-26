# docs/agent/ — AI 协作规范与技能

本页按任务和子系统分流。协作边界归 rules，多步任务归 skills，机制和命令配方查三本书。

**每次会话先读**：本文件 · [workflow.md](rules/workflow.md)（流程主线与边界）· [philosophy.md](rules/philosophy.md)（判断准则）。
动任何文档（README / 书页 / 本目录）之前先读 [doc-system.md](rules/doc-system.md)（文档规则）；具体任务流程按下方 **Skills** 按需加载。

## 开工：先找 README 和书

分析 / 审查仓库前先同步最新版本并记录基线，见 [workflow 阶段 0](rules/workflow.md#阶段-0意图识别)。

**读代码前，先按这个顺序找资料**——README 是入口，书是细节，别从源码盲搜：

1. **定位目录**：查下表，或根 [README](../../README.md#repository-structure) 的 Repository Structure。
2. **读目录 README（必须）**：「功能索引」找入口，「如何测试验证」拿验证命令；读某目录的代码前必须先读它的 README
   （如果存在），再决定读哪些文件。
3. **进书**：要理解机制、决策、在哪改 → internals 对应页；要确认对外行为（语法、API、CLI、诊断）→ reference 对应页。
   标准库的 reference 页由源码生成，读之前先 `xtask build docs`（见[文档地图](../README.md)）。
4. **定位符号优先用 [`z42 doc`](../reference/src/toolchain/cli-z42.md)**，需要全文 / 路径搜索时用 `rg`；
   构建 / 测试 / 调试命令 → [开发基础设施](../internals/src/devinfra/README.md)。

某目录 README 的「关联文档」链得不对，修正它属于本次的文档同步。

| 要动什么 | 目录 README | internals | reference | 规则 |
|---|---|---|---|---|
| 编译器 z42c | [src/compiler](../../src/compiler/README.md) → 子包 README | [编译器](../internals/src/compiler/README.md) | [语言](../reference/src/language/README.md) | [code-organization](rules/code-organization.md) · [bootstrap-and-formats](rules/bootstrap-and-formats.md) |
| 产物格式 zbc / zpkg / IR | [src/compiler/z42.package](../../src/compiler/z42.package/README.md) | [产物格式](../internals/src/formats/README.md) | — | [bootstrap-and-formats](rules/bootstrap-and-formats.md) |
| 虚拟机 z42vm | [src/runtime](../../src/runtime/README.md) | [运行时](../internals/src/runtime/README.md) | [嵌入](../reference/src/embedding/README.md) | [runtime-rust](rules/runtime-rust.md) |
| 标准库 | [src/libraries](../../src/libraries/README.md) → 包 README | [标准库](../internals/src/stdlib/README.md) | [标准库](../reference/src/stdlib/README.md) | [code-organization](rules/code-organization.md) · [bootstrap-and-formats](rules/bootstrap-and-formats.md) |
| 工具链 z42 / z42b | [src/toolchain](../../src/toolchain/README.md) | [工具链](../internals/src/toolchain/README.md) | [工具链](../reference/src/toolchain/README.md) | [code-organization](rules/code-organization.md) |
| 测试用例 | [src/tests](../../src/tests/README.md) | [测试体系](../internals/src/testing/README.md) | [测试](../reference/src/testing.md) | [workflow 测试要求](rules/workflow.md#测试要求必须遵守) |
| 构建脚本 / CI / xtask | [scripts](../../scripts/README.md) | [开发基础设施](../internals/src/devinfra/README.md) | — | [code-organization](rules/code-organization.md) · [bootstrap-and-formats](rules/bootstrap-and-formats.md) |
| 文档 | [docs](../README.md) | — | — | [doc-system](rules/doc-system.md) · [book-writing](rules/book-writing.md) · [readme-writing](rules/readme-writing.md) |

跨语言的坑（加载顺序、id 作用域）不分子系统，写任何代码前扫一眼 [common-pitfalls](rules/common-pitfalls.md)。

---

## Skills（按任务触发加载）

只加载当前步骤需要的技能。可组合使用，例如排查性能回退先复现，再按性能流程测量。只读分析停在证据与建议。

| Skill | 什么时候加载 |
|---|---|
| [language-feature](skills/language-feature/SKILL.md) | 设计、实现或调整语言语法和语义，核对编译器、运行时、测试与文档影响 |
| [bug-investigation](skills/bug-investigation/SKILL.md) | 复现缺陷、定位首个偏离契约的阶段、验证根因修复 |
| [pr-delivery](skills/pr-delivery/SKILL.md) | 开工建 worktree、撰写 PR 描述、跑按改动范围的 GREEN、合并前收尾、同步 main / 解冲突、squash 合并与清理 |
| [continuous-iteration](skills/continuous-iteration/SKILL.md) | User 要求持续迭代 / 批量授权推进、多 PR 合批与拆分、中断交接或说「继续」/「暂停」时 |
| [perf-optimization](skills/perf-optimization/SKILL.md) | 执行编译器 / VM 性能优化、同 runner A/B 基准测量、排查结果偏离预期与填写 PR 性能表 |
| [bootstrap-format-change](skills/bootstrap-format-change/SKILL.md) | 改动自举构建链 / 种子兜底、让仓内源码使用新语法/清单键/API（`support → use`）、或改 `.zbc`/`.zpkg` wire 格式 |
| [learn-chapter](skills/learn-chapter/SKILL.md) | 新增或修改 `docs/learn/` 学习手册章节、配套 `examples/` 工程、`ANCHOR` include 与 `.console` 会话脚本 |

提交与 PR 标题按[提交规范](rules/commit-log.md)编写。规则冲突按[判断准则](rules/philosophy.md#规范冲突检测必须遵守)处理。

## 工具入口

Codex 和 Claude Code 分别通过 `.agents/skills` 与 `.claude/skills` 目录链接读取同一份技能。
工具不跟随符号链接或检出环境未启用符号链接时，从根 [AGENTS.md](../../AGENTS.md) 进入本表。
相对路径按 `docs/agent/skills/<name>/SKILL.md` 的实际位置解析。执行权限以当前工具环境为准。
