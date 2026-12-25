# 插件、诊断与编译开关

这些字段属于 [工程清单](z42-toml.md)。

完整用法（怎么写一个 analyzer / generator / hook、契约长什么样、`--fix` / `#suppress`）见
[编译期扩展（Analyzer / Generator / Hook）](compile-time-extensions.md)。本节只列**清单字段**。

## `[plugins]` —— 加载进工具链进程运行、**不链入产物**

```toml
[plugins]
"demo.hook"         = { include = ["hooks/**/*.z42"], exclude = ["hooks/skip/**"] }   # 源集（推荐，对齐 [tests]）：include/exclude 圈源码，合成最小清单后代建
"demo.gen"          = { path = "../gen" }     # 按工程路径：z42c 代建该工程，取其 dist
"noisy.lint"        = false                   # 关闭携带进来的插件（见 [plugins.export]）
```

源码插件使用 `[plugins]` 的工程路径或源文件集。已编译插件通过 `[dependencies]` 按名或 `.zpkg` 路径引用，构建工具会识别并加载插件。

| | `[dependencies]` | `[plugins]` |
|---|---|---|
| 何时用 | 编译目标代码时解析符号 | 加载进工具链（z42c / z42b）、构建期执行 |
| 进不进产物 | 进 | **不进** |
| 在哪找（按名） | 依赖目录（`Z42_LIBS` / SDK `libs/`）；命中插件包（读头分流）则认领进工具链 | **插件目录**（`Z42_PLUGINS` / `Z42_HOME/plugins`）——仅供携带链与 deps 分流解析，查找域刻意分开，插件不污染运行期解析域 |
| `include = [...]` | 不支持 | **源集条目（推荐）**：相对本工程目录的源码 glob（须以文件模式收尾），`exclude` 同语义——与 `[tests]` 同键同配置法 |
| `path = "..."` | 支持，z42c 代建整个**闭包**；`.zpkg` 文件 = 现成产物直连（读头分流） | 支持工程目录或清单文件（代建**那一个工程**，它的依赖由它自己解析）；指 `.z42` 源文件 / 无清单源目录已删除（改用源集条目），指 `.zpkg` 已删除（改写 [dependencies]）|
| 被引工程的 `kind` | `lib`；**独立分发的插件包例外**（deps-plugin-routing）：zpkg 头自述包类型（lib/exe/plugin/harness，flags bit6–7）——插件包按名（插件目录）或 `.zpkg` path 声明即**自动分流**进工具链，不链入产物；插件**工程目录**经 `[dependencies]` 仍拒绝（源码引用属 `[plugins]`）；libs 里出现插件包 = 硬错 | 必须是 `plugin`（引普通库会在定位阶段被拒：头里没有插件能力位）|

**源集条目（include/exclude，推荐）**：与 `[tests]` 同键同语义——`include` 是相对本工程目录的
源码 glob（须以文件模式收尾，如 `hooks/**/*.z42` / `hooks/hook.z42`），`exclude` 圈掉不要的。
工具链合成一份最小插件清单（`name` = 条目键、`kind = "plugin"`，落消费方 cache 目录）后走与
工程条目**完全相同**的代建路。零依赖插件（hook 几乎全是）从此不写 z42.toml；`include` 模式
自动排除出本工程源发现——**显式分区**：模式圈中的文件归插件，不被 `**/*.z42` 扫进 app 产物。
源集圈不到任何 `.z42` → 明确报错（不静默空）。`include` 与 `path` 互斥。
带 `[dependencies]` 的插件（如 z42.harness.lint）、要 `version` 的插件，仍用完整工程形态
（`path` 指插件工程目录；`z42 new --plugin` 可脚手架）——对齐 tests：单文件 / 源集 glob 测试
vs 独立测试工程。
`[plugins.export]` 不收源集条目：携带钉**精确版本**并按 dist 验发布件，插件须是有 `version`
的完整工程。

**工程路径**可以指向工程清单文件，或只有一份清单的目录。
插件的 `[project].name` 与条目名一致。工具链会定位它 → 校验 `kind = "plugin"` →
**代为构建**（用消费方的优化档）→ 把产出的 zpkg 按能力位交给对应宿主（analyzer / generator 进 z42c，
hook 进 z42b）。改了插件的源码，消费方下次构建会重编（指纹含该 zpkg 内容——`[dependencies]`
引用的插件产物同理，产物**字节**变了就失效缓存）。住在工程目录里的 path 插件目录会自动排除出
本工程的源发现，不会被 `**/*.z42` 扫进 app 产物。

> **代建产物不进消费方的解析域**：与 `[dependencies]` 的 path 闭包刻意不同 —— 插件只活在工具链
> 进程里，把它的 dist 并进依赖目录就等于让构建期代码对运行期代码可见。

**双向校验**：`kind = "plugin"` 的工程写进 `[dependencies]` → 报错（它永不链入产物，运行期不会
到场；按名引用也拦得住——读头能力位）；位全 0 的包出现在 `[plugins]` → 定位阶段即报「不是插件包」
（否则失败模式是「加载成功、发现 0 个 handler、什么都不做」的静默空转）。

一个段覆盖三类：z42c 从列出的每个 zpkg 里寻找 `: Analyzer` / `: Generator` / `: ModuleGenerator`，
z42b 反射出全部继承 `: BuildHooks` 的具体类——包提供哪几类由 zpkg 头能力位说明，条目里**不写类型**。

> ⚠️ 开发态构建产出的是 indexed zpkg（主文件 + 旁边散装 `.zbc`）。只拷主文件过去，加载时报
> **E0493**；连 `.zbc` 一起拷，或用 `--release` 得到单文件 packed zpkg。

## `[plugins.export]` —— lib 携带插件（消费方零配置自动获得）

```toml
# 写在 kind = "lib" 的工程里（插件工程 / exe 写它按清单错误报）
[plugins.export]
"foo.gen"  = { path = "../gen" }     # 工程路径：构建时读它的清单记「名 + 精确版本」进 zpkg PLGS 段
"foo.lint" = "0.1.0"                 # 按名携带（发布件形态；须写版本）
"foo.deep" = { path = "plugins/deep", internal = true }   # internal 授权（见下）
```

- **携带 = 引用而非内联**：lib 产物不含插件代码，只记引用；插件 zpkg 分发在**插件目录**——
  `Z42_PLUGINS` 显式指定，或 SDK 布局的 `<Z42_HOME>/plugins/`。携带方发布时须随行分发（release
  构建 lib 时会验证 path 条目的产物在、能力位非零、版本一致）。
- **消费方零配置**：依赖此 lib 的工程沿依赖闭包自动获得这些插件（显式 `[plugins]` 赢携带、
  同名先到先得）；`[plugins] "x" = false` 关掉某个携带项。携带分两档：**声明闭包携带是硬承诺**
  （缺件 / 版本不符 → 构建红、点名携带方）；**标准库携带是尽力而为**（标准库免声明、总是可见——
  z42.harness 经此把 lint 插件带给每个工程；插件目录没配齐时静默跳过，不判红）。
- 携带件缺失 / 版本不符 → 构建失败、诊断**点名携带方**——携带是发布承诺，不静默降级。
- 只对 lib 有意义：exe 无人依赖；插件工程不参与依赖图（携带链终止在 lib）。
- **`internal = true`（plugin-internal-access，仅 path 条目）**：宿主授权该插件以**同包待遇**编译——
  宿主的 internal 成员对插件源码可见（与测试单元看父包 internal 同一机制、同一个键位语义）。授权是
  宿主侧声明（插件自己声明无效）；只在 export 条目上合法（`[plugins]` 条目的插件先于宿主构建，引用
  宿主类型构成环）。可见性三级：**同包（自己）> 挂靠（internal 授权的插件、测试单元）> 依赖（public）**。

## `[lints]` —— 逐规则 severity 覆盖

```toml
[lints]
DEMO001            = "error"     # warning → error：编译失败、不产产物
"webgen.*"         = "none"      # 支持通配前缀
"W0607"            = "error"     # 内建诊断（多余的 using）同样按码调级
warnings_as_errors = true        # 特殊布尔键（不是规则名）
```

键是规则 ID，值是 severity 串。**精确 ID 优先于 `pkg.*` 前缀通配**。
内建诊断里只有多余 / 重复的 `using`（`W0607` / `W0608`）是规则，能在这里调级；其余 E/W 码的级别固定。
`warnings_as_errors` 是**保留的布尔键**，不当规则名解析。
`DiagRule.EnabledByDefault` 为 `false` 的规则默认不报，要在这里显式打开。

接受的 severity 串只有五个：

| 值 | 含义 |
|---|---|
| `"none"` | 抑制，不报 |
| `"hidden"` | 不显示，仅供 `--fix` 消费 |
| `"info"` | 建议 |
| `"warning"` | 警告 |
| `"error"` | 编译失败、不产产物 |

写错的 severity 串（`DEMO001 = "eror"`）、规则键写成非串值、`warnings_as_errors` 写成非布尔，都按清单错误
报出（与未知键同一通道，exit 2），不会被静默当成「无覆盖」。规则**名**不校验——analyzer 的规则表在编译期
才加载，写一个没有任何 analyzer 声明的规则名不报错。

---


两段同形：**逐项 bool**，键是名字、值是开关。manifest 只搬运中性 name/value 对，
**解释权在 z42c**（`z42.project` 不认识这些名字的语义）。两段都**参与包级缓存身份**，
所以只改 toml、不碰源码也会触发重编 —— 否则旋钮会「全量生效、增量被忽略」。

## `[optimize]` —— 逐 pass 优化开关

```toml
[optimize]
inline    = true
const-fold = false
```

| 事项 | 说明 |
|---|---|
| 已知名 | `const-fold` / `copy-prop` / `dce` / `inline` / `cse` / `licm` / `stack-alloc` / `loop-alloc-reuse` / `readonly-load` / `pure-call` / `dead-branch` / `devirt` / `compact-regs` / `loop-rotate`，外加 `all` / `none` |
| 优先级 | **CLI (`--opt` / `--no-opt`) > `[optimize]` > profile 默认**（release=全开、debug=全关）|
| 未知名 | **报错退出**，不静默忽略（与 CLI 侧 `--opt 乱写` 同一口径）|

## `[syntax]` —— 语法特性与升级兼容开关

`[syntax]` 同时管理两类开关：**语言特性裁剪开关**（布尔值，关掉后用到该语法报 **E0301**）与**语法升级兼容策略**（档位 `compat` 与逐规则模式，用于大工程平滑升级排查）。

```toml
[syntax]
# 1. 语法升级兼容档位（默认 "strict"）与单规则覆盖
compat            = "migrate"   # "strict"（默认报错）| "migrate"（降级为 W0302 警告）| "legacy"（静默放行旧写法）
global_file_scope = "warn"      # "deny" | "warn" | "allow"（亦支持 true="deny" / false="allow"）

# 2. 语言特性裁剪开关
control_flow  = false     # 关掉 if / while / for / foreach / do / switch + break / continue
exceptions    = false     # 关掉 try + throw
bitwise       = false     # 关掉 | ^ & << >>
ternary       = false     # 关掉 ?:
pattern_match = false     # 关掉模式（`x is 1` / `case 1:` / switch 表达式 / 解构声明）
using_stmt    = false     # 关掉 `using` **语句**（import / 别名**指令**不受影响）
```

### 升级兼容档位与迁移规则

| 键 | 可选值 | 说明 |
|---|---|---|
| `compat` | `"strict"`（默认）/ `"migrate"` / `"legacy"` | 预设全部语法升级迁移规则的基准行为：`"strict"` 按新规范报错；`"migrate"` 将迁移规则违例降级为 **`W0302`** 警告并照常产出（消息前缀指明原错误码）；`"legacy"` 静默放行旧写法 |
| `global_file_scope` | `"deny"` / `"warn"` / `"allow"`（或 `true` / `false`） | 控制 `Global.z42` 双向契约（`E0211` 位置锁 / `E0212` 纯净锁）。同一层内**先结算 `compat` 档位、再应用显式单规则键**，与 TOML 键书写顺序无关 |

### 三层优先级与缓存一致性

| 事项 | 说明 |
|---|---|
| 优先级 | **CLI (`z42c build --syntax <key>=<val>`) > 工程 `[syntax]` > 工作区 `[workspace.syntax]` > 默认（`Phase1Profile` + `compat = "strict"`）**。例如排障时无需改清单即可临时执行 `z42c build --syntax compat=migrate` |
| 未知名 / 非法值 | **报错退出**并列出已知特性名、迁移规则或合法档位，绝不静默忽略 |
| 粒度 | 特性裁剪一般是**整个语法构造**；`pattern_match` 例外，只关「进模式引擎」的那几条路 —— **`x is T` / `x is T v` 是类型测试，仍然可用** |
| 缓存 | `[workspace.syntax]`、`[syntax]` 与 CLI `--syntax` 全部折进包级缓存身份（`depsId`）⇒ 只改清单或命令行开关、不碰源码也会自动重编 |

以上六项布尔开关可禁用相应语法。`pattern_match = false` 时，`switch` 语句的 `case` 分支会报告 E0301，`default` 分支仍可使用。
