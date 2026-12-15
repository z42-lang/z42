# 平台配置与原生库

在 [工程清单](z42-toml.md) 中配置随包分发的原生库，以及 `z42 publish` 和 `z42 export` 所用的平台元数据。

## 随包提供的原生库

`[native.<库名>]` 中的 `dir` 指定预编译动态库的基目录，相对工程清单解析。把不同平台的二进制放进 `<dir>/<rid>/`，例如 `native/linux-x64/libmylib.so`。

```toml
[native.mylib]
dir = "native"
```

## `[platform.*]` 平台配置段

`z42c` 校验平台段。下表列出各平台命令使用的字段，以及清单接受但当前生成器未读取的字段。

| 段 | 发布或导出使用 | 接受但当前未读取 |
|---|---|---|
| `[platform.desktop]` | `apphost`、`publish_dir`、`bin`、`payload`、`link` | `icon`、`bundle_id` |
| `[platform.ios]` | `bundle_id`、`display_name`、`min_ios` | `version`、`team_id`、`device_families`、`capabilities` |
| `[platform.android]` | `app_id`、`display_name`、`version_code`、`version_name`、`min_sdk`、`target_sdk` | `permissions` |
| `[platform.wasm]` | `title` | |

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
