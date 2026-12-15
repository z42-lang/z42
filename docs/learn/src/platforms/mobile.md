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
导出的 Android 工程把应用和所需的包放在 `app/src/main/assets/`。iOS 工程把应用放在源码目录下，依赖放在同级的 `libs/`。两端都包含运行时启动必需的 `z42.core.zpkg`。添加或删除依赖后，可再次导出到同一目录。工具会更新应用包和未修改的模板，保留你编辑过的源文件。

下面以 nightly SDK 为例。使用其他发行版时，将命令里的 `nightly` 改为对应版本。`z42 workload install` 会下载相应平台的运行时。

## Android

先安装 Android Studio、SDK 和 NDK。导出的工程引用随工程复制的 `z42vm` Gradle 模块。

```sh
z42 workload install android --version nightly
z42 export --rid android-arm64 -o android-app
z42 run --rid android-arm64 --set run.device=emulator-5554
z42 publish --rid android-arm64 --project-dir android-app --format apk -o publish
```

设备标识用 `adb devices` 查询，也可写入清单的 `[run]` 表，字段为 `device`。真机和模拟器需匹配目标架构。
未签名的 APK 仍需签名后安装。只想查看工程结构时，可使用 `--skeleton`。

## iOS

在装有 Xcode 的 macOS 上，从示例工程根目录安装 workload，然后导出真机工程：

```sh
z42 workload install ios --version nightly
z42 export --rid ios-arm64 --sdk-ver nightly --output ios-app
```

用 Xcode 打开 `ios-app/hello-mobile.xcodeproj`，给应用目标设置签名团队，再选择已连接的 iPhone 运行。Xcode 的调试控制台会显示 `Hello from the mobile!`。

模拟器使用 `iossim-arm64` 及同架构 Runtime。启动模拟器后可以运行 `z42 run --rid iossim-arm64`。
在 macOS 上使用 `z42 publish --rid ios-arm64 --format archive` 生成 Xcode 归档。

自定义包标识、平台字段和更多导出选项，见 [平台配置](https://z42-lang.github.io/z42/reference/toolchain/platform-manifest.html) 和 [导出命令参考](https://z42-lang.github.io/z42/reference/toolchain/cli-z42.html#z42-export---rid-rid-options-manifest)。如果已有自己的原生宿主，可以在其中直接[嵌入 z42](embedding.md)。

## 离线查看工程结构

没有安装平台工具链时，可以先生成两个不带应用包和运行时的骨架。安装运行时后可在同一目录补全工程。

```console
{{#include ../../../../examples/platforms/mobile/run.console}}
```
