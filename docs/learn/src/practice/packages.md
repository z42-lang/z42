# 发布和使用类库

你写了一个问候库，另一个工程要用它。一起开发时，可以直接引用源码。只交付编译结果时，可以给对方一个 `.zbin`。要把库、符号和说明放进同一个文件，方便下载和缓存，就打成 **分发包**（`.zpkg`）。

进入仓库的 `examples/practice/packages/`，按顺序运行下列命令。准备一个空的 `vendor/` 目录或让命令创建它。发布这个类库无需安装 desktop workload。

## 一起开发时引用源码

`greeting/z42.toml` 定义了库名和版本。

```toml
{{#include ../../../../examples/practice/packages/greeting/z42.toml}}
```

```z42
// examples/practice/packages/greeting/Greeting.z42
{{#include ../../../../examples/practice/packages/greeting/Greeting.z42}}
```

应用在 `app/z42.toml` 里用 `source` 指向库工程。路径相对这份清单，依赖名 `greeting` 对应库的工程名。

```toml
{{#include ../../../../examples/practice/packages/app/z42.toml}}
```

代码里导入的是库声明的命名空间 `GreetingKit`。后面换用编译文件和分发包时，这份源码一直不变。

```z42
// examples/practice/packages/app/Main.z42
{{#include ../../../../examples/practice/packages/app/Main.z42}}
```

运行应用，构建器会先构建库。

```console
{{#include ../../../../examples/practice/packages/run.console:source}}
```

## 直接交付编译库

第二份清单 `app/direct.z42.toml` 用 `zbin` 指向准备发布的文件。文件主名、依赖名和库名都叫 `greeting`。三个应用共用源码，各自使用独立的构建目录，避免覆盖同名的 `greeting.zbin`。

```toml
{{#include ../../../../examples/practice/packages/app/direct.z42.toml}}
```

发布库，再用第二份清单运行应用。

```console
{{#include ../../../../examples/practice/packages/run.console:binary}}
```

`greeting.zbin` 是编译库，`greeting.zsym` 是配套的调试符号。更新库后需要重新发布，使用者无需拿到源码。

## 打包并检查内容

上一步已构建 Release 版本。这个库没有原生文件，可以直接把工程清单交给 `pack`。它读取已构建的文件，生成一份包内清单。源码变化后要先重新构建。

`[dependencies]` 留在工程清单中。恢复时工具从 `.zbin` 读取所需库名。若另一个库单独分发，先用 `z42 package add` 缓存它，再恢复当前包。

```console
{{#include ../../../../examples/practice/packages/run.console:pack}}
```

打包前可用 `z42 package pack greeting/z42.toml --dry-run` 预览文件来源和目标路径。打包后用 `z42 package inspect greeting.zpkg --files` 核对文件列表。
打开 `contents/z42.toml`，可以看到 `[package]` 里的名称和版本，以及 `[package.managed]` 里的文件列表。包内没有应用入口，不能用 `z42 run greeting.zpkg` 启动它。再次练习时请换用新的输出文件和解包目录。

## 按摘要引用分发包

把分发包加入本机缓存。`add` 输出文件的 **SHA-256 摘要**，即标识这份文件内容的 64 位十六进制字符串。`[..]` 代表你实际看到的摘要。已有缓存时，列表还会显示其他包。

```console
{{#include ../../../../examples/practice/packages/run.console:cache}}
```

在 Bash 中可以直接把命令输出存入变量。下面创建第三份清单 `app/cached.z42.toml`，用摘要选定包，用依赖名选定其中的库。

```sh
id=$(z42 package add greeting.zpkg)
z42 package tree "$id"
z42 package restore "$id"
cat > app/cached.z42.toml <<EOF
[project]
name = "fromcache"
version = "1.0.0"
kind = "exe"

[build]
output_dir = "artifacts/fromcache/\${profile}"

[sources]
include = ["Main.z42"]

[dependencies]
greeting = { zpkg = "sha256:$id" }
EOF
z42 run app/cached.z42.toml
```

输出仍是 `Hello, z42!`。`restore` 会在本机缓存中准备编译器需要的文件，编译时无需联网。前面的 `unpack` 只是为了查看内容，可以跳过。

## 从远程下载库或源码

如果库由别人发布，先选择一种下载方式。下面的变量需要换成发布者提供的 HTTP(S) 地址、可信摘要或提交号。工程清单引用下载后的内容，`z42 build` 和 `z42 run` 不会自动联网取包。

**下载分发包**。把 `pkg_url` 设为 GitHub Release 附件的下载地址，`pkg_sha256` 设为该文件的 SHA-256。下面的命令替代上一节的本地 `add` 和 `restore`，后续创建清单的步骤相同。

```sh
id=$(z42 package add "$pkg_url" --sha256 "$pkg_sha256") && z42 package restore "$id"
```

**下载源码**。选择下面一条命令，目标目录 `checkout` 必须尚不存在。Git 方式需要安装 Git，并指定完整的 40 位提交号。ZIP 或 tar.gz 使用源码归档自己的 SHA-256。若已缓存的包声明了 `[source]`，也可以按包摘要获取对应源码。

```sh
z42 package source "$repo" -o checkout --rev "$commit"
z42 package source "$archive_url" -o checkout --sha256 "$archive_sha256"
z42 package source "$id" -o checkout
```

下载不会触发构建。先检查源码，再找到库的 `z42.toml`。如果它位于 `checkout/greeting/`，把 `app/z42.toml` 的依赖改成下面这样，然后运行 `z42 run app/z42.toml`。

```toml
[dependencies]
greeting = { source = "../checkout/greeting" }
```

接下来可以[发布桌面应用](publishing.md)，或查阅[包管理命令](https://z42-lang.github.io/z42/reference/toolchain/cli-z42.html#z42-package-packinspectunpack)和[工程依赖](https://z42-lang.github.io/z42/reference/toolchain/project-dependencies.html)。
