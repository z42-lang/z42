# 优化管线（编译期 IR 优化 + 运行时 JIT/interp 分层）

> 运行时 JIT 分层已启用（调用计数 / OSR 升级），非异步函数在正常入口 JIT 编译完成后通过 `DispatchService::notify_compiled` 登记，并在下一次 GC 停顿确认所有线程帧栈无活跃解释帧后经 `BaselineEngineApi::reclaim_plans` 回收其基线 `BcOp` 预解码计划；仅走 JIT 编译的函数使用瞬态降级缓冲并在编译结束立即释放。

z42 有两条优化路径,共用同一份 z42 IR,但优化的位置和消费方式不同:

```
z42 源码 ──z42c──> z42 IR
                     │
   ┌─────────────────┴── 【编译期 IR 优化】(引擎无关,做一次,烘进/伴随 zbc)
   │     const-fold / DCE / copy-prop / …  → 更精简的 IR
   │
   ├──> interp : dispatch 优化后 IR（指令更少 = dispatch 更少）
   └──> JIT    : lower 优化后 IR → 原生 + Cranelift 二次优化（GVN/LICM/DCE 在原生层）
```

- **编译期 IR 优化**:引擎无关,两引擎共享。z42c 在 `IrGen.Generate` 末尾跑下述 IR 优化管线（朴素 codegen 之上）。
- **运行时优化**:JIT 的 Cranelift 原生层优化 + 分层执行(interp → JIT 热函数升级)。

---

## 设计准则（必须始终遵守）

### 优化前置与通用性

**把优化放在具备充分信息的最早阶段。** 先判断能否在编译期完成，再判断执行引擎还需要哪些信息。

| 已知信息 | 处理位置 | 例子 |
|---|---|---|
| 源码、静态类型和可证明的数据流 | z42c 生成或优化 IR，将结果写入字节码 | 折叠常量、消除冗余拷贝、按整数语义选择指令 |
| 加载后才能确定的绑定或引擎内部表示 | VM 加载或准备函数时处理，复用结果 | 解析调用目标、将指令解码为解释器内部表示 |
| 实际接收者类型、调用频率等动态信息 | VM 按需收集和使用，假设失效时回退 | 调用点缓存、热点方法的 JIT 编译 |

跨包时，定义方可以在 `.zpkg` 中提供可验证的优化摘要，让调用方编译器据此选择指令。
[构造函数的设计示例](../compiler/architecture.md#用指令和跨包摘要表达优化机会)说明了如何将分析前置，以及依赖变化时如何保证正确性。

**特化以运算语义为依据。** 可以借鉴其他语言的类型化指令、指令融合和循环不变量外提等通用技术。
例如，按位宽和符号性区分整数除法、取余、比较或右移，同一条指令在直线代码、条件分支和循环中都应适用。
选择指令时要保留原有的溢出、除零和异常顺序。类型标注不足以证明取值范围时，不能据此截断结果。

**VM 不为特定程序写专用执行路径。** 例如，不能识别某种整数累加循环的固定算式、常量或基本块排列，
再交给手写的整段循环执行。判断通用性的一个方法是换掉函数名、循环结构和相邻指令，
看同样的运算是否仍能按相同规则受益。基准用于发现和验证问题，不能成为优化的匹配条件。

只有 z42 的语言设计本身需要，或对 z42 的关键场景有特别重要且可验证的价值时，才考虑专用实现。
此时要说明通用方案的局限、专用路径的适用边界和语义保障，用代表性负载和未命中路径一起验证收益，
并计入编译时间、加载时间和内存成本。

### 准则 1：编译期 emit 的 IR，优化目标是 interp（interp-first）

**IR 层优化以「让 interp 执行更快」为第一准绳,而非以 JIT 友好为准绳。**

理由:
- **interp 直接承担 IR 的分发成本**。IR 里每留一条冗余指令,interp 每次执行/每次循环迭代都要多 dispatch 一次。
- **JIT 有 Cranelift 二次优化**:const-fold / DCE / LICM / GVN 在原生层 Cranelift 已经做了。IR 层为 JIT 做这些是重复劳动,IR 层优化对 JIT 至多省一点编译时间。

由此的具体推论:
1. **首要目标 = 减少 interp 要 dispatch 的指令条数**(每条指令 = 一次解释开销)。copy-prop 消冗余 `Copy`、DCE 删死指令、const-fold 折叠常量,都直接砍 dispatch 次数。
2. **指令形态选择偏向 interp 执行快的形态**(合并、专用指令减少每条的解释成本),即使该形态对 JIT 无所谓。
3. **不为 JIT 牺牲 interp**。若某优化让 IR 更适合 Cranelift 但增加了 interp 的 dispatch,不做 —— 那类优化归 JIT 自己的 lowering 层。

### 准则 2：运行时优化必须控制内存与时间开销；分层升级后旧层内存要能清理

**任何运行时优化(尤其 JIT 分层)都要为它多占的内存和多花的时间负责。**

具体约束:
1. **分层升级后,旧层的指令/代码内存要可回收**。一个函数从 interp tier 升级到 JIT tier 后,若其 interp IR / 旧 JIT 代码不再需要,**其内存必须能被释放,不能无限累积多份表示**。分层是「同一函数多种表示并存」,内存管理是分层的第一等公民,不是事后补丁。
2. **优化本身的时间/内存开销要有度**:
   - 编译期 pass 不能拖垮编译(pass 复杂度要与收益匹配;先测收益再投)。
   - 运行时分析(加载期/JIT 期)不能拖垮加载与执行;能编译期算好的静态分析就别留到运行时反复算(见 [self-hosting](../compiler/self-hosting.md) 的 REGT 先例:reg_types 编译期算好,运行时只消费)。
3. **分层策略要权衡「升级成本 vs 收益」**:只有热函数值得升级(升级有编译+内存成本);冷函数留在 interp。分层决策要有明确的升级触发条件与降级/清理路径。
4. **回收要池化,避免频繁向 OS 申请/归还内存**。分层升级/回收不得退化成 malloc/mmap 抖动 —— 回收的内存进 **free-list / arena 复用**(下次加载/升级重用),而非回收即还 OS、再要再申请。解释器和 JIT 共用执行状态持有的寄存器池。JIT code 页、IR blocks 回收同理:按块池化复用,批量申请,减少系统调用次数。

---

## 两层的职责边界

| 优化 | 层 | interp 收益 | JIT 收益 | 备注 |
|------|----|:---:|:---:|------|
| 常量折叠 / DCE / copy-prop / CSE | **编译期 IR 层** | **大(唯一来源)** | 小(Cranelift 已做) | 遵准则 1:为 interp 做 |
| 循环 / 支配 / 不变量分析 | 编译期 IR 层(或伴随 zbc 的元数据) | 快路缓存 | hoist 决策 | 单一真相,两引擎共用 |
| 纯表达式的循环不变量外提 | **编译期 IR 层** | 减少循环内分发 | 减少待编译指令 | 见下文 LICM |
| 原生 GVN / LICM / const-fold | **JIT 原生层(Cranelift)** | — | 自动 | 针对原生表示继续优化 |
| 分层升级 / 代码缓存 / 内存回收 | **运行时** | — | — | 遵准则 2:内存可清理 |

---

## 机制 / 实现

**位置**：`src/compiler/z42c.optimization/src/`。
`Pipeline` 管理开关、执行顺序与行表更新，`Analysis` 计算寄存器、逃逸和循环信息，`Transform` 实施改写。
循环分配复用在改写前调用 `Verification/LoopReuseSafety.z42` 判断对象和数组能否安全复用。
优化包只依赖 IR 模型 `z42.package`，
由 `z42c.emission` 的 `IrGen.Generate` 在出 IR 后调用。挂
`IrGen.Generate` 末尾。

> **逃逸分析栈上分配（`Opt.StackAlloc=64`）**：不逃逸的
> `ObjNew`/`ArrayNew`/`ArrayNewLit` 改到帧局部 arena 分配、绕过 GC。分析算法（CFG-free 规则表引擎）、
> 运行时 per-context arena、诊断防线详见 [逃逸分析与栈上分配](escape-analysis.md)。

> **对象标量替换**（`Opt.StackAlloc` 和 `Opt.CopyProp`）先检查已证明可以栈分配的本地对象。
> `IrObjectScalars` 只接受简单非泛型类，排除自定义基类、静态字段、类特性及类型初始化器。构造函数必须按声明顺序把参数直接写入至多 16 个整数字段，且没有其他操作。
> 入口块的分配可供后续分支读取，其他分配只在本块向后查找。字段读取的总数必须覆盖对象的全部用途，包括终结子在内。构造参数寄存器必须稳定。全部检查通过才删除分配，把读取改写为构造实参的复制。写入、传出或返回对象都会保留它。
>
> **字段写后读取消除**（同时开启 `Opt.StackAlloc` 和 `Opt.CopyProp`）在逃逸分析后执行。只处理入口块中已获准栈分配的非泛型对象。
> 在同一块中，`IrFieldForward` 从字段写入向后查找，允许跨越无副作用且不会抛异常的计算。下一次访问读同一字段且源寄存器未变时，将读取替换为源值复制。若下一次访问直接覆盖同一字段，删除第一次写入，保留两次赋值的求值过程。
> 字段必须由本地类直接声明，类型是与读写寄存器匹配的 `int` 或 `long`。类有自定义基类、构造函数缺少逃逸摘要、对象逃逸或两次访问间存在调用、取址或其他内存访问时停止。
>
> **小数组标量替换**。对可在栈上分配的原语标量数组字面量（`ArrayNewLit`）与定长零初始化数组（`new T[N]`，`ArrayNew`），`IrArrayScalars` 在同一块中最多检查后续 48 条指令，为至多 16 个元素记录当前值（未写先读的 `new T[N]` 槽位按元素类型合成零常量）。每个常量下标读取捕获当时的元素，后续写入不会改变已有读取。若出现动态或越界下标、不稳定的读源或未知用途，保留整组操作。
>
> **局部分配点去虚化**（`Opt.Devirt`）在生成实例调用时检查当前基本块末尾的八条指令。
> `EmitContext.FreshTarget` 只追踪接收者的复制和不改写该寄存器的整数常量，直到匹配到本包非泛型引用类的 `obj_new`。
> 属性访问按访问器键解析，接口调用按完整接口槽匹配实现的注册键，并校验实现确实由该类声明。
> 后续块中尚未解析的封闭接口槽会在整个函数生成后再检查一次。`IrReceiverOrigins` 追踪任意基本块中的对象分配和引用复制。通常要求寄存器只有一次定义，取址也算潜在写入。
> 多条分支可以合并接收者类型，前提是所有定义都能解析到同一非泛型具体类。`IrDefinitionCoverage` 从入口沿未经过定义的路径遍历，任何一条能直接到达使用点的路径都会阻止合并。派生类仍需通过接口槽和实现声明校验。
> 合并点只证明类型。调用时仍然传入实际路径选中的对象，类型不同或任一来源未知时保留虚调用。
> 每次复制和最终调用都要验证来源。块内的定义必须早于使用，跨块的定义必须支配使用块。入口块天然支配后续块，其他跨块查询按需构建并复用 `IrLoopUtil` 的支配信息。
> 例如循环体内的接口局部变量可以沿复制链找到循环前分配的对象。存在绕过复制的分支，或按块顺序扫描时尚未找到来源，就保留虚调用。
> 这样循环回边上来源不明的赋值会阻止直呼，修改对象字段仍可保留接收者的确切类型。跨块分析跳过异常处理、异步和结构体返回函数。
> 未命中、泛型方法、开放槽和需要隐藏返回槽的接口调用均保留原派发路径。
> `CallPlan.Instance` 统一构造实例调用。直呼把接收者放在首位，虚调用单独存放接收者，隐藏返回槽都在参数末尾。
>
> **私有实例调用**：本地类中通过显式或隐式 `this` 调用本类声明的非虚私有方法时，直接绑定声明类的实现。
> 派生类的同名私有方法不能覆盖该目标。此规则在关闭优化时同样生效，接口槽、虚方法和桥接调用仍沿用各自的派发路径。

> **基于 sealed 的去虚化（`Opt.Devirt=2048`）**：receiver 静态类型是
> 本地非泛型 **sealed 类** → 目标编译期唯一 → `CallEmitter._emitCall` **emit 时就地**把 `VCallInstr`
> 降级为直接 `CallInstr`（天然在 `IrInline` 前，解锁 virtual 方法内联；`VCall` inline pass 吃不进）。
> 目标解析不确定即回落 VCall。机制与 v1 边界详见 [sealed 修饰符 · 去虚化](https://z42-lang.github.io/z42/reference/language/sealed.html)。
> ⚠️ **「永不 miscall」依赖精确的校验判据**：校验「目标确为已发射函数」用的 `Deps.Statics`
> **含裸名别名**（`DependencyIndex` 给 `Name$N$T` 这类 mangle 名额外注册 `Cls.Name` / `ns.Cls.Name`），
> 若命中别名后拿**那个键本身**当直呼目标名 ⇒ 会发出一条指向不存在函数名的 Call（如 `typeof(int).GetType()`
> 在 `--opt-all` 下报 `undefined function \`Std.Type.GetType\``）。故判据是「entry 的真名与构造出的 fq 逐字相同」。教训：**「校验过了」要问清那个谓词回答的是哪个问题** ——
> 「这个键在表里吗」与「有一个真叫这个名字的函数吗」在有别名的表上不是同一件事。
> 注：这是**唯一的 emit 时优化**（其余在 `IrOptPipeline` post-emit）——因去虚化需 receiver 的**静态类型**，
> 而 lowering 后的 IR `VCall` 已不携带该信息。

> **按方法控制内联与优化：`[MethodImpl(MethodImplOptions.AggressiveInlining | NoInlining | NoOptimization)]`**（取 C# 同名写法）。
> `HandlerRegistry.MethodImplFlags` 把它烘进 `IrFunction.MethodFlags`（`IrMethodImpl`，zbc `method_flags`
> bit4 / bit5 / bit7；`NoInlining | AggressiveInlining` 互斥报 `E0918`），本包各 pass 按位消费：**AggressiveInlining** = 放宽单 callee 指令上限（24 → 96）与调用方内联预算（256 → 512）；**NoInlining** = 调用方把它当黑盒——`IrInline` 不内联、
> `IrPureFunctionTable` 与 `IrEscapeSummary` 不给它出摘要（调用不被 CSE / LICM 消掉、实参保守标逃逸）；
> **NoOptimization** = 它自己的体原样保留——`IrFunctionPasses.Run`、`IrEscapeAnalysis`、`IrLoopAllocReuse` 都跳过它，
> `IrInline` 也不往里内联。JIT 目前没有跨函数内联、也不消除调用，没有要跳过的东西；将来做其一时须读这些标志位。
> **典型用户**是 `Std.GC.KeepAlive` 与 harness 计时壳的逐次消费（纯 z42，不需要 native；
> 原 `BenchHelpers.blackBox` 已删除）。
>
> **无染色异步挂起屏障（`IrSuspendLiveness` / `IrNoSuspendTable` / `$InferredAsync`）**：顺序调用统一透明挂起，仅 `Task` 汇合发射 `__await_task`；可挂起函数在 SIGS `Attrs` 带 `$InferredAsync` 哨兵——`IrInline`、`IrFieldForward` 与 `IrPureFunctionTable` 排除可挂起函数，避免跨挂起点折叠或破坏帧状态恢复；`IrNoSuspendTable`（融合本模块不动点与导入包的 `ImportedStaticNoSuspend`）判定调用指令是否可能挂起，跨潜在挂起点存活的分配禁止 `StackAlloc`，含潜在挂起或 `__await_task` 的循环禁止 `IrLoopAllocReuse`，`IrLicm` 与 `_passCse` 不跨挂起屏障外提或复用可变状态。

解释器直接记录挂起指令的位置。JIT 在真正挂起时遍历该函数已有的挂起活跃性表，用内建调用借用的非空实参数组地址识别指令，同时核对操作名和目标寄存器。相同寄存器编号可在不同指令中复用。调用栈记录的前序调用位置仍用于异常定位，恢复则从实际挂起指令的下一条开始。若无法定位所属帧或指令，运行时回收尚未交给调度器的等待链并报告内部错误。


**OptSet：可独立开关的具名优化集**：`Opt` 位集 `ConstFold=1/CopyProp=2/
Dce=4/Inline=8/Cse=16/Licm=32/StackAlloc=64/LoopAllocReuse=128/ReadonlyLoad=256/PureCall=512/DeadBranch=1024/Devirt=2048/CompactRegs=4096/LoopRotate=8192/All=16383`。`IrOptPipeline.Run(m, optSet)` 逐 pass `if Opt.Has(optSet, X)` 门控（Devirt 例外：emit 时门控）——用户自助
勾选任意子集（**非**「高档含低档」的单调档位）。profile 默认：**debug=None**（`-O0`，忠实可调试）、
**release=All**（发布最高优化）；解析优先级 CLI（`--opt`/`--no-opt`）> toml `[optimize]` > profile。
**独立性硬约束（D2）**：每个 pass 单独开启都必须正确——允许「增效依赖」（inline 后 dce 删得更多），
**禁止「正确性依赖」**（任何 pass 不得假设别的 pass 先跑过才不出错）。落地检查 = 每 pass 各自重算
reads/defs + 单测逐 pass 单独开跑 golden。**顺序**只影响效果不影响正确性：inline 靠前（产更多下游
机会）、清理类（const-fold/copy-prop/dce）靠后。

> **dump / golden 路径特例**：`IrDump.BuildModuleD`（`dump ir` / `emit-zbc`、golden .zbc regen 与单文件基准）用 `IrDump.EmitZbcDefaultOpt()`（`Opt.All` 去掉内联、逃逸分析等跨函数 pass；`--opt-all` 开全集）；`IrDump._buildF`（`DumpFunc`/`DumpZbcHex` 单测）另减去 `Opt.LoopRotate` 以保持单函数文本断言的原始块标签稳定。内联行为由真实 release 自建（D7）+ `DumpFuncOpt(src,key,optSet)` 专项单测覆盖。

**读/写计数**（`IrRegCounts.Reads` / `Defs`，各 pass 唯一实现）：一趟扫全函数，`reads[reg]`（每指令读操作数 + 每块终结子读）、`defs[reg]`（每指令定义寄存器）。**枚举来源 = z42.package 的统一操作数接口**
（`IrInstr.DefReg / ReadCount / ReadAt`、`IrTerminator.ReadReg`）——每条指令自己回答操作数，
`IrOptInfo` 不逐 opcode 镜像 `ZbcWriter._regtInstr`（REGT 收集同走该接口），新增指令实现接口即被所有 pass 正确计入。参数寄存器 seed 为 live-out（out/ref 参数最终值由调用方读，函数内看不到）。

**函数内分析的有效范围**。控制流边或块编号变化后，需要重建 CFG、支配关系和循环信息。
读写计数按当前 IR 计算，写计数还包含 `LoadLocalAddrInstr` 对槽位的潜在写入。下表列出各阶段可能改变的内容。

| 阶段 | 控制流 | 指令和寄存器 |
|---|---|---|
| inline | 按展开后的函数分析 | 替换调用、引入指令和寄存器，重算读写 |
| copy-prop、CSE、temp-DCE | 保留边 | 删除指令或替换操作数，读写计数都可能变化 |
| const-fold | 保留边 | 折叠结果保留目标，但读操作数可能变化 |
| dead-branch | 改写分支、删除块 | 终结子读和被删除块的读写失效 |
| LICM | 保留边 | 移动原指令，全函数计数不变，定义所在块可能变化 |
| escape | 保留边 | 标记分配，并将符合条件的短整数数组替换成标量读取 |
| loop-alloc-reuse | 保留边 | 移动分配，可能引入构造器调用及新的目标寄存器 |
| loop-rotate | 改写 pre-header 分支、下沉循环头、合并单前驱块 | 克隆纯条件到新鲜寄存器并重排基本块，后续分析须重扫 |

`IrLicm.Run` 在首个具有干净 pre-header 的循环中建立全函数写计数，供该次调用的其余循环复用。
循环体内存在可能挂起或调用指令时，仅禁止 `ReadonlyLoad` 与 `PureCall` 外提；纯指令（`IsPure`）与循环头首条不变数组长度读取（`IsArrayLength`）只依赖不可变值或帧寄存器，跨挂起恢复后仍恒定，照常外提（从而也为含调用/虚调用的 `for (int i = 0; i < arr.Length; i++)` 循环解锁 `IrLoopRotate` 与线性块合并）。
每个循环仍根据当前指令位置重算 `defInLoop`。若外提改为复制、删除或改写定义，复用前须使写计数失效。
返回后不保留分析结果，循环分配复用阶段按需重建 CFG。

**pass 1 const-fold** 由 `IrConstFold` 先收集 `ConstI64`，再前向折叠并登记新常量，
因此 `1 + 2` 折为 3 后可继续参与 `3 + 3`。常规登记要求目标寄存器为非参数且在全函数中只有一次定义。
参数有调用方提供的入口值，取地址也会增加潜在写入计数。折叠单条指令只依赖操作数，登记结果才需要检查目标是否稳定。

对有重复定义的函数，`IrJoinConstants` 从入口沿可执行边传播常量。每个寄存器从待定变为常量或非常量。已知布尔条件只激活选中的边，条件变为非常量时补上另一条边。值变化只通知已到达的使用块。
同一寄存器的可达定义必须给出相同的值，支持 I32、I64、布尔值、同类型复制和现有折叠规则可计算的二元表达式。非 SSA 寄存器按整个函数合流，发生冲突后保守地放弃该寄存器。
从入口沿控制流图查找未赋值就能到达的读取，每条路径遇到首次赋值就停止。任一路径能绕过赋值、发生取址或包含未知写入时均放弃传播。
这项分析跳过异常表和挂起函数。已知比较折叠为布尔值后，`IrDeadBranch` 负责裁剪不可达路径。

`IrOptInfo.TryConstFold` 先处理位级恒等转换，再按二元运算的类型选择规则。

- 两个操作数均为整数时，双常量比较可折为布尔值。算术和位运算还要求结果类型为整数。
  同一个 `AddInstr` 可用于拼接字符串，`s + 0` 必须保留末尾的数字。浮点数 `x % 1` 可有非零小数部分，
  `NaN * 0` 仍为 NaN。
- 双常量求值保留无符号比较、除余和右移语义。只编码非负整数字面量，遇到除零、带符号最小值除以 −1
  或移位量超出 0 到 63 时放弃求值。
- 单常量恒等式按常量所在位置处理。`x + 0`、`0 + x`、`x - 0` 等可改成复制，`0 - x` 要保留减法。
  `x * 0`、`x & 0`、`x % 1` 可改为常量 0。后续 temp-DCE 只删除纯指令，保留操作数求值中的副作用。

单测见 `codegen_tests.z42`、`constant_table_tests.z42` 和 `opt_pipeline_tests.z42`，运行用例见
`src/tests/optimization/integer_fold_types.z42`。

每个模块按优化位集构造一次 `IIrFunctionPass` 序列。每个函数独享一个 `IrAnalysisManager`。指令改写调用 `InstructionsChanged` 清空读写计数，改写边或删除块调用 `GraphChanged`，同时清空 CFG 和遍历顺序。活跃区间按需重算。后续模块级变换独立建立分析，不能沿用函数级快照。

测试可用 `IrOptPipeline.RunChecked` 检查输入、内联结果、每个函数级阶段及最终输出。它检查块标签唯一性、跳转目标、终结符、操作数范围、异常表和局部变量槽。允许非 SSA 多次赋值，也允许压缩前用 `MaxReg` 本身作为目标。生产入口 `Run` 默认关闭检查。

**pass 顺序（`IrFunctionPasses`）**：先跑 **copy-prop**（消除局部初始化与内联留下的拷贝，把常量与规范寄存器直接暴露给下游），再依次跑 **const-fold**（若代数恒等式产出新 `CopyInstr` 则就地补跑一次 copy-prop）、**dead-branch**（若实际折叠或删块，再做一次轻量 copy-prop / const-fold 收口）、**LICM**、**CSE**，最后 **temp-DCE**。
`IrOptPipeline._simplify` 统一首轮和死分支消除后的简化顺序。实现分布在包内的 `IrCopyProp`、`IrConstFold`、`IrCse` 与 `IrTempDce`。读写计数只在各自的变换内使用，删块之后重新计算。即使未启用复制传播，常量折叠仍独立执行。

声明常量和默认参数在绑定阶段由 `ConstEval` 求值。求值器与表达式绑定共享整数字面量的定宽规则，
并用 `TypeFacts.ArithmeticResult` 计算每一步的类型。常量引用按声明类型参与下一次运算。

在 IR 优化阶段，`IrOptInfo` 先把 `I32` 算术结果绕回到有符号 32 位，再判断能否用非负字面量表示。
负结果保留原运算。恒等式替换为复制时必须保证原值的高位已符合目标类型。
局部公共子表达式的键包含结果类型，避免在复制传播后把操作数相同的 `int` 和 `long` 运算合并。

**pass copy-prop**：两相：
- **① producer-retarget**：SSA-lite lowering 系统性 emit `t = expr; copy local, t`（每个命名局部赋值一条 Copy）。
  相邻 producer→copy 且 t 单赋值(defs==1)单读(reads==1，那唯一读即本 Copy)、t≠local 时,把 producer 的 Dst
  retarget 成 local、删 Copy → `local = expr`。interp 每个赋值少一次 dispatch（热路收益大头）。
- **② use-site 级联传播（improve-copy-prop-cascade）**：producer-retarget 只吃**相邻**模式，`dst = copy src`
  中 src 无 producer 可 retarget（如 src 是形参 / 非相邻）时留存。级联相：对**单赋值** `dst = copy src`
  （dst 非形参、`defs[dst]==1`；src **稳定**=单赋值 temp `defs==1` / 从不重写形参 `defs==0`）建 `dst→src` 映射
  （**链式解析**到最终稳定 src），用 `IrOptInfo.ReplaceReads`（通用「按 remap 改写一条指令/终结子读操作数」，
  经接口 `SetReadAt` / `SetReadReg`）把**全函数** dst 使用点改写为 src、再删这些已死的 copy。
  安全：src 稳定 ⇒ 其值在 dst 每个使用点相同（IR 有效=def 支配 use；src 单赋值故值恒定）。`ReplaceReads` 同为 CSE 复用。

来源链解析复用已得终点，并把沿途映射登记为相同来源；解析时间为 O(R+C)（R 为寄存器槽数、C 为合格 copy 映射数），结果仍保留终点的 `TypedReg` 类型。稳定来源的有向环违反定义支配使用的前提；有界遍历检测到这种异常输入时，本次 use-site 传播不改写或删除 copy。

**pass CSE（公共子表达式消除，`Opt.Cse`；跑在 copy-prop / const-fold / dead-branch / licm 之后）**：分两层：
- **块内稳定值编号（Layer 1）**：对单赋值常量（`ConstI64` / `ConstBool`，按值与目标类型键化）、数组长度、readonly 字段读、纯调用与纯计算 op（arith/cmp/位/一元/convert）建 key，同块同 key 复现即复用首个结果并改写跨块使用点。
- **单前驱扩展基本块（EBB）CSE（Layer 2）**：沿唯一前驱边（`predCount[B]==1 && uniquePred[B]==P && P!=B`）向下继承轻量值表（覆盖非单赋值循环变量与原语/字符串 `ArrayGet`，排除 `LoadLocalAddr` 取址槽与 `struct`/`Ref` 数组；`ExcCount>0` 时将每个异常处理器入口块 `CatchLabel` 标记为多前驱以强制刷新表，防止跨受保护区隐式跳转复用旧值）。遇寄存器覆写即 kill 依赖项，遇非只读指令（白名单外的一切指令，含 `ArraySet`/`FieldSet`/`Call*`/`LoadElemAddr`）即 kill 全部 `ArrayGet` 项，遇挂起屏障清表；仅当重复单赋值定义的使用全部落在当前块内且命中寄存器后续未被覆写才删指令，多赋值纯计算目标改写为 `CopyInstr`（保写副作用、消除重复算术）。
- 开启 `CopyProp` 时，EBB 消重可直接记录跨块的寄存器替换，遍历结束后统一改写使用点。仅处理同类型、未取址、单定义的非参数临时寄存器，不重复计算读写计数。多定义写入仍然保留。
> **安全边界**：① Layer 1 操作数须稳定（`defs==1` 或未重写形参）；Layer 2 允许非单赋值操作数，但严格受单前驱继承 + 异常入口隔离 + 逐指令 kill + 块内局部使用判定约束。② `Div`/`Rem` 可入——首个在前，若 trap 则控制流到不了第二个，否则同值。
> ③ Layer 2 `ArrayGet` 仅限不可变原语与字符串（`I8..Str`），排除按值拷贝的 `struct[]`；任意写内存或调用即清空内存值表。④ 常量与 `convert` key 均含目标类型标签（同值不同目标类型不可复用）。

**pass 2c LICM（循环不变量外提，`Opt.Licm`；跑在 const-fold 后、cse 前）**：把自然循环体内**纯 + 循环不变**的
计算提到循环 pre-header（每进循环只算一次），interp 收益大头（循环主导运行时）。机制（`IrLicm.z42`）：
⓪ **异常表感知 CFG（`ExcCount>0`）**：无异常表函数沿用 `IrLoopUtil.BuildCfg`；有异常表（`try/catch/finally`）的函数通过 `IrLoopUtil.BuildCfgWithExceptions` 将 `[TryStart, TryEnd) -> CatchLabel` 异常隐式边一并纳入前驱表与支配关系，并限制只外提严格无异常无副作用的 `IsPure` 不变量（不外提 `ReadonlyLoad` / `PureCall` / `ArrayLength`），既保护异常处理器可达性与抛异常顺序，又为带 `using` / `try-finally` 的循环消除纯不变量重复计算。
前驱表按源块下标升序构造，建表时间与空间均为 O(N+E)，循环体和 preheader 查询复用同一份表。块标签解析在 ≥128 块时建立字符串索引（重复标签保留首个块，缺失目标仍为 -1），后继解析平均为 O(N+E)；小函数保留直接扫描，避免索引分配成本。

支配查询统一走 `IrLoopUtil.DomHas(cfg, b, x)`。少于 128 块时保留位图不动点算法。更大的图从入口按逆后序迭代求直接支配节点，再迭代遍历支配树，用每块的先序半开区间判断支配关系。两次遍历复用显式栈，支配分析的额外空间为 O(N)，查询为 O(1)。不可达块的前驱全不可达，旧算法中该块的支配集始终为全集。新区间算法保留此语义：不可达的 b 对任何 x 都返回真，而不可达的 x 不支配任何可达的 b。

① CFG（各块终结子取后继 Br→1/BrCond→2/Ret·Throw→0，直接反转得 CSR 前驱邻接表，同一源块的重复后继只登记一次）；② **支配**（迭代数据流
`dom[b] = {b} ∪ (∩ dom[preds])`，entry=Blocks[0]）；③ **回边**（边 b→h 且 h 支配 b）→ 自然循环，body =
h + 从 latch 反向可达（不过 h）（**并**同 header 所有回边体，多 latch 才完整）；④ **pre-header 保守判定**：
h 的**唯一**循环外前驱 `ph` 且 `ph` 终结子 = `br h` → 干净 pre-header，否则**跳过该循环**（不做 CFG 手术造
pre-header）。

⑤ **按依赖顺序判断不变量**。普通外提只考虑纯指令，结果必须是全函数单赋值的非参数寄存器。
形参在入口已有值，即使只有一条显式赋值，也不能在循环执行零次时提前覆盖它。
分析先标记循环头支配域内的定义（含退出块）和所有被取址的槽位。
逐条遍历指令的实际读操作数，若有未解析、越界或仍标记为可能变化的输入，就保留原指令。
这一步按读操作数数量检查，无需为每条指令分配和扫描全函数寄存器计数表。

⑥ **按相同顺序移动指令**。一旦选中一条指令，就把其结果标记为后续指令可用的不变量。
例如 `(a * b + c) * i` 中，若参数 `a`、`b`、`c` 不变，乘法和加法可以依次移到循环前，
依赖迭代变量 `i` 的最后一次乘法仍在循环内。收集时保持块和指令的遍历顺序，
将原指令追加到 pre-header 终结子之前，保留源码行标注。
若存在跳向较早块的非回边，按逆后序访问，确保支配块中的定义先于使用。`IrAnalysisManager` 按函数缓存 CFG、遍历顺序和读写计数，并为活跃区间分析提供同一 CFG 接口。外提只移动指令，可继续复用计数。删改指令后清空计数，重写控制流后重新创建分析对象。

⑦ **归纳变量与强度削减**。`IrInduction` 检查从零开始、单位步长、以 `i < N` 结束的 I32 循环。若 `i` 除比较和更新外只用于 `i * k`，乘积只被下一条指令读取，且正整数常量上界和步长没有其他使用者，可直接按 `k` 递增并与 `N * k` 比较。要求最后一次递增也不溢出，跳过可能挂起、退出后还读取原下标或存在额外写入的循环。

旋转后的数组循环由 JIT 单独判断能否消除边界检查。除了单块循环，还接受连续的条件块、两条分支和公共回边块组成的菱形。两臂只能从条件块进入，必须在回边块合流。整个区域共用入口的数组布局检查，只有公共回边块可以更新下标，更新后的访问继续检查边界。I32 的最后一次更新可能溢出时进入带检查的原循环。

静态数组的 `Length` 有独立的外提条件。发射器在内存 IR 的 `FieldGetInstr` 上保留数组类型信息，普通对象的同名字段不参与。只有循环头第一条指令读取稳定数组、目标单赋值且循环满足上述控制流与挂起限制时，才把读取移到唯一外部前驱的无条件跳转之前。即使循环体执行零次也要计算条件，因此保留首次空引用异常的顺序。接收者在循环支配域内重新赋值或被取址时，保留原始读取。

> **⚠️ 支配域判不变（关键正确性）**：判「操作数是否循环内定义」**必须用 header 支配域**（`dom[b*n+h]`）而**非**
> 「latch 反向可达的自然循环体」——后者**排除**了循环内的**异常/多出口退出块**（`throw` 块无后继、到不了 latch），
> 而这些块仍受 header 支配。若用反向可达体，退出块里定义的寄存器会被漏判为「循环外」→ 误提到 pre-header →
> 运行期 `undefined register`（`TopoOrder` 嵌套循环+throw 即触发）。所有真循环块都受 header 支配 ⊆ 支配域，
> 故用支配域**保守安全**（至多少提循环外后继块的定义，绝不误提）。外提**源**仍用自然循环体（只移真循环内指令）。
> **安全边界**：普通计算仅提 **IsPure** 指令（白名单排除 Div/Rem 除零陷阱、FieldGet/ArrayGet NPE·越界、Call*/*Set 副作用）
> → 提到「可能零迭代」的 pre-header 也安全（纯值、不触发陷阱/副作用）。单赋值 temp（`defsGlobal==1`，经 `IrRegCounts.DefsCap`
> 计入 `LoadLocalAddrInstr` 取址槽位与 `IrExcEntry.CatchReg`；且被取址槽位同步标入 `defInLoop`，防环内初始化或读取址局部的表达式被误提）+
> pre-header 支配循环 → 提前定义仍支配所有使用点，正确。处理序（回边按块序）确定 → 不动点收敛。

**pass 2e 循环内分配 hoist + 对象/数组复用（`Opt.LoopAllocReuse=128`；模块级，跑在 escape 之后）**：
把循环体内**每迭代 `new` 的临时对象/数组**——若**迭代内可复用**——hoist 到 pre-header **只分配一次** + 循环体
**重初始化**，消除 escape-栈分配的**帧 arena 累积**（量测：循环体 stack-alloc 从 1.01× 提到接近 per-call）+ 把
堆分配的 N 次 malloc+GC 降到 1 次。复用 `IrLoopUtil`（LICM 抽出的 CFG/支配/自然循环/干净 pre-header 机件）。
机制（`IrLoopAllocReuse.z42`）：
建 CFG 之前先扫描当前函数的指令。只有找到带 `StackAlloc` 标记的 `ObjNew`、`ArrayNew` 或 `ArrayNewLit` 才继续分析。该标记只是必要条件，单独运行此 pass 时也以当前 IR 为准。
- **资格 5 条**（任一不足即跳过，安全兜底）：**C1** `StackAlloc==true`（逃逸分析已证不逃逸函数；对象另含
  「ctor 不泄漏 this」，可复用 ⟹ 不逃逸，故 C1 必要且直接复用已有结果）；**C2 迭代内局部**——alloc 的 dst
  （单赋值 temp）的**前向 copy 闭包**不含任何**多赋值 reg（defs>1）**，否则对象引用被循环携带（`head=new Node(i,head)`
  / `prev=p`），复用会让携带别名看到改写 → miscompile；**C3 形状固定**——`ArrayNew.Size` 不在循环体内定义，`ArrayNewLit` 元素数固定且 `≤ 64`；**C4 重初始化完整**——对象 = ctor **单基本块且对 this 无条件写全
  本类每一个实例字段**，基类只能是隐式 `Std.Object`。类描述缺失时禁止复用。每个字段首次读取前必须已写入，
  写全前若复制或传出 `this`，也保守拒绝复用。否则，构造器内的 `this.Hits = this.Hits + 1` 会读到上一轮的值，
  五次新建对象的计数总和就会从 5 变成 15。`ArrayNew` 要求常量下标**读前写全**（单块线性扫：ArraySet
  常量下标入已写集、ArrayGet 常量下标要求已写、动态下标/其它读 → 失败），而 `ArrayNewLit` 自带全元素初始值列表，展开为逐项 `ArraySet` 后天然写全每个槽位；**C5** 干净 pre-header 的自然循环。
- **变换（无格式 bump、无新指令）**：**对象** `%r = ObjNew(Cls, ctor, [args])` → pre-header 追加 `%r = ObjNew(Cls, ctor="", [])`
  （**空 ctor 名哨兵 = 裸分配**，走运行时 `obj_new` 的 `outcome=None` 路径：`func_index.get("")` 皆 None → 跳过
  ctor、只分配），循环体原址 → `Call ctor(%r, [args])`（静态调 ctor，`this=%r` 前置——运行时 obj_new 内部本就
  `exec_function(ctor,[obj,...args])`；dummy dst 防覆写 `%r`，bump `MaxReg`）；**定长数组** 整条 `ArrayNew` 移到 pre-header；**数组字面量** `ArrayNewLit` 在 pre-header 追加等长常量 `ArrayNew`，并在原址展开为逐元素的 `ArraySet` 重初始化。保留 `StackAlloc` 标 → arena 只分配一次、帧退出释放。
- **正确性（SSA 支配）**：dst 单赋值、定义支配所有使用点 → 变换后 ctor-Call/元素写仍在原址（支配所有读）→ 每迭代
  「先重初始化再读」，跨迭代无脏值。**主门 = `--no-opt loop-alloc-reuse` 开/关逐字节对拍**（e2e golden）；
  纯编译期变换，无运行时开关/断言（运行时拿到的已是变换后 IR）。IR dump 用
  `Opt.All - Opt.Inline - Opt.StackAlloc - Opt.LoopAllocReuse` 隔离（golden 稳定）。
> **仍保守未覆盖**：嵌套循环只 hoist 到内层 pre-header
> （处理序决定，仍正确、收益略逊全外提）；`ArrayNew` 动态下标 / 变长 Size / 多块使用。与 scope/回边 arena 复位互补。

**pass 2f readonly 字段读优化（`Opt.ReadonlyLoad=256`；piggyback CSE + LICM，`ReadonlyLoad` 单独门控）**：
`readonly` 字段构造后不变（类型检查强制：仅声明类实例 ctor 内经 `this` 或字段初始化器可赋值，否则 `E0415`），给
优化器一个可信契约——`FieldGet` 从「不可 CSE/LICM」（`IsPure` 因 NPE/可变排除）解禁为可消重/可外提。
- **信息通路（无 zbc 格式 bump）**：`FieldGetInstr.Readonly` 是内存标志，emit 时由 `ExprEmitter` 从
  `FieldSymbol.IsReadonly` 填充；跨包字段经 TYPE 字段类型后缀中的 `$Readonly` 标记在 `TsigReconcile` / `ImportedSymbolLoader` 恢复 `IsReadonly`，序列化的 `field_get` 指令字节不变。
- **块内 CSE**（`IrOptInfo.CseKey` 的 `fget|<objId>|<field>` 分支）：同一稳定接收者上对同一 readonly 字段的重复
  `field_get` ⇒ 同值 ⇒ 复用首个。**失效**：函数内该字段有任何 `field_set`（即 ctor 内多次写）时跳过其 readonly
  CSE（`_collectWrittenFields`，保守正确——普通方法无 readonly 写 → 全消重）。
- **LICM 外提**（`IrLicm._isHoistableReadonlyFget`）：要求接收者寄存器在循环内不变且该字段在循环内无 `field_set`，并满足以下三项非空 / 零次迭代等价证明之一以杜绝零迭代 NPE 时机漂移：① 实例方法中的 `this`（`reg0` 恒非空）；② 接收者在支配 pre-header 的基本块中由 `ObjNew` 分配或已被 `FieldGet` / `FieldSet` / `VCall` 解引用；③ 读取位于循环头首个出口分支前的必执行纯前缀中（即使循环零次迭代也必然求值）。
- **正确性主门**：`src/tests/optimization/readonly_field_hoist.z42`（开/关输出必须一致）。**实测 interp ~1.87×**
  （热循环每迭代 3 次 `this.x` 读被外提+消重到 ~0；bench `readonly_field_bench.z42`）。

**pass 2g 纯函数调用优化（`Opt.PureCall=512`；piggyback CSE + LICM，`PureCall` 单独门控）**：
`IsPure` 白名单把**任何 `Call` 判为不纯** → 用户函数调用永不进 CSE/LICM。**自动推断**同模块函数纯度并跨包导出具体非虚函数摘要
（`IrPureFunctionTable`），解禁纯调用的消重/外提。**无用户标注**（`pure` 关键字 Deferred）。
- **纯度推断（模块不动点 + 跨包摘要）**：`IrPureFunctionTable.Compute(m, extPure, extSpec)` 对标 `IrEscapeSummary`，方向相反——**乐观全纯 →
  发现副作用降级 → 单调收缩收敛**（递归纯函数因乐观初值自然判纯；StrMap 无 Remove → 每轮重建）；启用 `PureCall` 的包构建通过 `ComputeAndStamp` 在具体非虚函数的 SIGS `Attrs` 上标记 `$PureIr` 与 `$SpeculatableIr`，消费包经 `ImportedStaticPure` / `ImportedStaticSpeculatable` 注入外部已证集合。
  收敛对象是函数名字集合：某份函数体未通过但同名的另一份仍通过时，不代表名字被移除。由于集合单调收缩，比较重建前后的元素个数即可判断稳定。
  小模块和短依赖链保留扫描。至少 256 个函数、四轮后名字集仍收缩且非空时，先确认短尾是否已稳定；只有后续两次候选检查仍未收敛，才按需构建本次 `Compute` 的反向调用图：记录每个函数体是否仍有效、每个名字还有多少活跃候选；非纯名字只在最后一个候选失效时移除，再通知调用者。每个函数体最多失效一次，重复调用边不重复扣减候选数。没有非纯来源的递归环保持纯；缺失且未在 `extPure` 登记的 callee、无体和 `NoInlining` 仍不提供纯摘要。图不跨 `Compute` 保留。 图节点编号复用不再写入的候选名字表的哈希槽位；图存活期间原表不能扩容或写入，需要移除名字时构建新的结果表。
  `pure(f)` ⟺ f 每条指令是「`IsPure` 白名单内」或「对本模块/跨包已证纯函数的 `CallInstr`」或「**readonly 字段读**
  （`FieldGetInstr.Readonly`，**复用 readonly 标志**——`int scale(C c,int k){return k*c.f;}` 读
  readonly `c.f` 即纯）」，**且无块以 `throw` 终结**。其余（写字段/静态/数组、读非 readonly 字段·静态·数组、
  **分配**、`Div/Rem`、IO、`VCall`/动态派发、调非纯）→ 非纯。未带 `$PureIr` 的外部函数或无体桩 → 保守非纯。
- **纯度定义为何这么窄**：CSE/LICM 假设「同参同结果」——读可变外部状态会破坏它，故排除非 readonly 字段/数组读；
  **分配排除**因 CSE 消重会改对象身份（`==`/GC）；**no-throw** 因 LICM 提到可能零迭代 pre-header，会抛的
  「纯」函数提前执行 = 异常时机漂移。
- **「纯」不等于「可投机执行」**：「无 `throw` 终结子」挡不住所有异常——readonly
  字段读的接收者（形参）可能是 null ⇒ NPE；乐观初值还会把含死循环的函数判纯 ⇒ 投机调用挂死。CSE 不受影响
  （同一处第二次调用，第一次抛/不返回就到不了），LICM 受影响（循环零迭代时原程序根本不调用）。故 LICM 另用
  `PureTable.IsSpeculatable`：纯 ∧ **不含 `FieldGet`** ∧ **块图无环** ∧ **不递归** ∧ 只调本模块或 `extSpec` 中已证可投机的函数。用**最小**不动点
  （从空集往上长：callee 全在集中才入集）⇒ 直接 / 互相递归的函数永远入不了集（正确性优先）。代价：`fib` 这类递归纯函数不外提；CSE 消重不受影响。
  不动点计算期间函数体和纯函数集合不变，因此按函数位置惰性缓存「无字段读且 CFG 无环」的局部判据，避免等待 callee 时反复扫描函数体和分配遍历数组。缓存仅存在于本次计算；再次 `Compute` 时重算。小模块沿用扫描；至少 64 个函数且两轮扫描后仍有进展时，按需建立反向调用图：按函数体统计尚未入集的直接调用次数，名字入集后沿反向边递减等待计数，归零的函数体发布其名字。每个名字只发布一次，每条等待边只消费一次；重复调用边分别计数，重复函数名由任一合格函数体发布即可。没有来源的 callee 不能解锁，递归环仍不能自行入集。图与缓存均不跨 `Compute` 复用。两类不动点分别按需传播：纯度最大不动点由非纯来源向调用者移除名字，可投机最小不动点由可投机叶子向调用者增加名字；二者的递归边界不同。图传播每条边只处理一次，不将其等同于整个编译流程线性化。
  门：`src/tests/optimization/pure_call_no_speculation.z42`（`opt_all`）。
- **CSE**（`IrOptInfo.CseKey` 的 `call|Func|argIds` 分支）：同 callee + 全 args 稳定的纯调用消重（纯 = 不依赖
  可变状态 → **无需失效表**，比 readonly 简单）。**LICM**（`IrLicm._isHoistablePureCall`）：全 args 循环不变的
  **可投机**（见上）的纯调用提到 pre-header。
- **与 inline 的分工**：小函数被 `Inline` 抢先消化（展开成算术，常规 CSE/LICM 处理）；pure-call 的价值在
  **非内联或跨包函数**（大 / **递归** / 跨 `.zpkg` 辅助函数）。**正确性主门** `src/tests/optimization/pure_call_hoist.z42`（开/关一致）。

**pass 2h 常量条件死分支消除与短路跳线（`Opt.DeadBranch=1024`；跑在 const-fold 后、licm/cse 前）**：
喂料来自 [`const` 编译期常量](https://z42-lang.github.io/z42/reference/language/const.html)替换（`const bool` 引用 → `ConstBoolInstr`）、const-fold（常量比较 → `ConstBoolInstr`）与 `&&`/`||` 短路求值。分步迭代：
- **① 常量条件折叠**：块终结子 `br.cond(cond, T, F)` 且 `cond` 由**单赋值** `ConstBoolInstr` 产出 → 折成无条件
  `br(命中分支)`。**始终安全**（条件跳转→无条件跳转，不移块）；折掉的 `cond` 读消失，其 `ConstBool`
  producer 由后续 temp-DCE 清。
- **② 短路跳线、空跳板块直连、单前驱合并与移块（仅 `ExcCount==0`）**：
  - 若两个后继块各自只装入一个相反的布尔常量并立即返回该值，则直接返回条件或其取反。只省略未取址、单定义的非参数临时量写入。若两臂写同一槽后跳往同一汇合点，则用 `copy` 或 `not` 保留写入。两种形式都保留条件求值和短路路径，原块由可达性分析清理。回归见 `src/tests/optimization/boolean_result.z42`。
  - 对空块 `M`（`br.cond %c, T, F` 且全函数仅 `M` 读 `%c`），无条件跳到 `M` 且尾指令为 `%c = const.bool val` 的前驱 `P` 直接改跳 `T/F`；仅当 `M` 其余所有前驱均无条件重定义 `%c` 时删去 `P` 的 `const.bool`（避免误删 `while (flag)` 跨循环初始化写）。
  - 空跳板块 `E`（`br T`）直连目标 `T`（若 `T` 含回边则保留来自 `br.cond` 的空块，避免破坏 `IrLicm`/`IrLoopAllocReuse` 的干净 pre-header），并折叠 `br.cond c, X, X → br X`。
  - 从 entry(block0) 可达性 BFS 移除不可达块，并将唯一前驱无条件跳转的直线块 `A → B` 合并，暴露单前驱 EBB 给下游 `IrCse` 与 `IrLoopRotate`。
- **⚠️ CFG 铁律**：z42 IR 的终结子 CFG 不含异常隐式边（try→catch/finally）——故 `ExcCount>0`
  的函数**只折不移、不跳线、不合并**（贸然改块会破坏 handler 可达性 → miscompile）。移块
  安全性：有效 IR 里 def 支配 use → 可达块引用的寄存器其定义块必可达，移不可达块不产生悬垂读。
- **正确性主门** `src/tests/optimization/const_dead_branch.z42`（开/关行为一致——死分支本就不该执行）。

**pass 3 temp-DCE**：删「IsPure 白名单内(不抛/不调用户码/不写内存/不分配) + Dst 全函数零读 + 非参数」的死指令。
Div/Rem(除零陷阱)、FieldGet/ArrayGet(NPE/越界)、Call*/*Set 等不在白名单 → 保留。

**pass 0 函数内联（`IrInline`，`Opt.Inline`；跑在清理 pass 之前，并由 `IrInline.RunPackage` 在整包装配期执行跨 CU 写时复制内联）**：逐 caller 展开合格直接调用点。

- **资格（D4，`_eligibleCallee`）**：① 直接 `CallInstr`（不展开虚调用目标）；② 同模块或同包无歧义跨 CU 按名解析到 callee；
  ③ 非递归（`callee.Name ≠ caller.Name`）；④ 各块以返回、无条件分支或条件分支结束；
  ⑤ 无异常表 / 无 varargs / 实参数 == `IrOptInfo.FixedParamCount(callee)`（精确物理 arity，含值类型返回方法的末尾隐藏 `sret` 槽）；⑥ curated 体（见下）；
  ⑦ `instrCount ≤ 24`（标注 `[MethodImpl(MethodImplOptions.AggressiveInlining)]` 时放宽至 `96`）**或**同模块单调用点（恒内联）；⑧ per-caller 预算 `INLINE_CALLER_BUDGET=256`（`AggressiveInlining` 放宽至 `512`）；⑨ 带取址实参的调用仅当经 `IrInlineRef` 判定全部地址实参均为同块前置、单定义单使用且目标槽互不别名、类型匹配的 `LoadLocalAddrInstr` 时放行，否则保守跳过。
  首次遇到超限候选时，`InlineCallees` 统计直接调用点。单块替换在提交块时批量扣除，多块拆分在每次替换后扣除。
  同时启用 `CopyProp` 时，在多块内联拆分前先传播同块内的单读二元操作数快照。
  例如 `sum += F(a)` 可以在续延块直接读取未改写的 `sum`。源寄存器被取址或在使用前被重写时保留快照。
  普通模块内调用只有一种例外。包装函数将每个 `int` 或 `long` 形参至少转发一次并直接返回结果时，允许将这条调用复制到调用者。
  例如 `Reverse(a, b)` 可以转发到 `Subtract(b, a)`。调用者先按原顺序求值，内联器只调整已求值的寄存器顺序，并按来源位置核对参数类型。
  `Add(x, x)` 可重复读取同一个实参寄存器，即使调用者传入有副作用的表达式也只求值一次。
  还允许在调用前定义一个与目标形参类型一致的整数常量，例如 `Add(x, 1)`。漏传、转换或计算参数时保留原调用。
  目标必须是同模块中符合指令白名单的单块叶函数。提交替换时同时增加目标调用计数，目标上的 `NoInlining` 仍然生效。
  `IrInlineForward` 还会合成至多四层只转发寄存器的包装调用，每层成本为一次调用加实参数，累计成本受单个候选和调用者剩余预算约束。整条链必须到达可验证的叶函数，递归、取址、挂起屏障、禁止内联的中间函数和超预算路径均保留原调用。
  单块扫描没有发现合格的多块目标时跳过第二轮扫描。
- **curated 指令集**：内联通过统一操作数接口 `Clone` + `SetDefReg` / `SetReadAt` 克隆并重命名寄存器，`IsInlinable` 只表达「哪些指令内联安全」的**策略**。允许集合覆盖：const*（i32/i64/f64/bool/char/str/null）/ copy / 算术（add/sub/mul/div/rem）/ 比较（eq/ne/lt/le/gt/ge）/ 位·一元（bit_and/or/xor/shl/shr/not/neg/bit_not/convert）/ 对象与具体值类型操作（field_get/field_set 及不含 `$mta:`/`$cta:` 型参标记的 `struct_alloc`/`struct_copy`/`struct_fget_prim`/`struct_fset_prim`）/ 数组操作（array_get/array_set/array_len）/ 字符串操作（str_concat/to_str）/ 目标不含 `$mta:` 或 `$cta:` 型参标记的 `is_instance` 与 `as_cast`。共享泛型体中的方法级或类级型参仍由原激活解析。其他指令（包括堆分配和普通调用）会阻止整个函数内联。
- **整包装配期跨 CU 写时复制内联（`IrInline.RunPackage`）**：多文件包在 `PackageCompile._assembleZpkg` 中对无歧义跨 CU 直接调用执行写时复制内联——仅在实际发生跨 CU 内联时深克隆目标 `IrFunction` 与浅克隆目标 `IrModule`，把来自被调模块的 `ConstStrInstr` 字符串池条目驻留重映射到调用方模块池，并对修改函数重跑 `IrFunctionPasses`、`IrCompactRegs` 与 `IrLineTable.RebuildFunc`。文件级增量缓存（`IncrementalCacheWriter`）始终持久化未混入跨 CU 体的原始 `cms[i].Module`，保证增量命中与全量重编产出逐字节一致的 `.zpkg`。
- **字符串包装函数**：接收者为 `IrType.Str` 时，允许函数体保留无参虚调用 `get_Length` 或对包外 `Std.String` 的 `get_Length`、`get_ByteLength`、`IndexOfAnyAscii` 直接调用。仅接受参数数量匹配且不带方法类型实参的调用。内联只移除包装函数这一层，保留字符串操作的分派、异常和执行顺序。同模块/同包同名函数不走这条例外。
- **展开（D5）**：`offset = caller.MaxReg`（fresh reg 区，> 所有 caller reg → 无碰撞）；callee reg `r` → caller
  reg `r+offset`。① **形参绑定**：`ref` 形参（`IrInlineRef` 已消去同块 `load_local_addr`）直映射到调用方局部槽位，并强制同调用点所有非 `ref` 逻辑形参在入口拷贝快照以保留读写别名（如 `AddSelf(ref a, a)`）语义；**只读**形参及末尾 `sret` 槽 → body 中直接**代入调用方
  实参寄存器**、不 emit copy；**被写**形参
  → `copy (p+offset), arg[p]` 材料化到可写 fresh reg（body remap 到 `p+offset`）。免去每形参一条 `copy`
  给 interp 增回的 per-arg dispatch，且让常量实参的内联算术直接被 const-fold 折叠（`Add(2,3)`→`const 5`）；
  ② body：单块每条 curated 指令克隆 + 按重映射（`ref`→目标槽 / 只读形参→实参 / 其余→`+offset`）；
  ③ `Ret` 有值 → `copy call.Dst, remap(retReg)`（绑返回值；只读形参直返时 remap 即实参），void / `sret` → 无；④ `CallInstr`
  被上述序列原地取代；⑤ **reg_types 同步扩**（`callee.RegTypes[r] → caller.RegTypes[r+offset]`，否则内联后 typed
  指令 / JIT i64 特化失效）；⑥ **稳定序**（按 block/instr idx 顺扫 + 声明序 remap 确定）→ 输出确定（自举不动点前提）。

**调用目标查找**：函数数不少于 128 的模块在首次查找时建立名字到位置的索引；小模块保留线性扫描，没有调用候选的模块不分配索引。倒序登记保留首个同名声明的优先级，缺失名字仍视为不可解析。内联过程中名字和函数位置不变，但函数体会更新，因此索引只保存位置，每次资格判断仍读取当前函数体；会被变换改变的调用点数和资格结论不缓存。

- **传导内联（emergent）**：按声明序逐 caller 就地改写，先定义的 callee 若在其自身处理时被内联成 curated
  直线体，随后的 caller 会看到并可再内联它 → 沿声明序向后自然传导。对声明序确定、每函数处理一次 + 预算
  → 终止有界。
- **自举字节不动点（D7）**：内联纯优化、**不新增语法 / 不改 zbc·zpkg 格式** → 不触发 bootstrap-seed 两阶段。
  稳态 gen1==gen2（确定性稳定序）。self-host byte-identical 是 opt-in soak（非默认 GREEN gate）+ pair-gen
  兜底 → 不阻塞发布链。
- **多块 callee**：放宽「单块」限制——含控制流（if/loop → `br`/`br.cond` + 多 `Ret`）的
  多块 curated callee 也可内联。资格：**每块**终结子 ∈ {Ret,Br,BrCond}（Throw 不可）+ 全 curated 指令 + 总
  指令数门。展开分两 Phase：**A** 单块 callee 就地 splice（原路径）；**B** 多块 callee **split+insert**——拆 caller
  块为 `head`（前半 + 被写形参 copy + `br entry`）与 `cont`（后半 + 原终结子），中间插 callee 各块（唯一
  relabel `__il<ctr>_`、指令 clone+remap、`Br`/`BrCond` 目标 relabel、每 `Ret` → 绑返回值 + `br cont`）。
  被写形参 copy 放 head（只执行一次 → loop 安全）；只读形参直代入实参。唯一标签前缀按处理序递增 → 确定
  → 自举不动点收敛。
- **仍保守（后续 spec 放宽）**：跨包函数体内联、单态 `VCall` 内联、含异常表 callee 或数组元素/对象字段 `ref` 调用点内联。
- **只读实参直代入**：callee 只读形参（body 从不写它）→ body 中直接代入调用方**实参
  寄存器**、不 emit `copy`；被写形参才 `copy` 材料化。免去每形参一条 copy 给 interp 增回的 per-arg dispatch，
  且让常量实参的内联算术直接被 const-fold 折叠（`Add(2,3)`→`const 5`）。只读性由**过程内分析**（`_writtenParams`
  扫 callee body）判定——callee body 全可见时无需注解。

> **语言侧使能优化**：`readonly` / 不可变注解在**分析够不到**处解锁更多优化——
> ① **`readonly` 字段** → 字段 load 提升 / CSE：**同模块与跨 zpkg 导入字段均已实现**（pass 2f `Opt.ReadonlyLoad`，经 TYPE `$Readonly` 字段标记传递）；② **`in`/`readonly` 参数** → **跨包内联**：callee body 不可见时由**签名**携带「不写」保证（展望）；
> ③ **不可变局部（`let`/`val`）** → 更强 copy/const 传播 + 无别名推理（展望）。②③ 属 lang 变更、phase-gated，届时独立 spec。

**正确性边界**：只碰单赋值 temp（命名局部重赋值需 def-use，留后）；单趟不级联（保守）。一个寄存器值 escape
函数的途径 = 返回 / out·ref 参数 / 有副作用指令读，三者齐全 DCE 才安全（out_var 回归即漏 out 参数 live-out）。

> **⚠️ 跨子系统坑（runtime）**：编译期删指令会改变「哪些寄存器被指令引用」。JIT 的 `max_reg`（给 frame.regs
> 定尺寸）若只从指令流反推 dst，会漏掉异常表 catch_reg → copy-prop 删掉最后引用该 reg 的指令后 JIT 帧越界 panic
> （interp 因 frame.set 自动扩容免疫）。故 `translate.rs` 的 max_reg 补扫 catch_reg 并折入 func.max_reg。
> **教训：任何从指令流反推寄存器集的运行时分析，遇到 IR 优化都可能暴露不完整 —— 以编译器权威 reg 数/显式表为准。**

> **行号表随指令流重排（`IrLineTable`）**：DBUG 行表条目按 `(blockIdx, instrIdx)` 定位源码行，运行期取
> 「不越过当前位置的最后一条」。优化挪动指令下标（DCE 删指令、DeadBranch 移块、LICM 外提、内联展开），
> 条目却停在原处 ⇒ release 构建的栈回溯报错行（死代码消除挪走 throw 之前的几条指令，throw 就落进上一行的
> 区间）。`IrOptPipeline.Run` 首尾各一趟：入口 `Annotate` 让每条指令记下自己所在的条目（`IrInstr.LineRef`），
> pass 搬动指令对象时标注跟着走；出口 `Rebuild` 按最终指令序重扫回写。
> **新增 pass 的两条规矩**：搬动、删除既有指令对象不用管行表；**新造或替换指令**必须给 `LineRef`——替换某条
> 指令的继承被替换者（const-fold、循环内分配复用），展开另一个函数体的归调用点（`IrInline`：栈回溯报调用行，
> 与不内联时调用方那一帧一致）。回写的条目数没有「不超过原条目数」的上界（外提让同一条目在 pre-header 与
> 循环体各落一次），原表里落在空位置上的条目（语句没发出指令）会消失。无体 / 无行表 /
> `[MethodImpl(NoOptimization)]` 的函数跳过；`Opt.None` 不进这套机制，debug 构建的行表逐字节不变。
> **正确性主门** `src/tests/optimization/stack_trace_lines.z42`（`--opt-all` 下栈回溯行号与未优化时一致）+
> `z42c.emission/tests/codegen/line_table_tests.z42`。

> 待办：分层升级触发条件与旧表示回收路径（准则 2 运行时面）。

### z42c 寄存器模型对优化的影响（关键前提）

- **表达式临时寄存器单赋值**(每个 temp 全新 `Alloc`,不复用)→ const-fold / temp-DCE / copy-prop **几乎不需分析即可做**。
- **命名局部变量重赋值**(`x = x+2` 经 `CopyInstr` 拷回同一寄存器,"SSA-lite")→ 局部变量的 DCE/const-prop 需 def-use 分析,较重,留后。
- 因此**低垂果实排序**:先啃单赋值 temp 上的优化(易、interp 直接受益),局部变量的重分析留后阶段。

### 循环条件旋转与单前驱链合并

`loop-rotate`（`IrLoopRotate`，`Opt.LoopRotate=8192`）排在 `licm` 与 `loop-alloc-reuse` 之后、`compact-regs` 与行表重建之前。前序外提步骤依赖 `ph` 以无条件 `br h` 终结的干净 pre-header，同时把数组 `.Length` 与循环不变量移出 `h`，使 `h` 只剩纯比较指令。

对 `ExcCount==0`、未标注 `NoOptimization` 的函数，若自然循环头 `h > 0` 拥有干净 pre-header `ph`、所有循环内回边前驱均以无条件 `br h` 终结（排除已底测的 `do-while`）、`h` 以 `br.cond` 终结且恰有一支留在循环内（`body != h`），并且 `h` 内指令数不超过上限、全部 `IsPure`、定义仅在 `h` 内后续位置被读取的非形参非调试局部单赋值临时寄存器，则：
1. 将 `h` 的纯条件指令克隆到 `ph` 末尾（分配新鲜寄存器并扩展 `RegTypes`/`MaxReg`，保留 `LineRef`），把 `ph` 终结子改写为与 `h` 同目标的 `br.cond`（守住零迭代语义）；
2. 将 `h` 下沉到该自然循环最后一个基本块之后，保证 `h -> body` 成为向后回边（`bodyIdx < hIdx`），保留解释器与 JIT 在回边上的安全点及 OSR 触发；
3. 对可达块上的单前驱无条件跳转链（`A` 终结于 `br B`、`B > 0`、`B != A` 且可达前驱数为 1）做线性合并，使单块 `while`/`for`/`foreach` 收敛为单个底测自循环基本块，消除每轮迭代的无条件跳转。

### 定长小循环展开

`IrBlockCoalesce` 合并直线块后，`IrSmallLoop` 在同一 `LoopRotate` 开关下寻找单块自回边。入口和回边必须用同一 32 位计数器与上界做小于比较，两个失败分支指向同一出口。入口常量、全函数写计数和唯一前驱共同证明从零开始、步长为一、执行 2 到 4 次。取址可能增加写计数，证明不成立时保留循环。

每个函数最多展开一处，最多生成 16 条纯整数运算。保留最后一次自增和每条克隆指令的行号。异常表、可挂起函数、调用和可能抛异常的循环体不参与展开。移除回边后重新合并直线块，原 CFG 不再使用。

### 最终寄存器布局

`compact-regs` 在所有增删指令的变换结束后、重建行表前执行。它保留参数前缀和隐藏的结构体返回槽，标记定义、读取、终结符、异常接收槽和调试局部变量，按原编号顺序压紧寄存器。取址、捕获和跨挂起值仍使用各自独立的槽。此步骤保持指令位置不变。类型表、异常表和局部变量表与操作数使用同一映射。

当参数和指令结果合计超过解释器栈内帧容量（24 个槽）时，`IrIntegerTemps` 会检查能否复用临时槽。它处理单定义整数常量、二元运算、取负与按位取反，允许条件分支、跳转与返回。先为独立槽位编号，再将复用者映射到对应槽位，因此寄存器编号可以与定义顺序不同。含异常表、挂起或隐藏返回槽的函数跳过复用。调试局部变量保留独立槽位，其余临时值仍可复用。

`IrTempLiveness` 记录每个值的最后一次读取，包括终结指令。跨块读取要求定义支配使用点。分析从使用块逆向遍历前驱直到定义块，把生存区间延长至途经的每个前驱出口。循环回边由此保留下一轮还要读取的值。
遇到先读后定义、重复定义或需要拆分区间的控制流时，整个函数只压紧编号。第二次扫描让类型相同、区间严格不重叠的运算结果共享最多三个槽。

参数和布尔条件保留独立槽位。常量也保留独立槽位，以便解释器把单定义的常量折叠成立即数。

Release 默认开启。可用 `--no-opt compact-regs` 对照。未开启优化的 Debug 构建以及标注 `NoOptimization` 的函数保留原布局。

## 关联文档
- 自举与 REGT 先例(编译期算好、运行时消费的模式):[self-hosting](../compiler/self-hosting.md)
- JIT 惰性逐函数编译:[jit-lazy-compile](jit.md)
