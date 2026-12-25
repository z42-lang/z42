# 编辑器集成、语法诊断与方法导航

> 代码：
> `src/toolchain/editors/vscode/`（扩展资产）、`src/toolchain/devtools/src/lsp/transport.z42`、
> `src/toolchain/devtools/src/lsp/session.z42`（语言服务器传输与会话）、
> `scripts/src/setup/vscode.z42`（生成器 + 门禁检查）、
> `src/compiler/z42c.syntax/src/Lexer.z42`（关键字 SoT）、
> `src/compiler/z42c.driver/src/Commands/DriverCommand.z42`（`dump keywords` 路由）、
> `scripts/src/test/gate.z42`（gate 挂接）。

SDK 的语法诊断与方法导航可由一次性 CLI 查询或持续运行的 LSP 会话调用。VS Code 扩展连接 LSP，并用 TextMate grammar 提供语法高亮。

## 客户端共用的接口

`src/toolchain/devtools/src/core/` 接受源码快照与来源名称，复用编译器的解析结果，生成统一的诊断码、严重级别和零基 UTF-16 区间。解析所需的源文本由调用者提供。CLI 在 `src/cli/` 负责文件、标准输入、JSON 输出与退出码。LSP 在 `src/lsp/` 负责文档 URI、版本、会话生命周期与通知。两条入口对同一段源码返回相同的诊断数组。

| 调用方 | 接入方式 | 宿主封装与交付状态 |
|---|---|---|
| 模型或脚本 | `z42d query diagnostics --stdin [path]` 或 `query definition`、`query references` 加文件与位置 | SDK 已提供。调用者读取 stdout 上的一份 JSON，也可使用 `z42d doc <名称> --json` 查已有符号 |
| VS Code | `z42d lsp` | 已实现。扩展注册文件类型和设置，启动服务，把诊断映射到问题面板，注册定义和引用提供程序 |
| Visual Studio | `z42d lsp` | 规划为独立 VSIX，注册 `.z42` 文档类型，用 Visual Studio 的 LSP 客户端连接 SDK，并在 Windows 实机验收。[Microsoft LSP 扩展](https://learn.microsoft.com/en-us/visualstudio/extensibility/adding-an-lsp-extension) |
| IntelliJ IDEA | `z42d lsp` | 规划为独立 IntelliJ Platform 插件，按目标 IDE 版本声明平台 LSP 依赖，注册文件类型与服务启动方式。[IntelliJ Platform LSP](https://plugins.jetbrains.com/docs/intellij/language-server-protocol.html) |
| Xcode | 优先验证当前缓冲区的一次性 JSON 查询 | 规划从 XcodeKit 编辑器命令取得未保存文本。先在 macOS 验证签名、沙箱下与本机 SDK 的通信及结果呈现，再确定可发布的功能。原生实时诊断和工作区导航分别验收。[Apple XcodeKit](https://developer.apple.com/documentation/xcodekit/creating-a-source-editor-extension) |
| Chrome（可选） | 浏览器扩展经 Native Messaging 转发一次性 JSON 查询 | 网页内出现具体需求后接入。扩展把用户选中的源码交给单独注册的本机桥接程序，由它调用 `z42d query diagnostics --stdin` 并返回结果。桥接程序只接受扩展 ID 和已定义的查询，封装 Chrome 的消息帧。[Chrome Native Messaging](https://developer.chrome.com/docs/extensions/develop/concepts/native-messaging) |

各插件位于仓库的 `src/toolchain/editors/<宿主>/`，分别维护清单、用户设置、SDK 定位、界面映射、宿主测试及发布流程。发布汇总为每个已交付的宿主生成独立归档，SDK 用户使用 `z42d install <宿主>` 安装所需扩展。新增目标按真实可安装的产物登记，在干净的宿主环境验证首次安装、重复安装与升级。每个目标负责调用宿主支持的安装机制和提示所需的确认。

不同 IDE 可以使用各自的 LSP 客户端库。它们从 `initialize` 返回的能力表启用功能，处理未保存文档并丢弃过期结果。

方法导航在 `src/core/method_navigation.z42` 内读取最近清单选中的源码，构建包内符号表。类型检查器把调用处的方法名区间和选中重载的声明区间交给查询。CLI 用 `--stdin` 覆盖当前文件，LSP 用会话里已打开的文档覆盖对应文件。两者返回相同的文件 URI 和 UTF-16 区间，按路径与源码顺序排列。

## 1. SDK 与 VS Code 已实现的能力

| 能力 | 有没有 | 来自 |
|---|:-:|---|
| 语法高亮（注释 / 字符串四形态 / 数字 / 关键字六组 / 属性 / 运算符 / 类型名 / 函数调用） | ✅ | `syntaxes/z42.tmLanguage.json` |
| 括号匹配、自动闭合、包围对、注释切换、折叠标记、缩进规则 | ✅ | `language-configuration.json` |
| 词法与语法诊断 | ✅ | `z42d query diagnostics` 与 `z42d lsp` 共用 `SyntaxDiagnostics.Collect` |
| 包内静态与实例方法的定义和引用 | ✅ | CLI 的 `query definition`、`query references`，LSP 的标准请求，以及 VS Code 的 F12、Shift+F12 |
| 包级类型诊断 / 更多符号导航 / hover / 重命名 / 语义着色 | ❌ | 后续语义分析与导航工作 |
| VS Code 独立扩展包 | ✅ | 发布维护者用官方 `vsce package --no-dependencies` 生成通用 VSIX |

`z42d lsp` 通过标准输入输出承载 JSON-RPC。传输层保留短读剩余的字节，按
`Content-Length` 收齐正文后解码 UTF-8，写回复后立即刷新 stdout。会话层负责
`initialize`、`shutdown` 与 `exit`。客户端可从初始化结果的能力表判断可用功能。

静态调用通过 `BoundCall.OwnerCt` 与 `MethodName` 找到选中的重载。实例调用在绑定时从选中的 `MethodSymbol.Decl` 取得声明区间，因此继承和重写都按编译期接收者类型定位。解析器在具名方法声明上保存 `NameSpan`，提供目标文件及标识符区间。
在同一包的符号表中，指向同一重载的调用共享声明对象。调用端的 `MemberExpr.NameSpan`
给出成员名的位置，便于按绑定结果归集跨文件调用点。

诊断引擎解析调用者传入的完整源文本。LSP 按 URI 跟踪打开的版本，在打开和全文变更时发布诊断，关闭时清空。解析器的标量偏移在输出边界转换为零基 UTF-16 区间。扩展在可信工作区运行 SDK 进程，只显示与当前文档版本相符的结果。

## 桌面调试

VS Code 扩展用 `z42d dbg --dap` 启动纯 z42 实现的单会话 DAP 适配器（`src/toolchain/devtools/src/debug/local_session.z42`）。适配器在 `launch` 时按需校验 SDK 内的 `z42vm`、Core 与调试组件，于回环地址随机端口启动监听并生成一次性令牌，随后拉起 `z42vm --debug-session` 子进程。`z42vm` 经 `host::debug_wire` 的 `Z42/2` 制表符文本协议与 `z42d` 通信，不携带 DAP JSON 协议或 `serde_json` 依赖；子进程的标准输出/错误通过独立管道被适配器实时包装为 DAP `output` 事件。

桌面断点事件的 `threadId` 标识执行线程。任务执行期间的 `stopped` 事件还带有十进制字符串 `z42TaskId`，保留完整 64 位 ID。扩展请求 `z42/tasks` 按分片读取至多 1024 条任务记录，返回 `tasks` 和 `truncated`。各分片采集时间可以不同。查询不会消费任务异常或延长 VM 生命周期。

编译器用包名和包相对路径记录源码身份。调试目标进程启动握手时上报入口包名与可执行行表，适配器校验并映射本地路径后通过 `SETBP` 下发断点。暂停时目标进程保有停点句柄并通过 `STOP`/`FRAME`/`REG` 推送只读快照，恢复执行时对应的帧和寄存器引用失效。适配器先更新停点并写出请求响应，再处理 VM 回复之后的停点或退出事件，避免快速单步或退出时事件先于响应到达。

目标发送 `EXIT` 后关闭 TCP 写端，最多等待两秒让适配器关闭连接。适配器读到完整退出消息后先关闭连接，再排空进程输出，依次发送 `exited` 和 `terminated`。连接异常中断时报告错误并结束会话，不推测目标退出码。

## 远程调试

IDE 通过标准输入输出向 `z42d dbg --dap --remote` 发起 DAP `attach`。Z42 实现的适配器只在回环地址监听。原生宿主经 TCP 连接，浏览器宿主经 WebSocket 连接并校验 Origin。原生宿主通过 `z42_host_debug_connect` 或 `z42vm --debug` 将配置交给调试组件。WASM 由 `Z42VM.create` 建立连接并通过 `z42_web_breakpoint` 注册停点。两者复用调试组件的行断点匹配和同一套会话消息。宿主加载前取得行断点，首次命中后发送 `breakpoint` 事件确认绑定。

一条持久连接复用多个停点。首条消息为 `Z42/1` 与令牌，适配器依次发送 `BREAK` 和 `READY`。宿主的 `STOP` 携带停点 ID、行、列、文件和函数名。`CONTINUE` 按 ID 释放停点，全部继续逐个释放。原生记录以 LF 结束，WebSocket 每个文本消息承载一条记录，字段以制表符分隔。适配器每秒发送 `PING`，宿主回复 `PONG`。断开、超时或 `DISCONNECT` 释放所有等待，宿主退出发送 `EXIT`。

每次停驻分配临时 DAP 线程和帧 ID。原生接收线程或浏览器通信 Worker 独立于停驻的执行线程。回调提供当前源码位置和函数名，远端暂不提供单步、寄存器和完整异步栈。变更断点需重启宿主会话。

## 2. 生成链：关键字只有一个来源

手写 grammar 的通病是关键字表成了第二份真相，加关键字忘了同步就静默少高亮一个词。这里的做法是
**机械生成 + 门禁闭环**：

```
Lexer.z42 _initKeywords()                 ← 关键字唯一 SoT
    │  KeywordCount() / KeywordNameAt(i)
    ▼
z42c dump keywords                        ← 每行一个，注册序
    ▼
scripts/src/setup/vscode.z42
    ├─ 分类表（control / declaration / modifier / operator / type / literal）
    ├─ 穷尽校验（漏 / 幽灵 / 重复 → 报错指名）
    └─ 模板渲染：z42.tmLanguage.tpl.json 的 __KW_<GROUP>__ → kw1|kw2|…
    ▼
syntaxes/z42.tmLanguage.json              ← 生成产物，入库
```

生成器 fork in-tree 的 z42c（`dump keywords`；编译器没 build 过就先 `build compiler`），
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
| `z42d install vscode` | **SDK 用户** | 按当前 SDK 发版标签下载扩展，安装到 `~/.vscode/extensions/z42.z42-lang/` |
| `xtask setup vscode` | **仓库开发者** | 重新生成 grammar 写回入库路径，然后建 symlink `<repo>/.vscode/extensions/z42.z42-lang` → `src/toolchain/editors/vscode` |
| `xtask check vscode-syntax` | 门禁 | **in-process** 调同一个生成函数渲染到内存，与入库文件做字节 diff（分类穷尽校验顺带跑了）；产物缺失 → 提示去跑 install |

**为什么两条安装路而不是一条**：SDK 里没有生成器（`dump keywords` 那套是编译器的调试面），
只有生成好的产物；而开发者要的恰恰是「改完 Lexer 立刻看到效果」，需要 symlink 回源码树。
两者落点故意不同（用户级 vs 工作区），互不覆盖，可并存。

检查是 in-process 调用生成器的检查函数，不是给 install 留一个 `--check` 旗标——一个动词一个语义。

`vscode` 是 `xtask setup` 的一个子命令（不带子命令的 `setup` = 装平台必备依赖，不碰编辑器资产）。
它属于依赖模型的第三类：**主机集成，用户显式触发**——编辑器集成没法「用到时自动装」。

`vscode-syntax` 挂在全量 gate 的链尾（`scripts/src/test/gate.z42`，`_gateStages` 中登记），
守的是跨子系统的 SoT 一致性，性质同自举字节不动点。成本≈一次 z42c fork，可忽略。
CI 的分腿 job 用 `xtask test --skip vscode` 把它挪到别的腿上。

## 4. 编辑器扩展的发布与安装

`xtask package release` 读取 `src/toolchain/editors/vscode/package.json` 的 `files`，生成独立归档 `z42-editor-<label>-vscode.tar.gz`。发布索引的 `editors.vscode` 记录归档名称和 SHA-256。独立 VSIX 读取同一份扩展清单。

扩展归档包含运行资产、许可与说明。宿主测试留在客户端的 `tests/`，生成器输入 `*.tpl.json` 留在源码仓库。发行包验证检查独立归档内容和下载后安装行为。

`z42d install` 按 `Z42_HOME`、apphost 注入的 `Z42_PORTABLE_VM`、`~/.z42` 的次序定位 SDK，读取清单中的 `package.release-tag`。下载器校验索引标签和归档摘要。解包通过后，安装器替换用户扩展目录。

## 5. 开发者那条为什么装在项目目录

symlink 落 `<repo>/.vscode/extensions/z42.z42-lang`（**工作区本地扩展**），不是 `~/.vscode/extensions/`：

- 随仓库走——clone 下来跑一条命令就有高亮，不污染 `~`；
- symlink 用**相对路径**（`ln -sfn ../../src/toolchain/editors/vscode`），仓库整体移动不破链；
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
