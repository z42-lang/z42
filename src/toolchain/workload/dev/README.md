# workload/dev — 开发与测试能力 workload（按需下载）

## 职责

承载平台无关的**开发脚手架与测试运行能力**（`z42 workload install dev`）：

1. **工程模板集**（`templates/`）：`hello-world`、`lib`、`plugin`、`workspace` 等项目脚手架模板，供 `z42 new [<name>] [--template|-t <tpl>] [--list]` 发现与渲染（支持 `{{name}}` / `{{namespace}}` 占位符及 `_gitignore` → `.gitignore` 映射）。
2. **跨平台测试运行器载荷**（`agent/`）：on-device test-agent（`z42.testagent.zpkg`，一份 z42 字节码，经嵌入式 z42vm 在各平台执行同一套 `Std.Harness.Runner` / `BundleRunner`）。
3. **跨平台嵌入契约夹具**（`fixtures/`）：各平台 R1–R7 嵌入契约测试共用的 `hello` 与 `multi_line` 示例工程（仅仓库内测试消费，不打入发布归档）。

**边界**：平台专属的嵌入宿主壳（`Z42TestHost.swift` / `.kt` / `testhost.c` / `run.js`）归各 `workload/<plat>/`，随对应平台 workload 下载；本目录只收平台无关的模板、test-agent 与共享测试夹具。

## 功能索引

| 功能 | 入口 / 文件 |
|------|-----------|
| 工程模板（`hello-world` / `lib` / `plugin` / `workspace`） | `templates/<name>/`（由 `src/toolchain/builder/src/builder_new.z42` 发现并渲染） |
| test-agent（命令 → 跑测试 → 结构化报告） | `agent/src/agent.z42` 的 `Z42.TestHost.Agent.Main` |
| agent 工程（`z42.testagent.zpkg`） | `agent/z42.toml` |
| 跨平台 R1–R7 嵌入契约夹具 | `fixtures/{hello,multi_line}.{z42,z42.toml}` |
| bundle 执行核（agent 与 z42b 共用） | `Std.Harness.BundleRunner.RunBundle`（`src/libraries/z42.harness`） |

## 基础用法

```bash
# 查看与使用工程模板
z42 new --list
z42 new my-app                         # 默认 hello-world
z42 new my-ws --template workspace     # 多成员工作区骨架

# 编译 test-agent → z42.testagent.zpkg
z42c build src/toolchain/workload/dev/agent/z42.toml --release
```

test-agent 通过转发的 `-- <args>` 接收一次性命令 `<target> [format] [out-path]`：

```bash
z42vm z42.testagent.zpkg -- <target-test.zbc> json                  # 单模块 → stdout
z42vm z42.testagent.zpkg -- <target-test.zbc> json /tmp/report.json # 单模块 → 写文件
z42vm z42.testagent.zpkg -- bundle-manifest.json pretty             # 测试包（聚合 golden + unit）
```

## 如何测试验证

```bash
xtask package workload dev [--archive] # 产出 z42-workload-<version>-dev/（z42.testagent.zpkg + templates/ + manifest.toml）
xtask test toolchain                   # z42b 测试调度与 bundle-host 冒烟
xtask test app desktop                 # 经 test-agent / host 跑嵌入语料与 R1–R7 契约
```

## 关联文档

- workload 分发模型：[workload-distribution](../../../../docs/internals/src/toolchain/workload-distribution.md)
- 测试流水线两层模型：[test-pipeline](../../../../docs/internals/src/devinfra/test-pipeline.md)、[embedded-app-run](../../../../docs/internals/src/testing/embedded-app-run.md)
- 用户命令契约：[`z42` 命令面](../../../../docs/reference/src/toolchain/cli-z42.md)

## 核心文件

| 文件 / 目录 | 职责 |
|------------|------|
| `templates/{hello-world,lib,plugin,workspace}/` | `z42 new` 工程脚手架模板目录 |
| `agent/src/agent.z42` | test-agent：单模块 `Runner.RunModule` / bundle `BundleRunner.RunBundle` |
| `agent/z42.toml` | agent 可执行包清单 |
| `fixtures/` | 跨平台 R1–R7 嵌入契约共用 z42 夹具 |
