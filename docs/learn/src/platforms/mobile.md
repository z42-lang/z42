# 导出 iOS 与 Android 工程

将一个 z42 应用包嵌入 Xcode 或 Android Studio 工程。基础 SDK 可编译应用和生成 Android 骨架。要构建原生应用，还需要对应的 workload 和平台开发工具。

## 准备应用与平台标识

进入 `examples/platforms/mobile`。两个平台用同一个 z42 入口，各自的应用标识写在平台段。

```z42
// examples/platforms/mobile/src/Main.z42
{{#include ../../../../examples/platforms/mobile/src/Main.z42}}
```

```toml
{{#include ../../../../examples/platforms/mobile/z42.toml}}
```

## Android

导出生成 Gradle 工程，将包放进 `app/src/main/assets/`。生成的 Kotlin 入口从 APK 的 assets 解析包。

```console
{{#include ../../../../examples/platforms/mobile/run.console:android}}
```

安装 Android Studio、对应 Android SDK 和 NDK，并让 Gradle 能找到这些工具。下面以 nightly SDK 为例，`sdk` 是 SDK 根目录的绝对路径。

```sh
z42 workload install android --version nightly
workload="$sdk/runtimes/nightly/workloads/android"
"$workload/gradlew" -p "$workload" :z42vm:assembleRelease
cp "$workload/z42vm/build/outputs/aar/z42vm-release.aar" android-app/app/libs/
```

用 Android Studio 打开 `android-app/` 并同步 Gradle。安装到设备或模拟器时，选用 AAR 包含的 ABI。生成的 Activity 在后台线程运行包，失败会在 Logcat 以 `z42` 标签记录。

## iOS

iOS 导出需要先找到匹配的 Runtime 中的组件 framework。干净 SDK 中缺少 framework 时，命令会返回错误。

```console
{{#include ../../../../examples/platforms/mobile/run.console:ios}}
```

在装有 Xcode 的 macOS 上安装 workload，再重新导出。以下用 nightly SDK。

```sh
z42 workload install ios --version nightly
z42 export --rid ios-arm64 --sdk-ver nightly --output ios-app
```

成功后打开 `ios-app/hello-mobile.xcodeproj`，检查项目含有应用包、Swift 宿主和运行时 framework。在 Xcode 的构建设置中选择 iOS SDK，再选择与 framework 平台相匹配的运行目标。真机运行前在 Xcode 设置签名。Swift 宿主将 z42 的标准输出写到进程输出，可在 Xcode 的调试控制台查看。

当前导出器优先取所选版本的 `ios-arm64` Runtime，缺少时才取 `iossim-arm64`。要导出到模拟器，请用只装有同版本模拟器 Runtime 的 SDK 环境。
使用 `iossim-arm64` Runtime 从命令行构建时，向 `xcodebuild` 传入 `-sdk iphonesimulator ARCHS=arm64`。

自定义包标识、平台字段和更多导出选项，见 [平台配置](https://z42-lang.github.io/z42/reference/toolchain/platform-manifest.html) 和 [导出命令参考](https://z42-lang.github.io/z42/reference/toolchain/cli-z42.html#z42-export---rid-rid-options-manifest)。如果已有自己的原生宿主，可以在其中直接[嵌入 z42](embedding.md)。
