# toolchain/workload — 平台相关能力束（按需下载）

## 职责

承载按需下载的 **workload**，分两类：**平台 workload**（`ios` / `android` / `wasm` / `desktop`）把 runtime 产的平台无关 `app.zpkg` + 原始库包装成各平台可发布/可导出的工程与产物；**能力 workload**（`dev`）提供跨平台共享的开发脚手架模板（`templates/`）与 on-device test-agent（`z42.testagent.zpkg`），外加各平台嵌入契约测试共用的 `fixtures/`。**按需 `z42 workload install <name>`** 下载。

立柱（见 [platform-export-lifecycle.md](../../../docs/internals/src/toolchain/platform-export.md)）：**`z42 build` 一次产平台无关 `app.zpkg`，零 workload；`export`/`publish`/on-platform `test` 才分叉并门控对应平台 workload。**

Runtime 提供 VM、宿主接口和各目标的原生库。workload 提供平台绑定、发布管线、脚手架及 R1–R7 契约测试。各平台 README 记录实际支持的执行模式和组装方式。 [统一 C SDK](../../runtime/include/README.md) · [平台嵌入契约](../../../docs/internals/src/toolchain/platform-contract.md)
与 `launcher/`（SDK）的区别：launcher = `z42` CLI core（install/build/run...），引导关键、baked-in；本模块 = 平台命令（publish/export/工程生成），目录发现、按需装。

不做：VM 执行引擎（归 `runtime/`）；CLI core（归 `launcher/`）。

## 功能索引

| 子目录 | 内容 |
|------|------|
| [android/](android) / [ios/](ios) / [wasm/](wasm) | 平台 workload（appbuilder + platform）|
| [desktop/](desktop) | 桌面 workload：apphost stub + C-ABI 契约测试 |
| [dev/](dev) | 能力 workload：`templates/`（`z42 new` 工程模板）+ `agent/`（on-device test-agent）+ `fixtures/`（各平台共用夹具） |

## 目录结构

每个平台一个独立目录直接挂 `workload/` 下，平台内按关注点分子目录：

```
workload/<plat>/          # ios / android / wasm（desktop 见下）
├── appbuilder/   # z42 workload handler（: WorkloadBase）+ export.z42 —— 发布管线的平台实现
└── platform/     # Swift / Kotlin / JS 绑定与该平台的 R1–R7 嵌入契约测试
                  #（ios `Tests/`、android `z42vm/src/androidTest/`、wasm `tests/`）
```

> 四**平台** workload：`ios` / `android` / `wasm`（含 target runtime pack）/ `desktop`。分发模型见 [workload-distribution.md](../../../docs/internals/src/toolchain/workload-distribution.md)。
>
> **desktop 不套上面这个模板**：它复用宿主 runtime ⇒ 既没有 runtime pack，也**不需要 export**
> （`export.z42` 才是那三个 appbuilder 里唯一的活代码，被 `launcher_export.z42` 调用）。
> 它没有 `appbuilder/`（apphost patcher 的实现只有 z42b 内联的那一份）。
> 它**有** `platform/apphost/`（per-RID apphost stub 的 Rust 源，打进 `z42-workload-desktop` 包，
> `z42 publish` 必需）、`shell/`（测试壳 C 源）与 `tests/`（R1–R7 C harness，见其 README）。
>
> 另有一个**非平台的能力 workload**：[`workload/dev/`](dev)——「开发脚手架与测试运行」能力
> （`z42 workload install dev`；平台无关，`host:["*"]`，无 per-RID runtime pack），内含：
> - `templates/`：`hello-world` / `lib` / `plugin` / `workspace` 工程模板集，由 `z42 new` 发现与渲染；
> - `agent/`：on-device test-agent（`z42.testagent.zpkg`），一份字节码全平台共享；
> - `fixtures/`：各平台 R1–R7 嵌入契约测试**共用**的 z42 夹具（`hello.z42` / `multi_line.z42` 及其 `.z42.toml`），由 `xtask test app <plat> assets` 编译并喂给各平台测试壳。

## 如何测试验证

```bash
xtask build workload                  # 构建 4 个平台 workload 库
xtask test app all               # 各平台 R1–R7 嵌入契约（wasm / ios / android / desktop）
xtask test app desktop                   # 经 test-agent 跑嵌入语料
```

各平台细节见各自 README。

## 关联文档

- 设计与机制：[platform-export.md](../../../docs/internals/src/toolchain/platform-export.md)、[workload-distribution.md](../../../docs/internals/src/toolchain/workload-distribution.md)、[platform-contract.md](../../../docs/internals/src/toolchain/platform-contract.md)

## 依赖关系

- 依赖 `runtime/`（原始库 + C ABI 头）；被 `launcher` 的目录发现注册为平台命令。
