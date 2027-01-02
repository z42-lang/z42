# z42.package 包管理库

## 职责

为 `z42 package` 提供打包、缓存、源码下载和依赖恢复功能。为 SDK 命令解析发行索引，下载和安装 Runtime、Workload 及编辑器扩展。编译容器和字节码由 [z42.binary](../../compiler/z42.binary/) 读写。

## 功能索引

| 文件 | 职责 |
|---|---|
| `src/PackageArchive.z42` | 收集清单声明的内容，读写和校验 TAR + Zstd 分发包 |
| `src/PackageLayout.z42` | 补全独立目录的默认区段，将打包输入的 `from` 和 `to` 转换为包内相对路径 |
| `src/PackageCache.z42` | 按 SHA-256 缓存、列出、重新校验和移除库分发包 |
| `src/PackageTarget.z42` | 按目标平台、ABI 和版本选择完整的 Native 文件组 |
| `src/PackageRestore.z42` | 按 `.zbin` 的 DEPS 从缓存恢复库和资源，拒绝歧义和冲突 |
| `src/PackageTree.z42` | 保留解析时的库引用，显示依赖关系和提供库的包 |
| `src/PackageSource.z42` | 独立获取固定 Git 提交或校验源码归档 |
| `src/ReleaseIndex.z42` | 读取指定发行版的索引，查询三类资产 |
| `src/ReleaseDownload.z42` | SDK 发行标签、HTTP 获取、摘要校验、解包和安装替换 |

## 基础用法

调用方打开一次 `ReleaseIndex`，按目标查询资产，再交给 `Install`。三类组件只接受 `.zpkg`，安装时校验摘要和包内角色。调用方提供安装目录，也可在替换前验证解包后的文件。

## 如何测试验证

`xtask package sdk --verify` 检查 SDK 只有一份共享库，发行包夹具覆盖浏览器组件和编辑器扩展的下载。

## 关联文档

- [SDK 打包](../../../docs/internals/src/devinfra/packaging.md)
- [编辑器集成](../../../docs/internals/src/toolchain/editor-integration.md)

## 依赖关系

使用标准库 HTTP 客户端、归档和 SHA-256，通过 z42.project 读清单，通过 z42.binary 校验托管文件。SDK 将它装在 `programs/package/`，由 launcher 和 `z42d` 共同加载。
