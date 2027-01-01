# z42c.optimization

## 职责
编译期 **IR → IR 优化管线**：常量折叠 / 复制传播 / CSE / LICM / 内联 / 逃逸分析栈上分配与局部数组标量替换 / 循环内分配复用 /
死分支消除 / 纯函数推断，以及决定开哪些优化的具名位集 `Opt`。只依赖 IR 模型（`z42.package`），不碰语法树、
符号表或 Bound 树——输入输出都是 `IrModule`。

**不做**：Bound 树 → IR 的代码生成（[`z42c.emission`](../z42c.emission/README.md) 的 `IrGen`）；
清单 / 命令行开关的解析编排（`z42c.pipeline` 的 `ManifestKnobs`、`z42c.driver`，它们只调本包的 `Opt.*`）。

## 功能索引
| 能力 | 入口 |
|---|---|
| 跑优化管线 | `IrOptPipeline.Run(m, optSet)`（`z42c.emission` 的 `IrGen.Generate` 末尾调用；`Opt.None` = -O0 整体跳过） |
| 函数内优化 | `IrCopyProp.Run` 传播拷贝，`IrConstFold.Run` 折叠常量并报告是否产生拷贝，`IrCse.Run` 消除重复计算并合并跨块的单定义临时寄存器，`IrTempDce.Run` 删除无用临时值。循环外提和公共子表达式消除共享同一函数的分析结果。 |
| 行表随优化重排 | `IrLineTable`（`IrOptPipeline.Run` 首尾调用：入口 `Annotate` 给每条指令标 `IrInstr.LineRef`，出口 `Rebuild` 按最终指令序回写 DBUG 行表；各 pass 不直接管行表） |
| 优化开关 | `Opt.ConstFold` / `CopyProp` / `Inline` / … / `All`、`Opt.Has` / `ByName` / `ProfileDefault` / `Resolve` / `FromToml` |
| IR 读写分析 | `IrOptInfo`（定义 / 读操作数 / 改写 / 纯度 / 常量折叠）、`IrRegCounts`、`IrReceiverOrigins` |

## 如何测试验证
本包无独立 `tests/`：优化的正确性靠「源码 → IrGen → 优化」整条链断言，住
[`z42c.emission/tests/codegen`](../z42c.emission/tests/codegen)（按 `Opt.*` 逐位开关对拍）与 golden
`src/tests/optimization/`（必须带 `opt_all` 侧车）。
```bash
./xtask test compiler        # 自举不动点 + 编译器各包单测（含 codegen）
./xtask test e2e --dir optimization
```

性能载体：`benches/z42c.optimization.bench.cfg.z42.toml`，Main 接收块数和重复次数；`[Benchmark]` 入口为 `bench_loop_cfg_256`、`bench_loop_cfg_2048`、`bench_loop_reuse_unmarked_256`（未标记分配的循环）与 `bench_licm_16_loops`（构建夹具并对 16 个串联循环执行 LICM）。emission 的 codegen 单测将两种支配关系表示的查询结果与稠密参考算法逐对比较。

性能载体：`benches/z42c.optimization.bench.copy.z42.toml`；Main 接收拷贝链长度，`[Benchmark] bench_copy_chain_1024` 测量夹具构建与复制传播。基准夹具由 emission 的 codegen 单测复用。

管线协同基准：`benches/z42c.optimization.bench.pipeline.z42.toml`，Main 接收重复表达式数，`[Benchmark] bench_opt_pipeline_copy_fold_cse_64` 覆盖 copy-prop 前置解锁局部常量折叠、常量死分支消除与块内常量/表达式级联 CSE。

内联查找基准：`benches/z42c.optimization.bench.inline.z42.toml`，Main 接收叶函数与调用方的对数，第二个参数可选择无调用场景。`bench_inline_lookup_512` / `bench_inline_no_calls_512` 包含模块构造与一次内联，覆盖索引收益与无调用模块的成本。

可投机分析基准：`benches/z42c.optimization.bench.speculation.z42.toml`，Main 接收链长，第二个参数选择叶函数优先顺序；三个 `[Benchmark]` 入口分别覆盖反向调用链、叶函数优先顺序，以及含重复调用边的扇出；第二参数 `fanout` 选择扇出场景。小模块保留扫描；至少 64 个函数且两轮后仍有进展时，按需构建反向调用图，用名字入集事件解锁等待的函数体。图与局部函数体判据都只属于一次 `Compute`，跨调用重算。

## 关联文档
- 机制：[优化管线](../../../docs/internals/src/runtime/optimization-pipeline.md)、[逃逸分析](../../../docs/internals/src/runtime/escape-analysis.md)
- 命令行 / 清单开关：[z42c / z42b CLI](../../../docs/reference/src/toolchain/cli-z42c-z42b.md)

## 核心文件
| 文件 | 职责 |
|---|---|
| `src/Analysis/IrOptInfo.z42` | **IR 优化基石**：逐 opcode 的写寄存器 `DstId`/`AddDef` / 读寄存器 `AddReads`+`AddTermReads`（经 z42.package 统一操作数接口 `DefReg`/`ReadAt`/`ReadReg` 枚举）/ **读操作数重写 `ReplaceReads`+`ReplaceTermReads`**（按 remap 改写读操作数，供 use-site copy-prop / CSE 复用）/ **CSE value-number `CseKey`+`DstReg`**（单赋值常量与纯计算 op 的 value-number key + dst 提取）/ 可删性 `IsPure`（白名单，未知 opcode 保留）/ retarget `SetDst`（copy-prop）/ `TryConstFold`（分离恒等转换、整数双常量求值、比较和单常量恒等式，先检查操作数和结果类型） |
| `src/Passes/OptSet.z42` | **可独立开关的具名优化位集**（`Opt` static class）：`ConstFold=1/CopyProp=2/Dce=4/Inline=8/Cse=16/Licm=32/StackAlloc=64/LoopAllocReuse=128/ReadonlyLoad=256/PureCall=512/DeadBranch=1024/Devirt=2048/CompactRegs=4096/LoopRotate=8192/All=16383`、`KnownNames` + `Has`/`ByName`/`ProfileDefault(isRelease)`（debug=None/-O0、release=All）/`Resolve`（CLI>toml>profile）|
| `src/Transform/IrLoopRotate.z42` | 在循环不变量与循环分配复用外提后，将具有干净 pre-header 的顶测纯条件自然循环旋转为底测循环，并合并可达单前驱无条件跳转链。 |
| `src/Analysis/IrIntegerTemps.z42` | 按生存区间规划整数一元及二元运算的临时槽，固定调试局部变量。 |
| `src/Analysis/IrTempLiveness.z42` | 通过支配关系和前驱遍历计算跨块生存区间。 |
| `src/Analysis/IrAnalysisManager.z42` | 在函数内按需提供 CFG、遍历顺序、寄存器读写计数和活跃区间分析，指令改写后丢弃计数。 |
| `src/Analysis/IrDefinitionCoverage.z42` | 验证每条到达使用点的路径都已赋值，供常量传播和接收者类型合并复用。 |
| `src/Analysis/IrJoinConstants.z42` | 沿可执行边传播整数与布尔常量，按寄存器使用点重访块，检查多定义寄存器的赋值覆盖。 |
| `src/Transform/IrInduction.z42` | 识别零起点、固定上界的单位步长循环，在最终更新也不会溢出时消除下标乘法。 |
| `src/Transform/IrObjectScalars.z42` | 将只读局部对象的字段替换为稳定的构造实参，支持入口分配的跨块读取。 |
| `src/Transform/IrArrayScalars.z42` | 对不逃逸的小型原语标量数组字面量（`ArrayNewLit`）与定长零初始化数组（`ArrayNew`，≤16 元素）做块内常量下标标量替换。 |
| `src/Transform/IrInlineForward.z42` | 校验整型参数转发，按调用者预算合成多层实参映射。 |
| `src/Transform/IrInlineRef.z42` | 追踪地址寄存器传递闭包，识别并消除同块单定义单使用且目标槽互不别名的 `LoadLocalAddr` 局部 `ref` 调用点。 |
| `src/Transform/IrInlinePackage.z42` | 整包装配期跨 CU 写时复制内联（含 `ConstStrInstr` 字符串池重映射与修改函数收口优化），保持 per-CU `.zbc` 增量缓存纯净。 |
| `src/Transform/IrCompactRegs.z42` | 在优化末尾按原顺序消除寄存器编号空洞，保留参数、隐藏返回槽和调试位置。 |
| `src/Transform/IrDeadBranch.z42` | **常量条件死分支消除 pass**（`Opt.DeadBranch`）：单赋值 `ConstBoolInstr` 条件的 `br.cond`→无条件 `br` 折叠 + `ExcCount==0` 时可达性 BFS 移不可达块（`RunChanged` 返回是否改动 CFG 供管线决定是否补跑收口）。**`ExcCount>0` 只折不移**（CFG 铁律：异常隐式边不在终结子 CFG）。见 book optimization-pipeline |
| `src/Analysis/IrPureFunctionTable.z42` | **纯函数推断**：`PureTable`（funcName 集）+ `Compute(m)` 模块**单调不动点**（与 escape 相反：乐观全纯→发现副作用/读可变/抛/调非纯→降级→收敛；扫描路径重建名字集并按数量判断收敛，长链按需转入负向工作队列）。`pure(f)`=每指令 IsPure∪对纯函数 call∪readonly-fget 且无 throw 终结。供 CSE/LICM 判纯调用可消重/外提。无体/imported→保守非纯 |
| `src/Analysis/PurityDemotionWorklist.z42` | 负向纯度传播：每个函数体最多失效一次，同名最后一个活跃候选失效才移除名字；没有非纯来源的递归环保持纯。 |
| `src/Analysis/SpeculationWorklist.z42` | 可投机最小不动点的按需工作队列：每个函数体计未入集的调用次数，每个名字最多发布一次；反向边唤醒调用者，重复函数名保留任一合格函数体可发布该名的语义。 |
| `src/Analysis/IrEscapeSummary.z42` | **跨过程参数逃逸摘要**：`ParamEscapeTable`（funcName→`ParamFlags(bool[ParamCount])`，参数槽含 this=槽0）+ `Compute(m)` 模块**单调不动点**（乐观全 false→逃逸的置 true→收敛）。供 IrEscapeAnalysis 把「传进静态调用的实参」从「一律逃逸」精确成「按 callee 摘要逐判」。无体 stub 不登记→调用点保守 |
| `src/Analysis/IrEscapeAnalysis.z42` | **逃逸分析栈上分配 pass**（`Opt.StackAlloc`，入 All）：CFG-free 流不敏感 may-escape 过近似——`ComputeEscapedRegs(m,f,table)`（Pass A 角色感知逃逸汇点规则表 `_markEscaping` 入种子 + `IrSuspendLiveness` 跨挂起活跃寄存器标逃逸 + Pass B copy 传递闭包）。**跨过程摘要**：`CallInstr`(args[i]→槽 i)/`ObjNew`(args[i]→ctor 槽 i+1) 实参按 `ParamEscapeTable` 逐判；VCall/CallIndirect/builtin/闭包/跨包保守全标。对象合格前提 = ctor 摘要槽 0 不逃逸（原 `_ctorLeaksThis` 并入）。不逃逸+单赋值 `ObjNew`/`ArrayNew`/`ArrayNewLit`→`StackAlloc=true`。见 book escape-analysis-stack-alloc |
| `src/Analysis/IrSuspendLiveness.z42` | **异步挂起位点反向活跃与效应屏障**：结合 `IrNoSuspendTable` 对含 `__await_task`、可挂起内建或潜在挂起调用的函数按 CFG + 异常表（`IrExcEntry`）求反向活跃不动点，把跨挂起存活的寄存器标入逃逸集（经 `IrEscapeSummary` 自动传导到调用方），并为 `IrLoopAllocReuse`、`IrLicm`、`_passCse` 提供统一挂起屏障判据 |
| `src/Analysis/IrNoSuspendTable.z42` | **静态不挂起分析与跨包反极性打标**：计算模块内具体函数的静态不挂起不动点，融合导入包的 `ImportedStaticNoSuspend` 证明，并在包编译期（`ComputeAndStamp`）对未能证明不挂起且未标 `$InferredAsync`/`NoInlining` 的具体函数打 `$MaySuspendIr` 哨兵 |
| `src/Analysis/IrStructReadOnlyTable.z42` | **跨过程只读 struct 物理形参推断与打标**：对静态不挂起的非虚具体函数按单调不动点证明仅发生只读访问的物理参数槽，并在包编译期追加 `$ReadOnlyParam` 跨包摘要哨兵 |
| `src/Transform/IrStructParamAlias.z42` | **只读 struct 按值传参零拷贝别名替换**（`Opt.CopyProp`）：对静态不挂起 callee 的已证只读物理形参槽，在源 struct 为当前帧独立分配或未修改形参且无别名改写时消除调用前 `StructAlloc` + `StructCopy` |
| `src/Analysis/IrLoopUtil.z42` | **自然循环分析共享机件**（供 IrLicm + IrLoopAllocReuse）：`LoopCfg`（后继/稀疏前驱/支配）+ `BuildCfg`（<2 块 / 有异常表 → null）+ `BuildCfgWithExceptions`（计入 `[TryStart, TryEnd) -> CatchLabel` 异常隐式边）+ `Headers`（回边目标）+ `LoopBody`（并同 header 多回边体）+ `CleanPreheader`（唯一循环外 `br h` 前驱）+ `BlockIdx`。≥128 块时建立 first-wins 标签索引，小函数保留直接扫描 |
| `src/Transform/IrLicm.z42` | **循环不变量外提 pass**（`Opt.Licm`，入 All）：CFG/循环机件复用 `IrLoopUtil` + 不变量（IsPure + 非参数单赋值 dst + 输入在循环外定义或已判定外提）+ 外提。`ExcCount>0` 时经 `BuildCfgWithExceptions` 仅外提 `IsPure` 不变量；`ExcCount==0` 时另含 `_isHoistableReadonlyFget`（`Opt.ReadonlyLoad` 门控）与 `_isHoistablePureCall`（`Opt.PureCall` 门控）。见 book optimization-pipeline |
| `src/Verification/LoopReuseSafety.z42` | 对象、定长数组和数组字面量的循环复用资格检查，读取当前 IR 和分析结果，检查迭代内使用、构造器字段先写后读和数组重新初始化条件 |
| `src/Transform/IrFieldForward.z42` | 复用不逃逸对象的字段写入结果，消除观察前被覆盖的写入。 |
| `src/Transform/IrCopyProp.z42`、`IrConstFold.z42`、`IrCse.z42`、`IrTempDce.z42` | 函数内拷贝传播、常量折叠、公共子表达式消除（含异常处理器入口隔离的 Layer 2 EBB CSE）和临时值清理，调用顺序由 IrOptPipeline 维护 |
| `src/Transform/IrLoopAllocReuse.z42` | **循环内分配 hoist + 对象/数组复用 pass**（`Opt.LoopAllocReuse=128`，入 All；escape 之后）：复用 `IrLoopUtil`，把循环体内**迭代内可复用**的 `ObjNew`/`ArrayNew`/`ArrayNewLit`（≤64 元素）hoist 到 pre-header 只分配一次 + 循环体重初始化（对象=空 ctor 名裸分配 + `Call ctor(%r,args)`；`ArrayNew`=整条移走；`ArrayNewLit`=pre-header `ArrayNew` + 循环内逐项 `ArraySet`）。无格式 bump |
| `src/Analysis/IrReceiverOrigins.z42` | 按定义位置和支配关系追踪引用复制的分配来源，供发射器解析接口调用。 |
| `src/Analysis/IrRegCounts.z42` | **寄存器读/写计数单一实现**（`Defs` / `DefsCap` / `Reads`，扫全函数累加 `IrOptInfo.AddDef`/`AddReads`/`AddTermReads` 并计入 `LoadLocalAddrInstr` 取址槽位与 `IrExcEntry.CatchReg`）；IrOptPipeline / IrDeadBranch / IrLicm / IrEscapeAnalysis / IrLoopAllocReuse 共用。 |
| `src/Passes/IrLineTable.z42` | **行表随指令流重排**：DBUG 行表条目按 (block, instr) 定位，优化挪动指令下标后条目失准（release 构建的栈回溯报错行）。管线入口 `Annotate`/`AnnotateFunc` 让每条指令记下自己所在的条目（`IrInstr.LineRef`），出口 `Rebuild`/`RebuildFunc` 按最终指令序回写。单测住 emission 的 codegen（`line_table_tests.z42`），e2e 主门 `src/tests/optimization/stack_trace_lines.z42`。 |
| `src/Passes/IrFunctionPasses.z42` | 按模块构造启用的函数级变换序列，按 `IIrFunctionPass` 接口调度并维护分析有效性。 |
| `src/Verification/IrVerifier.z42` | `IrVerifier.Validate` 检查函数结构，`IrOptPipeline.RunChecked` 在优化过程中执行检查。 |
| `src/Transform/IrBlockCoalesce.z42` | 合并可达单前驱直线块。 |
| `src/Transform/IrSmallLoop.z42` | 在循环旋转后展开满足条件的定长整数循环。 |
| `src/IrOptPipeline.z42` | **编译期 IR 优化管线**（IrGen.Generate 末尾）：`Run(m, optSet)` 按 `Opt.Has` 门控每 pass（`None`→整体跳过=-O0）；首尾各一趟 `IrLineTable.Annotate` / `Rebuild`，行表随优化后的指令流重排（入口标注须早于 inline）。先模块级 inline（`IrInline.Run`），再逐函数 **copy-prop** → **const-fold** → **dead-branch** → **licm** → **cse** → temp-DCE。interp-first，见 book optimization-pipeline |
| `src/Analysis/InlineCallees.z42` | Per-run lazy callee lookup (`IIrCalleeScope`): large modules index immutable names/positions, preserving first-match order and live bodies; small modules retain direct lookup. Oversized candidates share a lazy call count index updated on each splice. |
| `src/Transform/IrInline.z42` | **函数内联 pass**（`Opt.Inline`）：模块级（`Run`）与整包装配期跨 CU 写时复制（`RunPackage`）逐 caller 展开合格直接调用点。curated 集覆盖常量、拷贝、算术/比较/位·一元/转换、字段与具体值类型（`struct_alloc`/`struct_copy`/`struct_fget_prim`/`struct_fset_prim` 含 `sret` 返回槽）、数组、字符串与具体目标 `is_instance`·`as_cast`；支持 `[MethodImpl(AggressiveInlining)]` 扩展阈值与 `IrInlineRef` 同块局部 `LoadLocalAddr` `ref` 消除。 |

## 依赖关系
`z42.package`（IR 模型 `Z42.IR`；常量折叠复用 `NumericLiteral.ParseInteger` 的权威字面量解析）。
被依赖：`z42c.emission`（`IrGen` 调管线、`Opt` 供 devirt 门控）、`z42c.pipeline`（`ManifestKnobs` / `PackageCompile` 解析开关）、
`z42c.driver`（`--opt` / `--no-opt` / `--opt-all`）。

负向纯度传播基准：`benches/z42c.optimization.bench.demotion.z42.toml`。入口参数为函数数量与场景编号：0 长调用链上的非纯叶子、1 浅扇出、2 全部局部非纯、3 全纯。4/5 为短链旁的纯函数体/纯调用者，6 为确认步骤之后仍有少量传播的控制。七个永久 `[Benchmark]` 入口覆盖传播收益、无需建图和需要建图的短尾成本。
