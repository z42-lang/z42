# JIT 分层与 OSR

> **代码** `src/runtime/src/components/bindings/state.rs` · `src/runtime/src/components/bindings/run/exec_support.rs` · `src/runtime/crates/z42-jit/src/translate/`
>
> **相关** [惰性逐函数 JIT](jit.md) · [引擎内分层的后续设计](tiered-execution.md)

调用阈值识别反复被调用的函数。循环回边计数识别调用少、单次执行时间长的函数，达到阈值后尝试 OSR（on-stack replacement）。

## 调用阈值与负缓存

调用未达阈值时继续解释执行，减少一次性函数的编译时间和代码页开销。

**机制**（`components/bindings/state.rs`）：
- **调用计数**：`JitSlot.calls`（lock-free `fetch_add`，零 per-call 堆分配），入口函数与惰性函数同一套。
- **三态槽**：`entry` 已填 = Compiled；`state == Rejected` = 不可编 / 编译失败的负缓存；其余 = Untried。
  Rejected 一次判定后缓存 → **不可编函数不再每次调用重扫 `jit_unsupported_reason`**（整函数指令走一遍），
  编译失败的函数也不会每次调用重编。
- **阈值**：`Z42_JIT_THRESHOLD` 默认为 2，最小值为 1。由调用计数触发的路径在第 N 次调用时尝试编译。

**各调用点接入阈值**：阈值需要调用点的 `None`-臂能健壮 interp 任意冷 callee。
- **`jit_call`（静态/自由）**：按 id 取到被调函数，冷 / 不可编时直接从调用方寄存器填 interp 帧解释执行，直接 tiered。
  id 依次来自：烘焙常量（翻译时站点 token 已绑定）→ 站点 `method_tokens` 单元（之后由任一后端绑定）→
  按名绑定（`interp::bind_callee`：解析、签名判定、写回 token；只有这里解码名字）。包级 / 类型初始化屏障
  用被调函数自己的名字（`FnEntry.func`），热路径不做 `from_utf8`。
- **`jit_vcall`/`jit_call_indirect`/`jit_obj_new`（方法/闭包/构造）**：把**所有**冷函数→`None`
  要求这三者的兜底健壮。各自如下：
  - `jit_vcall`：vtable 路径 `None`-臂本已健壮 interp（receiver+args）→ PIC + vtable 两 resolve site 切
    > `jit_vcall` 与 interp `vcall` 的**目标解析**合一为 `exec/ops/vcall.rs`（接收者阶梯 / 候选名 / PIC 安装），两侧只剩调用侧。PIC 载荷就是 JIT 槽位 id（`FnId`），惰性目标同样进 PIC：命中 → `resolve_fn_by_id_tiered(id)`，冷 / 不可编 → `fn_of(id)` 取函数直接 interp（不重新解析，每次调用只计一次数）；慢路径的 `Local { func, id }` 同理，无 id → interp `func`。
    `resolve_fn_by_id_tiered`。
    - **primitive 接收者也进 IC（镜像 interp）**：
      IC 快路径的 `recv_type` 对 object 取 `TypeDesc.id`、对 primitive（string/int/…）取
      `value_synthetic_type_id` 的合成 `PRIM_TYPE_*`；primitive 慢路径解析成功后按合成 id 安装 PIC
      （载荷是 `FnId`，惰性目标同样安装）。否则 primitive 接收者**每次**调用都走 `primitive_class_name` 慢路径的
      候选名分配，例如 string-key `Dictionary` 的 `GetHashCode` 和 `Equals`。Boxed / `Null` 返回 `None` 落慢路径，
      与 interp 一致。
  - `jit_call_indirect`：`None`-臂走 interp（env 前置 + args）。
  - `jit_obj_new`：类与 ctor 的解析与 interp 共用 `exec/ops/obj_new.rs`，站点缓存（烘焙进代码的
    `ObjNewSite` 指针）命中即得描述符与 ctor 的 `FnId`。已编译 → 原生（`this` 进 reg 0、实参直接从调用方寄存器取）；
    冷 / 不可编 / 无 id 的 `None`-臂按 `&Function` 走 interp 跑 ctor（原地改 `this`），不能静默跳过 ctor（字段未初始化）。
  三态负缓存两路径通用。

**验证**：`Z42_JIT_PROFILE=1` 下，冷静态函数不出现在编译列表、热函数出现（阈值为 N 时，调用不足 N 次的
冷函数留 interp；调试可 `Z42_JIT_THRESHOLD=1` 强制首调即编）；`test e2e --mode jit` 全绿（输出与 interp 逐字节一致）。

### 对照调用阈值和循环回边

用同一份字节码、每个阈值一个新进程，先固定回边阈值。以下命令使用仓库内的种子 SDK，测当前源码时换成同一次构建的编译器、运行时和标准库。

```bash
mkdir -p artifacts
.z42/bin/z42c --emit-zbc src/benches/scenarios/31_jit_call_threshold.z42 artifacts/threshold.zbc
for n in 1 2 4 8; do
  .z42/bin/z42vm --mode jit --set jit-threshold="$n" --set osr-threshold=10000 \
    artifacts/threshold.zbc Bench.JitCallThreshold.Main -- profile
done
```

校验和应为 `1601360`。首段 `burst_ns` 中，`Seed`、`Twice`、`Four` 各调用 1、2、4 次，
`Identity<int>` 和 `Identity<long>` 各调用 4 次。对照这两个实例，能看出阈值按实例还是按源函数累计。
后两段各调 8 次 `Hot`，每次循环 10 万轮，分别记录预热和预热后时间。进程启动和入口函数编译需另测墙钟时间。

另外一轮在 VM 参数中加 `--set jit-profile=true --stats=json`，分别观察 `lazy-compile` 和 `osr-compile`。
同一函数可能先编译 OSR 入口，再编译普通入口。`jit_methods_compiled` 包含两者的成功编译次数，
`jit_compile_us_total` 只累加普通入口成功编译的时间。编译日志本身不能证明 OSR 交接成功，也不提供机器码字节数。

### 阈值对惰性函数同样生效

惰性加载包的函数与入口模块函数共用一张 `slots` 表、同一个计数器和阈值：从 JIT 调用（`jit_call` /
`jit_vcall`）和从解释器调用（`try_native_static_call` / `try_native_method_call`，见下节）都计数，到阈值
编译。静态初始化器已并入每类型的类型初始化器、按首次使用触发，跑一次即止，阈值 2 下不会被编译。

## 混合模式：interp 帧回跳 JIT

若 interp 的 `Call`/`VCall` 永远留 interp（不回跳 JIT），会出现「冷子树粘滞」：一个冷函数（走 interp）
调用的所有子函数——**即便已编译为原生**——也全在 interp 跑。混合模式打破它:**interp 的调用分发也路由到
已编译的原生码**。

**结构**：interp 帧经 `VmContext::tier()` 读取中立 TierApi，静态/虚/闭包调用向其传入借用参数视图。TierBackend 的 JIT 实现选择原来的 tiered/peek 路径并构造自己的 JitFrame；interp 不认识 JitRuntime。没有已安装 tier 时继续解释执行。

**分发 hook**（`interp/ops/exec_call.rs::try_native_static_call` / `try_native_indirect_call` /
`exec_vcall.rs::try_native_method_call`）：解析出 callee 的 JIT id（`Call` 的 token；VCall 的 PIC 载荷或解析结果里的
`FnId`；`CallIndirect` 是 `FuncRef` / 闭包值里创建时绑定的 `FnId`，闭包的 env 作 reg 0）后，若 VM 装了 JIT
且 `resolve_fn_by_id_tiered(id)` 返回已编译 entry → 建 `JitFrame`
（`JitFrame::prepare`）并调用原生代码，转换返回结果；否则(冷/不可编)
返回 None → 原样走 interp。这一步也计数：从解释器调的函数（入口与惰性一样）照样到阈值升层。GC 统一帧链类型无关（interp `Frame` 与 `JitFrame` 都暴露 `regs`），
push/pop_frame 复制即安全。

混合入口与原生调用共用寄存器池的参数检查。源寄存器不存在时，混合入口返回执行错误，不进入原生代码。原生调用通过致命错误标记和待处理异常槽退出，跳过托管 catch。

> **`Ref(Stack)` 边界不变量（必须）**：路由前若 **arg 或 receiver 寄存器持有 `Ref(Stack)`**（out/ref
> 参数地址，由 `LoadLocalAddr` 产出）→ **不路由，留 interp**。原生码把每个寄存器都当普通值处理，把栈地址
> marshal 进去会让它被当成 I64 参与算术（症状：`type mismatch in arithmetic: Ref(Stack{..}) vs I64`）。
> `jit_call` 从不触发此路径——JIT 调用者不可能持有 `Ref`（用 `LoadLocalAddr` 的函数本身不可翻译）；
> 混合模式是**唯一**的 interp→native 边界，故这条守卫只在此处需要。这是边界不变量（"栈地址不进原生码"），
> 非兼容补丁。

### 集中拦截 backstop（保证「已编译函数永不被 interp 执行」）

上面的 per-site hook（`try_native_static_call` / `try_native_indirect_call` / `try_native_method_call`）只覆盖
interp 的**静态 Call、`CallIndirect` 与 IC 虚 VCall 热路径**。「interp 会执行函数体」的入口里还有多条绕过它们、直接经 `exec_function`
跑函数体：**构造函数**（`exec_object`）、**`ToString` 派发**
（`exec/ops/stringify.rs`）、**非 IC / vtable / base-fallback 的虚调用路径**、**跨包静态调用**、以及最隐蔽的
**builtin 回调**（传给 stdlib 原生方法的比较器/谓词，被调够多次编译后又经 `exec_function` 解释执行）。

只靠逐点补全，「已编译函数永不被 interp 执行」这条前提**不成立**——任何新增调用点都可能重开缺口。
解法是**单一 choke point**：三个入口变体（`exec_function` / `exec_function_from_regs` /
`exec_function_from_receiver_regs`）都汇到 `exec_function_body`。故在 `exec_function` 入口经注册 TierApi 执行
`try_native_exec`（JIT 内部 `id_of_func` → `peek_fn_by_id`，已编译即建 `JitFrame::new` 调原生、marshal 成
`ExecOutcome`；只看不计数，计数归各主调用点），**一拦对所有路径成立**。
两 `_from_regs` 变体只被已 hook 的热路径以**冷 callee** 调用（compiled 的先被 per-site hook 拦走），故
backstop 完备。同样带 `Ref(Stack)` 守卫（arg 为 Ref → 不路由）。

- **代价**：每次经 `exec_function` 进入函数体多一次地址比较 / `FnId` 读和一次槽读，不哈希。
- **分工**：per-site hook = 热路径快车道；`exec_function` backstop = 其余全部路径 +
  不变量保证。二者对同一调用互斥（hook 命中即 return，不到 `exec_function`），无重复执行。

## OSR / 循环回边分层

> 代码：`interp/run/exec_support.rs`（`try_osr`）与 `interp/frame/mod.rs`（`Frame.back_edge_count`）、
> `z42-jit/src/translate/mod.rs`（`osr_entry`）、`z42-jit/src/compiler.rs`（`compile_fn_osr`）、
> `components/bindings/runtime/frame.rs`（`from_interp_regs`）、`components/bindings/state.rs`（`resolve_osr_entry`）。

### 为什么 z42 做 OSR 特别简单

两个既有性质直接使能：
1. **寄存器在 `frame.regs`（内存），非 SSA**：JIT 原生码逐指令 load/store `frame.regs[i]`
   （`translate.rs` 缓存 `regs_base = frame.regs.as_mut_ptr()`）。故从循环头 block K 进入时，
   block `0..K` 计算的中间值**已在 `frame.regs` 内存里**（解释器写的），原生码直接读——无需把
   SSA 值重建。
2. **interp 与 JIT 寄存器模型同构**：都是 `Vec<Value>` 按 IR reg 号索引、同一 `Value` 类型。状态
   交接就是 `JitFrame::from_interp_regs(&interp.regs, max_reg)` 一次拷贝。帧里寄存器之外没有别的
   值状态（闭包恒堆分配，帧内没有闭包 env arena），所以这次拷贝就是全部交接。

### 机制

```mermaid
flowchart TD
    A[interp exec 循环<br/>Terminator::Br/BrCond] --> B{target ≤ block_idx?<br/>向后跳转=回边}
    B -- 否(前向) --> A
    B -- 是 --> C[check_safepoint<br/>frame.back_edge_count += 1]
    C --> D{count == osr_threshold?<br/>恰好一次}
    D -- 否 --> E[block_idx = target; 继续解释]
    D -- 是 --> F[resolve_osr_entry&#40;id, target&#41;<br/>编译/复用 OSR 变体]
    F -- None&#40;不可翻译&#41; --> E
    F -- Some&#40;entry&#41; --> G[JitFrame::from_interp_regs&#40;frame.regs&#41;<br/>push_frame → native → pop_frame]
    G --> H[marshal ExecOutcome<br/>return 出 exec_function_body]
```

- **回边计数**：per-activation（`Frame.back_edge_count`，每次调用归零）——语义正好是「这次执行的
  循环够热就升级」；per-function 累加会误触发「多次调用、每次循环几下」的函数（那是 call-count 的活）。
  复用已有的 `target <= block_idx` 回边检测点（原本给 GC safepoint 用），前向跳转零开销。
- **OSR 编译**（`translate_function(osr_entry: Some(K))`）：新建一个专用入口 cranelift block，跑
  正常 prologue（safepoint + `regs_base` + 数组指针 / 字段守卫 hoist——都是需支配全函数的 SSA 值），然后
  `jump cl_blocks[K]`。block `0..K` 变不可达，`seal_all_blocks` 时被 DCE。**非 OSR 路径（`None`）
  字节不变**——专用入口块只在 `Some` 时创建。
- **跳过 prologue 的正确性**：带 `ref` 形参的帧（`Frame.ref_writebacks` 非空）**不 OSR**——解释器在
  出口跑 `run_ref_writebacks` 把形参终值写回调用方，OSR 原生帧直接返回会越过它，调用方就看到调用前的旧值。
  其余帧无入口 ref copy-in、无出口 copy-out 要补；safepoint 刚在回边点查过。golden：`osr/ref_param_writeback`。
- **缓存**：`JitRuntime.osr_entries: Mutex<HashMap<(id, K), FnEntry>>`——按 `(JIT id, 循环头 K)`
  键（一函数两循环可在不同 K OSR）。入口函数与惰性函数都能 OSR（id 由 `id_of_func` 取得）。OSR 是稀有事件，用普通 Mutex（非热路径 lock-free 槽表）够。
- **v1 简化**：交接时解释器自身的 VmFrame 仍在栈上，OSR 原生帧再 push 一个——GC 双扫（interp regs
  是 OSR regs 的克隆，同一批 heap 引用，保守正确）；崩溃 trace 该函数出现两次（仅美观）。

### 三条分层线的分工

| 机制 | 管什么 |
|------|--------|
| call-count 阈值 | 「被调够多次」的函数升级；冷/一次性函数留 interp |
| 混合模式 + backstop | 冷 interp 调用者路由到已编译的热 callee |
| **OSR（本节）** | **「被调少但循环热」的函数就地升级——call-count 够不到的一类** |

三者合起来：分层真正按「热度 = 实际执行工作量」决策，不多编一个、不漏编一个。

`Z42_OSR_THRESHOLD` 默认为 10000，最小值为 1。验证状态交接时可用 `Z42_OSR_THRESHOLD=1` 触发尽可能多的 OSR 路径，并将输出与解释器对照。
