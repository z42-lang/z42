# docs/

z42 项目文档总入口：这里有哪些文档、各自给谁看、想做什么该读哪份。

## 结构

```
docs/
├── book/           站点门户      GitHub Pages 根分流索引（仅 1 页，不是一本书）
├── learn/          学习手册      用 z42 写程序的人（学）
├── reference/      语言参考      用 z42 写程序的人（查）
├── internals/      实现内幕      改 z42 本身的人
├── agent/          AI 协作规范   给大模型的工作流程与约束
└── <主题>.md       临时迭代底稿（迭代完删除）

src/**/README.md    目录说明      这个目录有什么、怎么用、怎么测、深入读哪页
README.md           仓库门面      定位 + 上手 + 分流
AGENTS.md           AI 协作入口   跨工具薄指针 → docs/agent/
```

## 三本书

| 书 | 给谁 | 回答什么 | 在线 |
|---|---|---|---|
| [`learn/`](learn) | 用 z42 写程序的人（**学**）：按顺序读一遍就会用 | 怎么上手做成一件事 | <https://z42-lang.github.io/z42/learn/> |
| [`reference/`](reference) | 用 z42 写程序的人（**查**）：不读实现也能用对 | 规则是什么、有哪些、怎么写 | <https://z42-lang.github.io/z42/reference/> |
| [`internals/`](internals) | 改 z42 本身的人：要动这块代码才需要读 | 怎么实现的、为什么这样、在哪改。构建、选测和发布从[开发基础设施](internals/src/devinfra/README.md)进入 | <https://z42-lang.github.io/z42/internals/> |

三本书各是一个 mdBook，同站发布；[`book/`](book) 仅作为站点根分流门户页，不放正文。
本地预览先安装 mdBook。门户、learn 和 internals 可在各自目录运行 `mdbook serve --open`。
reference 在仓库根执行 `xtask build docs`，再运行 `mdbook serve artifacts/intermediate/xtask/docs/reference --open`。
修改手写页或标准库注释后重新运行生成命令。类型导航、包概览和 API 页只在构建副本中生成。
本地校验：`xtask check docs`（链接、分层边界、摘要孤页、诊断码、布局与 scripts 源码树）；改了 `learn` / `examples` 追加 `xtask test docs examples`；改了 stdlib 注释追加 `xtask check doc-lints`。
用 `xtask build docs book` 构建发布站点，并核对生成页面里的站内链接与锚点。
门户与 internals 在独立的临时副本中安装 Mermaid，构建期间也不会改写源码目录中的配置和脚本。

语种：`learn` / `reference` 中文先行，内容稳定后出英文版（另一套 SUMMARY，共用 `examples/`）；
`internals` 只有中文。关键术语一律保留英文原词。

## 配套（不是书）

| 位置 | 是什么 |
|---|---|
| [`agent/`](agent/README.md) | AI 协作规范：大模型（及与之协作的人）干活的流程、判据与约束。系统知识不在这里 |
| [`internals/src/features.md`](internals/src/features.md) | 语言特性决策台账（决策 + 状态） |
| 各 `src/**/README.md` | 目录说明：这个目录有什么、怎么用、怎么测，深入去 internals 哪一页 |
| 根 [`README.md`](../README.md) | 仓库门面与分流 |
