# JIT 分层与 OSR

> **代码** `src/runtime/crates/z42-jit/src/runtime/state.rs` · `src/runtime/crates/z42-interp/src/exec/mod.rs` · `src/runtime/crates/z42-jit/src/translate/`
>
> **相关** [惰性逐函数 JIT](jit.md) · [引擎内分层的后续设计](tiered-execution.md)

调用阈值识别反复被调用的函数。循环回边计数识别调用少、单次执行时间长的函数，达到阈值后尝试 OSR（on-stack replacement）。

## 调用阈值与负缓存

调用未达阈值时继续解释执行，减少一次性函数的编译时间和代码页开销。

**机制**（`crates/z42-jit/src/runtime/state.rs`）：
- **调用计数**：`JitSlot.count`（lock-free `fetch_add`，零 per-call 堆分配），入口函数与惰性函数同一套。
- **三态槽**：`entry` 已填 = Compiled；`state == Rejected` = 不可编 / 编译失败的负缓存；其余 = Untried。
  Rejected 一次判定后缓存 → **不可编函数不再每次调用重扫 `jit_unsupported_reason`**（整函数指令走一遍），
  编译失败的函数也不会每次调用重编。
- **阈值**：`Z42_JIT_THRESHOLD` 默认为 2，最小值为 1。由调用计数触发的路径在第 N 次调用时尝试编译。

**各调用点接入阈值**：阈值需要调用点的 `None`-臂能健壮 interp 任意冷 callee。
- **`jit_call`（静态/自由）**：按 id 取到被调函数，冷 / 不可编时直接从调用方寄存器填 interp 帧解释执行，直接 tiered。
  id 依次来自：烘焙常量（翻译时站点 token 已绑定）→ 站点 `method_tokens` 单元（之后由任一后端绑定）→
  按名绑定（`DispatchService::bind_callee`：解析、签名判定、写回 token；只有这里解码名字）。包级 / 类型初始化屏障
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
.z42/bin/z42c emit-zbc src/benches/scenarios/31_jit_call_threshold.z42 artifacts/threshold.zbc
for n in 1 2 4 8; do
  .z42/bin/z42vm --mode jit --set jit-threshold="$n" --set osr-threshold=10000 \
    artifacts/threshold.zbc Bench.JitCallThreshold.Main -- profile
done
```

校验和应为 `1601360`。首段 `burst_ns` 中，`Seed`、`Twice`、`Four` 各调用 1、2、4 次，
`Identity<int>` 和 `Identity<long>` 各调用 4 次。对照这两个实例，能看出阈值按实例还是按源函数累计。
后两段各调 8 次 `Hot`，每次循环 10 万轮，分别记录预热和预热后时间。进程启动和入口函数编译需另测墙钟时间。

另外一轮在 VM 参数中加 `--set jit-profile=true --stats=json`，分别观察 `lazy-compile` 和 `osr-compile`。
同一函数可能先编译 OSR 入口，再编译普通入口。`jit_methods_compiled` 与 `jit_compile_us_total`
同时累加普通入口和 OSR 入口成功编译的次数与锁内耗时。编译日志本身不能证明 OSR 交接成功，也不提供机器码字节数。

### 阈值对惰性函数同样生效

惰性加载包的函数与入口模块函数共用一张 `slots` 表、同一个计数器和阈值：从 JIT 调用（`jit_call` /
`jit_vcall`）和从解释器调用（`DispatchService::try_tier_invoke`，见下节）都计数，到阈值
编译。静态初始化器已并入每类型的类型初始化器、按首次使用触发，跑一次即止，阈值 2 下不会被编译。

## 混合模式：interp 帧回跳 JIT

若 interp 的 `Call`/`VCall` 永远留 interp（不回跳 JIT），会出现「冷子树粘滞」：一个冷函数（走 interp）
调用的所有子函数——**即便已编译为原生**——也全在 interp 跑。混合模式打破它:**interp 的调用分发也路由到
已编译的原生码**。

解释器通过 `DispatchService::try_tier_invoke` 传入目标和借用的参数视图。Core 将请求转交给已注册的优化引擎。
按站点编号分派时，JIT 查找已发布入口或按调用次数尝试编译。无法取得原生入口时返回 `Fallthrough`，由解释器继续执行。

原生帧必须在执行前检查实参索引。源寄存器不存在时，混合入口报告执行错误，不能带着未初始化的实参进入原生代码。

> **`Ref(Stack)` 边界不变量（必须）**：路由前若 **arg 或 receiver 寄存器持有 `Ref(Stack)`**（out/ref
> 参数地址，由 `LoadLocalAddr` 产出）→ **不路由，留 interp**。原生码把每个寄存器都当普通值处理，把栈地址
> marshal 进去会让它被当成 I64 参与算术（症状：`type mismatch in arithmetic: Ref(Stack{..}) vs I64`）。
> `jit_call` 从不触发此路径——JIT 调用者不可能持有 `Ref`（用 `LoadLocalAddr` 的函数本身不可翻译）；
> 混合模式是**唯一**的 interp→native 边界，故这条守卫只在此处需要。这是边界不变量（"栈地址不进原生码"），
> 非兼容补丁。

### 其他调用入口的分层处理

构造器、反射和内置函数回调等路径也可能请求执行已有函数。解释器通过 `try_native_existing` 尝试使用优化引擎。
当目标种类为 `ExistingFunc` 时，JIT 先把函数句柄映射到编号。若 `interp_tierup` 为零，仅查已发布的入口，
否则按该阈值参与分层计数。两种情况下，无法使用原生入口都允许回到解释执行。

## OSR / 循环回边分层

### 从解释器切换到原生代码

解释器到达循环回边时，循环头需要的值已写入寄存器。两个引擎按相同的 IR 编号解释寄存器槽。
通过 `AbiOsrState` 交接时，JIT 把这些值复制到原生帧，并保留本次调用的 `frame_id` 和方法类型实参。
这样，切换前创建的结构体句柄仍然有效，泛型方法也能继续使用相同的类型绑定。

若存在待写回的引用参数、无法取得函数编号或找不到可用的循环头入口，优化引擎返回 `Fallthrough`。
解释器继续当前调用，负责完成退出时的引用写回。

### 机制

```mermaid
flowchart TD
    A[interp exec 循环<br/>Terminator::Br/BrCond] --> B{target ≤ block_idx?<br/>向后跳转=回边}
    B -- 否(前向) --> A
    B -- 是 --> C[check_safepoint<br/>frame.back_edge_count += 1]
    C --> D{count == osr_threshold?<br/>恰好一次}
    D -- 否 --> E[block_idx = target; 继续解释]
    D -- 是 --> F[resolve_osr_entry&#40;id, target&#41;<br/>编译/复用 OSR 变体]
    F -- None&#40;不可翻译或编译锁忙&#41; --> E
    F -- Some&#40;entry&#41; --> G[复制寄存器并保留帧标识与类型实参<br/>进入原生循环头]
    G --> H[marshal ExecOutcome<br/>return 出 exec_function_body]
```

- **回边计数**：per-activation（`Frame.back_edge_count`，每次调用归零）——语义正好是「这次执行的
  循环够热就升级」；per-function 累加会误触发「多次调用、每次循环几下」的函数（那是 call-count 的活）。
  复用已有的 `target <= block_idx` 回边检测点（原本给 GC safepoint 用），前向跳转零开销。
- **OSR 编译**（`translate_function(osr_entry: Some(K))`）：新建一个专用入口 cranelift block，跑
  正常 prologue（safepoint + `regs_base` + 数组指针 / 字段守卫 hoist——都是需支配全函数的 SSA 值），然后
  `jump cl_blocks[K]`。block `0..K` 变不可达，`seal_all_blocks` 时被 DCE。**非 OSR 路径（`None`）
  字节不变**——专用入口块只在 `Some` 时创建。
- **非阻塞编译锁退让**：与普通分层调用一致，`resolve_osr_entry` 以 `try_lock` 获取编译器互斥锁；若其他线程正在编译，当前 mutator 不在未 park 状态下阻塞等锁（避免拖慢 STW GC），直接退回解释器继续执行，且不写入永久拒绝标记。
- **引用写回**：原生帧直接返回会跳过解释器的写回步骤，因此带有待写回引用参数的帧必须保留在解释器中。对应测试为 `osr/ref_param_writeback`。
- **缓存**：`JitRuntime.osr_entries: Mutex<HashMap<(id, K), Option<OsrEntry>>>`——按 `(JIT id, 循环头 K)`
  键（一函数两循环可在不同 K OSR）。入口函数与惰性函数都能 OSR（id 由 `id_of_func` 取得）。OSR 是稀有事件，用普通 Mutex（非热路径 lock-free 槽表）够。
  缓存命中只复制机器码地址、函数句柄和最大寄存器编号。OSR 代码由 VM 内的 Cranelift 编译器持有。OSR 恢复已有帧，不提取普通调用入口的元数据，也不覆盖函数的 GC 根掩码。Tier 0 与 Cranelift 的普通入口共用 `FnEntry` 构造逻辑。编译完成后，先在编译锁内写入缓存再解锁。缺少键表示尚未尝试，值为 `None` 表示该入口已拒绝。
- **v1 简化**：交接时解释器自身的 VmFrame 仍在栈上，OSR 原生帧再 push 一个——GC 双扫（interp regs
  是 OSR regs 的克隆，同一批 heap 引用，保守正确）；崩溃 trace 该函数出现两次（仅美观）。

### 四条分层线的分工

| 机制 | 管什么 |
|------|--------|
| call-count 阈值（Tier 1） | 「被调够多次」的函数以 `opt_level = "none"` 快速首编，兼顾编译延迟与冷函数过滤 |
| 混合模式 + backstop | 冷 interp 调用者路由到已编译的热 callee |
| **OSR（本节）** | **「被调少但循环热」的函数就地升级——call-count 够不到的一类** |
| **JIT 内部 Tier-2 后台重编** | **已编译函数持续走热后，由后台线程以 `opt_level = "speed"` 非阻塞重编并原子替换入口与直接调用 IC** |

四者合起来：分层真正按「热度 = 实际执行工作量」决策，短生命周期代码不付重度优化税，长稳态热点获得完整 Cranelift 优化。

`Z42_OSR_THRESHOLD` 默认为 10000，最小值为 1。验证状态交接时可用 `Z42_OSR_THRESHOLD=1` 触发尽可能多的 OSR 路径，并将输出与解释器对照。

Tier 0 仅在带 OSR 检查的循环回边进入安全点慢路径时采样。若 `BrCond` 的两个目标都是回边，先判断条件，只轮询实际走的那条边，OSR 从该边的目标块继续执行。每次按 Core 刚重置的线程倒计时增加函数热度，通常等于 `Z42_SAFEPOINT_THROTTLE`（默认 1024）。函数入口和其他循环也消耗同一倒计时，强制轮询也可能改变间隔，所以这是近似值。

## JIT 引擎内二级后台优化（Tier 1 → Tier 2）

前台首次编译（Tier 1）使用 Cranelift `opt_level = "none"`，保证大工程冷启动与中短生命周期脚本的极低编译延迟。对于持续高频执行的热点函数，`z42-jit` 在引擎内部调度二级后台重编（`crates/z42-jit/src/runtime/tier2.rs`）：

- **零额外机器指令的热度采集**：不向生成码插入调用计数器指令。热度来自两条已有路径：跨边界进入 `call_entry` / `try_invoke_tiered` 时记权重 `1`；机器码序言与循环回边的 `safepoint_skip` 倒计时归零进入 `jit_check_safepoint_slow` 时，直接采样 `AbiFrameStack` 栈顶活跃帧（权重 `8`），不连带记挂起的外层调用帧。即便热点完全通过内联 `JitDirectCallIc` 直接 `call_indirect`，也会随序言/回边安全点节流被精确捕获。
- **有界非阻塞队列与独立编译线程**：当 `JitSlot.tier2_hotness` 达到 `jit_threshold * 48` 时，mutator 通过 CAS 将 `tier2_state` 从 `IDLE` 切为 `QUEUED`，按需惰性拉起每 VM 单线程 `z42-jit-tier2`（512 KiB 线程栈，线程内独立持有 `opt_level = "speed"` 的 `LazyCompiler` 与 `IcArena`，队列排空休眠前自动释放 Cranelift 峰值暂存缓冲），并在不持任何编译器锁的情况下调用 `DispatchService::lower_for_jit` 准备临时 IR。
- **入队与重试**：执行线程只尝试获取队列锁，不等锁。若锁正忙，释放临时 IR 并将槽位恢复为 `IDLE`，保留热度以便下次采样重试。若队列已满（64 项）或正在关闭，释放临时 IR 并清零热度，再恢复 `IDLE`。入队成功后由后台线程或关闭时的清理逻辑释放 IR。首次启动工作线程仍需等待初始化完成。
- **原子入口升级与内联 IC 热回填**：`FnEntry` 通过 `Arc<FnCodeSlot>` 间接持有 `AtomicPtr<u8>`。Tier 1 阶段绑定到该函数的所有内联直接调用槽（`JitDirectCallIc`、`JitVCallDirectIc`、`jit_obj_new_direct`）都会登记在 `FnCodeSlot` 中；后台线程完成 `opt_level = "speed"` 代码发射后，原子更新 `FnCodeSlot` 并一次性按 `Release` 语义回填所有已绑定的 IC `code_ptr`。正在栈上执行的旧 Tier-1 机器码帧继续安全运行至返回（两部分 RX 代码页均保留至 `JitRuntime::drop` 先 `join` 后台线程后再统一释放）。

