# 平台配置与原生库

在 [工程清单](z42-toml.md) 中配置随包分发的原生库，以及 `z42 publish` 和 `z42 export` 所用的平台元数据。

## 随包提供的原生库

`[native.<库名>]` 中的 `dir` 指定预编译动态库的基目录，相对工程清单解析。把不同平台的二进制放进 `<dir>/<rid>/`，例如 `native/linux-x64/libmylib.so`。

```toml
[native.mylib]
dir = "native"
```

## `[platform.*]` 平台配置段

四个平台段都支持字符串 `export_dir` 和 `publish_dir`。导出目录存放可编辑工程，发布目录存放交付文件。请分开设置，避免发布时覆盖源码。

```toml
[platform.android]
app_id = "org.example.demo"
export_dir = "projects/${rid}"
publish_dir = "packages/${rid}"
```

例如，`z42 export --rid android-arm64` 使用工程目录下的 `projects/android-arm64/`。目录中的 `${rid}` 展开为实际目标。省略配置时，导出到工程目录下的 `projects/<rid>/`，发布到 Release 输出目录下的 `publish/<rid>/`。自定义的相对路径以清单所在目录为准，命令行 `-o` 或 `--output` 优先并以调用目录为准。请将需要保留的工程放在 `z42 clean` 清理范围之外。

导出与发布目录应彼此独立，也请避开脚本产物和缓存目录。桌面应用仍可按原有配置发布到工程根目录。桌面和移动端导出工程会写入 `.z42-project`，Web 工程使用 `.z42-web-project`。请保留这些标记。发布与运行准备宿主时会检查目标目录及其上级，避免覆盖已标记的工程。如果在 `artifacts/` 里导出了工程，请先把它移出清理范围，再执行 `z42 clean`。

`z42c` 校验平台段。下表列出各平台专有的字段。

| 段 | 发布或导出使用 | 接受但当前未读取 |
|---|---|---|
| `[platform.desktop]` | `apphost`、`bin`、`payload`、`link` | `icon`、`bundle_id` |
| `[platform.ios]` | `link`、`bundle_id`、`display_name`、`min_ios`、`team_id` | `version`、`device_families`、`capabilities` |
| `[platform.android]` | `link`、`app_id`、`display_name`、`version_code`、`version_name`、`min_sdk`、`target_sdk` | `permissions` |
| `[platform.wasm]` | `link`、`title` | |

### 运行时链接方式

`link` 按平台设置。Android 默认使用共享库，iOS 默认使用动态 Framework，桌面自包含发布默认使用动态库。将对应平台的 `link` 设为 `"static"` 可选择静态链接。Web 只支持 `"static"`。

```toml
[platform.android]
link = "static"

[platform.ios]
link = "dynamic"
```

移动端静态工程从目标 SDK 复制归档和头文件，由 Android NDK 或 Xcode 链接。Android 的 JNI 桥仍是共享库。缺少必需的归档时导出会报错。桌面 `publish --self-contained` 需要提供匹配的预编译宿主，普通桌面 CMake 工程继续使用本机 SDK。

`[profile.debug.components]` 和 `[profile.release.components]` 分别控制诊断组件的包含策略。Debug 默认包含可用的 debugger 和 profiler，Release 默认省略，包含组件不会自动启动调试会话。

### `[platform.ios]`

```toml
[platform.ios]
bundle_id      = "com.example.myapp"   # required: CFBundleIdentifier
display_name   = "My App"             # optional: CFBundleDisplayName（默认 = project name）
min_ios        = "16.0"              # optional: IPHONEOS_DEPLOYMENT_TARGET（默认 "16.0"）
```

### `[platform.android]`

```toml
[platform.android]
app_id       = "com.example.myapp"  # required: Gradle applicationId
display_name = "My App"             # optional: app_name string resource（默认 = project name）
version_code = 1                    # optional: versionCode（默认 1）
version_name = "1.0.0"             # optional: versionName（默认 = project version）
min_sdk      = 26                   # optional: minSdk（默认 26 = Android 8.0）
target_sdk   = 37                   # optional: targetSdk（默认 37 = Android 17；compileSdk 固定为 37）
```

### `[platform.wasm]`

```toml
[platform.wasm]
title = "My App"   # optional: HTML <title>（默认 = project name）
```

### `[platform.desktop]`

```toml
[platform.desktop]
apphost = true
publish_dir = "published"
bin = "bin/myapp"
payload = "programs/myapp/myapp.zpkg"
```

可执行工程默认启用桌面启动器发布，`apphost = false` 可关闭。`publish_dir` 相对工程目录解析，命令行的 `--output` 优先。`bin` 和 `payload` 是发布目录内的相对路径，分别指定启动器和程序包的位置。自包含发布使用 `link = "static"` 或 `"dynamic"` 选择运行时链接方式。 [发布命令](cli-z42.md)

发布当前平台的桌面程序可以用 `z42 publish`。导出其他平台的工程时，用 `--rid` 指定目标，例如 `z42 export --rid browser-wasm --output web`。 [平台导出](cli-z42.md)
