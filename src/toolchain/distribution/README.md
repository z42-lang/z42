# 发布资产客户端

## 职责

为 SDK 命令下载发布索引和归档，并在调用方提供摘要时校验 SHA-256。

## 功能索引

| 文件 | 职责 |
|---|---|
| `src/ReleaseDownload.z42` | HTTP 获取、重定向和归档摘要校验 |

## 基础用法

调用方解析相应的发布索引条目，并把资产文件名与摘要传给 `ReleaseDownload.Archive`。

## 如何测试验证

`xtask package sdk --verify` 通过发行包夹具检查编辑器扩展下载和摘要拒绝路径。

## 关联文档

- [SDK 打包](../../../docs/internals/src/devinfra/packaging.md)
- [编辑器集成](../../../docs/internals/src/toolchain/editor-integration.md)

## 依赖关系

使用标准库 HTTP 客户端及 SHA-256，由 launcher 和 `z42d` 消费。
