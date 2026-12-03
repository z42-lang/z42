# 编辑器集成与语法诊断

> 代码：
> `src/toolchain/devtools/vscode/`（扩展资产）、`src/toolchain/devtools/core/lsp_transport.z42`、
> `src/toolchain/devtools/core/lsp_session.z42`（语言服务器传输与会话）、
> `scripts/src/setup/vscode.z42`（生成器 + 门禁检查）、
> `src/compiler/z42c.syntax/src/Lexer.z42`（关键字 SoT）、
> Main.z42（`Main`）（`--dump-keywords` 路由）、
> `scripts/src/test/gate.z42`（gate 挂接）。

SDK 的诊断引擎可由一次性 CLI 查询或持续运行的 LSP 会话调用。VS Code 扩展连接 LSP，并用 TextMate grammar 提供语法高亮。

## 1. 能力面（先划清边界）

| 能力 | 有没有 | 来自 |
|---|:-:|---|
| 语法高亮（注释 / 字符串四形态 / 数字 / 关键字六组 / 属性 / 运算符 / 类型名 / 函数调用） | ✅ | `syntaxes/z42.tmLanguage.json` |
| 括号匹配、自动闭合、包围对、注释切换、折叠标记、缩进规则 | ✅ | `language-configuration.json` |
| 词法与语法诊断 | ✅ | `z42d query diagnostics` 与 `z42d lsp` 共用 `SyntaxDiagnostics.Collect` |
| 包级类型检查 / 跳转 / 查找引用 / hover / 重命名 / 语义着色 | ❌ | 后续语义分析与导航工作 |
| `.vsix` 打包 | ❌ | 需要 vsce/node，仓库不引 node 构建链 |

`z42d lsp` 通过标准输入输出承载 JSON-RPC。传输层保留短读剩余的字节，按
`Content-Length` 收齐正文后解码 UTF-8，写回复后立即刷新 stdout。会话层负责
`initialize`、`shutdown` 与 `exit`。客户端可从初始化结果的能力表判断可用功能。

包内静态方法调用可从绑定后的 `BoundCall.OwnerCt` 与 `MethodName` 找到重载对应的
`MethodSymbol.Decl`。解析器在具名方法声明上保存 `NameSpan`，提供目标文件及标识符区间。
在同一包的符号表中，指向同一重载的调用共享声明对象。调用端的 `MemberExpr.NameSpan`
给出成员名的位置，便于按绑定结果归集跨文件调用点。

诊断引擎解析调用者传入的完整源文本。LSP 按 URI 跟踪打开的版本，在打开和全文变更时发布诊断，关闭时清空。解析器的标量偏移在输出边界转换为零基 UTF-16 区间。扩展在可信工作区运行 SDK 进程，只显示与当前文档版本相符的结果。

## 2. 生成链：关键字只有一个来源

手写 grammar 的通病是关键字表成了第二份真相，加关键字忘了同步就静默少高亮一个词。这里的做法是
**机械生成 + 门禁闭环**：

```
Lexer.z42 _initKeywords()                 ← 关键字唯一 SoT
    │  KeywordCount() / KeywordNameAt(i)
    ▼
z42c --dump-keywords                      ← 每行一个，注册序
    ▼
scripts/src/setup/vscode.z42
    ├─ 分类表（control / declaration / modifier / operator / type / literal）
    ├─ 穷尽校验（漏 / 幽灵 / 重复 → 报错指名）
    └─ 模板渲染：z42.tmLanguage.tpl.json 的 __KW_<GROUP>__ → kw1|kw2|…
    ▼
syntaxes/z42.tmLanguage.json              ← 生成产物，入库
```

生成器 fork in-tree 的 z42c（`--dump-keywords`；编译器没 build 过就先 `build compiler`），
把 dump 切成非空行数组，校验后按**六个** `__KW_<GROUP>__` 占位符注入 alternation。

**确定性**：每组的 alternation 按 **dump 的注册序**输出，不按分类表的声明序——同样的输入必然同样的字节，
入库产物才能拿来做 diff 检查。

### 分类表为什么不算第二个 SoT

分组（控制流 / 声明 / 修饰符 / 表达式运算符 / 基元类型 / 字面量）是**纯表现层概念**，Lexer 里本就不存在
这个维度，没法从 SoT 推导出来。它不成为漂移源，靠的是**穷尽校验的双向闭环**：

- dump 里的每个关键字必须**恰好**落一个分组——落 0 个报「not in any category」并指名该词，
  落 >1 个报「appears in N categories」；
- 分组里的每个词必须在 dump 里存在——否则报「Lexer no longer has」（Lexer 删词后分类表必须跟删，
  防"幽灵"关键字）。

所以新增一个关键字的路径是强制的：进 Lexer → `xtask check vscode-syntax` 变红 → 被迫补分类并重新生成。

## 3. 三个命令面

| 命令 | 谁用 | 做什么 |
|---|---|---|
| `z42d install vscode` | **SDK 用户** | 从 `<sdk>/editors/vscode/` 拷到 `~/.vscode/extensions/z42.z42-lang/`（用户级，重复执行即更新） |
| `xtask setup vscode` | **仓库开发者** | 重新生成 grammar 写回入库路径，然后建 symlink `<repo>/.vscode/extensions/z42.z42-lang` → `src/toolchain/devtools/vscode` |
| `xtask check vscode-syntax` | 门禁 | **in-process** 调同一个生成函数渲染到内存，与入库文件做字节 diff（分类穷尽校验顺带跑了）；产物缺失 → 提示去跑 install |

**为什么两条安装路而不是一条**：SDK 里没有生成器（`--dump-keywords` 那套是编译器的调试面），
只有生成好的产物；而开发者要的恰恰是「改完 Lexer 立刻看到效果」，需要 symlink 回源码树。
两者落点故意不同（用户级 vs 工作区），互不覆盖，可并存。

检查是 in-process 调用生成器的检查函数，不是给 install 留一个 `--check` 旗标——一个动词一个语义。

`vscode` 是 `xtask setup` 的一个子命令（不带子命令的 `setup` = 装平台必备依赖，不碰编辑器资产）。
它属于依赖模型的第三类：**主机集成，用户显式触发**——编辑器集成没法「用到时自动装」。

`vscode-syntax` 挂在全量 gate 的链尾（`scripts/src/test/gate.z42`，`_gateStages` 中登记），
守的是跨子系统的 SoT 一致性，性质同自举字节不动点。成本≈一次 z42c fork，可忽略。
CI 的分腿 job 用 `xtask test --skip vscode` 把它挪到别的腿上。

## 4. 资产怎么随 SDK 走

`packages.toml` 的 `[component.editor-assets]`（`kind = "editor-assets"`, `dest = "editors/"`）
在打包时把 `src/toolchain/devtools/vscode/` 拷进 SDK 的 `editors/vscode/`。

⚠️ **`*.tpl.json` 不进包**——它是生成器的输入，出现在用户扩展目录里只会造成困惑。
这条由 `xtask package sdk --verify` 里 packages.toml 自检的组件安装一层守着（`generator template NOT packaged`）。

`z42d install` 定位 SDK 根用的是与 launcher 同一套优先级：
`Z42_HOME` > apphost 注入的 `Z42_PORTABLE_VM` 反推 > `~/.z42`。

## 5. 开发者那条为什么装在项目目录

symlink 落 `<repo>/.vscode/extensions/z42.z42-lang`（**工作区本地扩展**），不是 `~/.vscode/extensions/`：

- 随仓库走——clone 下来跑一条命令就有高亮，不污染 `~`；
- symlink 用**相对路径**（`ln -sfn ../../src/toolchain/devtools/vscode`），仓库整体移动不破链；
- grammar 改动重载窗口即生效（源码目录就是扩展目录，没有拷贝步）；
- 链接路径已在 `.gitignore`（`.vscode/extensions/z42.z42-lang`）。

代价：VSCode 从 1.89 起才支持从工作区加载本地扩展，且首次打开仓库会弹信任/启用提示。
`package.json` 的 `engines.vscode` 声明的是 grammar 贡献点本身所需的下限（`^1.75.0`）——
**工作区本地扩展这条安装路径的实际下限是 1.89**，两个数字不是一回事。

Windows 不做自动安装（symlink 需特权）：生成器直接报错并打印手动指引——把该目录复制到
`<repo>\.vscode\extensions\z42.z42-lang`。

## 6. grammar 覆盖面

模板（`z42.tmLanguage.tpl.json`）里手写九个 repository 块：`comments` / `strings` / `chars` /
`numbers` / `attributes` / `keywords` / `types` / `functions` / `operators`。关键字之外的规则全部手写，
改高亮规则改**模板**，不改生成产物。

- 注释 `//`、`/* */`（不嵌套）
- 字符串四形态：`"…"`（含转义）、raw `"""…"""`、插值 `$"…{expr}…"`（洞内以 `$self` 递归嵌套高亮，
  scope `meta.embedded.line.z42`）、字符 `'…'`
- 数字：十进制 / `0x` / `0b`，`_` 分隔、小数、指数、后缀
- 属性 `#[…]`（含起止标点单独成 scope）
- 运算符全集，按语义分 scope（arithmetic / comparison / logical / bitwise / assignment / increment /
  ternary / range / scope / arrow / null-coalescing / expression）
- 约定式着色：PascalCase 标识符 → `entity.name.type.z42`，`ident(` → `entity.name.function.z42`

scope 命名循 TextMate 惯例（`keyword.control.z42`、`storage.modifier.z42`、`storage.type.primitive.z42` 等），
主流主题开箱就能着色，不需要扩展自带配色。

验收没有自动化的视觉检查——装完打开任意 `.z42`，对着上面这张覆盖表逐项核对。

## 相关

- [REPL 实现](repl.md)——另一个面向源码的交互前端；它的 Tab 补全与关键字表用的是同一个 `Lexer` 权威源
- [包划分与依赖层级](../stdlib/organization.md)——`z42c.syntax` 为什么是 stdlib（前端下沉后才有这条 dump 链）
