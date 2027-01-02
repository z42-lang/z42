# 惰性逐函数 JIT（lazy per-function compilation）

> **代码** `src/runtime/crates/z42-jit/src/` · `src/runtime/src/exec/ir_lower/` · `src/runtime/src/exec/services/`

## 配置输入

JIT 接收核心库的 `exec::JitConfig`（经 `z42_abi::types::AbiTierConfig` 传入 `OptimizingEngineApi::create_engine`）作为输入。门面 `RuntimeConfig::jit_config` 转换已解析的调用阈值、OSR 阈值、解释器入口升层阈值、profile 与 promotion-debug 标记；`engine_assembly` 的注册适配函数在原运行边界传入。解析、默认值和配置优先级仍集中在门面，后端不读取全局 RuntimeConfig。

`exec::engine::install_optimizing_tier(ctx, module, config)` 保持每 VM 一个 tier，首次发布后重装沿用同一对象；后续 config 参数不会热改已有 tier。`z42-jit` 内的 `JitRuntime` 保存分层输入，`LazyCompiler` 保存输出/翻译选项，翻译器显式接收 debug 标记。配置归属调整不改变编译阈值、OSR、支持的指令或回落协议。

## 按需编译

解释器与 JIT 共用按包惰性加载。一个包已装配后，JIT 仍按函数决定何时编译，冷函数继续由解释器执行。[依赖惰性加载](lazy-loader.md) · [JIT 分层与 OSR](jit-tiering.md)

普通 z42 调用通过运行时桥接解析目标。调用者可以先完成编译，被调用者按各自的热度和可编译性独立处理。原生转发和内联快路径见 [JIT 内联与操作快路径](jit-inlining.md)。

## 数据结构

```
VmCore（每 VM 一份，所有线程共享）
└── engines: EngineRegistry
    └── tier: OnceLock<ActiveTier>
        └── OptimizingTier                            // Core 侧纯 C ABI 句柄，析构时调 destroy_engine
            └── z42-jit::JitRuntime                   // 后端拥有代码与槽位，随 VmCore 一起释放
                ├── services: ServiceBundle           // 6 张 Core 域服务表副本 + VmLayout
                ├── slots: SparseSegTable<JitSlot>    // 按 FnId 索引（Untried | Tiering | Rejected | Compiled）
                ├── module: ModuleHandle              // 入口模块句柄
                ├── lazy: Mutex<LazyCompiler>         // 持有 Cranelift JITModule 与代码页
                ├── jit_threshold / osr_threshold
                └── osr_entries: Mutex<HashMap<(id, K), Option<OsrEntry>>>

VmContext（每线程一份）
├── exec.jit_head: JitHead (#[repr(C)])               // 生成码按偏移读
│        ├── stack_limit                              // 驱动本 ctx 的线程的栈下限，栈底帧 push 时写入
│        ├── cctors                                   // VM 的 CctorRegistry（包初始化门计数）
│        ├── jit                                      // 缓存的 &ActiveTier（未装 JIT 时为空）
│        └── optimizing_engine                        // 缓存的 EngineHandle，z42-jit helper 单次原子加载取 JitRuntime
└── threads.safepoint_skip                            // safepoint 节流计数，生成码按偏移读写
```

**线程上下文。** [原生函数入口](jit-design.md#原生函数-abi)通过 `ThreadHandle` 接收当前执行线程的上下文。
共享同一台 VM 的线程可执行同一段机器码，各自维护帧栈、异常状态和寄存器分配游标。
生成码依据 `VmLayout` 访问栈下限、初始化屏障和安全点计数。需要引擎状态的 helper 通过
已绑定的布局偏移取得本线程缓存的引擎句柄，借用该 VM 的 `JitRuntime`。
帧的存储和回收见[寄存器池与入口保护](vm-architecture.md#寄存器池引擎入口-guardframe_id)。

- **JIT id = `FnId`**（`VmCore.funcs`，见 [vm-architecture.md](vm-architecture.md)「Call 站点 token：FnId」）：
  入口模块的函数是 `0..n`（= `module.functions` 下标），惰性加载包的函数是之后的 id。interp `Call` 站点的
  token 存的就是这个 id，所以 JIT 直接烘焙、直接缓存，不另起一套编号。`JitRuntime::fn_of(id)` 无锁取回
  `&Function`（入口函数取模块，惰性函数取 FuncTable 槽，后者持有 `Arc` 保活）；`id_of_func(f)` 反查
  （入口函数按地址，惰性函数按 `f.id`，均不哈希）。模块不是 FuncTable 的入口模块时（单测里的裸
  `VmContext::new()`），只有模块下标算 JIT id，惰性函数没有 id、一律解释执行——与 interp 的 token 规则一致。
- **`slots`** 是稀疏分段表：段在首次触达时 CAS 分配、永不移动，`get(id)` 无锁，`OnceLock::get()` 交出的
  `&FnEntry` 在 VM 存活期内有效——**热路径读取零锁**。槽与 `JITModule`（代码页）同在 `JitRuntime` 里，随 VmCore 释放；
  还持有 VmCore 的线程（worker）因此始终能跑已编译的代码。
- **by-name 只在冷路径**：`id_by_name(name)` = `func_index` → `funcs.lazy_id` → `try_lookup_function`（可能加载包）
  → 同一套 by-id 槽。仍按名字进来的只有入口函数和 `ToString`。闭包 / `FuncRef` 在 `LoadFn` / `MkClos` 时就把目标绑成 `FnId`
  ，`jit_call_indirect` 直接按 id 查槽；`LoadFn` 的 token 编译时已绑定就内联成一次寄存器写（tag 9 + id），
  不调 helper，见 [dispatch-and-jit-bridge.md「闭包 dispatch」](dispatch-and-jit-bridge.md#闭包-dispatchclosure--funcref)。构造器取
  `ObjNew` 站点缓存里的 `FnId`（见 [dispatch-and-jit-bridge.md](dispatch-and-jit-bridge.md)「ObjNew dispatch」）。
- **`Mutex<CabiCompiler>`** 只在**真正编译某函数**时加锁。编译发生在**调用线程**上：哪条线程先让函数达到阈值，
  就由它在锁下编；别的线程要编同一个或另一个函数就等锁（见「线程安全」）。

## 首次调用流程

```mermaid
flowchart TD
    A[jit_call / jit_vcall / ctor / closure / ToString / interp 路由<br/>resolve_fn_by_id&#40;id&#41;] --> B{slots.get&#40;id&#41;.entry 命中?}
    B -- 是（已编译） --> R[返回 &FnEntry，走 native]
    B -- 否 --> S{state == Rejected?}
    S -- 是 --> I[返回 None → 调用方解释执行]
    S -- 否 --> T{tiered: ++count < 阈值?}
    T -- 是（冷） --> I
    T -- 分层达阈值 --> P{取得槽位编译权?}
    P -- 否 --> Q{已有入口?}
    Q -- 是 --> R
    Q -- 否 --> I
    P -- 是且入口仍空 --> C{prepare_jit_unit 失败?}
    P -- 已有入口 --> R
    T -- 显式立即编译 --> C
    C -- 是（interp-only 指令） --> X[state = Rejected] --> I
    C -- 否 --> G{分层且 Tier 0 编译成功?}
    G -- 是 --> R
    G -- 否 --> L[获取 Cranelift 锁]
    L -- 分层遇忙 --> Q
    L --> D{双重检查<br/>entry 仍空?}
    D -- 他线程已编 --> U[unlock → entry.get&#40;&#41;]
    D -- 仍空 --> E[compile_fn&#58; declare+translate+finalize<br/>get_finalized_function → FnEntry]
    E -- 失败 --> X
    E --> F[entry.set&#40;e&#41; 发布<br/>计数器 += 1]
    F --> U
    U --> R
```

伪代码（`JitRuntime::resolve_fn_by_id_thr`，`crates/z42-jit/src/runtime/state.rs`；`thr = 0` 即不分层、立刻编；`ctx` 是调用线程的上下文）：

```rust
fn resolve_fn_by_id_thr(&self, ctx, id, thr) -> Option<&FnEntry> {
    if let Some(e) = self.slots.get(id)?.entry.get() { return Some(e); } // 热路径：零锁
    let func = self.fn_of(ctx, id)?;                            // 经 DispatchService 取函数
    let slot = self.slots.get_or_init(id)?;
    if slot.state == Rejected { return None; }                  // 负缓存
    if thr > 0 && slot.count.fetch_add(1) + 1 < thr { return None; } // 冷 → interp
    let _attempt;
    if thr > 0 {
        let Some(owner) = try_claim(slot) else { return slot.entry.get(); };
        _attempt = owner;
        if let Some(e) = slot.entry.get() { return Some(e); }
    }
    let info = prepare_jit_unit(ctx, module, func);             // 锁外：可能加载包
    if info.unsupported != 0 { slot.state = Rejected; return None; }
    let prepared = tier0_allowed(thr).then(|| lower_for_jit(ctx, module, func).ok()).flatten();
    if let Some(ir) = &prepared {
        if try_compile_and_publish_tier0(slot, info, ir) { return slot.entry.get(); }
    }
    let mut guard = if thr > 0 { self.lazy.try_lock_or_defer()? } else { self.lazy.lock() };
    if slot.entry.get().is_none() {                             // 双重检查
        let ir = prepared.or_else(|| lower_for_jit(ctx, module, func).ok())?;
        match guard.compile_fn(&ir, None) {
            Ok(ptr) => { slot.entry.set(e); record_compile_stats(ctx, ...); }
            Err(_)  => { slot.state = Rejected; return None; }  // 编译确定性 → 不重试
        }
    }
    slot.entry.get()
}
```

**同步编译的 IR 生命周期**：一次函数解析中，Tier 0 若已取得 IR 但无法生成代码，Cranelift 直接复用该快照。首次降级失败仍在取得编译锁后重试。`Lowered` 只借用解释器缓存，对临时快照则在作用域结束时释放一次，包括锁忙回退和其他线程已发布入口的情况。后台 Tier 2 使用独立的队列所有权协议。

**入口函数**无调用者触发，故 `OptimizingEngineApi::invoke_entry` 在执行前显式解析并编译它：分层模式下（`jit_threshold > 0`）优先走 Tier 0 单遍基线编译，显式 `threshold == 0` 立即模式直接走 Cranelift Tier 1。`exec::engine::install_optimizing_tier` 保证每 VM 一个 JIT（已装则复用，换模块则报错）。

## Tier 0 单遍基线 JIT 与代码页回收

分层编译模式下，支持的目标平台（x86_64 SysV / Windows x64 与 AArch64 Linux / macOS / Android）通过 `crates/z42-jit/src/baseline/` 在不获取 Cranelift 编译锁的前提下以单遍线性发射生成原生码：

- **指令覆盖与内联**：支持常规控制流、`try`/`catch`/`finally` 异常表冷区着陆垫、常量/拷贝、静态类型化 `I32`/`I64`/`F64` 算术/比较（含 IEEE-754 `NaN` 语义）与整数移位内联，其余 VM 操作经共享 `vm_ops::emit_vm_insn` 分发至 C helper。
- **循环回边原地 OSR**：Tier 0 所有寄存器均实时驻留在 `NativeFrame.regs`；循环回边安全点慢路径（`jit_tier0_osr_safepoint`）在计数达到 `osr_threshold` 后，直接复用当前 `NativeFrame` 原地切入 Cranelift OSR 入口执行剩余循环，并在 OSR 返回后直接经 Tier 0 尾声返回，避免长循环单次调用滞留在 Tier 0。
- **可回收 16 KiB 代码池（`Tier0CodePool`）**：Tier 0 机器码不向直接调用 IC 暴露指针，所有执行入口均经 `Tier0ExecGuard` 维护活跃执行计数；当后台 `Tier2Worker` 将热点函数升级为 Cranelift Tier 2（`opt_level = "speed"`）并发布精确 `gc_root_mask` 后，归还旧的 `Tier0CodeHandle`，待对应 slab 活跃函数数归零且无在途 Tier 0 执行时在锁外 `munmap` / `UnmapViewOfFile` 回收。

## 为什么「编译时运行中的调用者不崩」

最关键的正确性问题：函数 A 的原生码正在栈上执行，调用 B 触发 B 的
`finalize_definitions()`——会不会让 A 的代码页失效？

**不会**。cranelift-jit 为每个函数**单独分配代码内存**；`finalize_definitions` 只对**本次
新定义**的函数做重定位 + `mprotect`，先前已 finalize 的函数代码页原地不动、指针保持有效。
这正是逐函数增量编译成立的基础。单测
`caller_lazily_compiles_callee_mid_execution`（`lazy_tests.rs`）专门锁定这条不变量。

## 线程安全

VM 的每条线程都跑 JIT 代码：主线程和 `__thread_spawn` 的 worker（`VmContext::new_with_core`）共用 `VmCore.exec.engines`，
各自以自己的 `VmContext` 作上下文参数。

- **分层编译**在准备函数前用 CAS 将该槽的 `SLOT_UNTRIED` 改为 `SLOT_TIERING`，成功后再查入口。
  同槽的并发或递归请求直接读取入口，未发布就先解释执行。不同槽可并行生成 Tier 0 代码。
  `TieredAttempt` 离开作用域时只撤销 `SLOT_TIERING`，保留永久拒绝状态；遇忙退出后允许重试。
  显式立即编译不参与该竞争，仍由 `OnceLock` 决定发布者，未发布的 Tier 0 代码交还代码池。
- **Cranelift 编译**在调用线程上、`Mutex<LazyCompiler>` 锁内进行，分层调用遇锁忙时回退。`OnceLock` 双重检查 → 同一函数只 `define` 一次、
  无数据竞争。等锁的线程**不 park**：调用方可能在 resolve 期间手握只在 Rust 局部变量里的值（`jit_obj_new` 刚分配、
  ctor 还没跑的实例），park 期间跑的回收看不到它。持锁方在锁内不到 safepoint、不等回收——Core 降级器只探查已加载的东西
  （`exec/ir_lower/lookup.rs`），可能加载包或运行初始化器的 token 解析与 `chained_forward` 查找都在锁外由 `DispatchService::prepare_jit_unit` 完成——
  所以等待以一次编译为上界，与 VM 其他内部锁同一立足点。代价：GC 请求要等排在编译锁上的线程轮完。
- **发布**：`compile_fn` 返回前 cranelift 已把代码页改为可执行、刷 icache 并对所有线程做流水线同步
  （`wasmtime_jit_icache_coherence::pipeline_flush_mt`）；之后 `OnceLock::set`（release）发布，别的线程 `get`
  （acquire）后直接跳进去。段指针 Acquire 读、CAS 发布（`SparseSegTable`）。
  编译组件的 `JITModule` 由 VM 侧的编译锁串行访问。
- **计数**：`count` Relaxed 累加，多线程一起计；丢一次增量只会晚一次升层。编译计数记在**编译线程**的计数器分片上，
  总数看 `counters_snapshot`。
- **负缓存**用 Relaxed 读写拒绝标记，槽位编译权的交接用 Release 和 Acquire。
- **OSR 缓存**：在编译锁内再查一次、编完在锁内写入（锁序：编译锁 → `osr_entries`），同一 `(id, K)` 只编一次。
- **调用点缓存**：`method_tokens` / `VCallIc` / `FieldIc` / `ObjNewSite` 位于 `Function.resolved` 中与解释器共享；
  JIT 专用的编译期驻留缓存（`vcall_leaf_pics` / `append_ics` / `type_check_ics`）由 `LazyCompiler` 持有、原子发布，
  且仅在卸载全部可执行代码映射后才释放。
- **GC**：worker 的 JIT 帧经 `enter_compiled` 压进 worker 自己的帧栈，safepoint 计数与慢路径都用 worker 自己的上下文，
  park 后由回收线程经 `scan_frames_parked` 扫描——与主线程完全相同。
- 单测：`concurrent_first_call_compiles_exactly_once`（两线程竞争首调）、`runtime_tests.rs`（一条线程编译、另一条线程原生调用；
  worker 到阈值在本线程编译；worker 上抛异常只落在 worker；序言按运行线程自己的栈下限检查）。

## 决策权衡

| 决策 | 选择 | 理由 |
|------|------|------|
| eager vs lazy | **彻底 lazy**，无 eager 全量循环 | 不留兼容路径；AOT 若需 eager，随 AOT 再引入策略分叉 |
| 槽结构 | `SparseSegTable<JitSlot>`，按 `FnId` 索引 | 入口函数与惰性函数一张表；热路径零锁 + 地址稳定（借用长期有效） |
| id 空间 | 复用 FnId，不另编号 | interp token、JIT 烘焙常量、站点缓存三者同值；惰性函数也能烘焙 |
| by-name 表 | 无，冷路径经 `id_by_name` 路由回 by-id | 消除第二套内部可变结构 |
| 计数器 | `jit_methods_compiled` = **实际编译数** | 更真实；`JitModuleCompiled` 事件仍每模块一次（报模块规模 + setup 耗时） |
| 上下文参数 | **运行线程自己的 `VmContext`**；共享 JIT 状态放 `VmCore.exec.engines` | 任何线程都能跑原生码，不经共享的单一 `vm_ctx` 指针；热字段按偏移读，少一次间接 |
| 编译在哪 | 首次编译在调用线程，Tier 0 不取 Cranelift 编译锁 | 批量和后台调度见 [JIT 设计](jit-design.md#runtime-jit-background-compilation-批量或后台编译) |

## 覆盖不变（与 interp 的关系）

被调到的可翻译函数照常 JIT 原生执行；interp-only 指令的函数（`LoadLocalAddr` /
`CallNative` 等，见 `jit_unsupported_reason`）槽位记为 Rejected，调用方解释执行——
与「skip 后 interp」逐一对齐。golden 套件 `test e2e --mode jit` 全部输出与 interp
参考逐字节一致，是「语义/覆盖不变」的最强回归保证。


## 实现专题

- [JIT 分层与 OSR](jit-tiering.md)
- [JIT 寄存器访问与标量驻留](jit-registers.md)
- [Cranelift 后端与组件装配](jit-design.md)

<a id="字符串原语内联"></a>

关于字符串内联的布局、守卫和慢路径，见 [JIT 内联与操作快路径 · 字符串原语内联](jit-inlining.md#字符串原语内联)。
