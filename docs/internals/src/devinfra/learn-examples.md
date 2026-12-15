# 学习手册示例与会话脚本

> 代码：`scripts/src/test/docs/examples.z42`、`scripts/src/test/docs/examples_book.z42`、
> `scripts/src/test/docs/examples_transcript.z42`
> 相关：[怎么跑测试](testing.md) · [GREEN gate](test-gate.md)

学习手册里的每段 z42 代码、每条命令及其输出都 include 自仓库根 `examples/`，由 `xtask test docs examples`
用真实 SDK 重放校验。这页讲会话脚本的格式、沙箱语义和本地怎么校验。

## Reference 完整示例

语言参考中，独立可运行的正例可以在围栏前单独写一行 `<!-- z42-check -->`，后面依次放 `z42` 源码块和 `text` 预期输出块，两块间仅留空白。参照 [泛型类型](https://z42-lang.github.io/z42/reference/language/generic-types.html)。片段、伪代码和故意报错的示例不标记。

- `xtask test docs examples reference --sdk <目录>` 只重放这些程序。无筛选的 `xtask test docs examples` 也会运行它们。`--book-only` 只检查 Learn 引用。
- 每个程序使用独立临时目录和 HOME，固定执行 `z42 run main.z42`。退出码非零、超时、标准错误非空、输出不符均失败。只统一换行符。预期块按文本比较，不解析成命令，也不随 `--bless` 改写。
- `xtask check docs` 比较词法器的关键字注册项、解析器与协议表中的符号和方法名，对照 Reference 中的关键字与重载表。检查读取当前源码的词法记号。若改变注册方式或表格布局，需要同步调整 `scripts/src/test/docs/reference.z42` 和测试。
- 同一检查写出 `artifacts/reports/language-coverage.md`，按语言参考页列出 Learn 章节中的直接站点链接。不含代码块和侧栏。缺少链接只提示阅读路径可能有缺口，不据此判断教程是否讲过该主题，也不阻断构建。

## 会话脚本（`*.console`）

文件内容就是书上渲染的终端画面：

```text
$ z42 run -- 小明
Hello, 小明!
$ z42 run
z42c build: 1 error(s) in ./src/Main.z42
  ./src/Main.z42(6,5): E0401: undefined: Consle
[exit: 1]
```

| 写法 | 含义 |
|------|------|
| `$ <命令>` | 一步。只允许 `z42 …` 与内建 `cd` / `cat` / `ls`；参数按空白切分，支持引号；不经过 shell |
| 其后的行 | 期望输出（stdout 在前、stderr 在后） |
| `[stderr]` | 紧随命令单独一行，要求标准输出为空，后续期望只匹配标准错误。出现标准输出时 `--bless` 也会失败 |
| `[exit: N]` | 期望退出码（块末独占一行；省略 = 0） |
| `[..]` | 匹配一行内任意字符（版本号、耗时等会变的内容） |
| `...`（独占一行） | 匹配零到多行 |
| `[ROOT]` | 沙箱根目录（输出里出现绝对路径时） |
| `# ANCHOR: name` / `# ANCHOR_END: name` | 把一个脚本拆成几段分别 include 到页面不同位置 |

- 沙箱：临时目录里放脚本所在目录的副本，环境变量清空（只留 PATH / HOME 等），每步默认超时 120 秒。
- 会话之间默认按 CPU 数并行调度，每个会话内的命令保持顺序；每条会话使用独立沙箱和 HOME。结果与错误按脚本路径的字典序输出，工作线程异常也判失败。
- `--jobs N` 指定本进程的会话并发度，`0` 为自动、`1` 为串行，负数报错；不限制 CI job 数量。`--bless` 始终串行，避免重叠示例目录在复制与改写期望之间互相影响。
- `ls` 按字典序列出、隐藏以 `.` 开头的条目、目录带 `/`；`cat` 原样输出文件。

## 校验与更新

```bash
xtask build toolchain && xtask package dev-sdk          # 先有一个当前源码的 SDK（artifacts/.z42）
xtask test docs examples                                # 书↔示例引用校验 + 重放全部会话脚本
xtask test docs examples getting-started/hello-world    # 只跑一章
xtask test docs examples --jobs 1                       # 串行重放，便于复现和对比
xtask test docs examples --book-only                    # 只校验引用（不需要 SDK）
xtask test docs examples <path> --bless                 # 输出确实该变时：用实际输出改写期望，再人工审阅 diff
```

- 失败时报告脚本位置、命令、期望 / 实际逐行对照，并保留沙箱目录供排查。
- `--bless` 整块替换期望输出，不保留 `[..]`——改写后检查 diff，把会变的部分改回通配符。
- 本地预览：`cd docs/learn && mdbook serve --open`。发布：合入 main 后 `deploy-book.yml` 构建到 `https://z42-lang.github.io/z42/learn/`，代码 include 在构建时展开，发布出去的就是 main 上已通过校验的代码。

## playground（预留）

代码块信息串可写 ` ```z42,example=<examples 下相对路径> `（mdBook 保留为 CSS class），将来 playground
按钮据此跳转并拉取**完整工程**运行。门禁已校验该路径存在；按钮本身待 playground 就绪后再加。
