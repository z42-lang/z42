# 按改动规划流程

> 代码：`scripts/flows.toml`、`scripts/src/flow/`、`scripts/src/ci/`、`scripts/src/test/changed.z42`
>
> 本地开发与 CI 使用同一个 xtask 规划器；配置描述目录归属、影响传播、执行前提和验证职责。

## 本地使用

```bash
./xtask flow plan                         # HEAD 到工作区，含暂存、未暂存与未跟踪文件
./xtask flow run                          # 执行同一计划，首个失败立即停止
./xtask flow plan --base main --merge-base # 分支分叉点到工作区
./xtask flow plan --base <sha> --head HEAD # 两个提交之间，排除工作区改动
./xtask flow plan --full                  # 完整策略
./xtask flow graph --format mermaid       # 输出目录与流程关系图
./xtask flow check                        # 校验配置并执行离线回归
./xtask flow layout                       # 打印 artifacts/ 布局树；带路径参数打印该条目的绝对路径
```

`flow plan` 先显示比较范围和变更文件数，再列出受影响的节点（`affected`）和前置依赖（`prerequisite`）。
用 `local commands` 查看合并重复验证后的本地命令。指定 `--job` 时，`job commands` 只列出该任务会执行的命令。
全量策略不统计变更文件数，因基线不可用而回退时会显示原因。`--format json` 提供完整的结构化计划。
保存与执行可分离，先用 `--dry-run` 核对命令。

新增文件或移动目录后，用 `./xtask test changed --dry-run` 逐文件核对归属。预览包含未跟踪文件，
重命名分别列出旧、新路径。每行显示首条命中的 `rule`，按工作区选包时还显示清单声明的 `package`。
若出现 `full`，先看是找不到工作区成员、包内相对路径未命中，还是没有匹配的输入规则。
例如把手册项目放入标准库包的 `samples/` 会触发全量验证。移到对应的 `examples/` 章节后，
还要检查同批生产源码的消费者是否保留。预览不执行命令。

```bash
./xtask flow plan --out artifacts/local-plan.json
./xtask flow run --plan artifacts/local-plan.json --dry-run
./xtask flow run --plan artifacts/local-plan.json
```

计划输出应放在 gitignore 覆盖的目录（如 `artifacts/`）或仓库外，防止计划文件自身变成新的改动。
计划绑定 schema、配置 SHA256、解析后的 base/head、事件策略及工作区摘要。工作区摘要包含索引状态、
tracked diff 与未跟踪文件的内容。配置在解析时将 CRLF 规范为 LF 后计算摘要，确保同一配置可跨 Linux / Windows checkout 消费。
工作区摘要仍保留原始内容校验；配置实质变更仍会使计划失效。执行时重新规划并核对整个计划；提交、配置或输入发生变化时拒绝旧计划。
提交模式还要求工作区干净。计划不携带可直接信任的任意 Shell，命令从当前配置重新推导。

`test changed [base] [--gate]` 与 `flow plan` 共用改动检测和规划（`_flowCreate`）。执行前检查 HEAD 与计划一致，提交区间要求工作区干净。
若本地计划已运行完整的 `test e2e`，它会负责 cross-zpkg 和 multi-exe，两套夹具各跑一次。只改 cross-zpkg 或 multi-exe 夹具时不再连带选择编译器单元和标准库测试。
只改一个现存的 cross-zpkg 或编译器 CLI 用例时，本地选测和 PR 根据目录名生成 `--file`，同一目录的多个文件只选一次。
文件已删除、目录改名、套件根文件、多目录或混合改动都保留对应套件的完整执行。main、定时和手动 CI 不按用例缩小范围。
夹具构建助手只选择 cross-zpkg 与 multi-exe，CLI 工具工厂选择 compiler 与 toolchain，两者都保留 xtask 自检。
保存的计划仍以 Git 差异重建并校验，执行命令从校验后的输入生成。
本地 `check docs` 已包含 `layout`。示例重放包含手册引用检查，完整重放也覆盖单章与语言参考，选测时省去重复命令。
`test changed --gate` 对纯手册改动只校验引用，不为示例组装 SDK。单章或仅语言参考沿用 PR 的筛选规则，多章或混合代码改动仍完整重放。
同理，完整的 `test stdlib` 已覆盖各单包测试，本地不再重复执行这些命令。单包基准与 CI 的包归属信息仍保留。
改动整程序 benchmark 时，本地流程用一条 `bench --quick` 命令点名所有当前存在的改动场景。仅删除场景时抽样剩余语料。
配置按每次操作读取；workspace 归属缓存仅存活于本次规划中。Git 读取由 `common/git.z42` 共用，成员归属在 `flow/owners.z42`，stage 键从 GREEN 执行注册表取得。
默认执行带 `command` 的本地节点。加 `--gate` 时合并 `stages` 登记的消费者，去掉已覆盖的命令并保留 `outside` 义务。
`test changed --gate` 和 `test --plan` 都把 gate 的 `stdlib`、`bench` 两个阶段收窄到
计划点名的包（改动包及其反向依赖，与 CI 的 `test stdlib --plan` 同一份归属）；没点名、全量回退或解析不了时跑全集。

## 配置与两种边

`scripts/flows.toml` 的 `version = 1` 标记 schema；`full` 是全量或未知输入时选中的根流程。
`[[inputs]]` 按文件顺序匹配，首个命中的规则拥有该路径；每个文件独立分类，混合改动取并集。
`include` / `exclude` 使用 `Z42.Project.PathGlob`：`*`、`?` 不跨目录，`**` 匹配零或多个目录段。
重命名以删除旧路径、增加新路径处理，删除的文件同样参与选择。

```toml
[[inputs]]
id = "runtime-private"
include = ["src/runtime/tests/*.rs"]
select = ["runtime"]
publish = false

[flows.runtime]
command = ["test", "runtime"]
stages = ["rust-units"]
outputs = ["runtime_checks"]
outside = true
```

`workspace` 指向现有 workspace 清单，`relative` 匹配成员内路径。成员及其排除规则复用项目发现器，
命令中的 `{owner}` 使用 `[project].name`，不从目录名猜测。`{chapter}` 用于 examples 的章节参数。
删除、排除或无法发现的成员不提供 owner 上下文，继续匹配后续规则；没有显式目录归属时仍全量回退。

`z42.text` 的 Unicode 数据生成和核验工具选中本包测试和文档注释检查，许可文件选中文档检查。
工具使用外部 UCD 数据，更新数据时还需按[包说明](https://github.com/z42-lang/z42/blob/main/src/libraries/z42.text/README.md)执行逐标量核验。
生成的 `src/UnicodeData.z42` 和 `src/UnicodeSequenceData.z42` 随库发布，按标准库实现选择消费者和基准。
全量回退只留给有意保留的文件：每个入库文件都要被某条规则认领，或登记在 `flow/scope_selfcheck.z42`
的 `_flowDeliberatelyUnowned` 里；两样都不占的新文件会让 `xtask check flows` 报红，登记项一旦有了归属同样报红。
编译器私有测试与基准按当前成员细分，整个编译器目录另有生产归属：成员移除后仍验证编译器及其消费者，
不执行已移除成员，也不因失去成员信息而额外选择 VM 性能、SDK 验证和平台流程。
被代码当输入读的文件不算纯文档或普通源码：Rust 测试会读的 `runtime-settings.md`、`format-bump.md`、`manifest-schema.json` 选 `runtime`，
`test-layout.md` 选 `layout`，按文本读版本常量的 `ZbcFormat.z42`、`ZpkgWriter.z42` 在编译器义务之外加 `runtime`；
新增这类文件时同步加规则，否则它们只走快速通道。
xtask 里被多个执行器共用的助手（`scripts/src/common/`）同理，而且不靠人记：`flow/consumers_selfcheck.z42` 按标识符引用
找出每个助手的全部消费者，核对助手的规则产出了消费者那条规则要跑的 CI 产出，随 `xtask check flows` 报红，
点名缺哪个产出、因为谁。基准测量是独立的义务，不随助手继承；有意窄选的助手（`versions.z42`、`selfcheck.z42`、
单测 harness 的三个文件）登记在该自检的 `_flowNarrowHelpers` 里，各有自己的断言。
`docs` 标记普通文档快速通道，`publish` 独立标记发布输入。性能范围由流程节点的 `bench_stdlib`、`bench_vm`、`bench_integration` 信号决定，不再另列输入白名单。

流程节点的字段：

| 字段 | 含义 |
|---|---|
| `command` | 本地 xtask 参数数组；空数组表示聚合节点 |
| `affects` | 该契约改变后受影响的流程，传递展开 |
| `requires` | 执行所需的流程或资源节点；前提的 `outputs` 同样汇总，且不沿 `affects` 扩散 |
| `stages` | gate stage 键；`@z42` / `@all` 从现有 stage 注册表展开 |
| `outputs` | CI 选择信号，由规划器汇总 |
| `outside` | 完整 GREEN 未覆盖的义务，如 SDK 验证或完整 Runtime harness |
| `job` | CI job 名，默认节点 ID |
| `ci_command` | CI 消费已有产物时的参数数组，如 compiler 的 `--no-build` |

**执行前提不会反向扩散测试影响。** 例如 `tests -> runtime-test`，`runtime-test requires build-runtime`，
只补齐构建；即使 `build-runtime affects e2e`，也不会因此选中 e2e。只有改动影响图选中的节点才沿 `affects` 传播。
只需 CI 消费者的节点可以省略本地 `command`，通过 `ci_command` 和 `job` 保留独立 job 的验证义务。
两张图分别拒绝环、未知引用和未知字段；未使用节点也须校验。稳定顺序与参数数组确保去重和含空格参数的准确传递。

`green` 节点执行完整 `test`，本地可覆盖已有窄测试命令；外部义务继续保留。被完整 GREEN 覆盖的节点仍保存在计划中，
CI 可以将其交给独立 job。SDK 验证、完整 Rust harness 和 benchmark 冒烟不会因选择 GREEN 而消失。

## CI 接入

`detect-changes` 先用种子 SDK 构建当前 xtask，不构建当前产品，再执行：

```bash
xtask check flows
xtask flow plan --event-file "$GITHUB_EVENT_PATH" \
  --out artifacts/ci-plan.json --github-output "$GITHUB_OUTPUT"
```

规划器分别输出 `host_checks`、`toolchain_build`、`test_assets`、`docs_checks` 和 `archive_checks`。每个 job 只消费对应信号：有改动不等于要构建产品，有宿主验证也不等于要组装第二份 SDK。PR 事件明确报告零文件时，GitHub 在分配 runner 前跳过规划和汇总。文件数未知时照常规划，若 Git 差异确认为空则不选择产品资源。无法读取验证基线及完整策略保留全部测试前提。
非 PR 的累计发布义务保留共享工具链编译和完整打包，不单独选择宿主测试或共享 golden 消费者；
`host_checks` 与 `test_assets` 由实际验证改动及其依赖选择，发布状态未知也不会扩大已知的验证范围。

| 改动职责 | 所选流程 |
|---|---|
| xtask 规划、命令路由、CI workflow | 种子 SDK 编译 xtask，`check xtask` 自身契约；VM benchmark runner 另用小型 Rust 夹具 |
| 标准库 / 编译器构建脚本 | 自身契约与对应 `build stdlib` / `build compiler`，CI 仅准备共享工具链 |
| VM 构建脚本 | VM harness、解释器 / JIT 验证和性能观测；不扩大为编译器或标准库单测 |
| 共享 unit harness | 宿主目标、stdlib / compiler 消费者与脚本 benchmark；不扩大为 VM、集成性能或设备打包 |
| toolchain 私有执行器 | 宿主 toolchain / manifest target 验证 |
| 发布归档与索引实现、归档自检 | 四平台种子 SDK 执行 `check release-archives`，覆盖所有 RID / workload 归档与真实解包；生产归档仍保留发布义务，选中 SDK 时由 SDK 验证覆盖 |
| 私有标准库测试 | 准备工具链，仅执行所属包；不测性能 |
| 标准库 `tests/<name>/` 目录 | golden 重放、JIT 一致性，加所属包的单测——该目录可能是 golden，也可能是带 `[Test]` 的目录型 unit，路径分不出来，取并集 |
| 运行时同级单测、`gc/heap_tests/*.rs`、明确登记的测试模块和组件 crate 集成测试 | 仅完整 Rust harness。堆单测由 `heap.rs` 在 `cfg(test)` 下引入。可由 `jit-test-support` 单独启用的 `test_builtins.rs` 保留生产验证 |
| 私有 benchmark | 仅所属性能类别；不自动选择正确性 job |
| 标准库实现文件 | 按依赖选标准库单元与 micro；保留宿主、编译器和整程序性能验证 |
| 入库字节基线夹具（`{zbc,zpkg}-format/`） | 编译器、标准库单测，加读取它们的 Rust strict-pin 测试 |
| Android / iOS / wasm 执行器 | 仅对应平台编译与 smoke。仅改 iOS 执行器或 `.github/actions/test-ios/` 的 PR 只编模拟器，同时涉及平台打包时仍编真机。共享设备实现保留全部平台契约 |
| `examples/**/README.md` | 文档链接检查；不当成章节重放 |
| VM 内部算法（`tasks/task_sched/wait.rs`）与 JIT crate（`crates/z42-jit/**`） | PR 保留桌面 C ABI、解释器/JIT 一致性、编译器、标准库与对应性能验证（`z42-jit` 仅跑 `jit` A/B 且跳过 GC Criterion），省去移动端/WASM 平台打包。非 PR 仍执行完整平台验证 |
| 桌面专用运行时工具 crate（`z42-repl` / `z42-debugger` / `z42-profiler`）与交互工具链（`src/toolchain/interactive/**`） | 仅保留运行时/工具链验证，不触发移动端/WASM 平台打包或 GC 基准 |
| 编译器子工程单测、非代码生成包（`z42.doc` / `z42.project` / `z42.build` / `z42.scripting`） | 子工程单测只跑 `compiler`；单元格式编译器测试按 `{owner}` 选测；非代码生成包跳过 A/B 性能门 |
| 其他 VM / 编译器 / 标准库生产源 | 正确性消费者与对应性能类别；其他 VM 生产源保留完整运行时和平台契约 |
| 无法识别的输入 | 完整策略，不以“脚本文件”作为自动免测依据 |

内部算法与桌面专用 crate 按精确路径登记，仍是发布输入。普通 VM 生产文件在 `runtime-execution` 之上增加 `platform`，混合改动取并集。包含 GC、原生接口或网络实现时仍选完整平台验证，即便改动只涉及生产文件中的测试钩子。单独的 SDK 或设备验证义务也保留。

文档由 `check docs` 聚合链接、诊断码、布局与 README 源码树检查：无宿主验证时复用规划器 job，有宿主验证时由宿主覆盖。归档契约是本地可直接执行的独立检查，完整 SDK 验证仍聚合相同夹具。

宿主 job 在本机准备工具链；`host-validation` 不额外申请供分片 / 编译器消费者下载的共享工具链产物。仅宿主验证的计划不会启动无消费者的 `compile-toolchain`，发布所需的准备仍由累计发布策略保留。
纯平台无关的 PR（纯算法标准库如 `z42.json` / `z42.yaml` / `z42.regex` / `z42.collections` 等、纯编译器改动、golden/包夹具）在 PR 阶段仅跑 `linux-x64`（覆盖 `interp` + `jit`），`main` push / 定期运行以及涉及 `src/runtime/**`、OS 敏感库（`z42.core` / `z42.io` / `z42.net` / `z42.crypto` / `z42.cli` / `z42.compression` / `z42.threading`）或工具链打包的 PR 仍保留完整四平台矩阵。

标准库实现文件的 CI 单元与 micro 选择使用标准库 workspace 的生产依赖图，取改动包和传递反向依赖。
开发目标与编译器域工程也可以直接引用已安装的包，因此按清单或源码是否实际引用受影响包名/命名空间来保留相关工程，不再无条件全选无关的编译器域包。
混合改动取并集。核心库、测试框架、清单变更、缺失基线或无法确认命名空间时保留全量。

`test stdlib --plan <文件>` 和 `bench stdlib --plan <文件>` 在计划绑定的工作树中保留 `{owner}`，并与分片取交集。micro A/B 向 base、head 分别传递同一组已验证的包名。

事件名与待验证提交来自 GitHub 环境。PR 从实际测试的合并提交读取两个 parent，验证第二个 parent 等于事件的 PR head SHA，再以第一个 parent 为基线。事件中的 base SHA 可能落后于合并提交，不能据此计算 PR 改动。浅克隆直接读取 commit 的 parent 头，再获取对应的不可变基线。push 默认使用 before SHA；main CI 通过 `ci main-scope` 取得最近成功的 main push CI，并以 `--base` 注入累计验证基线。`--event-file` 仅在 push 上允许覆盖 base，PR 基线不能被显式参数绕过。
首次 push、无法获取或验证基线时回退全量并打印原因；schedule / workflow_dispatch 使用全量策略。Bench 通过 `ci bench-scope --event-file` 复用同一规划器，输出 `base_sha` 供 A/B checkout、工具链构建与改动判断统一使用；无法建立比较基线时直接报错，避免比较错误的两棵树。
JSON 计划通过 `ci-plan` artifact 共享；消费 job 独立获取浅克隆中缺失的 base commit，再重新计算并核对计划。host 测试用 `xtask ci test-host --plan` 消费 stage 选择，编译器 job 用：

```bash
xtask flow run --plan artifacts/ci-plan.json --job compiler-checks
```

`--job` 只运行分配给该 job 的选中节点及其前提，使用 `ci_command`；未知 job 报错。矩阵、runner、缓存、权限、
产物下载上传与 job 级依赖仍由 GitHub Actions 负责，YAML 不重复维护目录归属。

发布另用 nightly 到 HEAD 的累计差异，通过相同输入规则的 `publish` 字段判断；不能拿单次 push 差异替代。
`ci main-scope` 分别输出累计验证基线与 `sdk` 发布信号；验证基线未知时工作流传入 `--full`，不会退回最后一次 push 的差异。`sdk` 作为 `XTASK_RELEASE_REQUIRED` 传入计划，决定发布所需的打包范围。缺失 nightly、API 失败或 compare 达到 300 文件上限时保留发布。main 合并队列与 PR 旧 head 清理的边界见 [CI 调度](ci.md)。

main 排队任务可通过 `xtask ci refresh-plan` 基于更新的成功祖先重算本地计划。API 差异须与真实 Git 重建一致，
同一 HEAD、schema 和配置校验保持不变；其它 job 共享的 artifact 不被改写。发布与验证的复核边界见 [CI 调度](ci.md#macos-并行与-runner-获取失败恢复)。

## 验证与限制

`xtask check flows` 验证配置、入库文件的归属对账、影响与前提的隔离、workspace 归属、真实 Git 事件基线、重命名、计划过期、
资源与三类 benchmark 选择、所属包和分片交集、发布范围、runner 恢复、上传重试、自举边界、golden 归档和安装器。它也作为完整 GREEN 的必跑 stage；选测与真实 Git 回归只由此 stage 执行一次。
`xtask bench check` 验证性能判定的入库夹具；`xtask ci check-installers book|wasm` 可单独运行原生安装器的离线回归。
`xtask setup book-tools` / `xtask setup wasm-opt` 共用于本地与 CI，从 `scripts/versions.toml` 读取固定版本；
安装器测试注入进程替身，不依赖 PATH 中的 Shell mock。仅书籍工具实现改动选 xtask；
Binaryen 安装器、共用命令实现和 `setup-wasm-opt` action 改动还选 wasm 流程，
该 action 有明确归属，不使用未知路径的全量回退。

目录图描述显式契约关系，不代替编译器的语义依赖分析。未知路径保守全量；流程执行串行，CI 的并行由 jobs 和矩阵实现。
已有测试命令内部仍负责各自产物准备，配置可为新的组合流程声明额外 `requires`，无需复制其内部构建实现。

`docs/learn/**` 选择 `learn` 和 `docs`，由规划作业校验书稿引用和文档。示例源码与会话脚本另有 `product-tools` 前提，仅在 Linux x64 重放，选中宿主打包时使用打包 SDK，否则使用开发 SDK。

共享进程包装器归属构建与打包基础设施，选择宿主、SDK 和平台验证；性能资源由生产源与 benchmark 执行器的对应规则选择。
