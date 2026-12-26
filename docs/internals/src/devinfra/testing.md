# 测试怎么跑

> 代码：`scripts/src/test/`、
> `src/tests/`、`src/libraries/<lib>/tests/`、`src/runtime/src/*_tests.rs`
>
> 用例放哪、写成什么形态、平台能力怎么声明见[测试用例组织规范](test-layout.md)（唯一权威）；
> gate 执行顺序与 skip 键用 `xtask test --list` 查询；`--skip` 与 `test changed` 的机制见[测试门禁](test-gate.md)；
> 一份测试是怎么被跑起来的见[测试流水线](test-pipeline.md)；CI 把 stage 摊到并行 job 见
> [CI 拓扑](ci.md)；`[Test]` 属性怎么写、`z42 test` 怎么用见
> [语言参考](https://z42-lang.github.io/z42/reference/toolchain/cli-z42c-z42b.html)。

这页回答三个问题：有哪几层测试、各层**单跑时**有哪些旗标、**我改了 X 该验什么**。
新增用例从[归属表与新增步骤](test-layout.md#1-用例放哪)开始：确定被测对象、选择 unit / golden / fixture、
确认执行器实际发现它，再核对平台能力与输出位置。CI 的构建、选测与发布边界见[CI 拓扑](ci.md#构建测试与发布的选择边界)。

## 1. 命令怎么分

`xtask test` 的子命令按**契约属于谁**划分，与[测试用例组织规范 §1](test-layout.md) 的 owner 表一一对应；
不跑用例的静态检查在 `xtask check`，打包自己的验证在 `xtask package sdk --verify`。

| 类别 | 命令 | 测什么 |
|---|---|---|
| 门禁 | `xtask test [--no-build] [--skip <csv>] [--plan <path>]` / `--list` | 完整 GREEN 或读取已保存的计划。`--list` 列出执行顺序与 skip 键 |
| | `xtask test changed [<base>] [--merge-base] [--head <ref>] [--gate] [--dry-run]` | 默认跑本地命令，加 `--gate` 合并按改动选择的 GREEN（§4） |
| 语言 / VM | `xtask test e2e` | `src/tests/**` 的 golden，interp + JIT 双模；`--dir cross-zpkg` / `multi-exe` 是多包夹具 |
| 库 | `xtask test stdlib [<lib>]` | `src/libraries/<lib>/tests/` 与编译器域库的 `[Test]`，由 `z42b` 调度 |
| 编译器 | `xtask test compiler` | 自举不动点（gen1 == gen2 逐字节）+ 编译器 `[Test]` 单元 + 编译器 e2e |
| | `xtask test compiler cli [--file <name>] [--no-build]` | 只跑命令行与构建夹具，按目录名精确选择 |
| | `xtask test compiler incremental` | 清理夹具前核对 driver 目录中的编译器包、同名标准库副本及可选调试旁文件的构建 ID。逐文件 touch，增量结果与全量**逐字节**相同 |
| | `xtask test compiler bootstrap [--rid <rid>]` | 自举边界：上一 nightly 的 z42c 能不能编当前 xtask 与 z42c 源 |
| 工具链 | `xtask test toolchain [<comp>] [--target <name>]` | 各工程约定的 `tests/`、清单显式声明的 `[[test]]` 或 `[tests].include` 匹配的源。builder 的清单和命令行夹具单独执行 |
| VM（Rust） | `xtask test runtime` | `src/runtime/src/*_tests.rs` + `src/runtime/tests/*.rs` |
| 嵌入宿主 | `xtask test app <desktop\|wasm\|ios\|android\|all> [step]` | R1–R7 + 嵌入语料在宿主 / 设备上跑（[test-layout §6](test-layout.md)） |
| 文档 | `xtask test docs [links\|examples]` | 相对链接可解析（死链一律红，无基线）+ 学习手册会话脚本用真实 SDK 重放 |
| 查询 | `xtask test list` | 用例目录（只读） |

`xtask test toolchain --target <name>` 点名一个 builder 夹具，组件参数可省略或指定 `builder`。
`--filter` 筛选工程测试单元，不能和 `--target` 同用。点名夹具时，目标或 `--no-build` 所需的产物缺失会报错。

裸 `test` 先确保 debug VM，再自建 z42c / stdlib 并重生 golden `.zbc` 基线。
`--no-build` 复用已有 z42c / stdlib，仍确保 debug VM 并重生 golden，不是跳过整个构建波。
GREEN 包含 Rust lib 单测（与 `xtask test runtime` 同一执行器）与全部测试 target 的编译检查；
完整 `cargo test` 因 signal-crash helper 在 CI 每条腿单列一步。
`--skip` 的完整键表用 `xtask test --list` 查询，编排规则见[测试门禁 §5](test-gate.md)。

gate 里还串着若干**静态检查** stage（纯文本扫描 / 生成物比对，秒级），单跑入口是 `xtask check`（每项是一个子命令，
`xtask check -h` 列出全部；`check docs` / `check xtask` 是聚合），一起列在下表：

| 命令 | 守什么 |
|---|---|
| `xtask check` | 每个叶子各跑一次，跑完汇总哪些红 |
| `xtask check doc-links` | 相对链接、本仓库 blob/main 链接、源码路径与文档结构（也在 `check docs` 里） |
| `xtask check diagcodes` | 每个发得出去的诊断码在登记表里登记恰好一次 |
| `xtask check vscode-syntax` | VSCode 语法文件 ↔ Lexer 关键字表同步 |
| `xtask check ci-shell` | CI composite action 的 `run:` 块没有先用后赋的变量 |
| `xtask check proc-env` | `Z42_LIBS` / `Z42_PROBING_PATHS` 只经 `_z42Proc` / `_z42bProc` / `_z42cProc` 设置 |
| `xtask check layout` | 测试布局规范里能机械判定的部分（[test-layout](test-layout.md) 的「实现」节） |
| `xtask check readme-tree` | `scripts/README.md` 的「源码结构」树 ↔ `scripts/` 下的入库文件双向一致：增删 xtask 源文件要同步改那棵树，目录下的 `README.md` 不计（也在 `check docs` / `check xtask` 里） |
| `xtask check versions` | `scripts/versions.toml` 与它的投影一致：Cargo workspace 版本、Android / iOS 平台下限，以及 workflow 里的 RID 矩阵（release.yml 的 package 矩阵、ci.yml 的 host-package 矩阵与平台打包步骤） |
| `xtask check doc-lints` | **文档门禁**：stdlib doc 注释没有 W08xx 发现（硬门、无白名单） |
| `xtask check xtask` | 聚合：只依赖种子 SDK 的 xtask 契约回归（stage 编排、规划器、夹具清单、workflow 文本、runtime 构建图布局等）加上表中归 xtask 自己的检查；GREEN 把同一份契约回归名单跑成恒跑的 `xtask-contracts` stage |

文档检查在构建副本中校验标准库导航和概览，保留工作区中的手写模板。
`xtask build docs book` 分别复制门户与 internals 的 `book.toml`、`src/` 和 `theme/` 到临时目录。Mermaid 安装和渲染都在副本中进行，成功或失败时只清理该副本。
发布站点中，标准库生成页的工具栏链接到包源码目录，声明旁的链接定位到具体源码行。手写概览页保留 GitHub 编辑入口。直接运行 `mdbook serve` 只预览 Markdown 渲染，核对工具栏时请使用 `xtask build docs book` 的输出。
正文中以 `src/runtime/`、`src/compiler/`、`src/libraries/`、`src/toolchain/` 或 `scripts/src/` 开头的独立行内代码路径会按本地文件核对（扩展名为 `.rs`、`.z42` 或 `.toml`）。示意路径使用占位符或围栏代码块。

书页符号引用用 `z42 doc --page <页>` 手动查看（`?` = 未解析链、`✗` = 行号引用；原 `check doc-refs` 批量报告已在引用清零后退役）。doc-lints 在 GREEN gate 里，改了 stdlib `///` 的 PR 走的正是它。reference 的 stdlib 生成页
不入库、没有对账门（发布时现生成）。两道的机制见[文档索引与 `z42 doc`](../toolchain/doc.md)。

builder 的命令行与常规构建 smoke 由 [声明式夹具](fixture-harness.md)驱动，覆盖 `z42b/` 与
`manifest-targets/` 两套夹具；断言放在测试工程旁的 `expect.toml`。
需要预置损坏产物或检查插件执行顺序的用例保留专用代码。

工具链测试包、库的 test / bench、编译器独立工程、cross-zpkg、multi-exe 与 manifest targets 通过
`scripts/src/common/projects.z42` 中的 `ManifestLocator.FindIn` 复用
[项目模型的清单定位](../compiler/project-model.md)，只查当前目录。`expect.toml` 等其他 TOML
不参与工程选择，命名清单的歧义会报错。测试包的身份取 `project.name`，
允许目录名、命名清单文件名与包名不同；工作区本身不作为反射测试包。
工具链自身的测试由桌面宿主执行，不需要逐用例声明平台或 tier。

`test stdlib` 与 `bench stdlib` 从 stdlib / compiler 两个 workspace 的 `members` / `exclude`
发现真实工程，按 `project.name` 点名和分片，不把目录名当包名。`default_members` 只决定默认构建集合，
不缩小测试集合（例如 compiler 域的 `z42.doc`）。独立编译器测试工程仍由 `test compiler` 执行；
同包的 benchmark 继续按 `benches/` 发现。未知包名在准备工具链前报错，空分片不扩大为全量。
layout 检查同样按 workspace 的声明包名识别产物 owner，允许成员目录名与包名不同，仍拒绝无 owner 的残留目录。

打包相关：`xtask package sdk --verify` 组装完 SDK 后先自检 `packages.toml` 的解析 / 组件安装 / 发布归档，再拿这份
发行版（`bin/z42c`、`bin/z42vm`、`libs/`、launcher）跑[发行包夹具](fixture-harness.md)（命令行路径 / 桌面发布 /
发布态 analyzer 与 hooks）与 golden（interp / jit；本机桌面 workload 不在会先打一份）。

发行包 golden 的编译 / 执行由 `scripts/src/test/sdk/goldens.z42` 负责：同一份源只编译一次，
各模式复用该产物；进程必须退出 0，且 stdout + stderr 与期望输出匹配，才计为通过。
输出相同不能掩盖非零退出；编译失败、进程启动 / 等待失败同样判红。该 runner 先用真实退出 0 / 7
的程序自检，再运行发行包语料。

## 2. 各层的单跑姿势

### VM golden

```bash
./xtask test e2e                       # 默认重建 + interp & jit 双模跑
./xtask test e2e --mode interp         # 只一种模式
./xtask test e2e --dir cross-zpkg      # 只跑一个类别
./xtask test e2e --file <name>         # 只跑一个用例（名字或路径子串）
./xtask test e2e --dir multi-exe --file two_mains  # 按目录名精确选择夹具
./xtask test e2e --no-rebuild          # 跳过重建波
./xtask test e2e --shard k/n --jobs 4  # CI 分片 + 并行
./xtask build test                     # 只重生 golden .zbc，不跑
```

默认重建是有意的：不强制刷新依赖产物时，「stdlib zpkg 旧 / golden zbc 旧」会让测试结果对当前
代码不真实——假绿和假红都出过。`--no-rebuild` 只在**确认上一次重建是新的**、且正在反复迭代
同一个用例时用。

VM golden 按源文件选择与分片，选中的用例缺少镜像 `.zbc` 时计为失败。通过要求退出码为 0、stderr
为空、stdout 与期望相符（忽略末尾换行）。输出不符时显示首个不同的行。缺少期望文件时 stdout 期望为空。

`test e2e`、`test stdlib`、`bench stdlib` 与 `test app` 的 `--shard k/n` 必须满足
`1 <= k <= n`；非法参数在构建前报错并返回 2，不退回全量运行。e2e 分片只选择 golden，
不能与 `--dir cross-zpkg` 或 `--dir multi-exe` 同用；`test app --zbc` 点名单个产物，也不能同时分片。

单跑一个已编好的 golden 可以直接调 VM：

```bash
./artifacts/build/runtime/release/z42vm src/tests/<category>/<name>/source.zbc --mode jit
```

**cross-zpkg**（`src/compiler/z42c.pipeline/tests/fixtures/cross-zpkg/<name>/`）是 golden 的一个类别，验多 zpkg 协作：
驱动按 `target/` → `ext/`（依赖 target）→ `main/`（依赖两者）编译，全部 zpkg 放进 `libs/`，
再用 VM 跑 main 入口。覆盖跨包类型解析、`impl Trait for Type` 传播、跨包泛型实例化与
interface dispatch、`using` 的跨包 namespace 解析、同名 namespace 冲突。
每个用例目录需要 `target/` 和 `main/` 的工程清单。缺少 `expected_output.txt` 时，
用例仍会运行，要求退出码为 0 且 stdout 与 stderr 都为空。配置了编译诊断期望时，内容必须非空。

**multi-exe**（同级 `multi-exe/<name>/`）每个目录需要一个项目清单，且至少声明两个名称不同的
`[[exe]]` 目标。工程编译一次，实际的 `.zpkg` 文件须与声明逐一对应，再按产物路径排序执行。
对这两个类别，`--file <name>` 精确匹配夹具目录名；找不到时在构建前返回 2。
这两套夹具都要求每个运行进程退出码为 0，提供 `expected_output.txt` 时 stdout + stderr 必须完全一致；
输出相同也不能掩盖非零退出码。期望编译失败的 cross-zpkg 用例只检查构建失败与诊断，不进入运行阶段。
构建与临时 libs 的共用助手位于 `scripts/src/common/harness/fixture_build.z42`；cross 按夹具并发，
每个夹具内部按依赖顺序执行。完整 multi-exe 套件在开跑前用真实退出 0 / 7 的程序自检两个 runner，并检查 project.name 的产物选择。

### stdlib `[Test]`

```bash
./xtask test stdlib                    # 全部带 [Test] 的库
./xtask test stdlib z42.numerics       # 单库
./xtask test stdlib z42.io -k process_env_cwd # 按测试目标名过滤
./xtask test stdlib --jobs 4           # unit 级并行批宽
./xtask test stdlib --mode jit         # JIT 下跑
./xtask test stdlib --mode both        # 同一组工程依次跑 interp 和 JIT
./xtask test stdlib --no-build         # 消费已有工具链
./xtask test stdlib --vm <p> --driver <p> --libs <p>   # 完全用外部预建产物
```

默认库枚举包含 stdlib 与编译器域；采用独立 `tests/<unit>/` 工程的编译器包由 `test compiler` 跑，不重复进入 `test stdlib`。

`-k` 按目标名子串筛选，单文件目标通常使用去掉扩展名的文件名。上例运行
`process_env_cwd.z42` 中的全部测试。直接传入其中的 `[Test]` 方法名可能匹配不到目标。
未分片时，若已选中库但所有库均未命中，命令退出码为 2。单个包或分片可以没有匹配项。
清单选择复用 `ManifestLocator`：同一层有多份候选时列出路径，唯一候选按顶层表判断类型。
编译后按工程的 `BuildLayout` 与 `project.name` 执行主 zpkg，不扫描执行目录里的旧包或依赖包。
这项测试归属规则不用于 benchmark：`bench stdlib` 仍发现这些包的 `benches/`，并按基准 unit 数估算分片负载。

`test stdlib --shard k/n` 与 `bench stdlib --shard k/n` 选择全库中的分片，不能同时点名单库。
分片数大于包数时允许空分片：它成功退出，不构建工具链、不执行其他库；`bench stdlib --json <path>`
仍写出 `benchmarks` 为空数组的报告。未指定分片、也未点名单库时才选择全部库。

**什么算一个 unit**：`tests/` 下的单个 `.z42` 文件，或者一个**目录内任一 `.z42` 声明了
`[Test]`** 的目录（目录里 `**/*.z42` 全部编进同一个 unit）。目录判据**只看有没有 `[Test]`**，
与入口文件叫什么无关。含 `source.z42` 但只有 `void Main()`、没有 `[Test]` 的目录不是 unit，
而是这个库的 golden 用例，由 `test e2e` 跑。

> 「发现」和「列表」用的必须是**同一条**判据，否则失配是静默的：`test list` 会照常列出一个
> 目录，`test stdlib <lib>` 却报 "all 0 file(s) passed"——绿得毫无破绽。守这一点的门是：
> **点名某个库、其 `tests/` 下有 `.z42` 源却发现不到任何 unit → 直接判红**
> （无名扫全库、以及「库根本没有 `tests/`」不受影响）。

**`--mode jit` 有个副作用**：in-process runner 硬编码走解释器，所以 `--mode jit` 会强制退化成
**subprocess fork**（每个 test 一次 `z42vm --mode jit`），而 fork 形态下 `[Setup]` / `[Teardown]`
**不执行**。CI 中 `--mode both` 的第二轮和独立的 JIT 作业都会走这条路，用途是抓 stdlib 的 interp / JIT 分歧。
两种执行形态的机制见[测试流水线](test-pipeline.md)。

xtask 的 `--jobs N` 是**上层 unit 级**批宽（每批 N 个 unit 同时 compile + run，重叠掉每个 unit 的
`z42.core` bootstrap，这是 stdlib 测试的主要耗时），与 runner 自己的 `--jobs` 不是一回事；
每个 runner 在其 unit 内仍串行，`[Setup]` / `[Teardown]` 因此正常执行。`test` 默认传 4。

更细的 runner 旗标（`--format pretty|json`，格式契约见[测试门禁 §8](test-gate.md)）直接对
`z42b`：`z42b <unit>.zbc --format json`。

### 编译器 / Rust VM

```bash
./xtask test compiler                                      # 单元、CLI 夹具和自举不动点
./xtask test compiler cli --file build-run-app             # 一个 CLI 夹具的所有步骤
./xtask test e2e --dir cross-zpkg --file available_skew    # 一组跨包依赖和运行结果
./xtask test runtime                                       # cargo test（串行化）
(cd src/runtime && cargo test <substr>)  # 按名过滤
```

已构建当前源码的 release VM、编译器和标准库时，可用 `xtask test compiler --no-build` 复用它们。
测试仍编译并运行单元与 CLI 夹具，并强制重建 gen2，与已有 gen1 对账。单独运行 `test compiler cli --no-build` 也可复用这些产物，仅准备 builder 和运行 CLI 夹具。
编译器单元工程按空闲线程领取任务，无需等待同批最慢的工程。CLI 独立目录最多并行 4 个，可用 `Z42_REGEN_JOBS=1` 串行排查。每个目录内的增量构建、产物比较和运行按声明顺序执行，
最终按目录名汇总。指定 `--file` 时只匹配完整目录名，找不到用例会失败。

CI 只在 Windows 腿跑 `cargo test`，容易静默腐烂——改 ClassDesc / 反射 / 版本相关代码后
**本地必跑**；版本 bump 还要更新 `reader/reader_tests.rs` 里的 version-pin 测试。

## 3. 用例放哪

「被测对象在哪，测试就在哪」+「中央 VM e2e 按特性分类」。

| 目录 | 形态 | 谁运行 |
|---|---|---|
| `src/tests/<category>/<name>/` | `source.z42`，输出契约可附 `expected_output.txt` | `xtask test e2e` |
| `src/compiler/z42c.pipeline/tests/fixtures/cross-zpkg/<name>/` | target / ext / main 三个 toml 工程 | `xtask test e2e --dir cross-zpkg` |
| `src/compiler/z42.package/tests/fixtures/{zbc,zpkg}-format/<name>/` | 入库的 `.zbc` / `.zpkg` 字节基线 | `xtask test runtime`（`git diff` 即格式漂移探针） |
| `src/benches/` | 计时场景 | `xtask bench` |
| `src/compiler/z42c.<member>/tests/` | 按阶段分（lexer / parser / decl / stmt / dump…） | `xtask test compiler` |
| `src/libraries/<lib>/tests/` | 顶层 `*.z42` 是 `[Test]`；`<name>/source.z42` 是 golden | `test stdlib` / `test e2e` |
| `src/runtime/src/<mod>_tests.rs` | Rust 单元 | `xtask test runtime` |
| `src/runtime/tests/*.rs` | Rust 集成（跨语言契约 / native e2e） | `xtask test runtime` |

**加新用例往哪放**（先到先得）：库 API 行为 → 该库的 `tests/`；编译器 pipeline 单元 →
`src/compiler/z42c.<member>/tests/`；VM 内部（GC / interp / decoder）→ `*_tests.rs`，
跨语言契约 → `src/runtime/tests/`；跨多 zpkg → `src/compiler/z42c.pipeline/tests/fixtures/cross-zpkg/`；其余语言 / VM 特性 e2e
→ `src/tests/<category>/`（拿不准先归 `basic/`）。

判据是**这条断言在描述谁的契约**：测 `String.Trim` / `Enum.Parse` / `List<T>` 的行为就写在
那个库的 `tests/`，哪怕它由 VM builtin 实现；测语法、派发、GC、优化 pass 就写 `src/tests/`。

golden 用例的文件约定：

| 文件 | 含义 |
|---|---|
| `source.z42` | 必须 |
| `source.zbc` | 由 `xtask build test` 生成，**镜像到 `artifacts/`**（gitignored）；唯一例外是 `{zbc,zpkg}-format/*` 的入库基线，就地重写 |
| `expected_output.txt` | stdout 期望；**空或缺失 = 靠内置 `Assert.*` 自验**（跑通无输出即过）。强制 LF，见[开发环境](dev-setup.md#windows) |
| `interp_only` | 空文件 marker：JIT 模式跳过该用例 |
| `opt_all` | 空文件 marker：用 `emit-zbc ... --opt-all` 编。默认 emit 优化集关掉了 StackAlloc / Inline / PureCall / DeadBranch / Devirt（开了会改 golden 字节），**不挂这个 sidecar 的用例一条优化 pass 都走不到** |

> 🔴 **`opt_all` 要挂在「语言特性」类目上，不只是 `optimization/`**：
> `optimization/` 里的用例测的是 **pass 本身**，形状是为触发 pass 挑的；
> 「一个带 struct 字段的普通类」这种日常形状不在其中。若只有优化类目挂 `opt_all`，`--release` 下的对象表示对
> `types/` · `generics/` · `classes/` · `interfaces/` · `cross-zpkg/` 这些特性类目就**整体不可见**。
> 现在全部特性类目都挂了（`opt_all` 约 350 个、覆盖 32 个类目）；这一覆盖当初炸出了几个既存的 release-only 崩溃
> （debug 全绿），例如栈分配对象上的内联 struct 字段读写（interp 崩、jit 正常）：
>
> | 元凶 pass | 症状 | 影响面 |
> |---|---|---|
> | **Inline** | `ref` 形参的 `Value::Ref` 流进算术（7 个 `refs/*` 用例） | 任何被内联的带 `ref` 形参的函数（已修，见 [逃逸分析](../runtime/escape-analysis.md) 的 `ref` 调用点一节）|
> | **Devirt** | 去虚化到不存在的 `Std.Type.GetType`（`types/value_type_object_methods`）| 值类型收者上的 `GetType()`（**尚未修**）|
>
> 挂 `opt_all` 的成本是一个空文件 —— **写涉及对象分配 / 字段布局 / 调用约定的用例时默认挂上，
> 不要因为「这不是优化用例」就不挂**。Devirt 那条未修，故 `value_type_object_methods` 是**唯一刻意不挂 `opt_all`** 的用例 ——
> 修好那条 pass 时**连它的 sidecar 一起加上**。
>
> ⚠️ 数 `opt_all` 有两种拼写（dir 形态 `opt_all` / flat 形态 `<name>.opt_all`），判据两种都要认。
>
> ⚠️ **写 GC / 分配行为的用例时要问：我要测的那次分配，在全优化下还存在吗**？不逃逸的对象会被**栈分配**、
> 一个字节都不碰 GC 堆（例如 `try { var obj = new BigObj(42); }` 里从不被用的 `obj`，strict OOM 不会触发）。
> **没人承诺「每个 `new` 都落 GC 堆」**；要强制堆分配就让它逃逸（如存进数组元素）。汇点表见 [逃逸分析](../runtime/escape-analysis.md)。
>
> ⭐ **「先补测量，再谈重构」的样本**：这类崩溃的修复成本远小于发现它们的成本，而发现
> 它们只需要一批空文件。

单文件形态（`<category>/<name>.z42`）的 marker 写成同名前缀：`<name>.interp_only` / `<name>.opt_all`。

查用例元数据不必读源码：

```bash
./xtask test list [--dir <bucket>] [--filter <kw>] [--kind golden|test] [--json]
```

它把「用例名 → 运行命令 / interp·jit / 声明的能力要求（`requires`）」列成表；缺能力的平台上，
设备上的 runner 会把这些用例记为 skipped（见[跨平台测试 §4](../testing/cross-platform.md)）。

## 4. 缩窄迭代范围

本地与 CI 共用同一个规划器（[流程规划](flows.md)）。同一条命令按需选择验证范围：

| 命令 | 跑什么 | 用于 |
|---|---|---|
| `xtask test changed [<base>] [--merge-base] [--head <ref>] [--dry-run]` | 计划里的本地命令，首败即停；含 GREEN 之外的义务（`test runtime` 完整 harness、`package sdk --verify`、`bench --quick`） | 开发中反复跑 |
| `xtask test changed origin/main --merge-base --gate` | 在同一份计划中合并本地命令与受影响的 GREEN 阶段，重叠检查只跑一次，首败即停 | 提交 / 合并前 |

两种模式与 `flow plan` 共用改动检测，范围写法一致：

| 范围 | 写法 | 比的是什么 |
|---|---|---|
| 工作区（默认） | 不带 `--head` | `<base>` 到工作区：tracked 改动（暂存与未暂存）加 untracked 文件 |
| 分叉点 | `--merge-base` | 先取 `<base>` 与 `HEAD` 的 merge-base，再比到工作区；main 前进后不用先并入，别人的提交不算进来 |
| 提交区间 | `--head <ref>` | 只比 `<base>..<head>` 两个提交，不含工作区；执行时要求 `HEAD` 就是 `<head>` 且工作区干净 |

`<base>` 默认 `HEAD`（工作区对最近提交），也可以给 ref 或用 `Z42_TEST_CHANGED_BASE`。`--dry-run` 只预览当前模式，加 `--gate` 可看合并后的执行顺序和跳过项。
Git 范围读取失败时，快速模式返回 2，门禁模式回退到完整 GREEN。只有门禁模式接受 `--no-build` 和 `--skip <csv>`，后者只影响具名阶段。

改动标准库包的 `src/**/*.z42` 或 `plugins/**/*.z42` 时，`test changed` 在局部测试前先运行
`xtask check doc-lints`，检查整个标准库的公开接口文档。跨包改动只检查一次，缺少 `///` 等问题会直接报错并停止。
仅修改包测试或基准不会触发这项检查。若计划已选择完整 GREEN，沿用其中的文档检查。

提交前跑一次 `--gate` 即可。构建波、goldens 和静态检查默认保留，`@z42` 等聚合节点补齐消费者阶段。
仅改一个现存 CLI 夹具，或仅改 cross-zpkg、仅改 multi-exe 时，`test changed --gate` 和 `test --plan` 只准备相应工具链并保留静态检查，跳过语言 golden 的生成和回放。
`test changed --dry-run` 查看命令，追加 `--gate` 查看相同范围内的实际阶段；单个 CLI 或跨包用例的阶段名包含目录名。
完整 E2E 选中时，goldens 跑 interp 和 JIT，两个多包夹具各跑一次。选中 `test runtime` 时保留 Cargo 契约校验，
由完整 Rust harness 统一跑单元和集成测试。SDK 验证、正式基准等额外命令排在门禁阶段之后，写入同一份执行记录。
标准库测试与冒烟基准按包及反向依赖收窄。未识别路径保守选择全量，发现缺失的消费者时补跑并更新 `scripts/flows.toml`。

纯文档等只选中静态检查的改动可省略 `--gate`。空差异下快速模式直接返回，门禁模式仍跑必需阶段。

更小的内循环：单跑一个用例 / 类别 / 库（`xtask test e2e --file <name>`、`--dir <cat>`、`xtask test stdlib <lib> -k <name>`），
或跳过重建波（`--no-build`，golden 那边是 `--no-rebuild`）。标准姿势是先完整跑一次 `xtask test`（或 `build`）备好工具链，
之后 `xtask test e2e --file <name> --no-build` 反复迭代——只重编 + 跑那一个用例。

### 冷跑一轮

夹具产物是热的（缓存命中就不重编），编译错误可能只在冷构建时出现。改动会影响编译产物时（编译器 / 清单解析 /
发现规则），合并前清掉热产物再跑一次完整 gate：

```bash
rm -rf src/compiler/*/dist src/toolchain/builder/tests/fixtures/z42b/*/artifacts
xtask test
```

## 5. 我改了 X，该验什么

通用前提：提交前按 §4 跑完本次改动的计划——`test changed origin/main --merge-base --gate`。下表给每类改动的窄命令、
规划器选不到的额外必跑项，以及 CI 另有的覆盖。

| 改动 | 快速迭代 | commit 前额外必跑 | CI 替你验的 |
|---|---|---|---|
| **编译器 `src/compiler/`** | `test changed` | 触及 lexer / parser / codegen / 格式 writer，或源里用了新写法 → `test compiler bootstrap` | `compiler-checks`、`test-host`（含种子自举边界）、`test-vm-jit` |
| **stdlib（加 API / 改实现）** | `test stdlib <lib> -k <kw>` 或 `test changed` | — | PR 的 Linux x64 分片各跑两种模式，其他平台由 `test-host` 或独立作业跑 interp |
| **stdlib（删 / 改 xtask 或 z42c 在用的 API）** | 同上 + 迁调用点 | ⚠️ 两步舞，见 §6 | 每腿 `ci-bootstrap`（用**种子** stdlib 编 xtask / z42c 源） |
| **VM `src/runtime/`** | `xtask test runtime` + `test e2e` | — | `test-host`、`test-vm-jit`、`test-stdlib-*`、`package-*`（feature 组合）|
| **只改用例 `src/tests/`** | `test e2e` | — | `test-host`、`test-vm-jit`（`stdlib-*` 不跑） |
| **库 golden（`src/libraries/<lib>/tests/<name>/`）** | `test e2e --file <name>` | — | `test-host`、`test-vm-jit`、所属包的 `test-stdlib-*` |
| **只改运行时测试（`*_tests.rs`、`src/runtime/tests/`、组件 crate 的 `tests/`）** | `(cd src/runtime && cargo test <substr>)` | — | `test-host` 的 `test runtime` |
| **格式字节基线夹具（`{zbc,zpkg}-format/`）与版本常量所在的 `ZbcFormat.z42` / `ZpkgWriter.z42`** | `test compiler` + `test runtime` | — | `compiler-checks`、`test-stdlib-*`、`test-host` 的 `test runtime` |
| **xtask 源 `scripts/`** | `z42 publish scripts/xtask.z42.toml` 重建后随便跑条命令冒烟 | 未登记的 `scripts/**` 路径回退全量；改 `gate*.z42`、`flows.toml` 跑完整 gate | 每腿 `ci-bootstrap` 的种子编 xtask 步 |
| **xtask 共用助手 `scripts/src/common/`** | `test changed`（规则按消费者选，多数是完整 gate 加 `test runtime`、`package sdk --verify`） | — | 计划点名的全部 job；`check xtask` 核对规则没有漏掉消费者 |
| **新语法 / zbc·zpkg 格式** | 阶段一只落 support（仓库源码不用）→ `test compiler bootstrap` | 格式 bump 另跑 [格式 bump 清单](format-bump.md)；等 nightly 发布后才 use | 全腿 `ci-bootstrap`（种子编当前源）+ `compiler-checks` |
| **打包 `scripts/src/package/` / `packages.toml`** | `xtask package sdk --verify` | 同左 | `package-host` + `package-{ios,android,wasm}` |
| **codegen / 优化 / typecheck / IR writer（会改产物字节）** | `test compiler` | 运行自举与受影响的回归用例 | 编译器与宿主门禁 |
| **增量编译（IncrementalBuild / CacheStore / ZbcReader）** | `test compiler` | `test compiler incremental`（逐文件 touch 对账，增量 == 全量逐字节） | `compiler-checks` |
| **学习手册 / `examples/`** | `test docs examples <part>/<chapter>`（只改页面加 `--book-only`）；输出确实该变则 `--bless` 后审 diff | `xtask package dev-sdk` + `test docs examples` | 书稿由规划作业检查引用，示例仅在 Linux x64 重放，选中 `package-host` 时使用打包 SDK；另有 `deploy-book` |
| **launcher / z42b 的命令行输出** | `test docs examples`（手册会话脚本记录了这些输出） | 同上 | 同上 |
| **纯文档** | `test changed`（只选中 `check docs`） | 无 | 文档快速通道 `check docs` |
| **`examples/**/README.md`** | `test changed`（只选中 `check docs`） | 无 | 文档快速通道 `check docs` |
| **Rust 测试会读的文档**（`runtime-settings.md`、`format-bump.md`、`manifest-schema.json`） | `test changed`（`check docs` + `test runtime`） | — | `test-host` 的 `test runtime` |

## 6. 自举边界：什么会断链

CI 每条腿冷启动时，**xtask 源和 z42c 源都由「上一 nightly 的种子 z42c + 种子 stdlib」编译**。
这把这两个源码域钉死了两根轴：

1. **语法 / 格式轴** —— 不得用比上一 nightly z42c 更新的语法；
2. **stdlib API 轴** —— 不得引用上一 nightly stdlib 里不存在的 API。

stdlib 源自身不受种子约束（它由自建的当前 z42c 编译）。所以加 API / 改实现是最常见也最轻的
情形，不需要任何边界动作；新 API 想被 xtask / z42c 源使用，等它随 nightly 发布之后。

**删 / 改 xtask 或 z42c 在用的 API** 要走两个 nightly 周期的剧本：

```bash
grep -rn "GetSize" scripts/ src/compiler/     # 第 0 步：判定是否踩边界（以改名 GetSize → Size 为例）
```

无命中就按普通情形处理。有命中则分两阶段，**中间必须隔一次成功的 `publish-nightly`**：

- **阶段一（commit A）**：stdlib 加新 API，**旧 API 原样保留**（这是「不留兼容」规则的种子例外，
  只为跨一个 nightly），`scripts/` 与 `src/compiler/` 的调用点**一律不改**。跑完整 gate、push。
  然后**硬等待**新 nightly 发布：

  ```bash
  gh run list --workflow=CI --branch=main -L 1     # 本次 CI 全绿
  gh release view nightly --json publishedAt       # publishedAt 晚于 commit A 的 CI 完成时间
  ```

- **阶段二（commit B）**：调用点全切到新 API，**同一个原子提交里删掉旧 API**。先
  `xtask test compiler bootstrap`（绿 = 新种子已含新 API，z42c 源切换安全）再完整 gate。

踩线的症状：阶段二在 nightly 发布前 push → 所有腿在 bootstrap 阶段红（种子 stdlib 没有新 API），
`publish-nightly` 因 `needs` 不满足而不发布，种子链不被污染。处置是 revert commit B、
等 nightly 滚过去再重来，**不要**试图往种子里手补。不要与 zbc/zpkg 格式 bump 排在同一个
nightly 周期——两个断链窗口叠加。

`xtask test compiler bootstrap [rid]` 是这条边界的本地快门（两轨对照的判定逻辑见
[构建编排 §9](build.md)）。注意它**只编编译器成员、不编 xtask 源**——xtask 侧的越界目前只能
靠 CI 冷启动兜底。

## 7. 平台测试与嵌入 corpus

**设备测试走一条命令**，本地与 CI 相同：

```bash
./xtask test app <desktop|wasm|ios|android|all> [stage|build|assets|bundle|run] [--filter <kw>] [--shard k/n]
```

准备 test agent → R1–R7 → 嵌入 bundle → 在宿主工程副本里构建 → 设备上运行，最后给汇总表；本机跑不了的
平台（非 macOS / 无 Xcode；Linux 无 KVM；Android 没有在跑的设备）记为**跳过**并说明原因。
步骤与设计见[测试用例组织规范 §6](test-layout.md)。下面两条是它串起来的分步命令，排查单步时用：

```bash
./xtask test app <desktop|wasm|ios|android|all> [stage|build|assets|run]
```

三阶段：`build` 造平台原生工程（apphost / rust-lld / xcframework / AAR）；`assets` 编
fixture `.zpkg` + 收 stdlib zpkg 进平台 bundle；`run` 跑测试（C ABI harness / Playwright /
`xcodebuild test` / emulator）。省略 step 就是三段全跑。平台测试**不在** GREEN gate 里
（各需重型工具链），CI 各平台独立 job。从零的本地配方见[平台构建与嵌入](build-platforms.md)。

```bash
./xtask test app desktop [--rid <rid>] [--case <name>|--filter <kw>|--shard k/n] [--format json|pretty]
```

`test app desktop` 把 `src/tests` golden + stdlib `[Test]` 汇成一个 bundle，穿过**嵌入**的 VM 跑。
用例源码声明的 `// requires-caps:` 随 bundle 下发，目标 VM 缺其中任一能力时该用例记为 skipped、不加载；
`test list` 能先查每个用例声明了什么。两种覆盖模式：

- **默认（无 `--shard`）**：桌面全量；非桌面按语料类别 round-robin 采样至 60 例，避免偏向字母序
  靠前的类。平台角色读取 `scripts/versions.toml` 的 `[rid.*].category`，不按 RID 名称猜测，也不按 CI tier
  判断。省略 RID 的桌面调用保持全量；未登记的 RID 报错。采样用于本地 / 手动验证嵌入执行路径。
- **`--shard k/n`**：不设 cap，取能力门控后的第 k/n 片（`index%n` 分区，n 片并集 = 全集、
  零重叠、确定）。受限平台的单个 job 有时间墙（wasm 的 Playwright、android 的 emulator），
  提 cap 会撞墙，分片把编译 + 跑摊到 n 个 runner 上，墙不动而覆盖到 100%。CI 的
  wasm / iOS-sim / android-emu 三条 nightly 腿都是 `--shard k/3`。

本地验分片切分：`xtask test app ios bundle --shard 1/4`（及 2/4…）看报告里的
selected 数。
