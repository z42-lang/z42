# 开发基础设施

第一次从源码构建时，先准备种子 SDK 和 `xtask`。已有开发环境时，按这次要完成的任务选入口。

| 任务 | 从这里开始 | 预期结果 | 遇到问题 |
|---|---|---|---|
| 首次构建 | [开发环境准备](dev-setup.md) | 能运行 `./xtask` 并从源码构建各组件 | [检查构建顺序与依赖](build.md) |
| 按改动选测 | [按改动规划流程](flows.md) | 能从计划中看出哪些文件触发了哪些检查 | [区分开发时选测和提交前验证](testing.md) |
| 定位 CI 失败 | [CI 拓扑与本地复现](ci.md) | 找到失败的 job、前置产物和对应的本地命令 | [追踪失败的 GREEN 阶段](test-gate.md) |
| 修改文档 | [文档与静态检查](testing.md) | 文档检查通过，涉及的学习手册示例可重放 | [排查示例和会话脚本](learn-examples.md) |
| 比较优化前后性能 | [性能基准与回归门禁](benchmarking.md) | 取得同一 runner 的 A/B 结果和复测结论 | [对照 CI 触发条件](ci.md) |
| 排查发布失败 | [发版流程](release.md) | 确认目标平台应有的包和校验结果 | [排查打包步骤](packaging.md)或[格式变更后的自举](format-bump.md) |

## 深入了解

- **构建与调试**　[xtask](xtask.md) · [平台构建](build-platforms.md) · [产物目录布局](artifacts-layout.md) · [调试手法](debugging.md)
- **测试组织**　[测试流水线](test-pipeline.md) · [测试用例组织规范](test-layout.md) · [声明式夹具](fixture-harness.md)
- **仓库约定**　[本仓命名与目录约定](repo-conventions.md)适用于 z42 仓库本身。用户程序的命名规则见语言参考。

本部分介绍仓库如何组织和运行测试。反射发现、runner 协议和平台后端见[测试体系](../testing/index.md)。
