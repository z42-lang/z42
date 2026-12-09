# 自举种子、格式 bump 与编译器指纹纪律

> 触发条件：
> - 改「构建工具自己也要被构建」的链路（z42c、xtask、stdlib 的构建 / 供种 / 自举路径）；
> - 让 z42c、stdlib、xtask 的源码开始使用新语法、新 API、新清单键；
> - 改 `.zbc` / `.zpkg` 的 wire 格式，或改编译器输出（codegen / 优化 / 类型检查 / lowering / 诊断）。
>
> 机制、种子来源、四约束轴、格式版本常量与本地重建清单在书里（唯一 SoT）：
> [编译器自举](../../internals/src/compiler/self-hosting.md) ·
> [格式 bump 清单](../../internals/src/devinfra/format-bump.md) ·
> [编译器缓存身份](../../internals/src/compiler/compiler-fingerprint.md) ·
> [CI 拓扑](../../internals/src/devinfra/ci.md)。本文件只放必须遵守的纪律。

---

## 一、删种子兜底：与替代来源同一个变更（必须遵守）

z42c、xtask、stdlib 互为前置，任何「从源码全新构建」的入口都必须先有一个已存在的种子。所以：

1. **删除任何构建期种子 / 兜底路径，必须和「为所有入口提供替代种子」在同一个 PR 里落地**——不拆成两步，不「先删兜底，回头再补」。
2. **「所有入口」里冷启动入口最容易漏**：本地全新 checkout，以及 CI 上每条在全新 runner 上冷建的 job（构建、打包、只下载种子就跑的 gate）。逐条核对 [CI 拓扑](../../internals/src/devinfra/ci.md) 的 job 表。
3. **本地验证可复现的冷路径，CI 验证全新 runner 的入口**：两者不能互相替代；push 后跟进 CI，失败时修复或回滚。
4. **不要和格式 bump 踩在同一周期**：格式 bump 当次本来就有 job 会红一跑，两件事叠在一起分不清是谁的锅。

## 二、support 先行，晚一个 nightly 再 use（铁律）

**当前源码须能被已发布种子编译。** 源码消费种子尚不支持的语法 / 清单键 / API 时，先发布支持，再切换使用；第二步等待 nightly **包含**支持提交。自依赖 API 的例外见下文；wire 格式 bump 按第四节与 CI 自举机制处理。

| 引入什么 | 第一步：support | 第二步：use |
|---|---|---|
| 新语法 | z42c 支持它，源码仍用种子可编译的写法 | 源码开始使用 |
| 新清单键或键改名（`z42.toml` / `z42.workspace.toml`） | 解析器认识新键（改名时新旧并存） | 仓内清单写新键 / 删旧名 |
| xtask、z42c 源用到的 stdlib 或编译器域 API | 加新 API，删改时旧 API 暂留供种子启动 | 切全部调用点，同一提交删旧 API |

- **「nightly 已包含」按提交判断，不按时间**；怎么确认见 [CI 拓扑](../../internals/src/devinfra/ci.md)。
- **z42c 运行期自依赖的那几个库**有例外：加 API 可以同一提交就用；改名、删除、给导出类型加字段仍有约束，见[编译器自举 · 轴④ 与改名](../../internals/src/compiler/self-hosting.md)。stdlib 源本身不受 API 这一维约束。
- 第一步的 PR 描述中记录消费侧的前提与收尾动作；确认 nightly 已包含支持提交后再切换调用点，同步删除已消失的过渡形态说明，不按日历天数判断种子是否可用。
- 种子所需的新旧键 / API 短期共存是[兼容规则的种子例外](philosophy.md#不为旧版本提供兼容)；必须记录移除条件，消费侧切换后删除，不扩展为长期兼容层。

## 三、自举边界检查（必须跑）

改了 z42c 的 lexer / parser / codegen / 格式 writer、加了新语法、bump 了格式，或新增 / 收敛了 z42c 运行期自依赖的库之后，跑自举边界检查（命令与判读见[怎么跑测试 · 自举边界](../../internals/src/devinfra/testing.md)）：

- 上一个 nightly 编得过当前 z42c 源 → 没越界；
- nightly 编不过、当前 z42c 编得过 → **越界**：按第二节拆成两步，或回退过早的使用。
- 运行期自依赖的问题本地 warm 验不出来，**新增 / 收敛这类库时，冷启动路径本地必验**（配方见[编译器自举](../../internals/src/compiler/self-hosting.md)），别只验 warm 就合。

## 四、格式 bump 与编译器缓存身份（必须遵守）

1. **writer 与 reader 的版本号同一个提交一起改**。pre-1.0 是 strict-pin：版本不匹配直接拒读，没有兼容回退。
2. **改了 wire 格式就必须 bump minor**，同一提交重生入库字节基线，并更新两端的格式语义与约束说明。旧产物随之全部失效是预期行为，不写任何兼容代码（见 [philosophy.md 不为旧版本提供兼容](philosophy.md#不为旧版本提供兼容)）。
3. **只修 reader / writer 的非格式 bug（不改 wire 布局）→ 不 bump**。
4. **按[格式 bump 清单](../../internals/src/devinfra/format-bump.md)完成专门自检**：可本地执行的提交前跑；仅由 CI 覆盖的检查跟进结果，不把完整 `xtask test` 当作全部格式验证。
5. 旧种子相关 CI 可能因版本失配失败；按 [CI 拓扑](../../internals/src/devinfra/ci.md) 定位、重建或重跑，不把「下一次会自愈」当作验证结论。合并条件统一按 workflow 的门禁与必需 CI 检查。
6. **编译器缓存身份**：增量缓存使用加载器提供的内容身份；编译器语义变更仍按适用范围运行自举与回归检查（详见[编译器缓存身份](../../internals/src/compiler/compiler-fingerprint.md)）。
