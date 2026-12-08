# Rust VM 开发规范

> 写 `src/runtime` 及 native 扩展时的**行为约束与红线**。VM 架构、分层表、C API 契约与实现细节在书里，
> 入口见[开工导航](../README.md#开工先找-readme-和书)的「虚拟机」行；四层制品分级见
> [组件化运行时](../../internals/src/runtime/componentized-runtime.md#1-库边界与四层制品分层tier-04)，
> 公开面与禁止边见[运行时模块边界](../../internals/src/runtime/module-boundaries.md)。

## 跑 cargo

- **cargo 只经 xtask 跑，或在 `src/runtime/` 目录里跑，或显式带 `--config src/runtime/.cargo/config.toml`**：
  仓库根下 `cargo … --manifest-path src/runtime/Cargo.toml` 读不到该配置，产物会落进 `src/runtime/target/`。

## crate 分层与依赖纪律（必须遵守）

四层制品分级（Tier 0–4）、允许依赖与 `cdylib` 体积预算（Core ≤ 5.0 MB）见[组件化运行时 §1](../../internals/src/runtime/componentized-runtime.md#1-库边界与四层制品分层tier-04)。

- 新建、拆分 crate 或改变接入形态前，先在目录 README 的「职责」声明所属 Tier、消费者和依赖方向。
- **严禁逆向依赖**：Tier 0 / 纯 C ABI Tier 2 组件 / Tier 3 独立原生模块禁止依赖 `z42` Core；生产 VM 不依赖具体执行组件；组件不依赖 host 或其他组件实现（由 `tests/architecture.rs` 静态锁定）。
- 静态链接、共享链接、运行时装入三种使用形态须分开建模与验证，不得混用名称或回落到被禁用的形态（矩阵见[组件三种使用形态](../../internals/src/runtime/componentized-runtime.md#组件三种使用形态)）。

## 模块边界与公开面（必须遵守）

四层可见性契约（L1–L4）与 `FORBIDDEN_RULES` 见[运行时模块边界](../../internals/src/runtime/module-boundaries.md#设计目标与约束)。

- **默认最小可见性**：新增任何 `pub` 项前须明确所属层级与真实外部消费者；Core 生产代码禁止 `pub use ...::*` 通配再导出，禁止公开可变内部锁字段。
- **稳定消费路径**：实现文件默认私有，领域根 `mod.rs` 具名再导出消费契约；搬动实现文件须保证调用方零改动。
- **`host` 严格隔离组件管理**：禁止从 `host` 再导出组件管理/协议 API，或在公开签名中暴露 `VmContext`、GC、组件 ID、工厂、描述符、注册表或租约。
- **VM 消费者统一经 `components::api`**：禁止穿透 `catalog`/`instance`/`backends`/`profiling`，禁止传具体实现的组件 ID 或符号名。
- **查询、准备与执行分离**：查询接口只读已知状态，不隐式装库、创建实例或发布默认配置；执行热路径使用装配时绑定的能力，不逐指令查表。
- **所有权归域**：代码装载归 `loader`（`components` 不自行 dlopen）；装配只保留一条主线；协议定义归 `object`，执行桥接归 `exec`；`VmContext` 只组合状态与生命周期，不在各域散布 `impl VmContext`。
- **C ABI 刚性约定**：遵循[运行时模块边界 · C API 刚性约定](../../internals/src/runtime/module-boundaries.md#c-api-刚性约定)（`#[unsafe(no_mangle)]`、`z42_` 前缀、`src/<domain>/ffi.rs` 与 `.h` 1:1 对账、不透明句柄、成对释放）；修改导出须同步 `.h`、打包输入与正/负 C 消费者，不留旧名转发。
- **审查与验证覆盖边界**：收口边界须配正向消费者与 `compile_fail` doctest，不靠宽泛豁免掩盖依赖。

## 文件命名与目录组织（必须遵守）

- `src/` 顶层只允许 `lib.rs`、`cli.rs`、`main.rs` 三个入口文件；命令行实现保持在单文件 `cli.rs`。
- 只有一个实现文件的模块用同名 `.rs`，不为 README 或测试单建仅含 `mod.rs` 的目录；无独立契约的叶目录收回所有者。
- Rust 文件用 `snake_case`（领域 + 职责：`*_config` / `*_policy` / `*_registry` / `*_loader` / `*_dispatch` / `*_abi`）。
- 每领域最多一个 `state.rs`（及 `thread_state.rs`）专指挂在 `VmCore`/`VmContext` 的域状态容器；C ABI 适配统一用 `ffi.rs` + `c_*.rs`；静态装配表按所有权具名，禁止跨领域重复使用裸 `linked.rs` / `native.rs` / `utils.rs`。
- 重命名同步声明、调用点、测试、README 与书页，不留转发别名。

## 错误处理与测试文件组织

- 可失败函数返回 `anyhow::Result<T>`；内部错误用 `bail!` / `anyhow!`；**非测试代码禁止 `unwrap()` / `expect()`**；类型不匹配明确报错，不做静默转换。
- 单元测试放同级独立文件 `foo_tests.rs`（实现文件末尾仅留 `#[cfg(test)] mod foo_tests;`），集成测试放 crate 级 `tests/`；仅根目录 `cli.rs` 例外允许内联 `mod tests`。

## 原生代码与 GC（必须遵守）

触发条件：写 builtin / corelib / native 扩展，或任何让 Rust 持有 / 写入 z42 堆值的地方（做法与测试形状见[原生代码与 GC 的协作约定](../../internals/src/runtime/native-gc-contract.md)）：

1. **根集之外不持有 z42 值**：优先存为 z42 对象字段；必须暂存时须 pin 并由守卫释放。
2. **可能阻塞的 native 调用必须 park**：park 区间内不分配、不执行 z42 代码、不持共享锁；新增阻塞 builtin 须带 park 计数单测与阴性对照。
3. **写堆引用只走带写屏障的原语**（含批量写）；新增含引用的堆布局须配开/关屏障存活测试。
4. **wasm 上不取时钟**：关闭的探针不取时钟，必跑计时提供 wasm 替代实现。

## 执行模式与引入依赖

- 未覆盖后端/路径必须明确报错，不返回伪结果或静默降级；新能力按 interp → JIT → AOT 推进。
- 引入新依赖前先评估成熟开源库并在 `Cargo.toml` 注明用途，动手前查[运行时 · 依赖与参考实现](../../internals/src/runtime/README.md#依赖与参考实现)。
