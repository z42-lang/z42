# CI 拓扑与 job 表

> 代码：`.github/workflows/ci.yml`、
> `.github/actions/ci-bootstrap/`、`.github/actions/xtask-bootstrap-artifact/`、
> `.github/workflows/{bench-pr,release,deploy-book,jit-fixpoint-check,retry-ci-runner}.yml`、`scripts/src/ci/retry.z42`
>
> 每个 job 具体跑哪条 `xtask` 命令见[测试怎么跑](testing.md)；gate 的 stage 组成见[测试门禁](test-gate.md)。
>
> 待办：`ci-bootstrap` 每代构建前清空其就地 artifacts 的那一步（§1.5）只在冷启动 + 格式 bump 时走到、本地不可验，
> 暂时保留；下一次格式 bump 的 PR 里删掉它并观察 CI——那时它正好被真实行使一次。

改 CI 编排、或者想知道「这条腿为什么没跑 / 我这个改动会触发哪些 job」时读这页。

## 1. 流水线形状

```mermaid
flowchart TD
  C["detect-changes<br/>（轻量契约与文档）"] --> TB["compile-toolchain<br/>（linux-x64）"]
  TB --> WP["package-wasm"]
  WP --> WT["test-wasm"]
  TB --> WT
  WP --> PUB
  C --> TH["test-host ×4 OS"]
  C --> ARC["check-archives ×4 OS<br/>（仅归档契约）"]
  TB -->|test_assets| SDK["current-sdk + goldens"]
  TB --> PKG["package-host / package-{ios,android}"]
  PKG --> T2["test-android / 定时或手动的 test-ios"]
  SDK --> CONS["test-consume"]
  SDK --> JIT["test-vm-jit ×3 / 全量 ×4"]
  TB --> SL["test-stdlib-{both,jit,interp}"]
  TB --> CHK["compiler-checks"]
  TH --> PUB["publish-nightly<br/>（push to main）"]
  PKG --> PUB
```

核心思想：**平台无关的东西编一次、下游消费**。`compile-toolchain` 把当前源编成一套
`{z42c, stdlib, xtask}` zpkg 上传成 `toolchain-ubuntu-latest` artifact。选中 `test_assets` 时，`assemble-current-sdk` action
调用 `xtask build test` 编译一次 golden `.zbc`，再通过 `xtask package dev-sdk --bundle-goldens` 连同 `.z42` 布局打成 `current-sdk-ubuntu-latest`。下游测试 job 下载这些产物
直接运行。`goldens.tar` 同时保存 `artifacts/build/tests/` 下的语言 golden 和各库 `release/tests/` 下的 golden，
路径相对 `artifacts/build/`。Interp 消费验证和 JIT 分片都经 `xtask test e2e --goldens-archive <tar> --no-rebuild` 解包回同一镜像并运行。

工具链和测试资产**只在 Linux x64 构建**：产物全是 zpkg，与宿主无关，macOS / Windows 的消费方
取的是同一份（只有 z42vm 按宿主 cargo 现编）。

`xtask-bootstrap-artifact` 按消费方选择 VM 准备方式与 Rust 工具链安装。默认 `vm: build` 在本机编 release VM 和原生库。
所有 Linux x64 下游消费方（包括不调 Cargo 的 `compiler-checks`、`test stdlib --no-build`、`publish-nightly`，以及只需要交叉编译或静态库的 `package-android`、`package-wasm`、`test-wasm`、`test-android`、`test-desktop`）均使用 `vm: prebuilt`，直接复用 `compile-toolchain` 上传的 `z42vm-linux-x64`（VM 与同目录 cdylib，由 `xtask ci verify-prebuilt-vm --rid linux-x64` 恢复可执行位并校验动态库与版本号）。
PR 和 main push 在 `package-ios` 的同一台 Mac 上运行模拟器冒烟测试，直接使用本机 VM 和已验证的模拟器运行时目录。仅涉及 iOS 执行器的 PR 只构建模拟器目标，`platform_package` 同时验证真机目标。定期与手动运行的 `test-ios` 分三片并行，通过 `vm: prebuilt-macos-arm64` 复用同一轮打包任务上传的 VM 和动态库（由 `xtask ci verify-prebuilt-vm --rid macos-arm64` 校验）；模拟器入口统一调用 `xtask ci test-ios`。
需要后续执行 Cargo 的预编译消费方通过 `rust-targets` 或显式 `setup-rust: "true"` 安装 Rust 与 Swatinem 缓存，不重复编译宿主 release VM。
`package-host` 在四个平台统一用 Bash 执行 `run` 步骤，确保 Windows 同步等待无扩展名的 `.github/ci/xtask` 并传递退出码。
该任务使用 `vm: deferred` 只准备 Rust 和缓存；`package sdk` 构建完整 components 运行时图，并用同一图的 VM 编译及发布工具链程序，不再预先构建另一套普通 release VM。组件单测目标、统一 feature 和发行包验证仍保留。

`test-vm-jit` 使用 `vm: deferred` 准备 Rust 和 debug 依赖缓存，由 `xtask test e2e` 构建 debug VM 和压缩库，
保留 debug 断言及溢出检查，并跳过 release 链接。全量 JIT golden 单 job 即可在 ~2 分钟内完成。

选中 `test_assets` 时，`compile-toolchain` 直接复用本机构建树生成 `current-sdk` 和 golden 归档，
省去独立作业的排队及工具链重复下载；`test-consume` 与 `test-vm-jit` 在其成功后跨 job 下载验证。未选 `test_assets` 时跳过该步骤。

WASM 打包是唯一需要 Binaryen 的步骤。CI 和发版共用 `setup-wasm-opt`，在打包机上恢复缓存，
由 `xtask setup wasm-opt` 校验版本与修订、必要时从固定修订构建并注册 PATH。
冷构建时间计入 WASM 打包的超时预算。浏览器测试分片直接下载 `runtime-pack-browser-wasm`，先经 `xtask test app wasm prime` 预热 npm 依赖与 Chromium，再运行 `xtask test app wasm`。Android 模拟器作业同样经 `xtask ci enable-kvm` 与 `xtask ci test-android` 执行等待就绪、持续抓取 logcat、运行测试、校验 JUnit 并回收 tombstones。
`ci-ok` 和 nightly 发布直接依赖 `package-wasm`，安装或校验失败会阻止发布。

`test-consume` 把 `current-sdk-ubuntu-latest` 下载到 `.z42/`，直接调用 `./.github/ci/xtask --toolchain .z42 test e2e --mode interp --no-rebuild --goldens-archive .z42/goldens.tar --jobs 4`：垫片在无预编译 `xtask.zpkg` 时先用 `.z42/` 内的 `z42vm` + `z42c.driver.zpkg` 编译并启动 `xtask`，随后解包共享 `.zbc` 并把 cross-zpkg 与 multi-exe 各编跑一次，整条路径都只使用下载的工具链。

`test-host` 是例外——它每条腿自己从上一版 nightly 种子完整自举一遍（`ci-bootstrap` action），
这既是 gate 也是「种子能编当前源」这条边界的实测。

### 步骤里怎么调 xtask

CI 步骤遵循[三层委派原则（CI → xtask → SDK 工具）](xtask.md)：构建、测试、校验与打包逻辑统一通过 `xtask` 执行（除冷启动种子调用 `scripts/install-z42.{sh,ps1}` 与无检出状态汇总步骤外，由 `xtask check flows` 机械扫描守卫），以便本地开发直接复现。
两个 bootstrap action（`ci-bootstrap` / `xtask-bootstrap-artifact`）结束时都把
[`.github/ci/xtask`](https://github.com/z42-lang/z42/blob/main/.github/ci/xtask) 所在目录加进 `$GITHUB_PATH`，之后的步骤一律写

```bash
xtask ci test-host --plan artifacts/ci-plan.json
```

**xtask 跑在 `.z42` SDK 上，与本地 `./xtask` 完全一致**。两个 bootstrap action 都先经
[`setup-z42-sdk`](https://github.com/z42-lang/z42/blob/main/.github/actions/setup-z42-sdk/action.yml) 调用 `scripts/install-z42.{sh,ps1} --archive` 把上一版 nightly 装进仓库根 `.z42/`（同一台 runner 上已存在有效 `.z42/` 时直接复用）——
与本地安装同位置同形态；xtask.zpkg 也是用这份 SDK 的 z42c 编的。垫片于是只做本地
apphost 做的事：`.z42/bin/z42vm`（Windows 带 `.exe`）+ `Z42_LIBS=.z42/libs`（调用方设了则尊重）跑
`artifacts/xtask/xtask.zpkg`，**不设** `Z42_PORTABLE_VM` / `Z42_HOME`。

这带来两点：

- **编 xtask 与跑 xtask 是同一个工具链**。若用种子编 xtask、却在 cargo 现编的构建树 z42vm 和构建树
  stdlib 上跑它，本地和 CI 就不一样。xtask 引用的 SDK 库（`z42.project` / `z42.build`）因此能直接用 SDK 里的，
  不必复制进产物。
- **Windows 不需要「从拷贝启动」**。xtask 跑在 SDK 的 VM 上，cargo 碰不到它；若垫片跑构建树的 `z42vm.exe`，`package` 等命令让 cargo 重链它时会
  撞上「不能覆盖正在运行的 exe」。

构建树的 z42vm（Cargo 现编或同轮预编译产物）仍然要有：那是**被测对象**，xtask 构建、测试当前源码时由它自己去
定位，与本地相同。

`xtask-bootstrap-artifact` 消费的 xtask.zpkg 来自 `compile-toolchain`，是用**那个 job** 装到的 SDK 编的，
同目录的 `seed-id.txt` 记着那份 SDK 的身份。如果两个 job 之间 nightly 被重发了（并发运行的 `publish-nightly`
会这样），本 job 装到的就是新的一版，而跨格式 bump 时旧 xtask.zpkg 在新 VM 上加载不了。所以 action 会比对
`artifacts/xtask/seed-id.txt` 与 `.z42/seed-id.txt`，不一致就用本机 SDK 的 z42c 原地重编 xtask（约 1 分钟）。

⇒ xtask 的启动方式只在这一个文件里，**CI 侧只改这一个文件**。`ci.yml` / `release.yml` / `bench-pr.yml` / `deploy-book.yml` 全部走它（`test-consume` 同样调用该垫片，让其在 `.z42` 下的 `current-sdk` 上现场自编译并运行）。`bench-pr.yml` 里
`cd base-src && xtask …` 也成立：垫片按**自己所在位置**定位 PR 树的三样东西、不看 cwd，于是跑的仍是
PR 的 xtask，而 xtask 的 `_root()` 取 cwd 的仓库根 = base-src（base 工具链另经 `--base-vm` 等显式传入）。

## 2. 触发与门控

### 构建测试与发布的选择边界

新增用例先按[测试用例组织规范 §1](test-layout.md#1-用例放哪)确定被测对象、位置和本地命令。
维护 CI 选择规则时分别回答下面三个问题；执行某个工具不等于要测试这个工具的全部消费者。

| 选择 | 判据 | 例子 |
|---|---|---|
| 构建前提 | 所选命令需要哪些产物、这些产物的真实输入是否改变 | 跑标准库用例需要 VM 和编译器，但不因此需要执行 Rust 单测；已有产物须核对来源、RID、profile 与工具链身份 |
| 测试范围 | 改动影响哪个组件的契约，以及哪些消费者使用该契约 | 私有库测试归该库；stdlib 生产 API 还需考虑消费者；原生绑定、ABI、BundleRunner 改动需对应集成验证 |
| 打包与发布 | 发布内容或打包机制是否改变，以及 nightly 还缺哪些生产改动 | Runtime 包含 native 与 stdlib：只改 stdlib 可能仍须更新包内 libs，但不自动要求重跑全部 Rust / 嵌入用例 |

工程与源集归属复用现有项目 / workspace TOML 和实际依赖。目录约定区分生产源、私有测试、benchmark 与
夹具；共享 helper 若被生产或 benchmark 引用，也保留对应消费者。不要把用例名或逐用例 tier 列表复制进 workflow。
工具链自身的用例归桌面宿主；通用语料是否能在设备执行由运行期能力判断，见[test-layout §4](test-layout.md#4-平台与能力)。

`xtask` 作为工具时需要能编译、启动并执行选中的命令；修改它的计划、调度或退出码时，才测试这些自身行为。
“源码编成同一个 zpkg”不定义测试影响范围。测试计划中没有被所选套件覆盖的验证义务（例如 SDK 验证、
整程序 benchmark）也要保留，不能被一次完整 GREEN 的选择静默覆盖。

**当前自动选择范围**见[流程配置](flows.md)：构建、测试、性能与发布各自选择。宿主 job 消费统一计划；需要宿主验证时才执行其构建波与 interp goldens。xtask 控制改动在规划 job 中运行自身契约，标准库 / 编译器构建脚本只申请共享编译。
累计发布只补齐共享编译与打包义务，不额外启动宿主测试和共享 golden 消费；已知验证范围保持按改动选择，验证基线未知时仍全量覆盖。
这些执行入口与本节的归属判据分别描述“现在怎么跑”和“调整路由时要核对什么”。
定期全量测试用于补全覆盖，nightly 发布则按标签到 HEAD 的累计差异判定；不能用单个 push 的 diff
替代发布判定，漏掉尚未进入种子的生产改动。

### 事件与快速通道

| 事件 | 行为 |
|---|---|
| `pull_request` / `push` to main | 无路径过滤——**纯文档改动照样跑 CI**，但走快速通道（见下） |
| `schedule`（每日 16:00 UTC） | 无条件全跑，外加只在这里跑的 Tier-2 平台测试 |
| `workflow_dispatch` | 无条件全跑；格式 bump 后手动重发 nightly 的逃生口 |

**空 PR 快速通道**：只有 PR 事件明确报告整个 PR 的 `changed_files` 为数字 0 时，`detect-changes` 和 `ci-ok` 才在分配 runner 前跳过。
保留工作流触发和必需检查名，GitHub 可将作业级 skipped 视为满足保护规则。文件数缺失、非零或类型异常时继续规划。
Draft 状态和最后一次提交是否为空均不影响判断。首次推送文件改动时，`synchronize` 自动恢复检查。
`workflow_run` 不提供文件数，维护流程只用带对应 head SHA 的空 PR 运行标题跳过旧运行清理。标题不参与验证或重试授权。

**文档快速通道**：普通文档由 `flows.toml` 选择 `docs_checks`，在 `detect-changes` 内复用已经安装的种子 SDK，执行 `xtask check docs`，聚合链接、诊断码与测试布局检查。链接失败会在下游 job 创建之前停止；学习手册页面额外执行 `xtask test docs examples --book-only`，检查书稿与示例之间的引用。

需要宿主验证时，文档检查由宿主门禁使用自建解析器覆盖，避免用种子解析器处理刚引入的新语法。stdlib 的源码文档 lint 仍随对应产品源验证执行。符号引用可用 `z42 doc --page` 按需检查。

**归档快速通道**：仅改变发布归档实现或归档自检时，`archive_checks` 在四个桌面宿主运行 `xtask check release-archives`。它只依赖种子 SDK 与系统归档工具，用小型包目录验证全部 RID、workload、归档根条目、特殊文件名及真实解包，不编译当前 VM、编译器或标准库。

同一计划已选择完整桌面 SDK 验证时，归档契约由 `package sdk --verify` 覆盖，不再创建独立归档矩阵。打包布局、组件、混合产品改动与发布仍保留各自的完整构建和验证。文档验证不会屏蔽累计 SDK 发布需要的工具链准备；job 直接消费原生规划器输出的资源信号。

PR 与 main 的不可变基线、未知输入回退及重命名边界见[流程规划](flows.md)。

### main 的累计验证与资产替换

main push 按 workflow、ref 和事件共用一个并发组，保留一轮正在执行的 CI 和一个等待位置。
A 构建时连续收到 B、C，GitHub 让 A 继续执行，用 C 替换尚未启动的 B。C 获得执行位置后再按累计范围规划，覆盖 B 的改动。
同一轮内的独立 job 仍并行。PR、每日全量和手动运行按 ref 和事件独立分组，组内允许取消正在执行的运行。

等待工作流执行位置时，`retry-ci-runner.yml` 的 `queue-status` 在收到 `workflow_run: requested` 后检查当前运行和提交状态。
仍在排队且没有已有信号时，轻量任务给该提交写入 `Nightly SDK` pending 并链接到对应 CI，无需自举。
取消或替换排队运行后，只结束链接仍指向本次运行的 pending，报告取消，保留已验证的发布结果。
规划作业启动时也会写入等待状态。等待验证和上传期间为 pending。汇总作业 `ci-ok` 根据实际发布步骤的结果更新状态：

- `Published and verified` 表示本轮完成了标签、发布元数据和资产摘要校验。
- `No SDK changes` 或 `Skipped` 表示无需发包、已有等效版本或已被更新版本取代。这些情况也可显示绿色，未上传新 SDK。
- 取消、失败或缺少预期的发布结果时不会报告发布成功。运行被强制终止或状态接口不可用时，状态可能缺失或停在 pending。

检查显示取决于 GitHub 调度。确认当前可下载的版本时仍应核对 nightly 标签和发布索引。

`detect-changes` 用 `xtask ci main-scope` 分别规划两条累计范围：

- **验证**：从最近一次成功的 main push CI 到本次提交。运行身份与祖先关系必须可验证；没有成功历史、API 读取失败或分支分叉时保守全测。中间提交的私有测试改动也参与选测，不能仅用最后一次 push 的 `before`。
- **发布**：从当前 nightly 到本次提交，按 `publish` 字段判断。缺失 nightly、compare 失败或达到 300 文件上限时保留发布；重命名同时检查旧路径。

所以代码提交 B 被取消后，文档提交 C 仍会从 nightly 累计发现 B 的资产改动。不会因最后一个 commit 只改文档而漏发。

**怎么确认 nightly 已包含某个提交**（阶段 1 落地后判断"能不能开始用"）：

```bash
gh api repos/z42-lang/z42/compare/<阶段1 的 main 提交>...$(gh api repos/z42-lang/z42/git/ref/tags/nightly -q .object.sha) -q .status
```

返回 `ahead` 或 `identical` 才算包含——**不是**「发布时间晚于合并时间」。SDK 改动可由包含该提交的后续 main 运行累计验证并发布，因此以标签祖先关系判断实际生效。

`publish-nightly` 自身仍是全局串行（job 级 `cancel-in-progress: false`）。获得发布锁后，`xtask ci check-publication` 确认标签祖先关系：
nightly 已指向本 commit 的后代，或当前 main 已更新 `.github/workflows/`，则在上传前跳过旧发布；API 失败、分叉或身份缺失时拒绝写入，不拿旧资产覆盖新 nightly。
核对 main 差异时同时检查当前路径和重命名前的路径。文件名缺失、类型错误或重命名缺少原路径时停止发布。查询 nightly 标签时，只有明确的 HTTP 404 允许按首次发布处理。
过时 workflow 不能使用 `GITHUB_TOKEN` 移动发布到该版本（[GitHub 权限规则](https://docs.github.com/en/rest/releases/releases#update-a-release)）；当前 main 继续承担累计发布，完整比较确认仅有后续文档改动时不阻止旧发布。
若已确认 main 领先旧运行，但两者间的比较达到 GitHub 的 300 文件上限，旧运行无法排除工作流变动，按过时处理并跳过写入，由新 main 承担累计发布。无法确认祖先关系时仍报错。
发布 job 的 `always()` 同时排除结果为 `failure`、`cancelled` 或 `abandoned` 的前置 job；只有归档汇总成功且防回退检查通过，资产更新步骤才用 `always()` 抵御普通取消。
矩阵汇总可能遗漏取消的子任务。下载前，`xtask ci check-publication --verify-inputs` 逐项检查宿主测试与打包结果，并检查本次运行的各桌面 RID、Android、iOS 和 Wasm 发布归档是否存在、非空且未过期。下载后仍需通过归档汇总及校验。
取消可终止构建和准备工作，不中断已开始的上传、移动标签和完整性校验。

串行靠 job 级 concurrency group，而 GitHub 每个 group **只保留一个等待者**：连续合并时，排队中的较早发布会被
更新运行的发布顶掉（`Canceling since a higher priority waiting request …`）。这是想要的结局——顶替者已过全部
前置 job、发布的是超集——所以 `ci-ok` 把 `publish-nightly = cancelled` 视为可接受（打印一行说明），main 上的
commit 不因此挂红。publish 真失败照样红。

### PR 调度

`detect-changes` 完成路径分类后直接创建下游 job，由 GitHub 原生队列分配可用 runner。
PR 之间不在运行中的 job 内轮询排队；同一 ref 的新提交通过 workflow concurrency 取消旧运行。
main 上的运行替换规则与 nightly 发布串行化分别由对应机制管理。

PR 的测试和打包矩阵使用 `strategy.fail-fast`，同矩阵已有失败时取消其它运行中或排队的项。
main / schedule / 手动运行保留完整结果。这个机制不跨独立 job 或 workflow 取消，
`ci-ok` 继续以 `always()` 汇总，取消和失败仍阻止当前提交合并。

普通取消会重新评估 job 的条件；旧运行中 `always()` 的聚合 job 可能继续等待 runner，
占住 workflow concurrency。可信 main 的 `retry-ci-runner.yml` 在 PR 和本仓 main push 触发 CI 的
`workflow_run: requested` 事件时调用 `xtask ci supersede`（不使用在公共仓库默认受限的 `pull_request_target`）：

- **PR（新提交取代）**：按 head 分支过滤最近 100 次 CI PR 运行，校验 workflow、PR 链接、head 仓库、分支与较早 run number，
  并在每次取消前重新读取开放 PR 的最新 head；先普通取消，等待两秒，再次校验后才 force-cancel 仍未完成的旧 head。
- **PR（已关闭/合并扫尾）**：拉取当前开放 PR（达到 100 个上限时保守跳过）与最近 100 次 `event=pull_request` 运行
  （覆盖 `ci.yml`、`bench-pr.yml`、`deploy-book.yml` 等全部 PR 工作流），筛出不属于任何开放 PR 的未完成运行；
  每次 cancel 与 force-cancel 前实时确认同 `head_owner:branch` 下无开放 PR 且关联 PR 均已 `closed`，避免已合并 PR 占满并发槽位。
- **main push**：当 main 已有更新提交而旧运行仍占着并发锁时，仅对**已必败**的旧 main push 运行执行同样的
  cancel + force-cancel——要求该运行不是当前 main head、至少已有一个非 `ci-ok` 且非 `publish-nightly` 的已完成 job
  结论不为 `success` / `skipped`，且没有任何运行中或排队中的 `publish-nightly` job。仍可能通过的旧 main 运行和正在发布的运行绝不取消。

API 的完成竞态按已完成处理，其它错误显式失败；`--dry-run` 可本地查看候选。
控制 workflow 只检出 `github.workflow_sha` 的可信源码，不消费 PR 产物或运行 PR 代码。

### macOS 并行与 runner 获取失败恢复

主 CI 不设置 macOS 数量上限或仓库槽位，宿主、打包、标准库与 iOS job 可直接并行申请 runner。
实际开始时间仍取决于 GitHub 的可用资源。main push 的串行范围覆盖整轮工作流。
nightly 写入另有 job 级互斥，避免手动运行与 main push 并发修改同一个 Release。

macOS main push 的任务拿到 runner 后，先用种子 SDK 执行 `xtask ci refresh-plan --role <职责>`。
若当前运行已被更新的 main 提交取代、且同轮已有其它必需 job 失败或取消（无活跃 `publish-nightly`），
`refresh-plan` 直接输出 `needed=false`，在 Rust 和产品构建之前立即退出并释放 runner。
否则它以最近成功的 main 祖先重新计算尚未验证的改动，核对完整 Git 差异后替换本 job 的本地计划；
待测私有测试以及由宿主代跑的 `stdlib` 解释器职责仍保留，已经由成功祖先覆盖的生产测试不再重复。PR、定期和手动运行不收窄。
发布前提只有在 nightly 是当前提交的祖先、其发布输入已由成功 CI 覆盖、tag 与 Release target 一致、非 draft 的 prerelease
且配置要求的全部资产均有 uploaded 状态、正大小与 SHA256 收据时才可解除。
同 head 重跑继续允许修复；缺失资产、错误状态、API 失败、截断差异或 Git 投影不一致均保留原任务。
未完成的验证和发布不会被视为成功。已无该职责的任务在 Rust 和产品构建之前结束，释放 runner。
发布 job 在原有互斥锁内复核同一条件，确认资产已经发布后跳过下载与重发。

GitHub 放弃获取 runner 时，job API 可能报告 `cancelled`，`needs` 矩阵结果可能为 `abandoned`；
两者都代表测试没有完成，`ci-ok` 仍须判红。

### 自动跟踪回归

`track-regressions.yml` 只跟踪本仓库 `main` 上由推送、定时或手动触发的 CI、Bench PR Regression 失败。
PR 检查失败留在原 PR 处理，即使后来合入也不从旧的 PR 运行补建 Issue。
只执行默认分支受信版本的 `xtask ci track-regressions`，不检出失败分支，也不执行其产物。
命令读取失败测试任务日志中的具名用例（标准库、golden、Rust 和嵌入报告），或 A/B 门禁最终判红的场景与模式。
任务日志接口失败或返回空内容时，等待 5 秒后用 `gh run view --job … --log` 从运行归档读取该任务。两条路径都不可用时，跟踪任务报错，日志仅记录任务编号和退出码。
微基准首轮可疑、取消、只有编译错误或无法辨认用例名的日志不建单。

同名用例跨任务合为一个 Issue，附提交、运行轮次和各失败任务链接。已打开且标题相同的 Issue 不重复创建，
关闭后再次发生可重新建单。一次最多新建 10 个，超出部分在跟踪任务日志中告警。
可设置 `GITHUB_REPOSITORY=z42-lang/z42` 后用 `xtask ci track-regressions --run-id <id> --dry-run` 只读核对最新轮次。

### 未获取 runner 的恢复

`retry-ci-runner.yml` 在 PR 或 main 的 CI 失败后读取 API，由 `scripts/src/ci/retry.z42` 决定是否重试：

- 仅处理 `.github/workflows/ci.yml`。PR 必须仍开放、目标为 main、head 与该次运行一致。推送、定时全量和手动全量必须来自本仓库 main，且仍是 main 最新提交。
- 运行已结束且结论为 failure；不恢复手动取消、被新提交取消的运行，也不处理过期的完成事件。
- 除汇总门 `ci-ok` 和下述发布前置检查外，每个失败 / 取消的 job 都必须没有 runner、没有执行步骤，且所有 failure
  annotation 均明确说明 hosted runner 获取失败。出现任意实际编译 / 测试错误或无法识别的故障就不重试。
- 一次 API 请求重跑失败 job 及其下游（含 `ci-ok`），复用成功 job 的产物。总轮次含首轮和手动重跑，PR、定时全量和手动全量上限为 3，main push 上限为 6。
  前两次自动重试直接请求，第 4、5、6 轮自动请求前分别等待 60、120、240 秒。等待由恢复任务承担，不占用 macOS runner。
  请求前再次检查运行状态与分支 head，避免恢复已过期的运行。手动触发恢复和 `--dry-run` 不等待。
- 仅 main 推送允许在宿主测试或打包任务确认未获得 runner 时一并恢复已执行的 `publish-nightly`，且其唯一失败步骤必须是 `Verify nightly inputs`。定时和手动全量的恢复程序不写提交状态。归档汇总或上传失败仍需人工排查。
- 恢复 workflow 只执行自身可信 revision 的脚本，不检出 PR、不消费 PR artifacts。写权限用于请求重跑、报告 PR 重试进度和更新 main 的发布状态。
- 仅重跑失败作业时，已成功的规划作业不会重新写入等待状态。GitHub 接受 main 重试请求后，恢复程序将同一运行的 `Nightly SDK` 失败状态改回 pending，标明重试轮次。已发布的 SDK 和其他运行的发布状态保持不变。首轮失败仍保留在 Actions 记录中，最终结果由重跑的 `ci-ok` 写入。
- GitHub 接受 PR 自动重试后，在受测提交上写入独立的 `CI runner retry` 状态，显示 pending、轮次和原运行链接。
  继续重试时直接更新轮次。PR 重跑结束后，维护流程核对运行 URL 和轮次，再按 CI 结果报告成功、失败或取消等异常。
  首轮正常通过的 PR 不增加维护作业。手动重跑没有对应状态时不新建状态。
  GitHub 会保留上一轮的红叉，失败到重试获准之间也可能短暂显示红色。该提示不覆盖原生检查，不应列为必需检查。

auto-merge 等待实际测试与 `ci-ok` 重跑通过后继续；恢复 workflow 自己成功不代表 PR 已通过。
重试耗尽仍失败时保持阻挡，需排查 runner 容量或改用有保障的 runner。

自动恢复 workflow 必须先合入默认分支才会接收事件。对已经失败、仍对应当前 PR head 的运行，可手动触发
相同的受限恢复逻辑（仍会检查故障类型和 attempt 上限）：

```bash
gh workflow run retry-ci-runner.yml --ref main -f run_id=<失败运行ID>
```

本地与 CI 的离线回归入口为 `xtask check flows`；它使用真实 Git 仓库、GitHub API 夹具、实际 YAML Shell 块及命令探针，
覆盖基线、选路、计划过期、恢复竞态、上传收据、自举与产物传递。只读诊断：
`GITHUB_REPOSITORY=z42-lang/z42 xtask ci retry-runner --run-id <ID> --dry-run`。

`detect-changes` 和基准规划 `bench-scope` 在 Linux ARM64 上运行，避免和 x64 构建共用队列。
`detect-changes` 用宿主种子 SDK 构建当前 xtask 后生成 `ci-plan` artifact，并输出下游 job 开关。
所有目录分类、stage 选择与发布输入规则集中在 `scripts/flows.toml`，不在 YAML 中复制路径清单。
配置、两种依赖边与本地复现方式见[按改动规划流程](flows.md)。

在 Actions 摘要中，`Initial selection` 列出受测提交、初始范围和受影响的 flow。排队后复核的任务另列本地基线与执行决定，原始 `ci-plan` 附件不会更新。
`CI job results` 汇总各 job 的结果。定位失败时，打开对应 job 首个失败步骤，查找 `▶ flow` 命令行。使用保存计划的 flow 任务还会给出 `--dry-run` 预览命令，需在对应提交的干净工作树中准备同一份计划。

Runtime 私有集成测试仅保留完整 Rust harness；build.rs 使用的 C 源码、未知数据及生产改动继续选择消费者。
SDK 私有验证选择桌面 SDK，不因此选择移动 / 浏览器消费者；生产打包输入选择对应平台。
编译器私有测试保留目录工程及扁平单元两种发现方式，生产输入还选择 IR 的消费者。
未知输入与无法读取的基线保守全量；定期与手动事件显式使用完整策略。

## 3. job 表

job 的 **key**（`needs:` 用的）与 **display 名**（PR 检查列表里显示的）不同名，
下表两列都列出。display 名的约定是 `<动作>-<目标>[-<scope>](<host-arch>)`。

| display 名 | job key | 门控 | 矩阵 |
|---|---|---|---|
| `detect-changes` | `changes` | 除明确空 PR 外均运行（含纯文档检查） | — |
| `check-archives(<plat>)` | `archive-checks` | `archive_checks && !host_package` | linux-x64 / linux-arm64 / macos-arm64 / windows-x64 |
| `test-host(<plat>)` | `build-and-test` | `host_checks` | linux-x64 / linux-arm64 / macos-arm64 / windows-x64 |
| `compile-toolchain(linux-x64)` | `toolchain-bootstrap` | `toolchain_build`（选中 `test_assets` 时一并组装 `current-sdk` 与 `goldens`） | — |
| `test-consume(linux-x64)` | `consume-current-sdk` | `test_assets` 且工具链组装成功 | — |
| `test-vm-jit(<plat>)` | `vm-jit-consistency` | `vm ‖ compiler` | linux-x64 / linux-arm64 / windows-x64，定时与手动全量另跑 macos-arm64 |
| `test-stdlib-<mode>(<plat>)` | `stdlib-consistency` | `stdlib` | PR 与 main push 的 Linux x64 分片用 `--mode both` 同跑 interp 和 JIT（单工程不分片）；未启用 `test-host` 时补跨平台 interp；定期与手动运行拆分 interp / JIT 并在四个宿主平台运行 JIT |
| `compiler-checks(linux-x64)` | `compiler-checks` | `compiler_checks` | — |
| `package-host(<plat>)` | `host-package` | `host_package` | linux-x64 / linux-arm64 / macos-arm64 / windows-x64 |
| `package-ios(macos-arm64)` | `package-ios` | `platform_package ‖ ios`，PR 与 main push 在本机运行模拟器冒烟测试 | — |
| `package-android(linux-x64)` | `package-android` | `platform_package ‖ android` | — |
| `package-wasm(linux-x64)` | `package-wasm` | `platform_package ‖ wasm` | — |
| `test-desktop-cabi(linux-x64)` | `test-desktop` | `platform ‖ desktop` | — |
| `test-wasm-browser(linux-x64)` | `test-wasm` | `platform_package ‖ wasm`（PR / main push smoke；schedule / dispatch 3 shard 全量） | smoke / 3 shard |
| `test-ios-sim(macos-arm64)` | `test-ios` | schedule / dispatch（3 shard 全量） | 3 shard |
| `test-android-emu(linux-x64)` | `test-android` | `platform_package ‖ android`（PR / main push smoke；schedule / dispatch 3 shard 全量） | 1 / 3 shard |
| `publish-nightly` | `publish-nightly` | （push to main 且 `sdk` 非 false）‖ dispatch | — |
| `ci-ok` | `ci-ok` | 除明确空 PR 且规划已跳过外均运行 | `ubuntu-slim`，Bash、jq 和 gh |

**`ci-ok` 是本 workflow 的单一结论，也是 main 分支保护唯一的必需检查**（钉在 GitHub Actions app 上，别的应用
冒充不了同名检查）：`needs` 全部其它 job，任一 failure / cancelled 即红，success / skipped 即绿。所以**凡在它
`needs` 里的 job，失败都挡合并**；不在里面的（如另一个 workflow 的 `bench-pr.yml`）红了也挡不住人。

不逐个列 job 当必需检查，原因有两条：新增 / 改名 job 时会漏（保护里挂着已删掉的 job，PR 永远等不到它）；而且
在 job 级被 `if:` 整体跳过的**矩阵** job 只上报一个未展开的名字（如 `test-host(${{ matrix.platform }})`），按平台名
列的必需检查（`test-host(linux-x64)`……）永远不会出现——纯文档 PR 走快速通道时就是这样卡住的。

汇总条件中的 `always()` 是关键：没有它，上游一红它就被 skip，而被 skip 的必需检查视同通过。新增 job 时记得加进它的 `needs`。

几条不显然的编排理由：

- **`test-vm-jit` 门控带 `compiler` 且覆盖三种调用约定**：z42c 改了 codegen / 优化 pass 会重构 IR，JIT 的**输入**
  就变了；`test-host` 的 interp golden 只覆盖新 `.zbc` 的解释执行，不覆盖它的 JIT lowering。
  矩阵同时覆盖 `linux-x64`（SysV x86_64）、`linux-arm64`（AArch64）和 `windows-x64`（Win64）三种调用约定，复用同一份 `goldens.tar`。
  定时与手动全量运行还在 macOS arm64 上执行同一份 JIT golden，覆盖 Darwin 的代码生成与执行。
- **Tier-2 测试复用运行时包**。测试通过 `Z42_RUNTIME_DIR` 读取已构建的运行时。iOS 在 PR 与 main push 上直接读取本机打包目录，
  其它跨 job 的测试通过 `runtime-pack-*` artifact 传递产物。PR 与 main push 跑快速冒烟，schedule / dispatch 跑 3 片全量语料。
- `platform_package` 在 `platform` 验证、定期 / 手动运行和需要发布的 main push 上选择全部平台包。
  `host_package` 还响应 `sdk_checks`，用打包的桌面 SDK 验证夹具与示例。
  main push 使用 nightly 的累计 SDK 差异。确认 `sdk=false` 时只按验证职责打包，未知结果保留发布所需的归档。
  `package-host` 始终构建并验证桌面 SDK，使用其归档离线安装，并用打包后的 SDK 重放手册示例。
  桌面 runtime / workload 归档与链接 runtime 包的 C 宿主检查（覆盖 Linux、macOS 与 Windows）由 `platform_package` 选择。
  只选择桌面 SDK 的 main 运行仍上传 SDK 归档，供 CI 种子回退使用。
  修改生产打包实现、混合生产输入、CI 配置及定期 / 手动事件均保留对应覆盖。
  执行失败经 `ci-ok` 挡合并；被职责选择跳过的 job 由 `ci-ok` 接受 skipped。
- **`publish-nightly` 的 `needs` 故意不含两条 jit 腿**：那些 job 在
  zbc/zpkg 格式 bump 那一轮会暂时红（要等一个兼容的 nightly），gate 上去就是死锁。
  「行为正确」由在 `needs` 里的 `test-host` + `package-*` 保证。

- **没有专门的「种子自举边界」job**：「上一版 nightly 能编当前源」由每个跑 `ci-bootstrap` 的
  job（`test-host` ×4 OS、`compile-toolchain`）顺带实测，且它们会真的**运行**刚建出的 gen1 z42c
  （编 stdlib + golden）；`compiler-checks` 用 `xtask test compiler --no-build` 消费同轮 release VM、gen1 和 stdlib，
  执行编译器单元和 CLI 夹具，并实际重建 gen2 进行不动点对账。再单设一个
  `ci-bootstrap` + `test compiler` 的 job 两半都与上述重复。
- **没有专门的 feature 组合 job**：host 上 `cargo check` interp-only / wasm / ios /
  android 四个组合没有必要：后三者 `package-*` 本就在真实目标平台上完整构建；「interp-only 不含
  cranelift」断言在 `package-wasm` 里。`.cargo/**` 并入 `platform` 过滤器（配置只有 `src/runtime/.cargo` 一份，由 `src/runtime/**` 覆盖）。

仅修改 `docs/learn/` 时无需组装 SDK。修改 `examples/` 下的示例源码或会话脚本时，即使同时改了书稿，也会选择 `examples` 和 `toolchain_build`。
只需要重放示例时，在 `compile-toolchain(linux-x64)` 上组装当前源码的开发 SDK，执行
`xtask test docs examples`。PR 只改一个示例章节时，规划器传入该章目录（可同时修改书稿），
只改语言参考时传入 `reference`。两者都先检查整本书的引用。跨章、混合代码改动、无法确定范围或非 PR 运行时保留全量重放。

如果同时需要 SDK、平台或发布验证，仅由 `package-host(linux-x64)` 用打包 SDK 重放示例。各平台仍执行 SDK 验证和安装测试。
未分配给工具链或打包作业的 examples 阶段仅由 `test-host(linux-x64)` 执行。其他宿主检查及本地完整
`xtask test` 按各自的计划执行。任一路径的失败都由 `ci-ok` 汇总。

`xtask ci test-host` 把 stage 卸给并行 job：linux-x64 跳 `stdlib,compiler,vscode-syntax`，
其余 OS（`linux-arm64`、`macos-arm64`、`windows-x64`）再多跳 `cross-zpkg,bench` 以及 OS 无关的静态检查
（`doc-links,diagcodes,flows,ci-shell,proc-env,layout,versions,doc-lints,readme-tree`），只保留各自平台真正依赖 OS/架构的验证。
各腿下载 `ci-plan` artifact，用 `xtask ci test-host --plan artifacts/ci-plan.json` 消费统一 stage 选择，执行前核对提交、配置与工作区。
PR 与 main push 的 Linux x64 标准库测试默认分成两片（仅命中单个工程时合并为一片），每片用 `--mode both` 在同一份工具链上依次执行解释器和 JIT 测试，任一模式失败都会判红；定期与手动运行保留独立的解释器和 JIT 作业。
PR 与 main push 同时选择宿主和标准库验证时，规划器从独立矩阵移出 Linux ARM64、macOS 与 Windows 解释器项，由对应 `test-host` 在已有自举工具链上执行同一计划选出的标准库用例（即使 `refresh-plan` 收窄了 `host_checks`，只要 `stdlib` 仍需验证，宿主腿仍会完成被委派的标准库测试）。
仅标准库验证的 PR 与 main push，以及定期或手动运行，保留独立 Linux ARM64 / macOS / Windows 解释器项；定期与手动运行还在 Linux ARM64、macOS ARM64 和 Windows x64 上分别运行独立的标准库 JIT 测试。
Linux x64 宿主的 micro 可运行检查与 A/B 使用同一计划的包范围。
首次 push、缺失或无法获取基线及 schedule / dispatch 使用完整策略。编译器专项以
`xtask flow run --plan artifacts/ci-plan.json --job compiler-checks` 消费同一份计划。
验证基线只用于本次提交的选测，发布仍按 nightly 到 HEAD 的累计差异决定。

完整 Rust 测试由计划的 `runtime_checks` 信号决定，宿主入口独立执行完整 `xtask test runtime`；此时各腿的 `test` 追加跳过 `rust-units`，避免重复执行 `--lib`。
完整 harness 使用同一 workspace、feature 与串行参数，覆盖窄版的库单测和所有 target 编译，并执行集成与文档测试。
其余情况下，窄版 `rust-units` 是否执行由改动映射决定：例如仅标准库改动不选 Rust 阶段，
未知输入或无法读取基线则保留保守的全量路径。本地不带改动分流的 `xtask test` 仍运行 `rust-units`。
仅修改 cross-zpkg 夹具的 PR 只启动实际执行该套件的 Linux x64 宿主，保留 debug VM 和静态检查。
仅修改 cross-zpkg 或仅修改 multi-exe 夹具的 PR 复用自举产物，跳过无关的语言 golden 再生成和回放。
若全部路径属于同一个现存用例，只编跑这个用例及其依赖。仅修改一个编译器 CLI 夹具的 PR 由
`compiler-checks` 复用同轮工具链并运行 `test compiler --no-build cli --file <name>`，不触发标准库矩阵。
夹具与生产源码混合修改时仍按生产代码的消费者范围验证。宿主打包和归档验证的矩阵不变。

常规四个桌面宿主（含 Windows）统一执行上述 `test` 阶段与 **zbc-format 字节基线门**
（`git diff --quiet -- src/compiler/z42.package/tests/fixtures/zbc-format`；regen 就地重写了基线，
有 diff = 提交的基线过期），失败经 `ci-ok` 挡合并。

测量重复 Rust 阶段时，先以同一源码与 Cargo cache 预热，再交替计时三轮：原编排为
`cargo test --lib`、`cargo test --no-run`、`cargo test --lib`，精简编排为一次 `cargo test --lib`；
两边都带 `--locked --workspace --features z42-test-fixtures --manifest-path src/runtime/Cargo.toml` 和运行时 Cargo config。
复现时需先运行 `xtask test runtime`，向 Cargo 传入[样例与标准库路径](build.md#6-rust-运行时测试的字节码样例)。
执行测试时带 `-- --test-threads=1` 及 `RUST_MIN_STACK=8388608`。两边共同的集成 / 文档测试不计入这个重复片段。
核对每次库测试的数量与成功状态，整条 CI 的耗时另外从 Actions 记录读取。

### 3.0 PR 的绿是「过期快照」——与抢号预检

**一个 PR 的绿灯说的是：它的 head 与「那次 run 触发时」的 base 合起来是绿的。**
`actions/checkout` 在 `pull_request` 事件下拿的是 merge ref，所以跑的确实是合并结果；
但 **base 后来前进不会自动重跑**。于是两个并行 PR 可以各自全绿、双双合入、main 才红。

实测：#747 在 13:43:15 合入 main，#759 在 13:46:00 合入而它的 `baseRefOid`
还停在 #761 —— 两边的绿都不含对方，两个 PR 各拿走了同一个诊断码号 `E0481`，
[诊断码唯一性](test-gate.md)的门在各自的 base 上都看不见冲突，`main` 才红（#762 收拾残局）。

根治是分支保护的 **`require branches to be up to date before merging`**（当前 `strict: false`，
**有意不开**）：它要求每个 PR 合并前 rebase 并重跑**整套**自举/多平台 CI，把并行开发串行化，
对这条 CI 太贵。

替代是 `test-host(linux-x64)` 末尾的 **抢号预检** 步骤：GREEN 已经跑完、树可以随便动，
若当前 HEAD 已包含最新 main，沿用门禁的诊断码扫描结果。否则尝试合入最新 main，成功后再跑一次 `xtask check diagcodes`。
窗口从「PR 的整个生命周期」缩到「最后一次 CI 到合并之间」；**按下 merge 前重跑一次这个 job
就能把窗口压到近零**。挖不到共同祖先（浅克隆）或与 main 有文本冲突时它**放行**——
前者是环境限制，后者 GitHub 本身已经挡住合并，不重复报警。

> ⭐ **为什么挂在 `test-host(linux-x64)` 末尾**：需要宿主验证的 PR 会执行它，失败经 `ci-ok` 挡合并，零额外 job。
> 新开 job 也可以，但必须加进 `ci-ok` 的 `needs`——不在里面就是「会红但不挡人的门」（[测试门禁](test-gate.md)里对
> 「它真会红吗 / 它真挡得住人吗」的讨论同理）。这个思路可以推广到**任何「两个 PR 各自合法、合起来才错」的维度**：
> 加判据时先问「它红了会不会经 `ci-ok` 挡人」。

### 3.0.1 Rust 缓存 key

Swatinem `rust-cache` 用 `shared-key` 跨 job 共享；**一个 key 命中后不回存**（post 步骤报
"Cache up-to-date"）。所以两个构建集合不同的 job 共用一个 key，后写的那个多编的东西永远进不了
缓存。规则：**构建集合不同 ⇒ key 不同**。

| key | 用它的 job | 构建集合 |
|---|---|---|
| `test-host-v2` | `test-host` | release + debug + 嵌套 `components/tests/runtime` test profile |
| `host-v2` | `compile-toolchain` | release（ci-bootstrap） |
| `artifact-host-v1` | `xtask-bootstrap-artifact` 默认 | release workspace |
| `vm-jit-debug-v1` | `test-vm-jit` | debug VM + 压缩库 |
| `tier1-desktop-static-v1` | `test-desktop` | desktop staticlib（`libz42.a`，host VM 复用 prebuilt） |
| `package-host-v4` / `ios-v2` / `android-v2` / `wasm-v2` | 各打包 job | + cdylib / staticlib / 交叉编译 |

⚠️ target 目录由 `src/runtime/.cargo/config.toml` 重定向到 `artifacts/build/runtime`（toolchain 平台 crate
经 xtask 显式传 `--config` 共用同一个 target-dir）。cargo 只从
**cwd** 向上找配置（不看 `--manifest-path`），所以 CI（含 `bench-pr.yml` 的 `bench warm` / `bench seed-base` / `bench vm`）不直接调 cargo，一律走 `xtask`。**所有** job 的
`workspaces` 都要写 `src/runtime -> ../../artifacts/build/runtime`——写裸 `src/runtime` 缓存的是
一个空目录。

Android 模拟器 job 在启动模拟器前通过 `setup-android-gradle` 恢复 Gradle 缓存。依赖缓存键取自宿主工程的
Gradle 构建文件、属性和 wrapper 配置。改动该 action 会选中 Android 验证。

## 3.1 自举种子从哪来

**每个**跑 xtask 的 job（`ci-bootstrap` 与 `xtask-bootstrap-artifact` 两条路径都一样）都要先经
[`setup-z42-sdk`](https://github.com/z42-lang/z42/blob/main/.github/actions/setup-z42-sdk/action.yml) 拿一份上一版 SDK，装进 `.z42/`。
它既是 xtask 运行所在的 SDK，也是 **z42c 种子**：用它编当前源码，xtask 的 `_seedSdkDir` 会自己找到 `./.z42`。
`ci-bootstrap` 的 `xtask-only=true` 只用这份 SDK 编译并运行当前 xtask 及其工具依赖，不暂存产品种子、
不读取当前产品的格式常量，也不执行产品格式的两代自举。xtask 的编译器、输出格式与执行 VM 均属于同一份 SDK；
当前产品格式和 SDK 不同时，文档 / 源码检查也不必先构建当前编译器和 stdlib。
普通模式仍检查格式差异并在需要时执行两代自举，再构建当前产品。
取用顺序如下：

```
nightly release 的 z42-sdk-nightly-<rid>          （首选，10 次重试）
  ↓ 下载不到，或包里没有 programs/z42c/
main 上最近 5 次成功 CI 运行的 release-host-<rid> artifact（回退，逐个试；内含 z42-sdk-nightly-<rid> 归档）
  ↓ 全都过期 / 没有本 RID
报错退出（错误信息带人工恢复指引）
```

**回退为什么是安全的**：自举纪律（[编译器自举](../compiler/self-hosting.md)）
保证「上一版 z42c 永远能编当前源码」——新语法与格式 bump 都是 support 先行、晚一个
nightly 再 use。成功 CI 运行的产物顶多落后一两个 commit，牢牢在这条**单向递推**的纪律内。

> 🔴 **回退目标必须是 CI artifact，不能是「最近的正式 release」。**
> 若回退到最近的正式 release，实测**救不回来**：正式 release 可能落后很多个 zpkg 格式 bump
> （实例：v0.5.0 是 minor 43、当时源码 48，差 5 个），会触发 [1.5] 两代自举；
> 而两代自举**全程用种子自带的旧 VM**，它加载不了 gen1 产出的新格式 stdlib——
> run 35290607109 的日志就停在
> `z42.core.zpkg … zpkg minor 48 not supported (writer is at 0.43)`。
> 成功 CI 运行的 artifact 格式天然对得上，**根本不进两代路径**。
>
> 附带一个好处：不依赖 release 是否被正确发布（artifact 里就是 package job 出好的同一份归档）。保留期 90 天，所以逐个试最近 5 次。

> 🔴 **候选运行从 artifact 列表挑，不能用 `gh run list --branch main --status success`。**
> 带过滤条件的运行列表是**最终一致**的，故障期间会长时间返回陈旧结果（实测返回的「最近 5 次成功运行」
> 全是一个月前的、artifact 早已过期，回退因此整条失效）。现在的做法：
> `GET /actions/artifacts?name=release-host-<rid>`（实时、新→旧）→ 留未过期且 `workflow_run.head_branch == main` 的
> → 逐个 `GET /actions/runs/<id>` 确认 `conclusion == success`（单个运行查询不走过滤索引）→ 前 5 个依次试。
> 每次下载失败都打印**该次**的错误，便于判断是没归档、过期还是权限问题。

> ⚠️ **权限**：这条回退要 token 的 `actions: read`。仓库默认 workflow 权限是 read（含 actions），
> 但自定义了 `permissions:` 块的 job（`publish-nightly`、`test-*` 平台测试、`release.yml`、
> `jit-fixpoint-check.yml`）**必须显式带上 `actions: read`**，否则回退会静默失效。现有的这些 job 都已带上，
> 新加 `permissions:` 时别漏。

> ⚠️ 按 RID **后缀**挑目录（`z42-*-<rid>-release`），不要硬编码 runner 标签
> （`ubuntu-latest` / `macos-26` 这些会变，包名由 packaging 决定、稳定）。

### 为什么必须有回退

若 nightly 是**唯一**种子来源，它一旦不可用——卡成 **draft**（draft 对别的运行的
`GITHUB_TOKEN` 不可见，下载一律 "release not found"）或缺 SDK 包——所有 bootstrap job
拿不到种子 → 全红 → `package-*` / `publish-nightly` 被 skip → **发不出新 nightly 自救**。

而 `workflow_dispatch` 那个逃生口**在同一个环里**——`publish-nightly` 的 `needs` 全是
bootstrap job。实测（run 35287940676）照样全红。

⇒ 破环只能靠**种子有第二来源**。这就是回退链存在的理由。

**回退链失效时的人工破环流程**（也是错误信息里指的那条）：

0. 先看 `gh release view nightly`：若只是卡成 draft、资产齐全，核对 SDK 包（见下）后
   `gh release edit nightly --draft=false --prerelease` 即可，不必走后面几步
1. `gh api 'repos/z42-lang/z42/actions/artifacts?name=release-host-linux-x64'` 找最新、未过期、
   `head_branch == main` 且所属运行 `conclusion == success` 的那次 run（别用带过滤的 `gh run list`，理由见上）
2. `gh run download <run> -p 'release-*' -D artifacts/packages --merge-multiple` 取它的归档（各 package job 已用
   `--archive --label nightly` 在自己的 runner 上随打包一起出好）
3. `xtask package release nightly --channel nightly --tag nightly --version nightly`
   （合并 desktop workload、打包编辑器扩展、生成 `SHA256SUMS`、`release-index.json` 与 `release-notes.md`，与 `publish-nightly` 同一条命令）
4. 按 `publish-nightly` 的原地更新顺序发布：`gh release upload nightly <归档…> --clobber` →
   `gh api -X PATCH repos/z42-lang/z42/git/refs/tags/nightly -f sha=<run 的 head sha> -F force=true` →
   `gh release edit nightly --title … --target <sha> --prerelease --draft=false`，再校验非 draft

发布前务必逐个核对 SDK 包**真的带种子**：解包后 `programs/z42c/*.zpkg` 非空、
`bin/z42vm` 在、`z42c.driver.zpkg` 的 zpkg minor 与当前源码一致
（`od -An -tu2 -j6 -N2` 读，源码侧看 `z42.package/src/ZpkgWriter.z42` 的 `Minor`）。
minor 不一致就会把所有 job 推进两代自举那条已知会挂的路。

### 发布方式：原地更新，从不删除重建

`xtask ci publish-nightly` 消费 `xtask package release nightly` 的汇总结果，由原生执行器生成标题 / 说明、选择归档和安装器并编排发布。执行前核对 `GITHUB_SHA` 与当前检出一致，必需资产和生成说明非空；YAML 只保留调用与发布保护条件。本地复现需要相同的汇总目录、GitHub 仓库身份与 token。

对 `nightly` release **只做原地更新**：① 复用 `xtask ci upload-release` 的上传器，调 `gh release upload --clobber` 串行覆盖并核对每项 SHA256 / 字节数 / uploaded 状态 →
② 删掉本次不再产出的旧资产 → ③ `PATCH git/refs/tags/nightly` 把 tag 移到本次 commit →
④ `gh release edit` 改标题 / 说明 / target。release 对象与 tag 从不消失；只有仓库里一个 nightly 都没有时才
`gh release create`。只有 release API 明确返回 HTTP 404 才进入创建分支；权限、限流、网络错误与无效响应直接失败。发布后校验非 draft 且为 prerelease、tag 与 release target 都指向本次 commit，以及全部资产的 SHA256、大小与 uploaded 状态。任一步失败均停止后续写入。

单项上传遇到 HTTP 5xx、EOF 或瞬时连接错误，或者上传返回成功但远端资产收据缺失 / 摘要、大小、状态不符时，最多尝试 5 次，间隔 1/2/4/8 秒。每次上传返回成功后用 release 的资产元数据核对本地内容，确认交付才继续下一项。每次重新解析并覆盖该资产，允许前次删除已生效但响应失败；成功的前序资产不在同一调用内重复上传。HTTP 4xx 等非瞬时错误或预算耗尽保留失败状态，后续 tag/metadata 更新与最终验证不执行，发布门禁仍为红。

不能「先删后建」：删掉再立刻重建**同名 tag**，在 GitHub 一侧是有竞态的——旧 tag 的删除可能在新 tag
建好**之后**几分钟才生效，把新 tag 一起删掉；tag 一没，release 就自动退回 draft，此时发布步骤自己的
「非 draft」校验早已通过。原地更新没有「不存在」的窗口，这条竞态无从发生。

剩余的小窗口：某个资产正在 `--clobber` 上传的那几秒，下载方可能拿不到它（或拿到上一版的完整归档）；
`setup-z42-sdk` 的 10 次重试覆盖它。发布中断或外部服务持续失败可能留下新旧资产并存或个别资产缺失；失败发布不能当作完整快照，
下一次发布重新覆盖并验证全部资产，下载方仍按自举种子回退机制恢复。

## 4. 其它 workflow

| 文件 | job | 干什么 |
|---|---|---|
| `bench-pr.yml` | `bench-regression(linux-x64)` | 同 runner A/B 性能门；用窄 `paths:` allowlist，纯文档 PR 天然跳过 |
| `release.yml` | `verify-version` / `package-<rid>` ×9 / `publish-release` | tag 触发的正式发布，见[打包与发版](release.md) |
| `deploy-book.yml` | `build` / `deploy` | 三本书 + 安装脚本发到 GitHub Pages；引导构建 xtask 后执行 `xtask build docs book --out _site`，生成标准库包页并校验站点，标准库源码、`z42.doc` 和 `scripts/src/build/docs/` 的改动也会触发 |
| `jit-fixpoint-check.yml` | `jit-fixpoint(<rid>)` | JIT 不动点实验腿 |
| `track-regressions.yml` | `track` | 自动跟踪具名测试失败与性能回归 |
| `retry-ci-runner.yml` | `queue-status` / `retry` | main 排队状态，PR、main 推送、定时和手动全量的 CI 在 hosted runner 获取失败时有限重试，见上文资源队列与恢复规则 |

## 5. 本地镜像 CI

CI 的分解只为并行；本地默认按改动选范围（[怎么跑测试 §4](testing.md#4-缩窄迭代范围)），
完整 gate 用于冷验证与改门禁自身：

```bash
./xtask test                 # 完整 GREEN gate（= CI 各腿 --skip 之前的全集）
```

想缓存昂贵的前段、只反复迭代测试时，照着 CI 的分段来：

```bash
./xtask build toolchain      # 编一次当前工具链（含 apphost）
./xtask package dev-sdk      # 组装成 SDK → artifacts/.z42
./xtask build test           # 编一次 golden .zbc
./xtask test --no-build      # 消费上面两者，不重编
```

`xtask test changed origin/main --merge-base --gate` 与 CI 消费同一份规划，是提交前的默认验证。
任何测试失败（含 pre-existing）都不得 commit / push。
