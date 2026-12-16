# 编辑器扩展

## 职责

按宿主维护编辑器扩展的清单、客户端代码和宿主测试。诊断、导航和调试客户端通过 SDK 的 `z42d` 接入。

## 功能索引

| 目录 | 职责 |
|---|---|
| [vscode/](vscode) | VS Code 的语法高亮、语法诊断、导航和源码调试 |

## 基础用法

`z42d install vscode` 下载并安装 SDK 对应版本的扩展。仓库内用 `xtask setup vscode` 生成语法文件并链接工作区扩展。

支持 DAP 的编辑器可通过标准输入输出启动 `z42d dbg --dap`，在 `launch` 请求的 `program` 字段中指定编译好的包。远程 `attach` 使用 `z42d dbg --dap --remote`，连接参数见[远程源码调试](../../runtime/crates/z42-debugger/remote/README.md)。

## 如何测试验证

运行 `xtask check vscode-syntax` 和 `xtask package sdk --verify`。宿主测试命令见 [VS Code 扩展](vscode)。

## 关联文档

- [编辑器集成](../../../docs/internals/src/toolchain/editor-integration.md)
- [命令参考](../../../docs/reference/src/toolchain/cli-z42c-z42b.md#z42d-install-target)

## 依赖关系

扩展调用 SDK 的 `z42d lsp` 和 `z42d dbg --dap`。发布汇总从扩展清单生成归档。
