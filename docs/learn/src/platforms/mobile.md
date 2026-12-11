# 导出 iOS 与 Android 工程

把同一个 z42 程序导出为 Xcode 或 Android Studio 工程。先安装 z42 SDK，再根据目标准备对应的 workload 和平台开发工具。

## 准备应用与平台标识

从仓库根目录进入 `examples/platforms/mobile/`。工程根目录有一份 `z42.toml`，两个平台共用 `src/Main.z42`。

```z42
// examples/platforms/mobile/src/Main.z42
{{#include ../../../../examples/platforms/mobile/src/Main.z42}}
```

```toml
{{#include ../../../../examples/platforms/mobile/z42.toml}}
```

`kind = "exe"` 和 `pack = true` 让工程构建出包含入口的单文件应用包。`bundle_id` 是 iOS 应用的标识，`app_id` 是 Android 应用的标识。两处 `display_name` 设置显示名称。
下面以 nightly SDK 为例。使用其他发行版时，将命令里的 `nightly` 改为对应版本。`z42 workload install` 会下载相应平台的运行时。

## Android

先安装 Android Studio。下面以 macOS 或 Linux 终端为例，从示例工程根目录安装 workload 并导出 Android 工程。自定义安装位置时，将 `sdk` 设成实际的 z42 SDK 目录。

```sh
sdk="${Z42_HOME:-$HOME/.z42}"
z42 workload install android --version nightly
z42 export --rid android-arm64 --sdk-ver nightly --output android-app
workload="$sdk/runtimes/nightly/workloads/android"
```

查看 `$workload/z42vm/build.gradle.kts` 中声明的 Android SDK、NDK 和 CMake 版本，在 Android Studio 的 SDK Manager 安装。
将下面的路径换成 SDK Manager 显示的 Android SDK 根目录和 Android Studio 所选的 Gradle JDK。然后在同一终端构建 AAR 并复制到导出目录。

```sh
export ANDROID_HOME="/path/to/android-sdk"
export JAVA_HOME="/path/to/gradle-jdk"
"$workload/gradlew" -p "$workload" :z42vm:assembleRelease
cp "$workload/z42vm/build/outputs/aar/z42vm-release.aar" android-app/app/libs/
```

导出目录应该包含 Gradle 工程和 `app/src/main/assets/app.zpkg`：

```console
{{#include ../../../../examples/platforms/mobile/run.console:android-layout}}
```

用 Android Studio 打开 `android-app/` 并同步 Gradle。选择与 AAR 中 ABI 匹配的设备或模拟器，确认应用能启动。运行出错时，在 Logcat 过滤 `z42` 标签查看异常。

## iOS

在装有 Xcode 的 macOS 上，从示例工程根目录安装 workload，然后导出真机工程：

```sh
z42 workload install ios --version nightly
z42 export --rid ios-arm64 --sdk-ver nightly --output ios-app
```

用 Xcode 打开 `ios-app/hello-mobile.xcodeproj`，给应用目标设置签名团队，再选择已连接的 iPhone 运行。Xcode 的调试控制台会显示 `Hello from the mobile!`。

模拟器需要 `iossim-arm64` Runtime。导出器优先选择同版本的真机 Runtime；要生成模拟器工程，请使用该版本下只装有模拟器 Runtime 的 SDK 环境。

自定义包标识、平台字段和更多导出选项，见 [平台配置](https://z42-lang.github.io/z42/reference/toolchain/platform-manifest.html) 和 [导出命令参考](https://z42-lang.github.io/z42/reference/toolchain/cli-z42.html#z42-export---rid-rid-options-manifest)。如果已有自己的原生宿主，可以在其中直接[嵌入 z42](embedding.md)。
