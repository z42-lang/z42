# docs/agent/ — AI 协作规范

给大模型（及与之协作的人）的**工作流程、判据与约束**，与具体 AI 工具无关：Claude Code、Codex、Cursor、Gemini 等
都从这里读同一份规范。这里只有规范；系统知识在三本书，目录说明在各级 README——下面「开工」一节告诉你怎么找到它们。

> z42 是一门融合 C#、Rust、Python 优点的系统编程语言：编译器 z42c 用 z42 自举（`src/compiler`，编译为 zpkg），
> 虚拟机用 Rust（Interpreter / JIT，规划 AOT）。当前迭代的范围与进度记在对应 PR。

**每次会话先读**：本文件 · [workflow.md](rules/workflow.md)（流程主线）· [philosophy.md](rules/philosophy.md)（判断准则）。
动任何文档（README / 书页 / 本目录）之前先读 [doc-system.md](rules/doc-system.md)（文档规则）；其余按下方索引「什么时候读」进。

规范去重与冲突处理见 [philosophy.md](rules/philosophy.md#规范冲突检测必须遵守)。

---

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

## 规范索引

### 推进一次变更时

| 文件 | 管什么 |
|------|--------|
| [workflow.md](rules/workflow.md) | 流程主线（以 PR 为单位）：隔离铁律、阶段 0–6、Spec-First、PR 描述、批量授权、持续迭代与发起 PR、自动解决冲突、按改动范围的 GREEN、越界防护、测试要求 |
| [commit-log.md](rules/commit-log.md) | 提交信息格式 `type(scope): 描述`、scope 子系统表、页脚 |
| [philosophy.md](rules/philosophy.md) | 做选择时的判准：最终方案优先 / 根因修复 / 不做兼容 / 设计完整性 / 工具链委派与 Cargo 原生产物优先 / 规范冲突检测 / 事实校正 / 延后管理 |

### 写文档时

| 文件 | 管什么 |
|------|--------|
| [doc-system.md](rules/doc-system.md) | 内容归属速查矩阵（README / 书 / agent）、链接方向、变更读写矩阵、三道门、防漂移 |
| [book-writing.md](rules/book-writing.md) | 三本书的页型与写法：页头、机制页骨架、图表、检索；`learn` 的章节写法与 `examples/` 会话脚本 |
| [readme-writing.md](rules/readme-writing.md) | 根 README 与目录 README 的**适用层级与六段模板（唯一 SoT）** |

### 写代码时

| 文件 | 管什么 |
|------|--------|
| [code-organization.md](rules/code-organization.md) | z42 代码与组织规范：文件/函数规模门禁与 `partial` 拆分；编译器、标准库、工具链与 `xtask` 子系统红线 |
| [runtime-rust.md](rules/runtime-rust.md) | Rust VM 约定：模块/组件边界、公开面与文件命名、错误处理、测试组织、原生代码与 GC、执行模式、依赖引入 |
| [common-pitfalls.md](rules/common-pitfalls.md) | 跨语言共同陷阱：加载顺序非确定性、id 作用域 |

### 碰自举链 / 改格式时

| 文件 | 管什么 |
|------|--------|
| [bootstrap-and-formats.md](rules/bootstrap-and-formats.md) | 种子替代、support / use 的 nightly 边界、冷启动自举校验、`.zbc` / `.zpkg` 格式 bump 纪律与编译器缓存身份 |

## 各 AI 工具的入口

规范只在本目录维护；根 [`AGENTS.md`](../../AGENTS.md) 负责入口与提交流程速查，各工具的入口配置指向它。
工具能力、记忆位置与执行权限以当前工具环境为准，仓库规范不替代工具权限设置。
