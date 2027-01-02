# 运行时设置（旋钮）

> 代码：
> `src/runtime/src/config/knob_table.rs`（旋钮全表）、`src/runtime/src/config/knobs.rs`（类型）、
> `src/runtime/src/config/render.rs`（三个查询命令的渲染）
>
> 命令行怎么设见 [`z42` 命令面](cli-z42.md)（`z42 run --set` / `--config` / `--mode`）；
> 在 z42 代码里读生效值见
> [`Std.Runtime.RuntimeConfig`](../stdlib/core.RuntimeConfig.md)。

z42vm 的行为由一组**旋钮**控制：GC 算法、执行模式、日志过滤、采样频率、模块搜索路径……
本页给出旋钮清单、每个旋钮的取值语义与默认值，以及查询它们的三个命令。

## 怎么设一个旋钮

一个旋钮有四种设法，同一个 key 只有最高的那一层生效（其余被记为 `ignored`，查得到）：

| 层 | 怎么写 |
|---|---|
| 命令行 | `z42vm --set gc-mode=stw`（也可经 `z42 run --set` / `z42 repl --set` 透传） |
| 环境变量 | `Z42_GC_MODE=stw`（每个旋钮的环境变量名见下表） |
| 用户配置文件 | `Z42_CONFIG` 或 `z42 run --config <file>` 指向的 TOML，写在 `[runtime]` 表里 |
| 应用侧车 | `<app>.runtimeconfig.toml` 的 `[runtime]` 表，由 `z42c build` 从清单的 `[profile.<n>.runtime]` 烤出、随产物分发 |

**命令行最高、内置默认最低**，中间依次是环境变量、用户配置、应用侧车。逐 key 独立——
环境里设了 `Z42_LOG`、侧车里写了 `gc-mode`，两个都生效。

TOML 语法错误会标明配置来源，在解析器提供位置时附上行列号。错误消息不回显原文。层级解析发现类型错误时会提示预期类型，普通模式继续检查较低优先级的配置。命令行错误或严格模式下的错误会终止启动。显式运行 `--show-config` 仍会显示各层的值，分享输出前请检查敏感信息。

配置文件**只认 TOML**，且只读 `[runtime]` 这一张表：

```toml
[runtime]
gc-mode = "stw"
log     = "z42=error"
```

`--set` 的 key 只接受下表的旋钮名（kebab-case），**不接受环境变量名**：

```console
$ z42vm --set Z42_GC_MODE=stw app.zbin
z42: unknown runtime knob `Z42_GC_MODE` in --set.
     Run `z42vm --list-knobs` (or `--list-knobs --all`) to see every knob.
```

### 设错了会怎样

| 来源 | 未知 key | 本 build 不可用 / 类型非法 |
|---|---|---|
| 命令行 `--set` | **报错，退出 2**（附最近邻建议） | **报错，退出 2** |
| 环境变量 / 配置文件 / 应用侧车 | 环境变量不检测；配置文件里的未知 key 警告 | 警告，回落默认后继续 |

```console
$ z42vm --set gc-mdoe=1 app.zbin
z42: unknown runtime knob `gc-mdoe` in --set; did you mean `gc-mode`?
$ echo $?
2
```

`--strict-config`（等价 `Z42_STRICT_CONFIG=1`）把非命令行层的警告升级为致命错误，
退出码 2——给 CI 当配置漂移门。

环境变量层**不检测未知 key**：`Z42_` 前缀是全生态共享的（`Z42_HOME`、`Z42_LIBS`、
测试框架的 `Z42_TEST_*`），对着它们喊「未知旋钮」是纯误报。

### 更早一层：构建期的名字校验

`mode` 由宿主默认值、`z42 run --mode interp|jit` 或 `Z42_MODE` 选择。把它写进工程清单的 `[profile.<n>.runtime]` 会导致构建失败。其他侧车旋钮名来自工程清单的 `[profile.<n>.runtime]`。`z42c build` 在编译前先查一遍
**两个 profile** 的全部旋钮名：

```console
$ z42 build
z42c build: warning: [profile.release.runtime] 未知运行时旋钮 `gc-mdoe`——是不是 `gc-mode`？
  它仍会被烤进侧车，目标机 VM 每次启动都会警告并忽略它；`z42vm --list-knobs --all` 列出全部旋钮。
```

是 warning 不是 error（用旧工具链为新 VM 构建时，新旋钮还不在旧表里），且只查名字、
不查可用性——可用性取决于目标机的 build 与平台。

## 查询命令

三个命令都不需要 `<FILE>` 参数，打印完就退出。

| 命令 | 看什么 |
|---|---|
| `z42vm --list-knobs` | **有哪些旋钮**：环境变量名 / 类型 / 可设置层 / 本 build 可用性 / 默认值 / 谁读它 / 说明 |
| `z42vm --show-config` | **旋钮当前是什么值**、来自哪一层，以及某一层的值为什么没生效 |
| `z42vm --info` | 构建信息（版本 / target / arch / profile / features / exec modes）+ 完整旋钮快照——提 bug 时贴这个 |

两个修饰旗标：

- `--all`：让 `--list-knobs` / `--show-config` 连 `unsupported` 与 `internal` 档一起列出；
- `--json`：改输出 JSON 而非文本。

### 默认只看得到 21 个

`--list-knobs` 默认**只列 `public` 档的 21 个**，`--all` 才列出全部 58 个：

```console
$ z42vm --list-knobs
runtime knobs (21 of 58; pass --all for unsupported + internal knobs)
…
$ z42vm --list-knobs --all
runtime knobs (58 of 58)
```

`--show-config` 同样默认 21 行、`--all` 58 行。从 z42 代码里调
`Std.Runtime.RuntimeConfig.Names()` 拿到的是**全部 58 个**——脚本侧不分档。

那 58 个里有 7 个是**元旋钮**（`Z42_CONFIG` / `Z42_APP_CONFIG` / `Z42_STRICT_CONFIG` /
`Z42_HOME` / `Z42_PORTABLE_VM` / `Z42_DEBUG_TOKEN` / `Z42_RUNTIME_LIBRARY`）。它们用于定位配置和 SDK、控制诊断或提供调试凭据，不能写入应用配置文件。调试令牌和 Core 路径只从环境变量读取。

`--show-config` 的输出每行是 `key = 值  [来源层]`，被压过的层缩进列在下面：

```console
$ Z42_GC_MODE=stw z42vm --set gc-mode=generational --show-config
gc-mode = generational  [cli]
  ignored [env] "stw"  (overridden by a higher layer)
```

### `probing-paths` —— 依赖的额外搜索目录

zpkg **依赖**在运行期按文件名解析，搜索序是：

```
[entry-zpkg 所在目录] → [probing-paths 展开后的各目录] → [libs]
```

放在中间意味着：挨着 exe 放的那份仍然优先，共享的那份又优先于框架自带的。**这就是「声明为
共享就不复制过去」的后半段** —— 构建期不把它拷进 dist，运行期从这里找到。

```toml
# 工程清单 <name>.z42.toml
[profile.release.runtime]
probing-paths = ["../shared", "../vendor"]   # 多条写数组（推荐，跨平台无歧义）
```

`z42c build` 把它烤进 `dist/<app>.runtimeconfig.toml`，目标机上无需任何环境变量。

| 规则 | 行为 |
|---|---|
| 相对路径 | 相对 **entry zpkg 所在目录**，**不是 cwd** —— 同一个安装从任何工作目录启动结果一致 |
| 绝对路径 | 原样使用 |
| 通配符 | `*` 匹配一层、`**` 递归；展开结果是**目录**（依赖再按文件名到每个目录里找）|
| 展开时机 | 运行期 —— 安装之后新增的插件目录无需重新构建也能被发现（此处「插件」指**运行期宿主插件**（native / host 加载），与构建期 `kind = "plugin"` 的工具链插件无关） |
| 顺序 | 按声明序；同一模式的展开结果按路径排序（不依赖目录读取的偶然顺序）|
| 不存在的目录 | 静默跳过（可选的插件目录不该让启动失败；同为运行期语义）|
| 同名 zpkg 出现在多个目录 | 取搜索序里第一个命中的，不做版本比较 |
| `${Z42_HOME}` | 展开成本机 SDK 根（见下）；未知或未闭合的 `${…}` 让**整条**失效 |

**`${Z42_HOME}` 占位符** —— 指回 SDK 而不烤死路径（**由你写在清单里**：侧车里的值就是清单里那一行的逐字拷贝，
所以构建输出里不会出现具体路径。唯一例外是 [`deploy = "sdk"`](z42-toml.md)：有这类依赖时 z42c 会**自动补**下面这一条——
同样只是占位符）：

```toml
probing-paths = ["${Z42_HOME}/programs/z42c"]
```

侧车随产物分发，所以里面写绝对路径换台机器就失效，而相对路径对「装在任意位置的应用要指回
SDK」无解。占位符由 VM 在**运行期**替换，候选根按此序（都不成立则这一条跳过）：

| 序 | 来源 | 说明 |
|---|---|---|
| ① | `$Z42_HOME` | 显式指定的安装位置（launcher 转发时已设）|
| ② | `$Z42_PORTABLE_VM` | 反推 SDK 根（`<root>/bin/z42vm` ⇒ 上两级）；apphost 启动前会设它 |
| ③ | 正在跑的 z42vm 自己的位置 | 同样上两级 —— 两个环境变量都没设时仍然有效 |

多个候选根都存在时按上表顺序各展开一次（都进搜索序，不是只取第一个）。展开结果必须是**真实
存在的目录**才会进搜索序，所以反推错了的档自然落空。

**解析不到时的提示**：含 `${Z42_HOME}` 的条目在所有候选根下都展开不出存在的目录（这台机器没装
SDK，或只装了 runtime 包、没有 `programs/z42c/`）时，该条照旧跳过。同一应用之后报告
`MissingSymbolException` 时，报错会附上本次启动的探测提示：

```
probing 路径 ${Z42_HOME}/programs/z42c 无法解析 —— 是否没有安装 z42 SDK？（安装 SDK，或设置 Z42_HOME 指向 SDK 根目录）
```

普通条目（如可选插件目录 `../plugins`）不存在是正常的，不触发这条提示。

> ⚠️ **未知占位符是整条作废，不是字面保留**：`${FOO}/x` 不会变成一个名叫 `${FOO}` 的目录去找。
> 这与清单里那套**编译期**模板变量（`${workspace_dir}` 等小写名）刻意不同 —— 编译期有诊断通道、
> 拼错当场报错；运行期这里没有不污染程序输出的通道，于是选了「跳过」这个既有语义。
> 大小写本身就是分界：`${lower_snake}` = 清单模板变量（编译期），`${UPPER}` = 环境派生的根（运行期）。

**两种写法**：

| 写法 | 何时用 |
|---|---|
| 数组 `["../a", "../b"]` | **推荐** —— 跨平台无歧义 |
| 字符串 `"../a:../b"` | 环境变量 `Z42_PROBING_PATHS` 只能这么写（沿 `PATH` 的惯例），清单里也仍接受 |

> 📌 **为什么多条要写数组**：路径列表的分隔符是**平台相关**的（unix `:` / windows `;`），所以一份
> 写成字符串的多条路径必然在某个平台上是错的 —— 这不是理论风险，本仓库的 `package-host(windows-x64)`
> 就因此红过一次（整串被当成一条不存在的路径）。
>
> 数组写法把摊平推迟到**运行这个应用的那台机器**：清单里的数组原样进侧车
> （`[runtime] probing-paths = ["../a", "../b"]`），由 VM 用它自己的分隔符拼 —— 那是唯一有权做这个
> 平台假设的地方。
>
> 数组只对**路径列表**类旋钮有效；其他旋钮写数组仍是非法值（不会被悄悄摊成字符串）。

## 旋钮清单（public）

公开旋钮如下。「默认」一列是**未设时**的行为。

| 旋钮 | 环境变量 | 类型 | 默认 |
|---|---|---|---|
| `aot-fallback` | `Z42_AOT_FALLBACK` | enum(`auto`\|`jit`\|`interp`) | `auto`（支持 JIT 的目标优先 `jit`，否则 `interp`） |
| `async-workers` | `Z42_ASYNC_WORKERS` | int[0..256] | CPU 核心数（单核主机为 `1`；`wasm` 不支持） |
| `blocking-max-threads` | `Z42_BLOCKING_MAX_THREADS` | int[1..4096] | `clamp(CPU 核心数 * 8, 64, 512)`（`wasm` 不支持） |
| `mode` | `Z42_MODE` | enum(`interp`\|`jit`\|`aot`) | build 默认（编进了 jit 就 jit，否则 interp）。SDK 的 launcher、builder、开发者工具与 REPL 采用此默认值。 |
| `log` | `Z42_LOG` | string | `z42=warn`（`--verbose` 下 `z42=info`） |
| `libs` | `Z42_LIBS` | path | `<z42vm 所在目录>/../libs/`；开发路径由构建工具通过环境配置注入 |
| `probing-paths` | `Z42_PROBING_PATHS` | path-list | 无 —— 依赖搜索序就是 `[entry-zpkg 目录, libs]` |
| `no-native-static` | `Z42_NO_NATIVE_STATIC` | bool | 关，允许激活静态链接提供方 |
| `no-native-shared` | `Z42_NO_NATIVE_SHARED` | bool | 关，允许激活共享链接提供方 |
| `no-native-load` | `Z42_NO_NATIVE_LOAD` | bool | 关，允许 VM 运行时加载 |
| `native-path` | `Z42_NATIVE_PATH` | path-list | 包相对搜索 |
| `crash-dir` | `Z42_CRASH_DIR` | path | 不写文件，崩溃报告只进 stderr |
| `debug-symbols` | `Z42_DEBUG_SYMBOLS` | enum(`auto`\|`off`) | `auto`（按需惰性读取 `.zsym`；`off` 禁用侧车探测） |
| `gc-mode` | `Z42_GC_MODE` | enum（见下） | `generational-mark-sweep` |
| `gc-max-bytes` | `Z42_GC_MAX_BYTES` | string（字节数或带后缀） | 无上限 |
| `gc-trace` | `Z42_GC_TRACE` | bool | 关（关时不装观察者，零开销） |
| `jit-profile` | `Z42_JIT_PROFILE` | bool | 关 |
| `sample-hz` | `Z42_SAMPLE_HZ` | int ≥1 | 关（不起后台线程） |
| `sample-out` | `Z42_SAMPLE_OUT` | path | `z42-samples.folded`（仅在 `sample-hz` 设了时写） |
| `thread-stack-bytes` | `Z42_THREAD_STACK_BYTES` | string（字节数或带后缀） | `16M` |
| `trace-out` | `Z42_TRACE_OUT` | path | 不写 trace |

逐条取值语义：

- **`aot-fallback`** — `mode = "aot"`（或 `z42vm --mode aot`）下，当某个包未附带 AOT 镜像（侧车 `<stem>.aot.{so,dylib,dll}` 或静态登记镜像缺失）或某个函数使用了仅解释器支持的基线指令时的回退执行引擎：`auto` 在当前运行时具备 JIT 引擎时优先使用 `jit`，否则回退 `interp`；显式设为 `jit` 但当前构建不含 JIT 引擎时在启动期直接报错。注意：**已找到的 AOT 镜像若存在魔数、ABI/VM 布局版本、目标架构或包 BLAKE3 内容哈希不匹配，一律立即报错终止，绝不静默回退**。
- **`async-workers`** — M:N 异步任务 Work-Stealing 线程池的目标并发度。设为 `0` 或 `1` 时退化为单线程协作调度（不启动后台工作线程）；未设置时按当前主机可用 CPU 核心数自动决定，并在首次出现多任务并行时惰性启动工作线程。
- **`blocking-max-threads`** — 弹性阻塞卸载池（`Task.Blocking`、大文件 I/O、DNS 解析与阻塞 FFI）允许同时存活的最大工作线程数，取值区间 `[1, 4096]`；空闲线程超时自动回收。
- **`mode`** — 默认执行模式。命令行 `--mode interp|jit|aot` 压过它，它压过 build 默认。仅当生效模式为 `aot` 时，运行时才会探测侧车 `<stem>.aot.{so,dylib,dll}` 或已静态登记的 AOT 镜像（默认/`interp`/`jit` 模式不会隐式加载 AOT 侧车）；请求 `aot` 或 `jit` 但对应执行组件未装入时在启动期报错。
- **`log`** — 逗号分隔的 `target=level` 列表，如 `z42::jit=debug,z42=warn`。事件按前缀匹配到的最长
  target 定级；只写 target 等于开到 `trace`，不写 target 的级别是其余 target 的默认。带 `[...]` 的
  span / 字段过滤不支持，读不了时整串回退默认。
- **`libs`** — 标准库 zpkg 的搜索目录。**单个路径**，不是路径列表。设了它就压过所有内置
  探测档，**经 apphost 启动的程序也一样**——这包括 SDK 自己的 `bin/z42c` / `bin/z42b` 等
  （它们都是 apphost）。`Z42_PORTABLE_VM` 只改 apphost 强制成哪个 libs，不影响 `Z42_LIBS` 的优先级。
- **`native-path`** — native `.dylib` / `.so` / `.dll` 模块的搜索路径，平台分隔符分隔。
- **`crash-dir`** — panic / 信号崩溃报告文件的落盘目录。
- **`gc-mode`** — GC 算法，四个取值：`stw` / `generational`，以及两者各自的
  `-mark-sweep` 别名（`stw-mark-sweep` / `generational-mark-sweep`）。表外的值按类型非法处理
  （见上面的严重度表：命令行致命，其余层警告并回落默认 `generational`）。
- **`gc-max-bytes`** — 软堆上限。接受纯字节数，或带 `K` / `KB` / `M` / `MB` / `G` / `GB`
  后缀（`512MB`、`2G`）。它**不是**回收器的开关——回收器的阈值是相对增长量，不设上限
  照样工作；设了则同时收紧回收配额并加一道近上限跳闸。上限按堆的**真实内存占用**判定：
  对象本身、每个对象的 GC 元数据、分配器的取整、尚未复用的死对象占位和 GC 自己的索引表都算在内
  （正是 `--stats` 里 `gc_committed_bytes` 那个数，只扣掉已整块空出、可直接复用的 chunk），
  而不只是活对象的字节数——所以同样的上限能装下的对象，比「活对象字节数」读起来少。
  上限低于程序实际需要的占用时，回收器会尽量守住，守不住就退避，不会无休止地反复回收。
  `strict-oom` 模式下按同一读数拒绝越界分配。
- **`gc-trace`** — 每次回收往 stderr 打一行：种类、回收前后堆用量、回收字节数、停顿毫秒，
  外加近上限 / 超预算的边界事件。
- **`jit-profile`** — 打开 JIT 编译剖析。bool 接受 `true`/`false`、`1`/`0`、`yes`/`no`、
  `on`/`off`。
- **`sample-hz`** — safepoint 采样剖析器频率（Hz），任何 ≥1 的值即请求 z42 级 CPU 采样。需要部署或静态登记同构建的 profiler；缺失或不兼容时在执行前报错。
- **`sample-out`** — 采样火焰图的 folded-stacks 输出路径（inferno 格式）。
- **`thread-stack-bytes`** — VM 创建的线程（`Std.Threading.Thread`、嵌入式 app 运行线程）的
  原生栈大小，写法同 `gc-max-bytes`。z42 调用在原生栈上递归，栈用完是**致命错误**（打印 z42
  调用栈后退出，`catch` 拦不住），所以它决定了程序能递归多深。主线程的栈由操作系统决定，不受它影响。
- **`trace-out`** — chrome / perfetto 采样时间线 JSON 的输出路径；设了它就额外录一份
  逐采样时间线。


## 已退役的旋钮

| 旋钮 | 环境变量 | 原因 |
|---|---|---|
| `path` | `Z42_PATH` | 散装 `.zbc` 模块的搜索路径。**解析出来只进日志** —— 五个生产调用方全传空，它承诺的「`.zbc` 覆盖 `libs/` 里的 zpkg」从未生效过。该能力已被 zpkg 打包格式取代：VM 的惰性加载器不再按命名空间路由，改按 zpkg 文件名。要给 zpkg **依赖**加搜索目录，用 [`probing-paths`](#probing-paths--依赖的额外搜索目录) |
| `repl-native` | `Z42_REPL_NATIVE` | 只服务一个库（REPL 行编辑器 cdylib）的路径覆盖。REPL 行编辑器改由通用规则查找：运行时各目录之后查入口程序所在目录（`z42i` 的 `programs/z42i/`）。要换一份库，用 `native-path`（`Z42_NATIVE_PATH`）指定它所在的目录 |

> 退役 = 从旋钮登记表删除。设了也不会有任何效果，`--list-knobs` 也不再列出它。
> 编号/名字空出来了，但**不复用**——复用会让老脚本里的配置突然有了新含义。

## 其余 37 个

`--list-knobs --all` 还会列出两档，**都不是稳定命令面**，取值语义以 `--list-knobs --all`
的实时输出为准：

- **`unsupported`**（18 个）——GC / JIT 的调参旋钮：`gc-adaptive-promotion`、
  `gc-incremental`、`gc-loh-bytes`、`gc-minor-threshold`、`gc-near-limit-ratio`、
  `gc-nursery-bytes`、`gc-pause-target-ms`、`gc-pause-window`、`gc-pressure-ratio`、`gc-promotion-age`、
  `gc-slice-ms`、`gc-soft-threshold`、`gc-throttle-ratio`、`jit-interp-tierup`、
  `jit-threshold`、`osr-threshold`、`safepoint-throttle`、`stackalloc`。
  它们能设、会生效，但默认值随版本调整，不承诺稳定。
- **`internal`**（19 个）——机制内部件、保留位与七个元旋钮：`aot-ar`、`aot-cc`、`fusion-debug`、`no-fusion`、
  `no-typed-fusion`、`jit-debug-promote`、`gc-phases`、`gc-verify-cards`、
  `spawn-env-delay-ms`、`stress-iters`（只在 debug build 存在，且只收环境变量）、
  `target`（保留，尚未实现）、`task-dump`（退出时向 stderr 打印异步调度器活跃任务与计数器摘要），
  以及 `Z42_CONFIG` / `Z42_APP_CONFIG` / `Z42_STRICT_CONFIG` /
  `Z42_HOME` / `Z42_PORTABLE_VM` / `Z42_DEBUG_TOKEN` / `Z42_RUNTIME_LIBRARY`。

一个旋钮的值要生效需四项全通过：允许的来源层 → build 类型（有的只在 debug build 存在）
→ 本二进制编进了它需要的 feature → 当前平台允许。任一不满足则值被丢弃并给一条诊断，
诊断里直接写清是哪一项：

```
z42: knob `jit-profile` (Z42_JIT_PROFILE, from [env]) is unavailable in this build:
     requires feature `jit`; this z42vm was built with: interp-only, native-interop.
     -> value ignored.
     Run `z42vm --list-knobs --all` to see every knob's availability.
```

## 应用侧车

`z42c build` 在产 `dist/<name>.zbin` 的同时，把清单里生效 profile 的
`[profile.<n>.runtime]` 表烤成 `dist/<name>.runtimeconfig.toml`：

```toml
# 工程清单
[profile.debug.runtime]
gc-mode = "stw"
```

```toml
# dist/<name>.runtimeconfig.toml（生成，勿手改）
# generated by z42c build — do not edit
# source: [profile.debug] of <name>

[runtime]
gc-mode = "stw"
```

三条边界：

- 构建无需写入运行时旋钮、依赖搜索路径或应用属性时，省略侧车；
- 目标路径已存在且不含生成标记头 → build 报错，不覆盖手写的侧车；
- `[profile.<n>]` 下**直接写键**（不放进 `.runtime` / `.properties` 子表）是清单结构错误，
  build 直接失败。

**运行时不需要任何人指路**：VM 按「与 app 文件同目录、同 stem」自己推出侧车路径。
`z42vm <app.zbin>` 直跑、`z42 run`、publish 出的（非自包含）apphost 都是这样。找不到侧车是常态
（多数工程没有 `[profile.*]` 旋钮），安静跳过。

嵌入式宿主通过 [文件回调](../embedding/c-abi.md#文件-resolver-回调) 提供侧车。每次启动解析自己的设置，
与环境及用户配置按原有优先级合并，并为所属 VM 固定快照。执行模式、原生加载策略和文件来源由宿主设置。

`Z42_APP_CONFIG` 只是**可选的显式覆盖**：它指向的文件解析出了内容就用它，指向一个不存在的
路径会警告并**回落到 app 自己的侧车**（指向一个**坏**文件——非法 TOML / `.json`——仍是硬错误）。
⚠️ 别把它 `export` 成全局变量：它描述的是**某一个** app，而环境变量会被子进程继承，
那会让子 app 拿到别人的侧车。要表达「这台机器上都这样」请用 `Z42_CONFIG`（用户层）。

侧车的另一半 `[properties]` 表存入所属应用的 VM，运行时经
[`Std.Runtime.AppProperties`](../stdlib/core.AppProperties.md) 只读。

## 诊断输出

`z42vm --stats` 在程序正常退出后把运行时计数器打到 stderr：`--stats` 是人读的文本块，
`--stats=json` 是单行 JSON（供工具抓取）。
堆统计中的 `used_bytes` 表示存活字节估计，`committed_bytes` 表示已计入的堆内存。
`pooled_bytes` 与 `occupied_bytes` 分别表示其中可复用的空块与池外字节。
退出报告中的 `elem_mode_entries` 和 `elem_mode_capacity` 分别表示当前执行上下文的数组元素模式缓存条目数和容量，单位均为条。
采样时若该表正忙，两项在 JSON 中均为 `null`，在文本中均为 `unavailable`。

`z42vm --verbose` / `-v` 等价 `--set log=z42=info`。

`Z42_DEBUG_TOKEN` 仅从环境变量读取，供原生远程调试握手使用。配置快照和 `--show-config --all` 只显示 `[redacted]`。

`Z42_RUNTIME_LIBRARY` 只接受环境变量：它在 Core 与 CLI 配置初始化前指定要加载的库文件，显式路径失败时直接退出。未设置时仅使用可执行文件相对的 native/ 或同目录库；不查构建目录。

原生来源许可在每 VM 装配时捕获。禁用某来源会阻止该 VM 的激活或装载，不撤销操作系统已装入的链接依赖；启动器加载 Core 本身不属于托管 VM 的原生模块加载。

## 离线 AOT 编译（`z42vm --compile-aot`）

默认尝试编译整个输入包。混合执行可使用 `--aot-trim` 缩小原生镜像。

```sh
z42vm --compile-aot --aot-trim app.zbin
z42vm --compile-aot --aot-trim --aot-consumer app.zbin libs/shop.zbin
z42vm --mode aot --set aot-fallback=interp app.zbin
```

应用入口自动保留。类库可重复传入 `--aot-consumer 文件`，从每个调用方推导包内入口，也可重复传入 `--aot-root 函数全名` 登记宿主、反射和插件调用的函数。全名必须唯一匹配编译产物中的符号，重载需使用编译器生成的完整名称。无入口且没有可选目标时失败。标准错误报告总数、选中数、原生函数数及需要回退的选中数。

裁剪只影响原生代码，仍需部署对应的字节码包和一个回退引擎。检查完整包的离线降级覆盖时可单独使用 `--compile-aot --aot-require-native`。任一函数无法降级即失败，此选项与 `--aot-trim` 互斥，不能证明外部包或动态实例均可原生执行。

桌面 SDK 的 `z42vm` 提供离线 AOT 编译入口，将 `.zpkg` 或 `.zbc` 包提前编译为原生镜像供 `--mode aot`（或 `Z42_MODE=aot`）装载：

```console
$ z42vm --compile-aot app.zpkg
$ z42vm --mode aot app.zpkg
```

可选参数（仅能与 `--compile-aot` 组合，不能与程序入口参数、`--mode` 或查询命令混用）：

| 参数 | 说明 |
|---|---|
| `-o <PATH>` / `--output <PATH>` | 显式指定输出路径；省略时在输入包同目录生成默认文件名 |
| `--emit <shared\|staticlib\|obj>` | 产物形态：`shared`（默认，`<stem>.aot.{so,dylib,dll}` 动态侧车）、`staticlib`（`lib<slug>_aot.a` / `<slug>_aot.lib` 静态归档，供静态嵌入宿主经 `z42_aot_register_static` 登记）、`obj`（`<stem>.o` / `<stem>.obj` 可重定位对象文件） |
| `--target <RID\|TRIPLE>` | 目标 RID（如 `linux-x64`、`linux-arm64`、`macos-arm64`、`windows-x64`、`android-arm64`、`ios-arm64`、`iossim-arm64`）或目标三元组；跨平台编译静态库或对象文件时无需目标平台运行时 |

