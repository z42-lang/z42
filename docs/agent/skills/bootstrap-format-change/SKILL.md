---
name: bootstrap-format-change
description: 编译器自举链、种子替代、support → use 分步切换与 .zbc/.zpkg wire 格式 bump 的统一判定与执行清单。触发于改动自举构建链、让编译器/stdlib/xtask 使用新语法或清单键、或修改 .zbc/.zpkg/IR 线格式时。
---

# 编译器自举与产物格式变更

> 本 skill 串联编译器自举链与 `.zbc` / `.zpkg` 格式变更的判定、分步执行与校验流程。
> 红线总纲见 [bootstrap-and-formats.md](../../rules/bootstrap-and-formats.md)；机制与配方唯一 SoT 见
> [编译器自举](../../../internals/src/compiler/self-hosting.md)、
> [格式 bump 清单](../../../internals/src/devinfra/format-bump.md)、
> [编译器缓存身份](../../../internals/src/compiler/compiler-fingerprint.md) 与
> [CI 拓扑](../../../internals/src/devinfra/ci.md)。

## 1. 先判定变更涉及哪条轴（可多选）

| 变更轴 | 命中情形 | 核心禁忌 / 策略 |
|---|---|---|
| **A. 种子 / 冷启动链路** | 改动 `z42c`、`xtask`、`stdlib` 的构建、供种或兜底路径 | 删除兜底与提供全部入口的替代种子**必须同 PR**；**不要与轴 D（格式 bump）踩在同一周期** |
| **B. 源码消费新能力（`support → use`）** | 让 `z42c`、`stdlib`、`xtask` 源码使用新语法、新清单键或新 API | 拆两步，晚一个 nightly 再 `use`（按提交判断是否已包含，不按天数） |
| **C. 编译器前端/后端或自依赖库** | 改 `z42c` 的 lexer / parser / codegen / 格式 writer，或新增 / 收敛 `z42c` 运行期自依赖库 | 必须跑自举边界检查；涉及运行期自依赖库变更须本地冷启动验证 |
| **D. `.zbc` / `.zpkg` wire 格式** | 改动 wire 布局或编码（仅修非格式 bug 不算） | strict-pin：同提交 bump minor、同步 reader/writer、重生入库字节基线、不写兼容代码 |

## 2. 按轴执行步骤

### 轴 A：删种子兜底与替代来源

1. 对照 [CI 拓扑](../../../internals/src/devinfra/ci.md) 的 job 表，逐条核对所有冷启动入口（本地全新 checkout，以及 CI 上每条全新 runner 冷建 / 打包 / 只下种子跑 gate 的 job）。
2. 确认「删除兜底」与「为所有入口提供替代种子」落在同一个 PR，不拆成先删后补。
3. 本地验证可复现的冷路径，push 后跟进 CI 全新 runner 入口，失败立即修复或回滚。

### 轴 B：`support → use` 两步切换

| 引入什么 | 第一步：support PR | 第二步：use PR（确认 nightly 包含第一步提交后） |
|---|---|---|
| 新语法 | `z42c` 支持它；仓内源码仍用种子可编译写法 | 源码开始使用 |
| 新清单键或键改名（`z42.toml` / `z42.workspace.toml`） | 解析器认识新键（改名时新旧并存） | 仓内清单写新键并删旧名 |
| `xtask` / `z42c` 源用到的 stdlib 或编译器域 API | 加新 API（删改时旧 API 暂留供种子启动） | 切全部调用点，同一提交删旧 API |

- **例外**：`z42c` 运行期自依赖库新增 API 可同提交使用，但改名、删除或给导出类型加字段仍有约束（见 [编译器自举 · 轴④ 与改名](../../../internals/src/compiler/self-hosting.md)）；stdlib 源本身不受 API 这一维约束。
- 第一步 PR 描述中写明消费侧前提与移除条件；第二步切换后同步删除过渡形态说明与短期共存代码，不留兼容层。

### 轴 C：自举边界与冷启动验证

1. 按 [怎么跑测试 · 自举边界](../../../internals/src/devinfra/testing.md) 执行自举边界检查并判读：
   - 上一个 nightly 编得过当前 `z42c` 源 → 未越界；
   - nightly 编不过、当前 `z42c` 编得过 → **越界**，必须按轴 B 拆两步或回退过早使用。
2. 新增或收敛 `z42c` 运行期自依赖库时，warm 构建测不出问题，按 [编译器自举](../../../internals/src/compiler/self-hosting.md) 本地冷启动必验。
3. 编译器语义变更涉及增量缓存时，按 [编译器缓存身份](../../../internals/src/compiler/compiler-fingerprint.md) 核对指纹与回归范围。

### 轴 D：wire 格式 bump

1. **确认是否真的改了 wire 布局**：只修 reader / writer 的非格式 bug 不 bump。
2. 同一个提交完成：writer 与 reader 版本号 bump minor → 重生入库字节基线 → 更新两端格式语义与 `docs/internals/src/formats/` 规格页、`format-bump.md`（若版本清单变）、`src/compiler/z42.package/README.md`。
3. 逐项执行 [格式 bump 清单](../../../internals/src/devinfra/format-bump.md) 专门自检（不把完整 `xtask test` 当作全部格式验证）。
4. 若旧种子相关 CI 因版本失配失败，按 [CI 拓扑](../../../internals/src/devinfra/ci.md) 定位、重建或重跑，不以「下一次会自愈」作为验证结论。
