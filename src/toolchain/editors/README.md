# 编辑器扩展

## 职责

按宿主维护编辑器扩展的清单、客户端代码和宿主测试。诊断、导航和调试客户端通过 SDK 的 `z42d` 接入。

## 功能索引

| 目录 | 职责 |
|---|---|
| [vscode/](vscode) | VS Code 的语法高亮、语法诊断、导航和源码调试 |
| [remote/](remote) | Browser、Android、iOS 与嵌入式调试宿主接入 |
| [neovim/z42.lua](neovim/z42.lua) | nvim-dap 本地启动与远程附加配置 |

## 基础用法

`z42d install vscode` 下载并安装 SDK 对应版本的扩展。仓库内用 `xtask setup vscode` 生成语法文件并链接工作区扩展。

Neovim 安装 nvim-dap 后，在配置中用 `dofile` 加载 `neovim/z42.lua` 的绝对路径。保留相邻的 `vscode` 目录，确保 PATH 能找到 `node` 和 `z42d`。本地启动选择编译好的包，远程附加使用端口 4711、环境变量 `Z42_DEBUG_TOKEN` 及可选的 `Z42_DEBUG_ORIGIN`。其他 DAP 客户端也可用 stdio 启动 `z42d dbg --dap` 进行本地调试，或用 `node /path/to/vscode/remote-dap.js` 进行远程附加。

## 如何测试验证

运行 `xtask check vscode-syntax` 和 `xtask package sdk --verify`。宿主测试命令见 [VS Code 扩展](vscode)。

## 关联文档

- [编辑器集成](../../../docs/internals/src/toolchain/editor-integration.md)
- [命令参考](../../../docs/reference/src/toolchain/cli-z42c-z42b.md#z42d-install-target)

## 依赖关系

扩展调用 SDK 的 `z42d lsp` 和 `z42d dbg --dap`。发布汇总从扩展清单生成归档。
