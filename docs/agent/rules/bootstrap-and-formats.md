# 自举种子、格式 bump 与编译器指纹纪律

> 触发条件：改动自举构建链（`z42c` / `xtask` / `stdlib` 供种与构建）、让仓内源码使用新语法 / 新清单键 / 新 API、
> 或改动 `.zbc` / `.zpkg` wire 格式与编译器输出。
>
> **完整判定表与分步执行清单见 [bootstrap-format-change](../skills/bootstrap-format-change/SKILL.md)**。
> 机制、四约束轴、格式版本常量与本地重建配方见书内唯一 SoT：
> [编译器自举](../../internals/src/compiler/self-hosting.md) ·
> [格式 bump 清单](../../internals/src/devinfra/format-bump.md) ·
> [编译器缓存身份](../../internals/src/compiler/compiler-fingerprint.md) ·
> [CI 拓扑](../../internals/src/devinfra/ci.md)。

## 四条红线（必须遵守）

1. **删种子兜底与替代来源同 PR 落地**：`z42c`、`xtask`、`stdlib` 互为前置，删除任何构建期兜底必须与「为所有本地及 CI 冷启动入口提供替代种子」在同一个 PR 完成，且不与格式 bump 踩在同一周期。
2. **`support` 先行，晚一个 nightly 再 `use`**：当前源码须能被已发布种子编译。源码消费新语法、新清单键或新 API 必须拆两步，按 nightly 是否**包含**支持提交（而非天数）决定切换时机；过渡共存按[兼容规则的种子例外](philosophy.md#不为旧版本提供兼容)记录移除条件并在切换后删除。
3. **自举边界与冷启动必检**：改 `z42c` 前端 / codegen / 格式 writer、加新语法、bump 格式或新增 / 收敛运行期自依赖库后，必须跑自举边界检查（命令见[怎么跑测试](../../internals/src/devinfra/testing.md)）；涉及运行期自依赖库变更还须本地冷启动验证。
4. **wire 格式 strict-pin + 同提交 bump minor**：改了 `.zbc` / `.zpkg` wire 布局须同提交更新 writer / reader 版本号、重生入库字节基线并按[格式 bump 清单](../../internals/src/devinfra/format-bump.md)自检，不写旧格式兼容代码（只修非格式 bug 不 bump）。编译器语义变更同步核对[编译器缓存身份](../../internals/src/compiler/compiler-fingerprint.md)。
