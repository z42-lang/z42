# 文档索引与 `z42 doc`

> 代码：`src/compiler/z42.doc/src/`（引擎，含 `DocParser.z42` / `DocLint.z42` / `DocRefs.z42` / `DocMd.z42`）、`src/toolchain/devtools/src/cli/doc_cmd.z42`（`DocCommand`）、
> `src/toolchain/devtools/rust-index/`（Rust 索引器）、`scripts/src/build/docs/generate.z42`（`build docs` / `build docs index` CLI）、
> `scripts/src/build/docs/index.z42`（Rust 索引构建）、`scripts/src/test/check/doc_lints.z42`（注释检查）、
> `src/toolchain/launcher/src/launcher_cli.z42`（`_forwardZ42d`）、`src/compiler/z42c.syntax/src/Lexer/DocBlock.z42`（doc 挂靠）
>
> 要查**怎么用**（旗标、输出、名字怎么写）→ 语言参考的 `z42` 命令页与 doc 注释页。

本页写 `z42 doc` 是**怎么实现的**：一次查询从命令行到输出经过哪几层、索引里的符号身份（Doc ID）怎么定、
名字按什么顺序解析、缓存凭什么判断失效。改查询行为、输出格式或索引范围时读它。

## 1. 分层

```
z42 doc <args>                      launcher：`doc` 原样转发
  └─ z42vm programs/z42d/z42.devtools.zpkg -- doc <args>
       └─ DocCommand                z42d：命令行 → DocQueryOptions；定索引根与缓存路径；打印
            └─ DocQuery.Run         z42.doc：建索引 → 解析名字 → 选输出形态（纯函数，有单测）
                 ├─ SourceTree      找根、遍历 .z42、按最近的清单归包
                 ├─ IndexCache      按文件增量：未变的文件抄缓存，变了的交给 SyntaxIndexer
                 ├─ ExternalIndex   并入 <根>/artifacts/doc/*.idx（Rust 运行时的条目）
                 ├─ SyntaxIndexer   Parser → AST → DocItem（doc 原文来自 Decl.Doc）
                 ├─ DocParser       doc 原文 → DocComment（摘要 / 正文 / tag / 链接 / 示例）
                 ├─ DocIndex        名字解析 / 成员 / 搜索
                 ├─ DocMd           --format mdbook：包索引 → reference 包页 markdown
                 └─ DocFormat       文本或 JSON（正文与 tag 经 DocParser 结构化渲染）
```

逻辑都在编译器域的 `z42.doc` 包里，z42d 只做薄胶水：工具链目录没有测试基础设施，而编译器包的扁平
`tests/*.z42` 由 `xtask test stdlib` 自动发现。`z42.doc` 不是编译器 driver 的依赖，SDK 的 `programs/z42c`
里没有它，所以 z42d 以 path 依赖引用、由 z42c 代建并连同 `z42c.syntax` / `z42c.core` 复制进 `programs/z42d`。

## 2. 语法级索引

只解析不做语义分析，所以快、能收私有成员、改完代码立即可查；代价是没有类型解析：

- **Doc ID** 的参数类型按源码写法记（`Ns.Type.Method(int,List<T>)`），不做全限定；同名不同命名空间的类型
  在参数表里分不开。语义级索引落地后由它给出全限定的 ID。
- 嵌套类型记作 `Outer+Inner`（与编译器展平嵌套类型的命名一致）；构造器记作 `Type.ctor(...)`，索引器
  `Type.this[...]`；`impl I for T` 的方法并入 `T`，目标写短名时按本文件命名空间补全。
- **可见性**：显式修饰符优先；否则接口成员 public、命名空间级 internal、类成员 private；枚举成员随枚举，
  union 分支随 union（分支记作 `Ns.Union<T,E>.Case`）。
- 签名只用 AST 渲染；参数默认值只写出字面量、负数字面量、名字与成员链，其余记 `…`。
- 摘要 = doc 首段，遇空行或首个 `@` 行即止。
- `DocParser.Parse` 把 doc 原文拆成 `DocComment{Summary, Body, Tags[], Links[], Examples[], Hidden}`：
  只做文本解析，正文 Markdown 原样保留；`@param` / `@typeparam` / `@throws` 拆出第一段作名字，`@example`
  收进 Examples 并去公共缩进，`@hidden` 置 Hidden 位，``[`Sym`]`` 抽进 Links。校验分两层：不需要语义的
  （`@param` 名是否在签名里、tag 是否在闭集、摘要、历史注记、孤立块、重复 `//!`）由 `DocLint` 在语法索引上做
  （§8）；类型与链接能否解析留给语义层。

## 3. 名字解析

`DocIndex.Find` 按级别找，命中即停：

1. Id 完全相等；
2. 限定名（去掉参数表）等于查询，或以 `.查询` / `+查询` 结尾——必须在段边界上，`andom` 不命中 `Random`；
   查询自带参数表时按完整 Id 比后缀；
3. 同 2，忽略大小写；
4. 短名包含查询（忽略大小写）。

同名重载一起返回；`DocQuery` 再决定展开（单个命中或全是同一个名字）还是列候选。命名空间没写 `//!` 时没有
命名空间条目，按「有类型或自由函数挂在它下面」认，表头是合成的、不带位置。直接查名字时私有成员可见；
轮廓与搜索默认隐去 private，`--private` 打开。

## 4. 索引根与缓存

- **根**：起点向上第一个含 `.git/HEAD` 或 worktree 的 `.git` 文件的目录（跳过空 `.git` 目录），否则最近的工程清单所在目录，
  都没有就用起点。遍历跳过隐藏目录与 `artifacts` `target` `node_modules` `tests` `benches` `examples` `fixtures`。
- **归包**：每个文件归到离它最近的上层清单（`z42.toml` 或 `<name>.z42.toml`，只认文件——stdlib 的 TOML 包
  目录就叫 `z42.toml`）。`--pkg` 只索引该包，且不读写共享缓存，免得把整份缓存冲掉。
- **缓存**：用户缓存根（与 `z42 run` 单文件工程、REPL 的命名空间索引同一规则，见 `UserCache.Root`）下
  `doc/<根路径的哈希>.idx`。行格式：表头记根路径，每个文件一条 `F`（相对路径、大小、修改时间、包名），
  其后是它的条目。查询时逐个 stat，大小、修改时间和包名都没变且源文件的修改时间严格早于缓存时才复用。
  两者落在同一毫秒时重新解析，防止等长覆写后查到旧符号。需要更新时整份重写。表头不符（格式
  版本或根路径不同）整份作废。写缓存失败只损失速度。
- 实测：本仓库全量冷建约 8 秒，热查询约 0.4 秒，缓存约 2 MB。

## 5. mdbook 渲染（`z42 doc --format mdbook`）

`DocMd.PackagePage` 把一个包的语法级索引渲染成 `reference/stdlib/<pkg>.md`：页首「由 z42 doc 生成」
注释、标题（包名 —— `//!` 摘要）、包路径与命名空间行、`//!` 正文与 `@warning`、每个类型一个 `##`
（类型文档 + ```` ```z42 ```` 签名总览块）、每个 public 成员一个 `###`（正文、`@param` 表、`@throws`、
`@example`）。单页包先列主命名空间中的公开类型，保留原有标题，随后用命名空间限定的标题列出
其余公开类型，如 `Std.Net.Http.SseReader`。同一类型的 partial 声明共用一个章节，嵌套类型的外层
类型名不计作命名空间。private 成员和 `@hidden` 声明不进参考页。

- **成员导航**：每个成员带一个 `<a id>` 锚点（Doc ID 的 slug），类型标题下一行成员索引链到各锚点。mdBook 的
  SUMMARY 不支持锚点条目，成员级导航只能放在页内。
- **源码位置**：每个声明一行 `file:line`。`DocMd.SourceBase` 非空时渲染成链接，点击直达仓库源码的那一行；
  基址取 book.toml 的 `git-repository-url`（`blob/main`），`Z42_DOC_SOURCE_BASE` 可覆盖（本地预览 / 镜像）。
  生成页里的行号随每次 gen 重写，不属于手写页的引用检查范围（§8）。
- **同名声明合并**：partial 类型并成一页（代表声明），泛型委托按元数各一页。
- **type-split**：太大的包一个类型一页——索引页 `<short>.md` 加每个类型的 `<short>.<Type>.md`（当前只有
  `z42.core`，清单硬编码在 xtask 里，待 `[doc] split` 清单键就绪后改读清单）。SUMMARY.md 里该包的页清单
  区段由 `xtask build docs` 重写：标记注释夹住，按命名空间分草稿章、章下列类型；区段外不许生成改动。区段随
  SUMMARY 入库、不设门禁——发布前总会重新生成，入库那份落后只表现为本地 gen 后 `git status` 多一处改动。

`z42d doc --format mdbook --out <dir> --pkg <name>` 渲染一个包到 `<dir>/<name>.md`（生成不写共享索引缓存）。
`xtask build docs` 生成全部写了 `//!` 的包的页面到 `docs/reference/src/stdlib/`，并删掉不再生成的旧页（该目录除
`README.md` 外全归 gen 所有）；内容不变的页不重写。**生成页不入库**（`.gitignore`）。标准库首页的总览表从同一批包的命名空间摘要更新，表外介绍保持手写。
文档检查和发布都会运行生成器：

| 谁 | 何时 |
|---|---|
| `deploy-book.yml` | 构建 reference 之前（xtask-only bootstrap 后 `xtask build docs`）；stdlib 源码、`z42.doc`、`scripts/src/build/docs/generate.z42` 的改动都触发它 |
| `xtask test docs`（GREEN gate 的 docs stage、CI docs-check） | 查链接之前——手写页链进生成页的链接、生成页自己的链接一起查 |
| 本地 | 读 / 预览 reference 的 stdlib 页之前手动跑一次 |

所以没有「生成页 ↔ 源码」的漂移门禁：发布物永远从当前源码渲染。代价是 GitHub 源码树里看不到这些页，看网站或
本地 gen。gen 用的解析器是 xtask 自带的 z42c.syntax，CI 上是种子 SDK 的那份——stdlib 用上种子还不认的语法时，
到下一次 nightly 前 deploy-book 与 docs-check 会红。

## 6. Rust 条目（外部索引）

仓库里的 Rust 运行时不归 `z42.doc` 解析，而是由 `xtask build docs index` 先产出一份外部索引，`z42 doc` 查询时并入：

```
xtask build docs index
  └─ cargo build src/toolchain/devtools/rust-index      （与 apphost 同一 cargo 配置）
  └─ z42-rust-index --root . --out artifacts/doc/rust.idx --regen "xtask build docs index" z42=src/runtime/src/lib.rs …
       从每个 crate 根文件沿 `mod` 声明走模块树（`#[path]` 照认，`#[cfg(test)]` 跳过）→ syn 解析 → 条目行
```

- **格式**：表头 `z42doc-items 1` 加可选的重建命令，之后是 `F`（文件、crate）与 `I`（条目）行，条目行与本地
  缓存同一格式，读取复用 `IndexCache.ReadItem`。条目 id 是 Rust 路径（`z42::exec::ambient::HeapGuard::enter`）；
  名字解析在段边界上同样认 `::`，查询里写 `.` 也当 `::`。
- **种类**：`module` / `struct` / `enum` / `enum-member` / `trait` / `func` / `method` / `field` / `const` / `static`
  / `type` / `macro`。`module`、`trait` 与类型一样能列轮廓；查模块名得到模块本身的轮廓。
- **签名**按源码原样截取（可见性起到签名末尾，空白折叠）；doc 取 `///` / `//!` 编译成的 `#[doc]`。
- **可见性**：`pub` → public，`pub(crate)` 等 → internal，不写 → private；trait 里的方法与 trait impl 的方法记 public。
- **`impl` 方法**挂在 impl 所在模块里的同名类型下；跨模块的 impl 会挂到一个不存在的父条目，方法本身仍能按名字查到。
- **过期**：外部索引不会自己更新。加载时逐个比对源文件与索引文件的修改时间，有源文件更新或已删除就在 stderr
  提示重跑表头记的命令，查询照常进行。

## 7. 书里代码引用（`--page` / `--docs`）

`DocRefs` 解析书页（markdown）里的代码引用：页头「代码」行（`> 代码：`…` 及其后连续 `>` 行）里带反引号的
路径是**范围**；正文单反引号里的 `A.B` / `a::b` 符号链当作引用（末段是文件扩展名、或写成 `文件:行号` 的
分别按文件 / 行号处理——行号一律报 ✗）。`DocIndex.Resolve` 先精确后后缀解析，命中优先取文件落在范围内的。
书页里写的**包名**（如 `` `z42.core` ``）与命名空间同形，按索引项自带的包字段兜底解析，不算未解析。

- `z42 doc --page <md>`：读一页，逐行输出 `符号 → file:line`；解析不了的多段链标 `?`，行号引用标 `✗`。
- `z42 doc --docs <sym>`：反查，扫 `docs/**/*.md` 与 `src/**/README.md`，列出引用该符号的页与行。
- 代码块（``` 围起来的）里的内容不算。

同一套解析供 `z42 doc --page` 的逐页引用报告使用（§8）：`?` = 未解析链、`✗` = 行号引用。

## 8. 注释检查与引用报告（`xtask check`）

doc-lints 是 GREEN 的一个 stage；书页引用检查用 `z42 doc --page` 手动查看（原 `check doc-refs` 报告已在 doc-refs 清零后退役——#1749）。

| 命令 | 行为 |
|---|---|
| `check doc-lints` | stdlib 各包的 doc 注释过 `DocLint` 语法级检查，任何 W08xx 发现即失败并列出位置 |

**DocLint**（`z42.doc` 包的 `DocLint.CheckPaths`）在语法索引上做不需要语义的检查，按包分组跑（W0808
「同一命名空间一份 `//!`」按包判）：W0801 孤立块、W0802 `@param` / `@typeparam` 名不在签名里、W0804 未知
tag、W0805 public 声明缺 `///`、W0806 历史注记（日期 / spec 名模式）、W0807 摘要缺失或超长、W0808 重复 `//!`。
范围只有 stdlib：编译器域的注释按 doc-system「契约不显然时写」，不要求 W0805 全覆盖。W0803（链接与
`@throws` 类型能否解析）需要语义信息，归编译器的 DocChecker pass，不在此列。

带「由 z42 doc 生成」标记的页面自带随生成重写的 `file:line`，不查；learn 的引用对象在 `examples/`、不进符号索引，
归 learn↔examples 重放检查，也不查。

## 构建插件专用文案

`GeneratorDoc.Parse` 从挂靠后的 doc 注释中解析 `@for-generator` 分组及其 `@generator` 字段，
返回按目标区分的字段文本、公开注释和格式诊断。过滤发生在文档解析层，插件加载状态与过滤无关。
`DocParser` 和查询的 JSON 格式都使用公开注释。字段诊断使用 W0804，公开覆盖检查使用剔除专用字段后的文本。

`z42.cli.help` 实现构建钩子 `AfterCompile`，从当前工程清单发现源码，经编译器语法索引读取 enum 成员，
再按完整成员名生成独立的 JSON 帮助资产。插件和语法索引都在构建进程中执行，应用产物的写入流程不读取帮助资产。

## 文档旁挂文件

`DocArtifact` 将语法索引写为版本化 JSON。头部记录 `format`、`level` 与 `package`，
`items` 记录 Doc ID、成员归属、签名、来源位置和公开文档。编码时按声明及其祖先筛选
可见性和 `@hidden`，公开文档经同一投影去除专用字段。读取端验证格式版本和索引级别，
重建 `DocIndex`，复用 `DocQuery` 的符号查询逻辑。

当前由 `z42 doc --format zdoc` 显式导出，索引级别为 `syntax`。`--zdoc` 查询只访问指定文件。
SDK 的 `[component.docs]` 从同版本源码生成标准库旁挂文件并安装到 `docs/`。
普通查询用 SDK 文档补齐工作区缺少的包。项目构建自动输出和语义级索引尚待接入。

## 9. 边界与限制

- 语法索引保留源码中的类型拼写。跨包符号链接、继承文档和实现者查询需要语义索引。
- `z42 doc` 查询用的 Rust 索引不会自己更新：手动 `xtask build docs index`（过期会提示）。
- 在仓库里查当前源码，直接用种子 SDK 的 `.z42/z42 doc …`；要用当前源码构建的 `z42 doc` 本身，先 `xtask package dev-sdk`，
  再用 `artifacts/.z42/z42`。

## Deferred

### doc-future-semantic-index：语义索引与编译期诊断

- **来源**：文档语义检查与跨包查询设计。
- **触发原因**：语法索引足以查询签名与位置，当前标准库门禁只依赖语法级检查。
- **前置依赖**：编译器绑定阶段提供声明的类型、作用域与继承关系。接入 W08xx 时复用诊断管线的 `[lints]` 和抑制规则。
- **触发条件**：实现 W0803（链接、`@throws` 类型解析）或跨包文档解析时，同步设计全限定 Doc ID、继承文档与实现者查询。
- **当前用法**：用 `xtask check doc-lints` 检查标准库的语法级问题，用 `z42 doc` 查源码与 SDK 文档。

### doc-future-build-emission：项目构建输出旁挂文件

- **来源**：`.zdoc` 的项目构建集成。
- **触发原因**：显式导出已经覆盖 SDK 发布和单包分发。项目构建目前没有文档输出选项。
- **前置依赖**：确定 `[doc]` 清单、构建输出位置与增量失效规则。语义级导出依赖语义索引，文档继续以独立文件交付。
- **触发条件**：接入项目自动导出时定义 `emit`、`private` 的默认值及覆盖规则，同时明确 `split` 的生成粒度配置。
- **当前用法**：用 `z42 doc --format zdoc` 显式导出，配合 `--private` 收录非公开符号。标准库的分类型配置由 xtask 维护。

### doc-future-doctest：执行文档示例

- **来源**：`@example` 的可执行示例设计。
- **触发原因**：现有解析和渲染仅展示代码块。独立编译、预期失败和输出断言需要测试驱动支持。
- **前置依赖**：定义示例作用域和测试隔离方式。可复用 `[Test]` 发现，给 `run`、`no_run`、`compile_fail`、`ignore` 各自定义判定规则。
- **触发条件**：实现 `z42 test --doc` 时一并验证 `// =>` 预期输出和标准库门禁的耗时。
- **当前用法**：需要执行验证的代码放入测试或 `examples/` 会话脚本。
