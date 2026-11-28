# workload/android — Z42VM Android facade

## 职责

把 z42 VM 编进 Gradle AAR 模块（`io.z42.vm.Z42VM`），Kotlin / Compose app 引入后运行 packed `.zpkg`；
并含 Android 平台 workload 的 appbuilder（`export`）与 R1–R7 嵌入契约测试。默认使用 interp，arm64/x64 可显式选择独立 JIT 组件。
不做：编译 `.z42`（host 端 z42c 构建 packed `.zpkg` 后装进 assets）。

## 功能索引

| 功能 | 入口 / 文件 |
|------|-----------|
| Kotlin 公开 API（`Z42VM` / `Z42VMModule` / `Z42VMEntry` / `Z42VMValue` / `Z42VMException`） | `platform/z42vm/src/main/java/io/z42/vm/` |
| 启动文件读取（`AssetZpkgResolver` / `MapZpkgResolver`） | `ZpkgResolver.kt` |
| JNI 桥 → `z42_host_*` C ABI | `platform/z42vm/src/main/cpp/z42vm_jni.c`，由模块的 `CMakeLists.txt` 编译。Gradle 指定 Runtime 的 include 目录 |
| Rust cdylib（`libz42.so`，`z42_host_*` 再导出） | `src/runtime/src/lib.rs` |
| 发布 / 导出管线（`: WorkloadBase`） | `appbuilder/AndroidWorkload.z42`、`appbuilder/export.z42` |
| 设备侧测试宿主 | `Z42TestHost.kt`（`main`）、`Z42VMInstrumentedTest.kt` / `Z42EmbeddedInstrumentedTest.kt`（`androidTest`） |

## 基础用法

```kotlin
import io.z42.vm.Z42VM
import io.z42.vm.AssetZpkgResolver

Z42VM(fileResolver = AssetZpkgResolver(assets)).use { vm ->
    vm.stdoutHandler = { bytes -> textView.append(String(bytes)) }
    val bytes = assets.open("hello.zpkg").use { it.readBytes() }
    val m = vm.loadBytes(bytes, "hello.zpkg")
    vm.invoke(vm.resolveEntry(m, "App.Main"))
}
```

构建与安装：

```bash
./xtask setup --os android        # SDK + NDK + emulator + AVD + Gradle，装到 artifacts/tools/
./xtask build stdlib
./xtask test app android build      # cargo-ndk × ABIs + gradle AAR
./xtask test app android assets     # fixtures + stdlib 进 assets
```

产物在宿主工程副本 `artifacts/intermediate/toolchain/workload/android/host/`（不写本目录）：
`z42vm/build/outputs/aar/z42vm-release.aar`、`jniLibs/{arm64-v8a,x86_64}/libz42.so`、
`assets/stdlib/*.zpkg`（`AssetZpkgResolver` 读各 zpkg 的 NSPC 建索引）。

## Runtime 组装

Runtime 为 arm64 和 x64 提供独立的核心、解释器、JIT 与 compression 归档和共享库。安装和设备测试从所选 Runtime 暂存目标 ABI 的库并指定 `native/include/` 路径。Gradle 将这组头文件交给 CMake 编译 JNI 桥。JNI 用同一份 `Z42HostConfig` 初始化执行模式、resolver 与输出回调。常规嵌入的 `AssetZpkgResolver` 直接通过 `AssetManager.open` 读取 APK 资源。部署测试宿主需要本地文件路径时，先将测试包和依赖复制到应用缓存目录。

默认模式是 interp。Kotlin 使用 `Z42VM(..., execMode = Z42VM.ExecMode.JIT)` 选择 JIT。动态部署使用同一 Runtime 包的核心、共享 Rust std 和所需组件。显式选择的组件缺失时由宿主返回错误。

门面提供单实例、同步调用以及 null、`I64`、`F64`、`Bool` 值。UI 宿主可用 `Dispatchers.Default` 调度调用。

## 如何测试验证

```bash
./xtask test app android [--filter <pat>]
```

一条命令跑完整条流水线（与 CI 相同）：test agent → .so + AAR + assets 进宿主副本 → 嵌入 bundle →
z42b 跑一次 `./gradlew :z42vm:connectedAndroidTest`（R1–R7 + 嵌入语料）。已有接着的设备 / 在跑的模拟器就复用
（CI 的 emulator-runner 就是这样）；没有就以 headless 方式启动 `@z42_pixel6_api37`（模拟器组件缺了先自动装，
约 4GB），等 boot 完成再跑，跑完 `adb emu kill`。期望尾部 `Finished 7 tests` + `BUILD SUCCESSFUL`
（7 个测试 = R1–R7，与 iOS XCTest / wasm playwright 对齐）。

## 关联文档

- 跨平台契约：[`../platform-contract.md`](../platform-contract.md)
- 嵌入机制：[embedding.md](../../../../docs/internals/src/runtime/embedding.md)
- 构建与故障排查：[build-platforms.md](../../../../docs/internals/src/devinfra/build-platforms.md)

## 核心文件

| 路径 | 职责 |
|------|------|
| `appbuilder/` | workload handler + export |
| `template/` | `export` 渲染进用户工程的脚手架 |
| `platform/z42vm/` | AAR 模块（Kotlin API + JNI C + androidTest） |
| `src/runtime/src/lib.rs` | cargo-ndk 构建的 cdylib |
