# export：原生工程生成器

> 代码：`src/toolchain/launcher/src/launcher_export.z42`、`src/toolchain/workload/{ios,android,wasm}/appbuilder/export.z42`
>
> `[platform.*]` 有哪些键 → [`z42.toml` 参考](https://z42-lang.github.io/z42/reference/toolchain/z42-toml.html)；
> export 与其它动词的分工 → [平台发布与导出](platform-export.md)。

`z42 export <manifest> --rid <rid>` 从一份平台无关的工程描述生成对应平台的原生工程骨架，
交给开发者在 Xcode / Android Studio / 浏览器里继续配置。生成器负责确定性渲染。
浏览器导出在渲染前准备同发行版的组件。离线可选择只生成工程骨架。
**改生成模板、加平台配置键、查「导出的工程为什么缺 xcframework / 缺字节码」时读这页。**

## 谁拥有生成器

移动端与浏览器由三个 workload 包生成，桌面由 launcher 生成 CMake 工程。

| RID 类别 | 入口 | 源 |
|---|---|---|
| `ios-*` / `iossim-*` | `Z42.Workload.Ios.IosExport.Generate` | `src/toolchain/workload/ios/appbuilder/export.z42` |
| `android-*` | `Z42.Workload.Android.AndroidExport.Generate` | `src/toolchain/workload/android/appbuilder/export.z42` |
| `browser-wasm` | `Z42.Workload.Wasm.WasmExport.Generate` | `src/toolchain/workload/wasm/appbuilder/export.z42` |
| 桌面 RID | `_desktopProject` | `src/toolchain/launcher/src/launcher_desktop.z42` |

`launcher_export.z42` 只做四件事：定位工程清单、按优先级解析配置、定位已构建产物与平台 SDK 目录、
按 RID 类别调对应的 `Generate`。

⚠️ **这三个包是 launcher 的编译期依赖**（`z42.toml` 的 `[dependencies]`），
随 SDK 一起分发（`programs/launcher/z42.workload.*.zpkg`），**不是** `z42 workload install` 之后才被发现的。
`workload install` 装的是**平台 SDK 载荷**（xcframework / `.so` / wasm 包），不是生成器代码。
工程骨架可以提前准备，例如填写 UI 或配置签名。iOS 和 Android 生成器使用已安装的组件。
浏览器默认走完整导出路径，`--no-install` 保留离线生成骨架的用法。

## 配置解析

优先级：**CLI 旗标 > `[platform.<plat>]` 清单段 > 内置默认值**。

| 平台 | 必填 | 主要键与默认 |
|---|---|---|
| ios | `bundle_id`（或 `--bundle-id`） | `display_name` = `[project].name`；`min_ios` = `16.0` |
| android | `app_id`（或 `--app-id`） | `display_name` = 工程名；`version_code` = `1`；`version_name` = `[project].version`；`min_sdk` = `26`；`target_sdk` = `37` |
| wasm | —— | `title` = 工程名；入口 = `--entry` > ZPKG 内的入口 |

段名用 `[platform.ios]` 而不是 `[export.ios]`：`platform` 表达「这个工程针对此平台」，
即使不导出工程，平台参数（最低系统版本之类）也适用。

输出目录：`--output`，缺省 `<工程目录>/projects/<rid>`。

平台 SDK 目录：`<SDK 根>/runtimes/<rid>/<ver>/`。`<ver>` 取 `--sdk-ver`，
各平台默认使用 SDK 清单中的发行标签。

## 生成的工程

### iOS

```
<output>/
  <Name>.xcodeproj/project.pbxproj     ← 完整 Xcode 工程（固定确定性对象 ID）
  <Name>/
    AppDelegate.swift                         ← AppDelegate，进程内起 VM 跑 app.zpkg
    Info.plist                         ← bundle id / display name / 最低版本
    Assets.xcassets/Contents.json
    app.zpkg                           ← 从 dist 拷（已构建时）
  z42.framework/                      ← 从对应 RID 的 runtime pack 自动复制
  z42_*.framework/                    ← interp/JIT、profiler、compression、共享 std
```

`project.pbxproj` 用**固定的 24 字符十六进制对象 ID**（按对象语义写死，不随机），
于是重复生成字节相同、可 diff、也不需要实现 RNG。Xcode 只要求 ID 在同一工程内唯一。
单 target，引用 `AppDelegate.swift`（Sources）与 `app.zpkg`、`libs/`（Resources）。应用只链接 `z42.framework`；组件与共享 std 通过 Embed Frameworks 复制和签名，profiler 不进入应用的启动链接依赖。

`AppDelegate.swift` 生成的是可运行的 AppDelegate：在后台队列上注册组件，再从 Bundle 的文件回调启动逻辑名为 `app.zpkg` 的应用。回调按名读取应用与 `libs/`，stdout 进设备 console。

### Android

```
<output>/
  build.gradle                         ← 根脚本；AGP + Kotlin classpath
  settings.gradle
  gradle/wrapper/gradle-wrapper.properties   ← Gradle 9.7.1（带 distributionSha256Sum）
  app/
    build.gradle                       ← compileSdk/targetSdk 37、minSdk 26、jniLibs 目录
    src/main/
      AndroidManifest.xml
      kotlin/<pkg>/MainActivity.kt     ← 从 AssetManager 直接读取启动包与依赖
      assets/app.zpkg
      res/{layout/activity_main.xml,values/strings.xml}
```

根脚本不声明 `kotlin-android` 插件——AGP 9 自带 Kotlin 编译；buildscript classpath 里的 KGP 条目
只是把 Kotlin 版本抬过 AGP 内置下限。

`MainActivity.kt` 在后台调用 `Z42VM.runApp("app.zpkg")`，由 `AssetManager` 回调直接读取 APK 中的文件。应用可以给回调配置私有可写目录，文件缺失时再读 APK。stdout 进 logcat。

完整导出包含 Android workload 的 `z42vm` Gradle 模块和 wrapper，并按 RID 选择 ABI。应用的 assets 提供入口与私有依赖。只需要编辑工程结构时可以使用 `--skeleton`。见[分发](workload-distribution.md)。

### WASM

```
<output>/
  index.html                           ← 页面（输出区 + 模块脚本）
  index.js                             ← 预取包和配置 → 建 VM → 加载 app.zpkg → 跑入口
  app.zpkg                             ← 已构建的 packed 应用包
  app.runtimeconfig.toml              ← 应用的运行配置（如有）
  link/link.mjs + link/components.rs     ← 本地重链接，发布时省略
  z42.js / z42.wasm                    ← 从平台 SDK 拷（若已装）
  stdlib-resolver.js                  ← 从 wasm workload 拷（若已装）
  libs/*.zpkg + libs/files.json        ← 应用依赖，供浏览器端 resolver 按名解析
```

Launcher 检查浏览器运行时、核心库与 workload 的 resolver。缺件时复用 workload 的发行索引下载和归档校验，再检查安装结果。
生成器沿应用包的 `DEPS` 收集私有依赖与平台标准库。网页通过 HTTP 预取这些文件，再用同步 `FileResolver` 按逻辑文件名交付给 VM。

`z42d serve` 用 `z42.net` 在回环地址处理预览请求。启动时从导出目录和 `libs/files.json` 建立 URL 到文件的映射，响应时直接查询该映射。JavaScript 和 Wasm 分别使用 `text/javascript` 和 `application/wasm`。

## 设计取舍

**iOS 复制同批组件。** 从 runtime pack 复制组件 Framework，缺失的组件直接报错；核心 Framework 不存在时提示安装对应运行时包。

**pbxproj 用固定 ID。** 换来重复生成字节相同，代价是同一工程里的 ID 必须手工保证不撞。

发布包验证会编译实际导出的 arm64 模拟器应用，检查所有 Framework 已进入应用包，并从 Mach-O 依赖中确认 profiler 没有被启动链接。

## 代码地图

| 组件 | 位置 |
|---|---|
| `export` 入口、RID 类别路由、配置解析、SDK/产物定位 | `src/toolchain/launcher/src/launcher_export.z42` |
| iOS 工程渲染（pbxproj / AppDelegate.swift / Info.plist） | `src/toolchain/workload/ios/appbuilder/export.z42` |
| Android 工程渲染（gradle / manifest / MainActivity） | `src/toolchain/workload/android/appbuilder/export.z42` |
| WASM 页面渲染 + stdlib 铺设 | `src/toolchain/workload/wasm/appbuilder/export.z42` |
| WASM 本地预览 | `src/toolchain/devtools/src/cli/wasm_preview.z42` |
| 平台模板与原生绑定 | `src/toolchain/workload/<plat>/{template,platform}/` |

## 边界与限制

- **iOS 导出需要对应 RID 的运行时包**；模拟器与真机 Framework 不能混用。
- **导出是单向的**：生成器每次整份重写目标目录里它负责的文件，不做合并。
  工程里要塞平台专属改动，目前只能在导出之后手改，改完再 export 会被盖掉。
