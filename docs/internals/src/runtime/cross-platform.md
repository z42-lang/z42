# Cross-Platform 构建

> 待办：wasm / iOS / Android 实际脚手架（P4.2/P4.3/P4.4）尚未实施。

z42 VM 同一份 Rust 代码通过 Cargo features 构建出适合不同平台的产物。`src/runtime/Cargo.toml` `[features]` 段定义可组合的 feature 集合。

## Features 清单

| Feature | 说明 | 默认 |
|---------|------|------|
| `jit` | Cranelift JIT 引擎能力（桌面、Android 及 iOS simulator `x64`/`aarch64`） | ✅ default |
| `aot` | AOT 原生镜像运行时装载能力（桌面、Android、iOS 真机与模拟器 `x64`/`aarch64`，无 Cranelift 依赖） | ✅ default（由 `aot-compiler` 隐含） |
| `aot-compiler` | 宿主离线 AOT 编译能力（启用 `aot` 与 `z42-aot/compiler` 的 `cranelift-object` 交叉对象生成） | ✅ default / `desktop-dynamic` |
| `interp-only` | 仅解释器，不引入 `jit` / `aot`；意图标识 | — |
| `wasm` | = `["interp", "interp-only"]`（wasm 沙箱禁动态代码生成） | — |
| `ios` | = `["interp", "aot", "native-interop", "net"]` | 真机支持 AOT + interp，不编译 JIT；模拟器包额外启用 `jit`（TLS 随独立模块 `z42-crypto` 交付） |
| `android` | = `["interp", "jit", "aot", "native-interop", "net"]` | arm64/x64 同时发布独立 JIT 与 AOT 组件（TLS 随独立模块 `z42-crypto` 交付） |
| `repl` | 静态链接 REPL 脚本模块（`z42_repl`，供 `z42i` 使用） | ✅ default；桌面预设启用，`ios` / `android` / `wasm` 不含 |

## 构建矩阵

```bash
# 默认（含 JIT + AOT 离线编译器，桌面开发用）
(cd src/runtime && cargo build)

# 仅 interpreter（轻量产物，无 cranelift）
(cd src/runtime && cargo build --no-default-features --features interp-only)

# 平台 preset
(cd src/runtime && cargo build --no-default-features --features wasm)
(cd src/runtime && cargo build --no-default-features --features ios)
(cd src/runtime && cargo build --no-default-features --features android)
```

CI 由 `package-wasm` / `package-ios` / `package-android` 在各自真实目标平台上完整构建对应 preset 来锁定；
`xtask check runtime-deps` 另断言 `interp-only` 与 `wasm32` 的依赖图里不含 `cranelift`、`z42-codegen`、`z42-jit`、`z42-aot` 与 `z42-interp`。

## CLI 行为差异

`z42vm` 命令行统一接受 `--mode <interp|jit|aot>` 以及桌面宿主的离线编译参数 `--compile-aot <FILE> [-o <OUT>] [--target <RID|TRIPLE>] [--emit <shared|staticlib|obj>]`。在未装入对应后端或目标不支持的平台上显式请求 `--mode jit`、`--mode aot` 或 `--compile-aot` 时，由 `components::backends` 在程序准备阶段给出明确的后端不可用错误，绝不静默切换执行模式。

## 源码 cfg gate 规则

- 执行引擎实现分别独立在 `crates/z42-interp`、`crates/z42-jit` 与 `crates/z42-aot`，`z42` Core 生产依赖不直接链接任何执行引擎
- `components/backends.rs` 统一检查平台能力（`z42_jit_supported` / `z42_aot_supported`）与后端来源；不支持的目标不编译对应原生引擎，请求不可用后端返回明确错误
- `ExecMode` 的所有枚举分支始终保留（`.zbc` / `.zpkg` 与配置层统一编码 `Interp` / `Jit` / `Aot`）

## 互斥不强制

Cargo features 设计上是 additive。`compile_error!` 互斥检查与 cargo 哲学冲突。开发者选错组合（例如 `wasm + jit`） → 由 CI 的 package-* job 暴露，而不是源码强制。

## 后续阶段

- **P4.2 add-platform-wasm**：C ABI + npm package + 浏览器 / Node.js demo
- **P4.3 add-platform-android**：Gradle AAR + JNI bridge + Kotlin facade
- **P4.4 add-platform-ios**：SwiftPM Package + xcframework + SwiftUI demo

每个 P4.x 在本 spec 之上叠加：选合适的 feature preset、加 host bridge、加 demo / e2e 测试。

> **跨平台测试架构**（同一份 `src/tests/` 在所有平台一致执行）见
> [cross-platform-testing.md](../testing/cross-platform.md) — library-first
> test-runner + zbc 一次编译 N 处分发 + `[SkipPlatform]` 选择性跳过。
