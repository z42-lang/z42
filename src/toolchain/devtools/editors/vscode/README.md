# toolchain/devtools/editors/vscode — VSCode z42 语言扩展

## 职责

VS Code 扩展提供语法高亮、语言编辑配置以及未保存文档的编译器语法诊断。客户端使用扩展宿主内置的 Node.js，无需安装 npm 依赖。脚本和模型可直接使用 SDK 的 `z42d query diagnostics` 或 `z42d lsp`。

## 功能索引

| 功能 | 入口 / 文件 |
|------|-----------|
| 语言注册（id `z42`、`.z42` 后缀） | `package.json` |
| 诊断客户端与标准输入输出传输 | `extension.js`、`connection.js` |
| 语法高亮 grammar（生成产物，勿手改） | `syntaxes/z42.tmLanguage.json` |
| grammar 模板（高亮规则的编辑处） | `syntaxes/z42.tmLanguage.tpl.json` |
| 注释/括号/缩进/包围对 | `language-configuration.json` |
| 生成 + 安装 | `xtask setup vscode`（`scripts/src/setup/vscode.z42`） |
| 防漂移检查（GREEN gate） | `xtask check vscode-syntax` |

## 基础用法

```bash
xtask setup vscode   # 重新生成 grammar + symlink 到 <repo>/.vscode/extensions/z42.z42-lang
# 重载 VSCode 窗口即生效；首次会提示信任/启用 workspace 扩展（需 VSCode ≥1.89）
```

装在**项目目录**而非用户目录（User 裁决：工作区本地扩展）：随仓库走、
不污染 `~`；symlink 用相对路径，仓库整体移动不破链（已 gitignore）。
Windows：不支持自动 symlink，把本目录复制到 `<repo>\.vscode\extensions\z42.z42-lang`。

## 如何测试验证

```bash
xtask check vscode-syntax    # 生成器一致性：关键字分类穷尽 + 入库 grammar 与重新生成字节一致
```

在可信工作区打开或新建 z42 文档。扩展默认使用 PATH 中的 `z42d`，用户设置 `z42.serverPath` 可指定 SDK 可执行文件的绝对路径。诊断显示在源码与「问题」面板中。

从仓库根目录用已安装的 SDK 和 VS Code 运行扩展宿主测试：

```sh
code --extensionDevelopmentPath="$PWD/src/toolchain/devtools/editors/vscode" \
     --extensionTestsPath="$PWD/src/toolchain/devtools/editors/vscode/tests/diagnostics.js"
```

视觉验收：安装后打开任意 `.z42`（如 `examples/getting-started/hello-world/greet/src/Main.z42` 或 `src/tests/` 下的用例），核对注释/字符串（普通、raw `"""`、插值 `$"{}"`、
字符）/数字（hex/bin/`_` 分隔/指数/后缀）/关键字五组/属性 `#[...]`/运算符着色。

## 关联文档

- 机制（SoT 生成链、分类表、安装原理）：[book 编辑器集成](../../../../../docs/internals/src/toolchain/editor-integration.md)

## 核心文件

| 文件 | 职责 |
|------|------|
| `package.json` | 扩展清单、激活入口、语言配置与 SDK 路径设置 |
| `language-configuration.json` | 注释 `//` `/* */`、括号对、自动闭合、包围对、缩进规则 |
| `syntaxes/z42.tmLanguage.tpl.json` | grammar 模板：非关键字规则手写 + `__KW_*__` 占位符 |
| `syntaxes/z42.tmLanguage.json` | **生成产物**（`xtask setup vscode`），入库；勿手改 |
