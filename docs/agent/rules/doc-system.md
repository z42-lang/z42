# 文档体系规范

> **文档地图**（有哪些文档、三本书各给谁看、在线地址、语种）见 [docs/README.md](../../README.md)，本文件不复述。
> 本文件只管**写文档时的规则**：内容放哪、链接怎么连、改代码要补什么文档、合并前查什么。

---

## 一、内容归属

### 1.1 三层：README / 书 / agent

| 层 | 给谁 | 放什么 | 不放什么 |
|---|---|---|---|
| **README**（根 / `docs/` / 仓库目录） | 人与 AI 的**入口** | 这里有什么、怎么用、怎么测、深入读哪页（分流导航） | 实质内容：原理、机制、完整规则 |
| **三本书** | 需要细节的人与 AI | 系统知识：语言规则（reference）、机制与决策、**操作清单与配方**（internals） | 行为约束（那是 agent 的） |
| **`docs/agent/`** | 大模型 | **规范（`rules/`）与按任务触发的执行流程（`skills/`）**；以及开工时去哪找 README 与书 | 系统知识；`internals` 命令配方副本；机制细节、事故案例与实测数据 |

判据一句话：**「什么情况下必须 / 禁止怎么做」是规范，归 `agent/rules/`；「按任务触发的多步协作流程 / 模板」归 `agent/skills/`；「这件事具体怎么做、为什么这样」是知识或操作配方，
归书；「这里有什么、去哪看」是入口，归 README。**

#### 内容归属速查矩阵（唯一权威落点 SoT）

| 内容类别 | 唯一权威落点（SoT） | 允许放摘要 / 链接的位置 | 严禁放入的位置 |
|---|---|---|---|
| 项目定位、核心卖点、极速上手、总分流 | 根 `README.md` | `docs/book/src/README.md`（仅三书分流） | 目录 README、`docs/agent/` |
| 仓库内文档总地图 | `docs/README.md` | 根 `README.md`、`docs/agent/README.md` | `doc-system.md`（不复述地图） |
| 零基础入门、动手任务、可重放终端会话 | `docs/learn/src/` + `examples/` | 根 `README.md` | `reference`、目录 README |
| 语法规则、类型/语义契约、不支持项 | `docs/reference/src/language/` | `learn`（只讲本章子集，余者链 reference） | `internals`（不重复用户规则）、目录 README |
| 标准库公开 API（签名、参数、异常、示例） | 源码 `///` / `//!` → `xtask build docs` 生成至 `artifacts/intermediate/xtask/docs/reference/src/stdlib/` | 包目录 `README.md`（仅核心文件与入口，链 reference） | 包目录 `README.md` 手写完整 API 教程 |
| 用户 CLI、`z42.toml`、运行时旋钮清单、C ABI、错误码全表 | `docs/reference/src/{toolchain,embedding,appendix}/` | `learn`、`internals`（链 reference，只写实现） | 目录 README、`docs/agent/` |
| 设计哲学与语言特性取舍 | `docs/internals/src/philosophy.md`、`features.md` | 根 `README.md`（对外摘要） | `reference`、`docs/agent/` |
| 编译器/VM/GC/JIT/工具链机制与 `.zbc`/`.zpkg`/IR 规格 | `docs/internals/src/{compiler,runtime,formats,stdlib,toolchain}/` | 目录 `README.md`（`## 关联文档` 链入） | **`docs/agent/`**、`reference`、`learn` |
| 开发环境、xtask、构建/测试门禁、CI、发版、基准配方 | `docs/internals/src/devinfra/` | 根 `README.md`（速启）、`scripts/README.md`（命令定位） | `docs/agent/rules/workflow.md`（只留触发与判据） |
| 目录职责、核心文件、入口符号、本地验证命令 | 该目录 `README.md`（模板见 [readme-writing.md](readme-writing.md)） | `docs/agent/README.md`（开工导航表） | `internals`（不在书页维护逐文件清单） |
| AI 与贡献者流程、提交规范、越界边界、MUST / MUST NOT 红线、任务 SOP | `docs/agent/rules/*.md` 与 `docs/agent/skills/*/SKILL.md`（入口 `AGENTS.md` + `docs/agent/README.md`） | 根 `README.md`、`docs/README.md`（仅总分流） | 三本书、`book.toml`、目录 README、源码注释 |
| 一次性分析、profile 数据、事故回放、迁移过程 | PR 描述与 git 历史（或 `docs/<主题>.md` 临时底稿，迭代完即删） | 无 | 三本书、README、源码注释 |

### 1.2 三本书之间

| | `learn` | `reference` | `internals` |
|---|---|---|---|
| **判据** | 按学习顺序读一遍就会用 | **不读实现也能用对** | **要动这块代码才需要读** |
| **组织** | 线性，后一章只依赖前面讲过的 | 按主题，可跳读，规则完整 | 按子系统，按机制 |
| **页型** | 章 | 参考页为主 + 概览页 | 机制页为主 + 概览页 + 协议规格页 + 操作页 |
| **代码** | 全部来自 `examples/`，门禁逐条重放 | 片段，说明用法 | 片段 + 伪代码 + mermaid，说明机制 |
| **明确不写** | 完整规则（链 reference）；任何实现细节 | 教学铺垫；实现机制；设计理由 | 用户用法（链 reference）；目录文件清单（链 README） |

**右边那行同样重要**——冗余都是从「顺手也写一点」开始的。页型与写法见 [book-writing.md](book-writing.md)。

### 1.3 边界裁决（容易混的，写死在这里）

| 主题 | reference 写 | internals 写 |
|---|---|---|
| 错误码 | **全量码表**（码 → 含义 → 触发示例） | 码怎么分配、如何新增一个码、诊断如何产出 |
| zbc / zpkg / IR | 用户可依赖的产物行为（名称、路径、CLI 支持与诊断） | 设计目标、约束、取舍与完整格式规格（`internals/formats/`） |
| 运行时设置 | 旋钮**清单**与取值语义 | 五层优先级如何归并、旋钮登记表机制 |
| `z42.toml` | 字段全表（契约） | `BuildLayout` 级联默认的实现 |
| 泛型 | `where` 能写什么、报什么错 | 约束检查器、TSIG、单态化策略 |
| GC | **不写**（除非有用户可感知的旋钮 → 归运行时设置） | 全部 |
| 测试 | `[Test]` 怎么写、`z42 test` 怎么用 | 反射发现、runner 协议、GREEN gate 组成 |
| CLI | `z42`（面向用户的命令面） | `z42c dump *`（编译器调试）、`xtask *`（仓库开发） |
| 嵌入 | C ABI **契约**（宿主开发者也在「用 z42」） | VM 内部如何实现这套 ABI |
| stdlib | 公开 API、语法覆盖、不支持项 | Tier 归属、extern 预算、怎么加一个包 |

learn 在相关任务中演示如何使用构建产物，例如构建后在哪里找到产物、怎样运行它。

### 1.4 不是书的位置

- **`docs/book/`（站点门户）**：仅作为 GitHub Pages 站点根分流索引（1 页），不是第四本书，不放正文。
- **PR 描述**：只记这一次迭代（方案 / 进度 / 验证），长期知识合并前上浮进书（见 §三）。
- **`docs/` 根目录的临时迭代底稿**：迭代完成即删除；届时未完成的项转入 internals 对应页，位置见[防漂移](#五防漂移)。

## 二、链接方向（硬规则）

### 2.1 层与层之间

```
docs/agent/  ──链──▶  README、三本书     ✅ 允许，且是首选
README       ──链──▶  三本书             ✅ 允许
三本书 / README ─链─▶  docs/agent/        ❌ 不允许（链接与纯文本路径引用均禁止）
```

- 根 `README.md`、`AGENTS.md` 与 `docs/README.md` 的总入口分流可引用 `docs/agent/`；其他书页、各书 `book.toml`、目录 README、源码注释、脚本和 CI 均不得出现 `docs/agent/`、`agent/rules/` 或 `agent/skills/` 路径（含反引号纯文本引用）。
- 需要解释操作与机制时链接书页，不把读者带进 AI 协作流程。`xtask check docs` 机械校验全仓相对链接、越层引用与 `book.toml`。

### 2.2 三本书之间

```
learn  ──链──▶  reference          internals  ──链──▶  learn / reference
                    │                   ▲
                    └──── 正文不得链 ────┘
```

**面向用户的两本书（learn / reference）的正文里，不出现任何指向 `internals/` 的链接**（绝对 URL 也算）。
需要交代「实现细节在别处」时，用不带链接的散文（「具体降解过程属实现细节，本手册不展开」）。

**唯一例外**：每本书首页（`src/README.md`）的分流导航可链接另外两本书，一行链接、不复述内容。

**书内链接用相对路径，跨书链接用绝对站点 URL。** 三本书分别构建，磁盘上的跨书相对路径在站点中不能直接沿用：
`docs/<book>/src/<路径>.md` 对应 `https://z42-lang.github.io/z42/<book>/<路径>.html`，README 首页对应 `index.html`。
正文链接到同书目录的 `README.md` 时写 `index.md`（例如 `../stdlib/index.md#概览`），否则 mdBook 会生成不存在的 `README.html`。
`SUMMARY.md` 登记章节时仍写实际源文件名 `README.md`。
绝对站点 URL 不受相对死链检查覆盖，页面移动时须人工核对；此格式要求不改变上面的链接方向限制。
agent 与仓库 README 仍按仓库文件路径链接。标准库生成页只存在于构建副本，仓库 README 引用这些页时使用发布站点 URL。

## 三、改代码要补什么文档：三问

**每个 PR 合并前，凡改变了对外行为或内部机制的，知识必须在同一个 PR 内上浮进书**；目的地由三问决定，不由作者偏好决定：

1. **用户能看见吗？**（语法 / stdlib API / CLI / 清单字段 / 诊断文本）
   → `reference` 对应页必改；该特性若已被 learn 覆盖 → `examples/<章节>/` + learn 章一并改。
   stdlib API 的 reference 页是生成物（不入库，发布时由 `xtask build docs` 从源码生成）：**改源码的 `///` / `//!`**，
   不手改页面；要看效果就本地 `xtask build docs`
2. **有维护者需要理解的机制、约束或决策变化吗？**（多阶段编排 / 状态循环 / 反直觉决策 /
   跨组件或跨进程协议；zbc / zpkg / IR 格式也归此处）
   → `internals` 对应页必改（机制、设计或协议规格）
3. **目录的结构、职责、对外入口、依赖或使用 / 测试方式变了吗？**
   → 该目录 `README.md` 必改（改哪段见 [readme-writing.md](readme-writing.md)）

**三问全否则无需补系统文档**；纯文档整理或协作规则变化直接维护其所属文件，不额外创造书页。

**按知识是否变化决定是否改书。** 私有符号改名、文件拆分、等价优化、修复偏离既有契约的实现时，若对外契约、机制、约束和决策均未变化，无需改书。目录入口变化更新对应 README，已有失效引用仍须修正。精确位置优先用 `z42 doc` 查询。

拿不准第 2 问是否命中时，对照现有机制页补充维护者需要的说明；不为文档详略单独停下询问。

### 变更驱动读写矩阵（改前读什么、同 PR 改什么、跑什么门）

| 改动类型 | 动手前必读 | 同 PR 必改 | 必跑文档验证 |
|---|---|---|---|
| **语言语法 / 语义**（含移除） | `code-organization.md`、`bootstrap-and-formats.md`、目标包 README、`internals/philosophy.md`、`features.md`、`reference/language/` 对应页 | `reference/language/` 对应页；决策或现状变化 → `internals/features.md`；机制变化 → `internals/compiler/`；若 learn 已覆盖 → `examples/` + `learn` 章 | `xtask check docs`（动 learn 加 `xtask test docs examples <ch>`） |
| **诊断错误码** | `internals/compiler/error-codes.md`、`reference/appendix/error-codes.md` | `reference/appendix/error-codes.md` + 相关 `reference/language/` 规则页 | `xtask check docs`（含 `diagcodes`） |
| **stdlib 公开 API / 新增包** | `code-organization.md`、`src/libraries/README.md`、包 README、`internals/stdlib/{architecture,organization,api-guidelines}.md` | 源码 `///` / `//!`；入口或核心文件变化 → 包 README（新包建六段 README 并在 `src/libraries/README.md` 登记） | `xtask check doc-lints`、`xtask build docs`、`xtask check docs` |
| **用户 CLI / `z42.toml` / 旋钮 / C ABI** | `code-organization.md`、对应目录 README、`reference/{toolchain,embedding}/`、`internals/{toolchain,runtime}/` | `reference/{toolchain,embedding}/` 契约页；删改名全仓 `git grep` 清残留；上手命令变化 → 根 README + `learn/getting-started/` | `xtask check docs`（动 `runtime-settings.md` 加 `xtask test runtime`） |
| **编译器 / VM 内部机制或性能优化** | 对应语言规范（`code-organization` / `runtime-rust` / `common-pitfalls`）、目录 README、`internals/` 机制页 | 机制/边界/限制变化 → `internals/` 机制页；入口变化 → 目录 README（性能 A/B 数据写 PR，不进书页与源码注释） | `xtask check docs` |
| **`.zbc` / `.zpkg` / IR 格式** | `bootstrap-and-formats.md`、`internals/devinfra/format-bump.md`、`internals/formats/` | `internals/formats/` 规格页、`format-bump.md`（若版本清单变）、`z42.package/README.md` | `xtask check docs`、`xtask test runtime` |
| **新增 / 移动 / 重命名目录或包** | [readme-writing.md](readme-writing.md)、父目录 README | 必选目录建/改六段 README、同步父 README；顶层目录变 → 根 README + `docs/agent/README.md`；更新引用旧路径的书页 | `xtask check docs` |
| **`xtask` / CI / 构建测试门禁** | `code-organization.md`、`scripts/README.md`、`internals/devinfra/{xtask,ci,testing,test-gate,flows}.md` | `internals/devinfra/` 对应页、`scripts/README.md`（含源码树）；删改命令名全仓检索清理 | `xtask check docs`（含 `readme-tree`、`layout`） |
| **AI 协作规范 / 文档规则** | `AGENTS.md`、`docs/agent/README.md`、`philosophy.md`（规范冲突检测） | 只改权威定义一处，同步索引；改门禁时同步对应检查和自检 | `xtask check docs`（改脚本加 `xtask check xtask`） |
| **learn 章节 / 配套示例** | [learn-chapter](../skills/learn-chapter/SKILL.md)、`docs/learn/OUTLINE.md`、`internals/devinfra/learn-examples.md` | `examples/<part>/<ch>/`、`docs/learn/src/<part>/<ch>.md`、`SUMMARY.md`、`OUTLINE.md`、`examples/README.md` | `xtask test docs examples <ch>`、`xtask check docs` |

### 书页与导航同步

- 可发布的新页登记到所属书的 `SUMMARY.md`。新增、移动或改名时，核对目录、分区首页与入链。路径或标题变化时，核对受影响的 URL 与锚点，跨书链接按 §二处理。
- learn 同步相关的 `OUTLINE.md` 条目、示例路径与 include，会话校验见 [learn-chapter](../skills/learn-chapter/SKILL.md)。涉及 reference 生成的 API 页时，运行 `xtask build docs` 在构建副本中生成目录条目，再核对导航目标。

### 源码文档注释

- `///` 写调用者需要的契约、边界、例外和示例。实现约束用靠近代码的 `//` 记录。
- 摘要用一句中文说明行为，标识符与代码保留原文。参数说明补充签名未表达的限制或单位。可引用已有契约时用符号链接。
- 标准库公开 API 由 `xtask check doc-lints` 检查文档覆盖。编译器与工具链内部只在契约需要说明时写 `///`。

## 四、三道门

| 门 | 内容 |
|---|---|
| **① 同一个 PR** | 文档与代码同分支同 PR。禁止「代码先合、文档后补」 |
| **② `xtask check docs`** | 聚合 `doc-links`（全仓相对链接、本仓 blob/main 链接、明确的源码文件路径、技能页头与索引、禁越层引用、禁跨书相对路径、`SUMMARY.md` 无孤页、必选目录 README 存在且含四段必备）、`diagcodes`、`layout`、`readme-tree`。动 `learn`/`examples` 另跑 `xtask test docs examples`；动 stdlib 注释另跑 `xtask check doc-lints` |
| **③ 合并前 doc-check** | 人工兜底，清单如下 |

**合并前 doc-check 清单**（全部勾上才能合并）：

- [ ] 三问与变更读写矩阵过一遍，命中的文档均已同 PR 更新
- [ ] 命中维护触发的 README 已同步；根 / 仓库目录 README 按[模板](readme-writing.md)，书内 README 按[概览页](book-writing.md#页型与页头)
- [ ] 所改 / 新写的书页描述当前状态、代码路径可解析，导航按[书页与导航同步](#书页与导航同步)核对
- [ ] `xtask check docs` 绿（涉及 `learn`/`examples` 或 stdlib 注释时对应专项门也绿）
- [ ] **删 / 改 / 重命名任何命令面**（xtask 子命令、CLI verb、工程文件字段、脚本入口）时，
      `git grep -n "<旧名>" docs/ scripts/ examples/ AGENTS.md` 检查并清理失效引用——命令面重构的文档半径系统性被低估，门禁不查这一项

## 五、防漂移

1. **唯一归属**：重复与冲突的统一处理见[规范冲突检测](philosophy.md#规范冲突检测必须遵守)。
2. **不写历史**：文档只描述**当前状态**——不写来源 / 日期标注，不写迁移与演进过程，不拿已消失的东西作对照，
   不写版本号这类会随迭代变化的值。演进史归 git 历史与 PR 描述。
3. **但「还没做什么」要写**——它是当前状态的一部分，读者靠它判断能不能依赖。禁的是回头看，不是向前看。
   **写在哪（唯一口径）：**

   | 位置 | 写什么 |
   |---|---|
   | 页头「待办」行（可选） | 本页已知缺口的一行摘要，没有就整行省掉 |
   | internals 机制页 `## 问题与后续` | 当前限制、已知缺陷及其影响；待办写明下一步，有可用的绕行办法时一并记录 |
   | 「问题与后续」下的 `### Deferred` | 已决定延后的具体事项及恢复条件，格式见[延后事项模板](#延后事项模板) |
   | reference 参考页 `## 不支持` | 用户需要知道的当前限制与已知问题 |
   | 目录 README `## 待办` | 只与本目录绑定的那几条 |

违反即按文档过时处理：见到就改，不需要单独立项。

### 技能登记

每个 `docs/agent/skills/<name>/` 目录提供一份 `SKILL.md`。页头用两行 `---` 包围，`name` 与目录同名，`description` 说明触发条件，两者各写一行、不加引号。
在 [Agent 索引](../README.md) 的技能表登记 `[<name>](skills/<name>/SKILL.md)`。模板和参考资料放在所属技能内，避免多个入口维护副本。

### 延后事项模板

```markdown
#### <ID>: <标题>

- **来源**：PR / 机制页 / 实施发现
- **触发原因**：为什么暂不做
- **前置依赖**：解锁需要什么
- **触发条件**：什么时候回来处理
- **当前 workaround**（如有）：现阶段如何绕过
```

ID 保持稳定；设计期可用 `<feature>-future-<name>`，实施期可沿用 `D-N` 或 `<name>-residual`。
完成后删除对应缺口与索引，历史由 PR / git 承载。
