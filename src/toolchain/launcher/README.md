# toolchain/launcher — `z42` 命令

## 职责

SDK 的唯一命令入口 `z42`：新建 / 构建 / 运行 / 测试工程、发布应用、管理平台 workload。
`new` / `build` / `test` / `bench` / `clean` 单向转发给 z42b，`repl` 转发给 z42i，`doc` 转发给 z42d；`run` / `publish` / `export` / `workload` / `toolchain` 在本组件内实现（其中 `run` 与 `export` 的编译步骤、桌面端 `publish` 的 apphost 生成同样委派给 z42b）。
不管理多个运行时版本（SDK 单版本，运行应用用同址 `bin/z42vm`），不做自更新（由安装脚本负责）。

`z42` 本身是通用 apphost stub（`src/toolchain/workload/desktop/platform/apphost`），打包时 patch 成
payload=`programs/launcher/launcher.zpkg`；本目录只有 launcher 核心的 z42 源。

## 功能索引

| 功能 | 入口 / 文件 |
|------|-----------|
| 声明式命令树、路由、转发 z42b / z42i / z42d、`help` | `src/launcher_cli.z42` 的 `_runLauncher` / `LauncherCommand` |
| SDK 布局解析（`_home` / `_sdkVm` / `_sdkLibs` / `_sdkBin`） | `src/launcher.z42` |
| `run`（工程 / 示例 / 单文件构建、`-p` 选成员、`--release` → z42vm） | `src/launcher_run.z42` 的 `_cmdRun` |
| `version` | `src/launcher.z42` 的 `_cmdVersion` / `_versionText` |
| `publish` / `export`（含工程定位与 Wasm 组件准备） | `src/launcher_export.z42` |
| `package pack / inspect / unpack` | `src/launcher_package.z42` |
| `toolchain install / list / doctor / path / uninstall` | `src/launcher_toolchain.z42` |
| `workload install / list / uninstall` | `src/launcher_workload.z42` |
| 类库包管理、Workload 和 Runtime 的发行资产查询、下载与安装 | [z42.package](../package/) |

## 基础用法

```bash
z42 new hello && cd hello
z42 run                 # 构建并运行当前工程
z42 run --example demo  # 构建并运行示例目标
z42 build --release
z42 test
z42 --version
z42 help run
```

完整命令参考见 book [z42 命令参考](../../../docs/reference/src/toolchain/cli-z42.md)。

## 如何测试验证

```bash
xtask package sdk --no-build            # 打出 SDK 包（含 launcher）
xtask package workload                  # desktop workload 的 apphost stub（发布类夹具要用）
DIST_SMOKE_ONLY=launcher xtask package sdk --verify# 只跑命令行路径的发行包夹具（新手路径 / 单文件 / run / repl）
xtask package sdk --verify                          # 完整：全部发行包夹具 + 打包 goldens
```

用例是 `tests/fixtures/package/` 下的声明式夹具（每个子目录一个最小工程 + `expect.toml`，工具与占位符见该目录
README）：新手路径（new → run → build → clean / 版本 / 帮助 / 错误路径）、单文件运行、`run --bin/--example/--release/-p/--set`、`repl`、
桌面发布、发布态 analyzer 与 build hooks。

## 关联文档

- 命令参考（用户面，唯一权威）：[docs/reference/src/toolchain/cli-z42.md](../../../docs/reference/src/toolchain/cli-z42.md)
- apphost 机制与运行时探测：[docs/internals/src/toolchain/launcher.md](../../../docs/internals/src/toolchain/launcher.md)
- 工程定位 / 产物布局实现：`src/compiler/z42.project/src/{ManifestLocator,BuildLayout}.z42`

## 核心文件

| 文件 | 职责 |
|------|------|
| `src/launcher.z42` | Main、SDK 布局、`version` |
| `src/launcher_run.z42` | `run` 参数解析、单文件清单合成、工程 / 示例构建与 VM 启动 |
| `src/launcher_cli.z42` | 命令树、路由、转发 |
| `src/launcher_export.z42` | `publish` / `export` |
| `src/launcher_ide.z42` | VS Code 源码工作区、任务和调试配置 |
| `src/launcher_mobile_static.z42` | 移动端静态库与组件注册头文件 |
| `src/launcher_workload.z42` | `workload` 子命令 |
| `z42.toml` | launcher 工程清单（产出 `launcher.zpkg` + 根 `z42` apphost） |
| `tests/fixtures/package/` | 发行包夹具（`xtask package sdk --verify` 在打包出的 SDK 上跑；格式见该目录 README） |
