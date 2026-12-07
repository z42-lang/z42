# Native 库的布局与解析（放哪、怎么找、发布期拍平）

本页讲**一个 native 动态库住在哪个目录、运行期怎么被定位到、多平台怎么随发布落地**——即 native 库
的*布局与解析*轴。它与[Native 扩展库（cdylib 机制）](native-extensions.md)正交：那页讲一个 native
库**内部怎么工作**（C ABI、回调、trampoline、如何新增一个），本页讲它**外部住哪、怎么被找到**。

z42 有**两类** native 库，住在不同的目录；运行期都由 loader 按逻辑库名拼候选路径，区别只在目录集合：

| | 标准库 native（如 compression） | 组件私有 native（如 repl 的 libz42_repl） |
|---|---|---|
| 归属 | 运行时横切库，随 **SDK** 分发，不属某个 app zpkg | 跟随**某个组件 / app** 的私有依赖 |
| 布局 | `<sdk>/native/`（集中） | **平铺在消费方 zpkg 旁** `<zpkg-dir>/lib<name>.<suffix>` |
| 发现 | loader 按逻辑名称查询运行时目录（显式配置、可执行文件旁、Core 映像旁）的候选路径 | 同一候选序末尾追加**入口程序所在目录**（程序加载入口登记） |
| 盲扫? | 否，只装入请求的库 | 否，只 stat 被请求的那一个名字 |
| 本页章节 | §1 | §2/§3 |

> native 库是「path 依赖」的另一半：path 依赖 colocate 私有组件的 **zpkg** 进 payload，native
> 库同族，也 colocate 在消费方 zpkg 旁。

---

## 1. 标准库 native：`<sdk>/native/` 按需加载

compression 等是**运行时横切库**（跨平台、随 SDK 走、不属任何单个 app），布局与解析如下：

- **布局**：`<sdk>/native/libz42_<name>.{so,dylib,dll}`。
- **发现**：首次调用时，loader 先查询显式注册的静态符号解析器；没有静态提供方时，loader 按逻辑库名拼接候选文件。目录顺序为 `Z42_NATIVE_PATH` 覆盖 → `<exe>/../native/` SDK 布局 → `<exe>/native/` → `<exe>/` dev 直放 → Core 映像所在目录（iOS 另含相邻 Framework）→ 入口程序目录（§2）。
- **确定序**：按候选顺序选择，不枚举目录或初始化未请求的库。每 VM 缓存命名解析结果，PAL 保留动态代码寿命。

---

## 2. 组件私有 native：平铺在消费方 zpkg 旁 + 按名定向解析

一个组件（interactive/app）可能带**私有** native 库——只有它自己用，不该进 `<sdk>/native/` 被全局
盲扫。布局与解析：

- **运行期布局唯一 = 平铺**：`<消费方 zpkg 目录>/lib<name>.<平台后缀>`，与该组件的 zpkg 同目录。
  无 rid 子目录、无嵌套——运行期永远只看「zpkg 旁那一个文件」。
- **发现 = 入口程序目录进候选序末尾**：程序加载入口（`vm/program.rs`）把入口文件所在目录登记为该
  VM 的程序私有 native 目录（`NativeLoading::with_program_directory`，加载时转成绝对路径）；
  `loader/native_paths.rs` 的 `candidates` 把它排在运行时目录（`Z42_NATIVE_PATH`、可执行文件旁、
  Core 映像所在目录）之后，按逻辑库名拼 `<dir>/lib<name>.<suffix>`。**只 stat 被请求的那一个名字**，
  不遍历目录、不 `dlopen` 任何未被点名的文件；没有程序请求该库时不做任何探测。
- **只对程序请求的库生效**：JIT / 解释器 / profiler 等运行时组件只从运行时目录解析，不从入口程序
  目录装入——程序目录只能提供程序自己按名声明的库。
- **多 rid → 发布期拍平**（非运行期选择）：运行期不做 rid 子目录挑选；由 `z42b publish` 按**目标
  rid**把对的那个 native 平铺进消费方 dist（镜像 zpkg 的 `_pubBundleProjectDeps`）。移动端复制到
  OS 约定目录（Android `jniLibs/<abi>`、iOS framework），运行期交 OS loader。→ 运行期 resolver
  只有「平铺 beside zpkg」这一条路径，dead simple。

```rust
// src/runtime/src/loader/native_paths.rs
pub(crate) fn candidates(name: &str, policy: &NativeLoading) -> Vec<PathBuf> {
    let mut directories = policy.search_dirs.clone();   // 显式配置 → 可执行文件旁 → Core 映像目录
    for directory in &policy.program_dirs {             // 入口程序目录，排最后
        if !directories.contains(directory) { directories.push(directory.clone()); }
    }
    crate::pal::dynlib::candidate_paths(name, directories)   // 每个目录一条 <dir>/lib<name>.<suffix>
}
```

### 2.1 唯一实例：REPL 行编辑器 cdylib（`libz42_repl`）

当前唯一的组件私有 native 库是 REPL 的 `libz42_repl`（host-only 行编辑器 cdylib，详见
[native-extensions.md](native-extensions.md)的 C ABI / 回调机制）。它的
「消费方 zpkg 目录」= interactive apphost 的 payload 目录 **`<sdk>/programs/z42i/`**（`z42i` 的
`z42.interactive.zpkg` 就在那）。

- **产出 + 打包**：`libz42_repl` 由 **z42.repl 自己的 build hook**
  （`repl/hooks/hooks.z42` 的 `ProvideNative`）在 `z42b publish z42.interactive` 时现场
  `cargo build -p z42-repl` 产出，经 `_pubBundleProjectNativeDeps` 沿 path-dep 闭包平铺进
  `programs/z42i/`——packaging 只整目录拷 publish 输出，无 repl 特殊处理。`_pkgInstallZ42vm` **不**往 `bin/` 放 repl 库；`_copyNativeLibs` 按精确文件名
  白名单拷（`_isEmbedLib` / `_isNativeExtLib`），repl 不在名单里（hook 把它建进共享 cargoOut，白名单防其漏进 `<sdk>/native/`）。
- **发现**：`z42i` 的入口是 `programs/z42i/z42.interactive.zpkg`，它所在的目录就是上面那条规则
  登记的程序目录，运行时里不写死库名或 `programs/z42i/`。查找序：`Z42_NATIVE_PATH` →
  `<exe>/../native/` → `<exe>/native/` → `<exe>/`（开发树的 cargo target 目录，与 z42vm 同目录）→
  Core 映像所在目录 → 入口程序目录 `<sdk>/programs/z42i/`。
- **脚本模块与编辑器分两段交付**：`z42_repl` 的脚本模块（描述符、每 VM 会话、通用输入）由 Core
  经 `repl` feature 静态链接（`LINKED_NATIVE_MODULES`；`default` 与两个桌面预设启用，移动端 / wasm
  图不链接）；行编辑器后端才是上面这个随 z42i 发布的 cdylib，模块首次需要编辑器时经 loader 的
  命名路径服务取符号。
- **组件私有边界**：编辑器随 z42i 发布，不成为共享 native 目录中的跨平台标准库扩展。loader 按逻辑库名获得候选路径，再由提供方绑定自己的 C ABI；不会扫描并初始化无关库。

Repl 和 compression 分别注册提供方，复用 loader 的命名路径服务与 PAL 装入原语。Repl 的同步回调协议仍由终端适配层处理。

---

## 3. 声明面：`[native.<name>]` + build-hook 产出

一个包在 manifest 里**声明**它携带的私有 native 库，由 build-hook 现场产出（或指向预编译文件），
`z42 publish` 沿依赖闭包自动把目标平台那份平铺进消费方 payload。

- **声明**：`[native.<name>]`（每库一张表，取逻辑名 + 可选 `dir`）。文件名**平台派生** `<prefix><name><suffix>`
  ——`<prefix>` = `DLL_PREFIX`（unix `lib`、**Windows 空**）、`<suffix>` = `.dylib`/`.so`/`.dll`。config、
  生产端、运行期 loader 的候选文件名（`pal::dynlib::file_name`）**共用这一条派生规则**，Windows 不是特例（模型 `NativeSpec`，
  解析 `ManifestLoader._parseNative` → `ProjectManifest.Natives`）。
- **两条产出/定位路径**（语言无关：rust/c/c++/vendor blob 一视同仁）：
  - **hook 现场编**：`[build] hooks` + `BuildHooks.ProvideNative(ctx)`（专用窄相位）
    —— hook `cargo build`/`cc` 出 native，拷进 `ctx.Dirs.Dist/<rid>/<prefix><name><suffix>`（按 rid 分目录，
    交叉编译不撞）+ `ctx.AddOutput("native", …)`。
  - **已提交预编译文件**：`[native.<name>].dir = "<基目录>"`（相对 manifest，**无**
    `[build] hooks`）—— 文件按约定放在 `<dir>/<rid>/<prefix><name><suffix>`，消费方按**目标 rid** 复制。示例：
    ```
    mylib/
      mylib.z42.toml            # [native.foo] dir = "prebuilt"
      prebuilt/
        macos-arm64/libfoo.dylib
        linux-x64/libfoo.so
        windows-x64/foo.dll
    ```
    二者并存时 **hook 优先**（`dir` 忽略）。
- **传递复制**：`_pubBundleProjectNativeDeps` 走消费方 dep 闭包（**按 dep 声明的 `{ path }` 解析**，
  version-string / 仓内 dep 才按名搜 `srcRoot`——故**仓外 path-dep 消费者**同样生效，无需在仓源码树内）
  → 对声明 `[native]` 的 dep：有 hooks 跑其 `ProvideNative`、无 hooks 从 `dir` 复制预编译文件 → 取**目标
  rid** 那份、平铺（去 rid 子目录）进消费方 dist → `_pubPlanDistDeps → 预检 → Apply` 带进 payload（如 `programs/z42i/`）。
  运行期 loader 从入口程序目录按名解析（§2），不变。
- **消费者**：`z42.toml` 声明 `[build] hooks` + `[native.z42_repl]`，hook 编 `crates/z42-repl`——**hook 路径**的实例。**预编译路径**由合成夹具
  （发行包夹具 `src/toolchain/launcher/tests/fixtures/package/publish-prebuilt-native/`）覆盖，暂无仓内真实预编译消费者。

**待办**：① 显式 per-rid 任意路径覆盖（`files."rid"="path"`，破 `<dir>/<rid>/<派生名>` 约定的 vendor
blob）；② cross-desktop / 移动端 native **交叉编译产出**（复制已支持任意目标 rid，产出仍 host-only）。

---

> 相关：[Native 扩展库（cdylib 机制）](native-extensions.md)、[加载上下文（LoadContext）](load-context.md)、
> [REPL 输入完整性判定](../toolchain/repl.md)。
