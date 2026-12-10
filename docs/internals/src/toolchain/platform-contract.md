# 平台嵌入契约（跨平台 facade）

> 代码：`src/toolchain/workload/{ios,android,wasm}/platform/`（三个 facade 与各自的 R1–R7 测试）、
> `scripts/src/test/app/{platform,wasm,ios,android,desktop}.z42`（契约测试的四个 backend）
> 相关：[嵌入宿主 API（VM 侧实现）](../runtime/embedding.md)、[平台构建与嵌入](../devinfra/build-platforms.md)、
> [跨平台测试](../testing/cross-platform.md)

Runtime 统一实现宿主生命周期、装载、调用和错误语义。iOS、Android、Wasm 三个平台 facade 只做语言转换和资源适配，
必须暴露同一套概念，方法名按各语言惯例。本页是这份契约的权威描述：宿主路径、共同形态、同形 API、FileResolver 协议、
命名约定和错误码映射。宿主怎么调（C ABI 的签名、返回码与线程约束）见
[嵌入 C ABI 契约](https://z42-lang.github.io/z42/reference/embedding/c-abi.html)，本页不复述。

## 宿主路径

z42c 在构建宿主上生成 `.zbc` 或 `.zpkg`，各平台宿主加载这些产物；各 workload 负责按目标导出工程并部署 Runtime。

| 平台 | facade | 宿主怎么接入 |
|---|---|---|
| 桌面 | 无 | C 宿主从[统一 C SDK](https://github.com/z42-lang/z42/blob/main/src/runtime/include/README.md)的 `z42.h` 使用 Runtime |
| iOS | [Swift](https://github.com/z42-lang/z42/blob/main/src/toolchain/workload/ios/README.md) | Swift 门面经 `Z42VMC` 模块调用 C ABI |
| Android | [Kotlin](https://github.com/z42-lang/z42/blob/main/src/toolchain/workload/android/README.md) | Kotlin 门面经 JNI 桥调用 C ABI |
| Wasm | [TypeScript](https://github.com/z42-lang/z42/blob/main/src/toolchain/workload/wasm/README.md) | JS 门面经 wasm-bindgen 调用 Runtime 的 Rust 宿主接口 |

## 共同 facade 形态

三个 facade 暴露相同的概念集合：

| 概念 | Swift（iOS） | Kotlin（Android） | TypeScript（Wasm） |
|---|---|---|---|
| VM | `class Z42VM` | `class Z42VM : AutoCloseable` | `class Z42VM` |
| 已加载模块 | `class Z42VMModule` | `class Z42VMModule` | `class Z42VMModule` |
| 已解析入口 | `class Z42VMEntry` | `class Z42VMEntry` | `class Z42VMEntry` |
| 值 | `enum Z42VMValue`：`null`、`i64`、`f64`、`bool` | `sealed class Z42VMValue`：`Null`、`I64`、`F64`、`Bool` | `type Z42VMValue = null \| boolean \| number \| bigint` |
| 错误 | `enum Z42VMError: Error`，带 `status` 与 `message` | `class Z42VMException(status: Int, message: String)` | `class Z42VMError extends Error`，带 `status`，`name` 区分类别 |
| 启动文件读取 | `protocol FileResolver` | `fun interface FileResolver` | `type FileResolver`（函数或带 `resolve` 的对象） |

## 同形 API

| 能力 | Swift | Kotlin | TypeScript |
|---|---|---|---|
| 构造 | `init(fileResolver:stdoutHandler:stderrHandler:execMode:)` | `Z42VM(fileResolver, stdoutHandler, stderrHandler, execMode)` | `new Z42VM(options)` |
| 运行打包应用 | `runApp(_:entry:args:)` | `runApp(fileName, entry, args)` | `runApp(fileName, entry, args)` |
| 加载程序 | `loadZbc(_:)`、`loadBytes(_:fileName:)` | `loadZbc(bytes)`、`loadBytes(bytes, fileName)` | `loadZbc(bytes)`、`loadBytes(bytes, fileName)` |
| 解析入口 | `resolveEntry(_:fqn:)` | `resolveEntry(module, fqn)` | `resolveEntry(module, fqn)` |
| 同步调用 | `invoke(_:args:)` | `invoke(entry, vararg args)` | `invoke(entry, args)` |
| 输出回调 | `stdoutHandler`、`stderrHandler` 属性 | `stdoutHandler`、`stderrHandler` 属性 | `options.stdoutHandler`、`options.stderrHandler` |
| 执行模式 | `ExecMode.interp`、`ExecMode.jit` | `ExecMode.INTERP`、`ExecMode.JIT` | 不暴露 |
| 释放 | `deinit` 自动 | `close()`，或 `use { }` | `dispose()`；模块与入口另有 `free()` |

- `fileResolver` 在 iOS 有默认值，在 Android 是必填参数，在 Wasm 是 `options` 的可选字段。
- 每条输出触发一次输出回调；未设置回调时输出写到进程的 stdout / stderr。
- 运行时是进程单例：宿主串行化调用，`invoke` 同步执行，UI 线程切换由宿主负责。

## FileResolver 协议

resolver 按逻辑文件名读取三类启动文件：`.zpkg`、`.zbc` 和 runtimeconfig 侧车（`kind` 依次为 1、2、3）。
iOS 与 Android 经 C writer 同步提交字节，Wasm 把 JS 返回的 `Uint8Array` 复制给 Rust 侧的文件 resolver；
回调的 C 侧约定见[文件 resolver 回调](https://z42-lang.github.io/z42/reference/embedding/c-abi.html#文件-resolver-回调)。

各平台对应用包、运行配置和传递依赖使用同一个同步 resolver。启动只传逻辑文件名、可选入口覆盖和应用参数；
读取策略、缓存和网络请求由应用或 workload 实现。

| 平台 | 自带实现 | 默认文件来源 |
|---|---|---|
| 桌面 | 无 | 从可执行文件旁和应用指定库目录按顺序读取 |
| iOS | `BundleZpkgResolver`、`DirectoryFileResolver`、`MapZpkgResolver` | `BundleZpkgResolver()`：`Bundle.main` 的 `stdlib` 子目录 |
| Android | `AssetZpkgResolver`、`DirectoryFileResolver`、`MapZpkgResolver` | 无默认值；`AssetZpkgResolver` 先查应用给出的目录，再查 AssetManager |
| Wasm | `stdlib-resolver.js` 的 `mapResolver`、`bundleStdlibNode`、`bundleStdlibBrowser`、`bundleApplicationBrowser` | Node 读本地目录；浏览器先预取，因为 resolver 是同步的 |

Wasm 的浏览器端由 `bundleApplicationBrowser` 取回应用包、它的 runtimeconfig 和 `libs/` 下的依赖，再交给 resolver；
`bundleStdlibBrowser` 按 `files.json` 列出的名字预取。

## 命名约定

| 项 | 规则 |
|---|---|
| 类名 | `Z42VM`、`Z42VMModule`、`Z42VMEntry`、`Z42VMValue`、`Z42VMError`、`Z42VMException`：`VM` 全大写，跨语言一致 |
| Swift 包与 module | SwiftPM 的包名和 target 都是 `Z42VM`；Runtime xcframework 提供的 C module 是 `Z42VMC` |
| Kotlin 包与产物 | 包名 `io.z42.vm`；产物是 `z42vm-release.aar`，宿主经 `implementation(files("libs/z42vm-release.aar"))` 引入 |
| npm 包名 | `@z42/wasm` |

## 错误码到平台异常的映射

各 facade 把 `Z42HostStatus` 映射为本平台的错误形式，保留 status code 与 message 供宿主诊断。
状态码的含义见参考手册的[状态码](https://z42-lang.github.io/z42/reference/embedding/c-abi.html#状态码)，
VM 侧怎么归类见[错误归类](../runtime/embedding.md#错误归类)。

| `Z42HostStatus` | 值 | Swift `Z42VMError` | Kotlin `Z42VMException` | Wasm `Z42VMError.name` |
|---|---:|---|---|---|
| `OK` | 0 | 正常返回 | 正常返回 | 正常返回 |
| `ALREADY_INIT` | 1 | `.alreadyInit(message)` | `status = ALREADY_INIT` | `AlreadyInit` |
| `NOT_INIT` | 2 | `.notInit(message)` | `status = NOT_INIT` | `NotInit` |
| `BAD_CONFIG` | 3 | `.badConfig(message)` | `status = BAD_CONFIG` | `BadConfig` |
| `FEATURE_OFF` | 4 | `.featureOff(message)` | `status = FEATURE_OFF` | `FeatureOff` |
| `BAD_ZBC` | 10 | `.badZbc(message)` | `status = BAD_ZBC` | `BadZbc` |
| `ENTRY_NOT_FOUND` | 20 | `.entryNotFound(message)` | `status = ENTRY_NOT_FOUND` | `EntryNotFound` |
| `ARG_MISMATCH` | 21 | `.argMismatch(message)` | `status = ARG_MISMATCH` | `ArgMismatch` |
| `VM_EXCEPTION` | 30 | `.vmException(message)` | `status = VM_EXCEPTION` | `VmException` |
| `FATAL` | 31 | `.fatal(message)` | `status = FATAL` | `Fatal` |
| `INTERNAL` | 99 | `.internal(message)` | `status = INTERNAL` | `Internal` |

Kotlin 一列的名字是 `Z42VMException` 伴生对象里的常量。`FATAL` 表示 VM 已不可继续（例如栈溢出），宿主应关闭 VM。

## 契约测试

R1–R7 端到端契约共用 `src/toolchain/workload/fixtures/` 下的程序，各平台用各自的绑定运行，桌面作为没有沙箱限制的对照组。
场景清单、能力门控与 CI 分工见[跨平台测试](../testing/cross-platform.md)；三个 facade 的构建步骤见
[平台构建与嵌入](../devinfra/build-platforms.md)。

## 设计原则

- Runtime 统一实现宿主生命周期、装载、调用和错误语义；平台绑定只负责语言转换和资源适配。
- C 消费者引用 Runtime 发布的同一组头文件；可选能力及其装配方式记录在各 workload 的 README。
- 新增平台就是再实现一次同形 facade 和一个 `IPlatformBackend`，不复制加载、初始化和错误语义。

## 问题与后续

- 值编组只有 null、i64、f64、bool 四种；字符串、对象和数组还不能跨 facade 传递，见[值编组](../runtime/embedding.md#值编组)。
- Wasm facade 不暴露执行模式选择。
- Android 产物是本地 AAR，没有 Maven 坐标。
