# z42b 命令行夹具

## 职责

每个目录是一个最小工程。`expect.toml` 声明要执行的 z42b 命令及退出码、输出、产物断言，
由 `xtask test toolchain builder` 复用通用夹具引擎执行；新增常规用例无需修改 xtask。
涉及过期父包副本、`--reuse-parent` 或插件执行顺序的测试仍由 `scripts/src/test/toolchain/targets.z42` 驱动。

## 工具与占位符

默认工具 `z42b` 使用开发树 VM、builder 与 stdlib，在用例目录执行。参数中的 `{case}` 是
用例暂存目录，`{vm}` 是开发树 VM 路径，`{rid}` 是当前宿主 RID。

夹具整棵树每轮重置后复制到 `artifacts/intermediate/toolchain/builder/tests/fixtures/z42b/`，
源码树不写入产物。`--list` 用例在构建前执行，验证不会创建 `artifacts/` 或 `dist/`。

## 功能索引

| 用例 | 验证内容 |
|---|---|
| `empty-glob`、`manifest-sections`、`orphan-source` | 编译失败的收尾、配置继承和未发现测试的错误 |
| `no-tests`、`dev-target-internal` | 无测试正常退出；只列目标、不编译执行；`--examples` 只露出父包公开面、拒绝父包 `internal` 并产出 JSON 错误条目 |
| `auto-entry` | 自动发现静态 Main、保留退出码、报告入口歧义，存在标注时优先运行反射用例 |
| `json-report` | 单目标报告转义失败信息，批量报告含各目标结果，夹具与入口日志走 stderr；`--report-dir` 另写 JUnit（单目标 `junit.xml`、多目标各一个文件），说明不进 json 的 stdout；配了 `output_dir` 时目标产物跟着它走、`clean` 删得到 |
| `discovery-exclude` | 目录目标保留辅助源码并排除指定文件，全排除时正常退出，有剩余未认领源码时报错 |
| `nested-project` | 父工程检查测试和基准时识别子工程清单；子工程可以单独运行 |
| `parent-path-deps` | 从零构建父包的传递路径依赖，验证反射测试和独立进程基准 |
| `dev-target-path-deps` | 从零构建测试和基准的路径依赖，批量运行使用同名依赖的反射目标 |
| `nested-prebuilt` | 验证可执行工程、反射测试和独立进程基准能加载预编译包及其传递依赖 |
| `build-hooks`、`hook-*` | hook 输入、hook/analyzer 源集与依赖携带插件编译加载、插件构建失败 |
| `carry-unresolvable` | 携带条目解析不了时构建失败并给出原因，不以未捕获异常收场 |
| `diag-severity-per-item` | 同一个文件既有错又有警告时，警告仍按警告呈现，不进 `compile failed` 段 |
| `manifest-checks` | 清单级判据对 z42b 也生效：旧形状的 `[profile.X]`、非法 `deploy`、`[plugins]` 的 path 指回本工程致命，未知旋钮名与声明了标准库包只警告 |
| `workspace-default` | 默认成员、依赖顺序、`--workspace` 全成员构建；成员的测试与示例目标产物默认落 `<输出>/debug/{tests,examples}`，示例可解析并运行兄弟成员依赖，`clean` 一并删得到 |
| `workspace-reflective-targets` | 工作区多个成员的测试可以包含相同全名的类型；多成员的工作区拒绝 `--report-dir` |
| `workspace-parallel` | 完整菱形图、共享叶子一次、预算、串并行字节一致、失败阻断与环图拒绝 |

## 如何测试验证

```bash
xtask test toolchain builder --no-build
```

## 关联文档

- [声明式夹具格式](../../../../../../docs/internals/src/devinfra/fixture-harness.md)
- [测试用例组织规范](../../../../../../docs/internals/src/devinfra/test-layout.md)
