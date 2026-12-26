# z42 代码与组织规范

> 适用于仓库内所有 `.z42` 源码（`src/compiler/`、`src/libraries/`、`src/toolchain/`、`scripts/`）。
> 跨语言共同陷阱见 [common-pitfalls.md](common-pitfalls.md)；Rust VM 见 [runtime-rust.md](runtime-rust.md)；
> 自举种子与格式纪律见 [bootstrap-and-formats.md](bootstrap-and-formats.md)；目录 README 模板见 [readme-writing.md](readme-writing.md)。

---

## 一、代码规模与类型拆分

- **文件与函数行数**：`.z42` 源文件的软限与硬限以编译器内建 `style.fileLines` / `style.fileLinesHard`、`style.fnLines` / `style.fnLinesHard` 为准（各包清单 `[lints]` 启用，见[编译期扩展](../../reference/src/toolchain/compile-time-extensions.md)），本文件不抄数值。测试文件不计入硬限，但明显过长时仍应按功能拆分。
- **类型规模与 `partial` 拆分**：类型按职责组织，优先抽协作对象；职责确属同一大类型时再用 `partial` 按关注点分片（每片一文件）。同名重载组放同一片，新重载追加在组尾，不为摊行数把无关方法塞进新 partial。
- **执行方式**：新增代码超软限时评估拆分，超硬限时本轮解决。历史 `[Suppress]` / `#suppress` 保留理由并在拆分后删除；**禁止给新越界加豁免**（见 [philosophy.md](philosophy.md#设计完整性原则必须遵守)）。与本轮目标无关的大范围整理另开 `refactor` PR。

---

## 二、编译器（`src/compiler/`）

- **入口与目录**：将包的主要调用入口放在 `src/` 根目录，按职责组织实现。只有一个文件的目录优先合入相邻模块，独立契约、生成代码等有明确边界时可以保留。移动入口时同步核对 README、脚本、路径选测和跨版本基线读取。
- **命名与拆分**：名称说明处理对象和行为，成对的读写类型共用格式名，如 `ZsymReader` / `ZsymWriter`。上下文已明确时省去重复前缀。按职责拆分大类，分部文件保留类型名前缀，入口保留编排与共享状态。检查分部类字段初始化和自举结果。
- **接口与可见性**：按调用方需要定义契约，跨包提供稳定入口，包内协作优先用 `internal` 或 `private`。收窄前检查工具链、插件和种子 SDK 调用。只有一个实现且没有替换需求时，直接使用具体类型。

- **只用种子可编译的语言子集**：沿用[编译器自举 · 受限写法约定](../../internals/src/compiler/self-hosting.md)，不引入临时绕过或未经评估的依赖；确需新语言能力时先按 workflow 取得方案授权，再按 [bootstrap-and-formats.md](bootstrap-and-formats.md) 分阶段引入。
- **编译器零 `extern` / `[Native]`**：`src/compiler/**` 不直接绑 VM builtin，所需能力调 `z42.core`（或独立非必需库）的公开 API；缺原语先在 core 补齐（见[包划分 · extern 落点](../../internals/src/stdlib/organization.md#extern-落点只有两处)）。
- **Parser 遇错不抛异常**：记录诊断后继续解析。错误码集中登记（见[错误码体系](../../internals/src/compiler/error-codes.md)），消息面向语言使用者，不暴露内部符号名。

---

## 三、标准库（`src/libraries/`）

- **域物理隔离**：`src/libraries/` 只放面向应用开发者的 `Std.*` 用户标准库；编译器域（`Z42.*`）留在 `src/compiler/`，禁止混入 `src/libraries/`（见[包划分与依赖层级](../../internals/src/stdlib/organization.md)）。
- **DAG 与 `extern` 收口**：包依赖图必须无环且 `z42.core` 在底；`[Native]` / `extern` 仅允许落在 `z42.core` 与独立原生封装包，禁止在普通上层库随意新增 VM builtin（见[实现分层与 native 预算](../../internals/src/stdlib/architecture.md)）。
- **接口面收敛与文档覆盖**：新增 API 遵循 Source × Operation 漏斗（如 `Std.IO.Stream`，具体操作放非 virtual 基类），避免接口随维度 `m×n` 爆炸（见[stdlib 接口面设计准则](../../internals/src/stdlib/api-guidelines.md)）；公开 API 必须带 `///` 并通过 `xtask check doc-lints`。

---

## 四、工具链与脚本（`src/toolchain/`、`scripts/`）

- **`build` 永不分叉**：`z42c build` 始终产出平台无关的 `.zpkg`，不引入 `--rid` 旗标；平台分叉只发生在 `export`、`publish` 与设备侧 `test`（见[平台发布与导出](../../internals/src/toolchain/platform-export.md)）。
- **`xtask` 与 `flows.toml` 改动纪律**：修改 `scripts/src/common/` 等共享 helper 会经 `flows.toml` 扩散触发所有消费者验证，非必要不让窄检查脚本反向依赖公共模块；改 `scripts/` 或 `scripts/flows.toml` 后必跑 `xtask check xtask` 与 `xtask flow check`（机制见[按改动规划流程](../../internals/src/devinfra/flows.md)）。

### 工具链三层委派原则（CI → xtask → SDK 工具）

- **CI 尽量调用 `xtask`**：不得把构建、测试、校验、打包或发版业务逻辑写进 workflow 内联 shell；落成 `xtask` 命令让本地开发与 CI 共用同一套入口。
- **`xtask` 尽量调用 SDK 工具（`z42` / `z42b` / `z42c`）**：通用编译、构建、测试调度、清单校验与打包能力优先补强到 SDK 工具而非在 `scripts/` 里平行实现，持续通过 dogfooding 完善 SDK。
- **改动 Rust 构建或打包时，先验证 Cargo 的原生产物**。优先用配置表达规则，仅在原生工具无法满足需求时给 `xtask` 增加处理。分工和验收依据见 [xtask 三层委派原则](../../internals/src/devinfra/xtask.md)。
- 冷启动种子和 CI runner 基础设施的边界也见上文链接。
