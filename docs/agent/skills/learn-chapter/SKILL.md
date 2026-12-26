---
name: learn-chapter
description: 编写或修改 docs/learn/ 学习手册章节与配套 examples/ 工程、ANCHOR 锚点 include 及 .console 会话脚本。触发于改动学习手册或 examples/ 时。
---

# 编写 learn 学习手册章节与示例

> 本 skill 负责 `docs/learn/` 与 `examples/` 的章节写法、include 门禁与校验同步。
> 三本书通用归属与链接方向见 [doc-system.md](../../rules/doc-system.md)；
> 会话脚本语法、沙箱重放与 `--bless` 机制见 [学习手册示例与会话脚本](../../../internals/src/devinfra/learn-examples.md)。

## 1. 章节组织与读者视角

- 一章一页，路径 `docs/learn/src/<part>/<chapter>.md`。未写章节登记在 [OUTLINE.md](../../../learn/OUTLINE.md)，可发布后挂入 `docs/learn/src/SUMMARY.md`。
- 围绕单一学习目标，按「目标 → 前置条件 → 动手步骤 → 预期结果 → 关键现象的解释 → 小结与下一步」组织。
- 首次术语加粗并解释；与 C# 不同的地方用引用块说明。
- 只讲本章所需的规则，完整契约链接 `reference`（用绝对站点 URL）；**不展开编译器或 VM 实现，正文禁止任何指向 `internals/` 的链接**。
- 通用阅读约定只写在 `getting-started/how-to-read.md`，各章不重复「代码在哪、输出怎么读」；具体片段仍须说明所属文件与运行方式。

## 2. 示例出处与输出写法

两种出处写法：

1. **手把手章节**：在正文点名新建 / 修改的文件，再 include 整文件，章尾链接示例目录。
2. **片段章节**：在 `z42` 块首写完整仓库路径注释，再 include 对应锚点：

````markdown
```z42
// examples/<part>/<chapter>/<file>.z42
{{#include ../../../../examples/<part>/<chapter>/<file>.z42:code}}
```
````

- 出处注释与 include 必须同指一个文件；同文件的后续片段也各自标注。
- `console` 块由命令行说明执行对象，不额外加出处注释。
- 报错示例同时展示触发错误的源码；多个片段的输出按会话锚点拆分，不能把整程序输出贴给单个片段。

## 3. include 与会话门禁（B2–B9）

`z42` 示例与可重放的终端命令 / 输出来自 `examples/`，由 `xtask test docs examples` 校验：

- **B6**：`z42` / `console` 块正文只放一条 include；`z42` 块可在前面加上述出处注释。
- 不可运行示意用 `text`，必要时少量使用 `z42,ignore`；安装、`curl`、编辑器等无法在会话沙箱运行的命令用 `sh` / `powershell`，示意输出用 `text`。
- **B2 / B3**：片段引用 `// ANCHOR: name` / `// ANCHOR_END: name`，不用行号。
- **B4**：有锚点的源文件不整文件 include。
- **B5**：页面只能 include `examples/<part>/<chapter>/` 下的内容；跨章节的独立示例各自维护。
- **B7 / B8 / B9**：章节目录与示例目录对应（B9）；每个工程至少被一个会话脚本覆盖（B8）；每个脚本至少被一页 include（B7）。

```text
examples/<part>/<chapter>/
  <project>/
    z42.toml
    src/Main.z42
    run.console
  <scene>/<scene>.console
```

- 工程会话的沙箱是工程副本；演示 `z42 new` 等创建操作的会话放在空 `scene` 目录。
- `examples/` 只放手册配套内容，语言 / 库的覆盖写进测试；源码不加重复页面说明的「本文件演示了」头注释。

## 4. 校验与导航同步清单

1. 运行 `./xtask test docs examples <ch>` 校验本章示例与会话脚本。
2. 需要更新期望输出时用 `--bless`，**事后人工审 diff**，尽量少用通配符，只匹配确实会变的部分，不能把不稳定输出直接固化。
3. 同步 `docs/learn/src/SUMMARY.md`、[OUTLINE.md](../../../learn/OUTLINE.md) 与 `examples/README.md`。
4. 运行 `./xtask check docs` 确认全仓链接、分层边界与导航全绿。
