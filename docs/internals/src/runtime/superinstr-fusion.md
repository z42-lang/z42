# 超级指令融合（super-instruction fusion）

> 代码：`src/runtime/crates/z42-interp/src/`（`fusion.rs`、`runtime/mod.rs`、`exec/bytecode/`、`exec/fast_mem.rs`、`exec/mod.rs`）

## 问题与目标

解释器逐条分发扁平 `IrInsn` 时，每条指令都要承担基本块内外双层循环、`regs.get(r)` 边界检查、
16 字节 `AbiValue` 填充写回、死布尔条件寄存器往返以及每次回边的原子安全点读写。

硬约束：
- 预解码仅在 `z42-interp` 进程内生成，不改变 `.zbc` / `.zbin` 线格式，也不改变异常行号、除零、溢出、类型错误、OSR 与异步挂起/恢复语义。
- 优化规则只依赖单条或相邻指令语义与静态 `IrType`，不绑定特定函数名或完整循环模板，对直线代码、分支和任意循环一致生效。
- 调试器激活、从块中途异步恢复、计划已回收或超大规模函数（寄存器数或块数超出 `u16` 编码范围）时无缝走 `execute_blocks` 冷回退路径。

## 全函数扁平预解码字节码（`exec/bytecode/`）

`PreparedPlan::prepare` 通过 `Program::prepare_with` 将整张合法 `IrFunction` 一次性预解码为定宽 16 字节的
`BcOp` 扁平序列（`Program`），执行期统一由 `Program::execute` 通过单层 `*pc` 指针循环分发（`Z42_NO_FUSION=1` 与 `Z42_NO_TYPED_FUSION=1` 直接在预解码阶段裁剪超指令与类型特化，同时保留 `i32` 回绕与 `u64` 无符号算术所需的静态 `IrType` 语义）：

- **寄存器定义和使用分析**：每个寄存器各用一个字节记录定义次数和使用次数，达到 255 后饱和。融合只区分零次、一次和多次，不能用这些计数推断高频寄存器的精确读写次数。
- **寄存器预校验与双 64 位对齐读写**：准备阶段校验全函数所有源/目标寄存器索引 `< ir.max_reg` 且
  `max_reg <= u16::MAX`；进入 `Program::execute` 时一次性确保寄存器文件容量，热路径通过
  `exec/fast_mem.rs` 以两条对齐 `u64` 存储写入 `(tag_word, payload)`，用单分支按位或校验双 `I64` 标签。
- **死比较写回消除与立即数折叠**：若块尾 `Cmp + BrCond` 的布尔结果寄存器未被 `LoadLocalAddr` / 异常槽钉住且在全函数仅有终结子这一处读取，直接生成不写回布尔寄存器的 `CmpJumpI64` 或 `CmpImmJumpI64`；若该布尔寄存器在后继块仍被读取，则生成保留写回的 `CmpSetJumpI64`。
- **支配块单定义常量传播与算术特化**：无异常表函数经 Cooper-Harvey-Kennedy 支配树识别所有支配块内的单定义整型常量，跨嵌套循环 pre-header 传播至受支配块；对块内单定义、单使用且不跨越调用点的整型常量，将其直接折叠进唯一消费指令（`AddImm`、`SubImm`、`AddImmBackedge`、`SubImmBackedge`、`CmpImmJumpI64`、`ArrayGetI32CmpImmJump`、`BitAndImm` 与有符号正 2 次幂整除 `DivPow2I64`），省去常量物化指令。`DivPow2I64` 仅对非 `U64` 有符号正 2 次幂除数启用，通过符号偏置算术右移保持对负被除数（含 `i64::MIN`）向零截断的精确语义。
  准备阶段为每个寄存器保留一个机器字，记录当前块中可消除的常量指令位置。零表示无候选，其余值为指令下标加一。只有消费指令实际嵌入立即数后，才会删除对应的常量指令。
- **直落跳转消除、数组访存融合与回边融合**：非空基本块无条件前向跳转到紧邻下一块时省略跳转槽，顺序 `pc.add(1)` 直接落入下一块；当非擦除 `i32[]` 读取的临时结果仅单次使用且无副作用时，将其与紧邻的有符号整型 `Add` 融合为 `ArrayGetI32AddI64`，或与块尾死布尔 `Cmp + BrCond` 融合为 `ArrayGetI32CmpJump` / `ArrayGetI32CmpImmJump`（冷回退先执行原 `ArrayGet` 再续行次条指令，完整保留空引用、越界与异常行号语义）；块尾整型加减与回边无条件跳转融合为 `AddImmBackedge` / `SubImmBackedge` / `AddBackedge`；底测旋转循环尾部的「原地常量步进 + 死布尔整型比较 + 条件跳转」融合为单条 16 字节 `AddImmCmpJumpI64`（支持块内与任意支配块常量）。
- **内联内存与零建帧调用快路径**：按静态 `IrType` 生成特化的 `ArrayGet{I32,I64,F64,Ref}`、`ArraySetI32`、`ArrayLen`、`FieldGet`（预判 `"Length"` / `"Count"`）、`FieldSet`、`StaticGet` 与基础数值转换 `ConvertPrim`（内联处理 `I64` 整型截断/符号扩展与 `F64` 直通，其余标签精确回退 `exec_ir_cold`）；`Call` / `VCall` 外提为非内联辅助函数以隔离主循环寄存器压力，并在无建帧快路径（`ScalarReturn`、`GuardedAppend`、`GuardedIndexGet`、字符串内建、单态字段读取器）命中时免除原子安全点冲刷。`Program` 同时按 `IrVCallSite` 持有单缓存行（4 个主槽和 3 个溢出槽）的 64 位无锁 `VCallLeafPic`（复用 `ScalarIntLeaf::pack_pic_word` / `decode_pic_word` 并预校验实参槽），稳态 0/1 参纯整型虚调用叶直接在 `BcOp::VCall` 内命中并本地扣减安全点，跳过 `exec_vcall_bc`、`VCallIc` 扫描与 `plan_by_fn_id`。
  准备阶段只为虚调用分配到最后一个符合标量叶缓存条件的站点，保留此前各站点的原始索引。若没有符合条件的站点，缓存切片为空。没有对应槽的调用走常规虚调用路径，零参数字段读取仍可使用独立的字段缓存。未分配的槽不计入 `prepared` 和 `bytes`，执行这些调用仍计入 `bypassed`。
- **寄存器批量安全点与精确回退**：主循环在寄存器中按最多 64 次回边/无建帧调用批量扣减安全点计数（当 `Z42_SAFEPOINT_THROTTLE=1` 时批大小自动降为 1，保持逐次轮询），向外冲刷时绝不覆盖 Core 写入的 `<= 1` 外部抢占戳记。任何类型失配、IC 未命中、写屏障触发、除零或复杂指令均通过与 `code` 平行的冷表 `locs` 定位原始 `(block_idx, instr_idx)` 回退到权威 `IrFunction` 执行，已完成写入绝不重放。

### 读取、调用和返回

`analysis.rs` 校验操作数，统计定义、读取和必须保留的寄存器。`prepare.rs` 识别跨指令组合，`lower.rs` 负责单条指令。非擦除 64 位整数数组读取、32 或 64 位整数字段读取与紧邻的有符号加法可合为 `ArrayGetI64Add` 或 `FieldGetAdd`。只消去定义和读取各一次、无需保留的临时槽。缓存、类型或边界检查失败时，按源位置先执行读取，成功才执行加法。

没有异常表的普通调用若直接返回未固定的调用结果，可合为 `CallRet`。嵌套调用正常返回且没有引用回写时直接传递结果。其他路径仍执行安全点同步和必要的引用回写。连续的前两个或三个参数可直接从调用者前缀填入小帧。堆帧沿用分配时填好的空值，借用的寄存器区仍显式初始化全部尾槽。

虚调用先查标量叶子缓存的首槽，再查其余三个主槽和三个扩展槽。每个不可变原子字同时保存类型和结果信息，满表后保留原条目。常量叶子命中后可继续处理紧邻的整数加法，先保留返回值并按原顺序轮询安全点。零参数字段读取器使用独立的单态字段缓存检查。

`opcode-profile` 编译特性统计实际派发的相邻操作码。每个执行帧单独记录前一条指令，线程退出时按频次输出前 20 对到标准错误。默认构建不插入统计代码。

成功构造字节码计划的线程还输出 `program-storage`。除计划数 `programs` 外，各项单位均为字节。`bytes` 累加 `Program` 本体（`headers`）、块起点（`starts`）、指令（`code`）、位置表（`locs`）、直接调用计划指针和快速槽（`call_plans`、`call_fasts`）、虚调用缓存（`vcall_leaf_pics`）和对象创建缓存（`obj_new_fasts`）。统计包含类型布局中的填充，不追踪指针指向的其他计划或分配器开销。重复构造会重复计入，释放时不扣减。下方虚调用统计中的 `bytes` 已包含在此总量中。

涉及虚调用叶函数缓存的线程还输出一行 `vcall-leaf-pic`。按线程汇总时，`prepared` 是成功构造的字节码计划中累计的缓存记录数，`eligible` 是其中参数形状等静态条件允许使用缓存的记录数，`bytes` 是这些记录占用的累计字节数（含不符合条件的记录）。重复构造会重复计入，不能据此推算当前驻留内存。

执行时，`probes` 只统计符合条件的字节码虚调用，`hits` 只计直接从该缓存得到结果的次数。字段读取缓存或后续慢路径的成功不计入。其余不符合条件的虚调用记入 `bypassed`。准备与执行可以发生在不同线程，计算整体命中率时先分别求和，再用总命中数除以总探测数（须非零）。

## 块尾融合规划与旋钮控制（`fusion.rs` / `exec/bytecode/prepare.rs`）

解释器准备函数时，`plan_ir_tails_with` 按块识别 `CmpBr` 和 `AddBr`，供 `Program::prepare_with` 与标量返回分析共用：
- **`Z42_FUSION_DEBUG=1`**：输出每函数识别到的融合块计数。
- **`Z42_NO_TYPED_FUSION=1`**：在 `Program::prepare_with` 中禁用类型化超指令（如 `CmpJumpI64`、`ArrayGetI32AddI64`、`AddImm*` 及支配块常量传播），保留非类型化结构融合（如 `CmpJumpAny`）与 `i32`/`u64` 基础算术标志。
- **`Z42_NO_FUSION=1`**：在 `Program::prepare_with` 中关闭全部跨指令超指令融合，每条 IR 指令与终结子一一下降为独立 `BcOp`，仍复用同一单层 `Program::execute` 分发器。
- **冷回退 `execute_blocks`**：仅服务于调试器探针激活、异步续体从块中途恢复、已被分层回收的基线计划或超出 16 位编码上限的函数，逐条执行原始 `IrInsn` 与 `IrTerm`。

## 相关机制：寄存器文件预分配

与融合同属 `loader::build_block_indices` 的加载后一次性预计算，确保解释器与 JIT 按函数寄存器总数一次性准备寄存器文件，避免执行期动态扩容：

```text
Function::reg_file_len()  ← 权威计数（纯函数，不读 self.max_reg）
   = 1 + max(
       param_count - 1,                       // 参数占低位寄存器
       max(exception_table[*].catch_reg),     // catch 寄存器（运行时在异常捕获入口写入）
       max(instr.written_reg() for 所有指令))  // 每条指令的写入目标
```

- `build_block_indices` 计算 `func.max_reg = func.reg_file_len()`，所有构建配置（含无 `jit` 特性的目标）共用 `z42-zpkg/src/ir/function.rs` 与 `Instruction::written_reg`。
- 预分配后，读取范围内未写入寄存器在解释器与 JIT 中一致返回 `Null`（合法字节码由编译器保证先定义后使用）。`reg_file_len` 的三个折叠维度由 `metadata/bytecode_tests.rs` 单元测试覆盖。

## 共享容器追加、索引读取与开放寻址哈希探测快路径（`GuardedAppend` / `GuardedIndexGet` / `GuardedHashLookup`）

- **`z42_rs::engine::append::GuardedAppend`**：在共享 `no_std` 层按 IR 数据流识别两参数追加方法：入口读取同一对象的计数和容量并比较相等后分支，仅融合不相等时的完整返回块（读取数组、按原计数写入参数、将原计数加一写回、返回 void）。64 位或 32 位小端宿主内置单字原子单态缓存 `fast_mono`，首次经四处 `FieldIc` 校验通过后将 `(tid, count_off, limit_off, arr_off)` 打包缓存。
- **`z42_rs::engine::index_get::GuardedIndexGet`**：在共享 `no_std` 层按 IR 数据流识别两参数边界检查索引读取方法（支持短路 `||` 合并块与双分支两种形如 `if (index < 0 || index >= this.count) throw ...; return this.items[index];` 的形态，要求索引参数为有符号整型）：首次经两处 `FieldIc` 校验通过后将 `(tid, count_off, arr_off)` 打包缓存至单字原子 `fast_mono`，稳态直接校验 `0 <= index < count` 与数组句柄代次后读取 `i32`/`i64`/`f64`/`char`/引用元素；负索引、越界、负计数、`Struct` 模式数组或多态接收者均无副作用回退到原调用体。
- **`z42_rs::engine::guarded_hash::GuardedHashLookup`**：在共享 `no_std` 层按 IR 数据流识别紧凑开放寻址哈希表查询方法（覆盖 `HashSet<T>.Contains`、`Dictionary<K, V>.ContainsKey` 与 `Dictionary<K, V>.get_Item` 的 31 位非负扰动探测循环）：首次经 `_index`、`_hashes`、`_keys`（及可选 `_values`，布尔查询记为 `0xFF`）字段 IC 校验后，将 `(tid, index_off, hashes_off, keys_off, values_off)` 打包至单个 64 位 `fast_mono` 字；稳态直接在 `VmLayout` 上完成 `i32` / `i64` / `char` / `byte` / `string`（在 `GcBlockHeader` 缓存 31 位 FNV-1a 哈希）键探测与值读取，任何容量非 2 次幂、非原生键类型、值类型 `default(V)` 未命中或多态接收者均无副作用回退到原调用体。

三者匹配均只看 IR 数据流与寄存器类型，不依赖类名或字段名：

- **解释器侧**：`z42-interp` 在准备函数时复用 `GuardedAppend::from_ir`、`GuardedIndexGet::from_ir` 与 `GuardedHashLookup::from_ir`，并在扁平 `Program` 上维护与调用点平行的单缓存行 40B `CallFastSlot` 旁表（记录 `kind`（`CALL_FAST_APPEND` / `CALL_FAST_INDEX_GET` / `CALL_FAST_HASH`）、预校验 2 参 `(recv, arg1)` 寄存器号及可选融合 `ArrayGet` 前缀或 `Convert`/`Add` 尾部元数据，不新增 `BcOp` 变体以保持主循环紧凑）。纯解释模式首次命中并确认非空调用屏障后，按 `Release` 语义将打包后的 64 位单态 `mono` 字与三处屏障指针（`ready_ptr`/`epoch_ptr`/`amb_ptr`）发布到 `CallFastSlot`；后续 `BcOp::Call` 在主循环内仅作一次 `mono != MONO_EMPTY` 原子检查，命中时调用紧凑的 `#[inline(never)] try_call_fast` 内联校验屏障并执行 `try_append_mono` / `try_get_mono` / `try_lookup_mono`，原地写回并维持本地批量安全点计数；若 2 参直接调用的 `Unknown` 单定义单使用结果紧接基础数值/字符 `Convert`（典型如泛型 `List<T>.get_Item` 或 `Dictionary<K, V>.get_Item` 读取），预解码将该转换折叠进同一 `CallFastSlot` 并跳过次条 `ConvertPrim`，稳态在 `try_call_fast` 内一步完成读取、转换并直写最终目标寄存器，消除中间 `ConvertPrim` 分发与临时寄存器往返；混合模式（存在优化引擎）与未命中时回落 `exec_call_bc` 并在正常返回后补齐转换。
  `block_tail` 在发射块主体前确定需要预留的尾部长度。普通块不预留指令，算术回边或单独比较预留一条，比较前的原地步进或数组读取满足融合条件时预留两条。步长必须等常量传播后再检查，若无法编码为有符号 16 位立即数，按原位置分别发射步进与比较。
  `call_tail` 在当前块的可融合范围内匹配 `Call + Add`、`Call + Convert` 和 `Call + Convert + Add`，匹配完成后才由准备阶段更新常量记录并发射指令。直接加法允许调用结果的静态类型为 `Unknown`，经过转换的加法要求两个操作数都是整数，两条路径都排除无符号 64 位操作数。若只有末尾加法不符合条件，仍保留已匹配的转换，让加法单独执行。
  对于 `ArrayGet + Call`，只有未擦除、未固定且单定义单使用的元素临时寄存器作为第二实参时，才可用数组和索引替换它。若紧随的转换或加法读取调用结果，则保留数组读取，优先尝试调用尾部融合。
- **JIT 侧**：`z42-jit` 在编译入口函数时于 `FnEntry` 记录 `guarded_append` 与 `guarded_index_get`，同时为符合条件的两参数无方法类型实参直接调用点按目标寄存器读写特征分别分配带不可变 `kind` 标记的常驻 `JitAppendIc`（记录 `mono`、`ready_ptr`、`epoch_ptr`、`kind`），并生成内联 Cranelift IR（`emit_guarded_append_ic` / `emit_guarded_index_get_ic`）；当两参直接调用的 `Unknown` 单定义单使用结果紧接目标为 `I32`/`I64`/`F32`/`F64`/`Char` 的 `Convert` 时，`translate_function` 直接将两者融合进 `emit_guarded_index_get_ic`，按 `to_tag` 一步分派对应紧凑数组模式并直接写入最终目标寄存器（含已提升的 Cranelift SSA `Variable`），免去中间 `frame.regs` 存回、`TAG_I64`/`TAG_F64` 标签复查与冗余窄化；未融合的 `Convert` 仍由 `tr_convert` 内联守卫。首次稳态命中经冷路径 `jit_call_append` 完成调用屏障后按 `Release` 语义发布 `JitAppendIc`；后续同态调用完全省去 `jit_call` 跨边界调用与 `JitFrame` 建帧，越界/扩容/模式失配/多态接收者均回落冷路径。

调试、方法类型实参、引用参数、异常表、方法标志、关闭融合或关闭类型融合都会禁用上述路径。计数与边界、字段 IC 与数组模式检查全部在首次写入前完成；任一检查失败均从入口执行原 IR 或原编译体。回归用例见 `src/tests/basic/guarded_append.z42`、`src/runtime/src/exec/engine_parity_tests/guarded_index_get_tests.rs` 与 `src/runtime/crates/z42-rs/src/engine/guarded_hash_tests.rs`，基准场景见 `src/benches/scenarios/40_guarded_append.z42` 与 `src/benches/scenarios/52_guarded_list_index.z42`。

### JIT 字符串键查找（`GuardedKeyGet`）

循环中的直接调用和虚调用可以共用 `emit_guarded_key_probe_from_hdr`。
探测命中后，`emit_index_get_ref` 检查引用数组的边界和值标签，写入目标寄存器并跳到完成块。
检查失败时它跳到调用点提供的回退块。两条路径都已结束当前基本块，
调用方要先切换到其他基本块才能继续发出指令。

## 问题与后续

### Deferred

- **多步算术表达式链融合** — 原因：把 `t = a + b; d = t * c` 这类跨多条算术指令的中间寄存器消除需要通用虚拟寄存器重分配或树形超指令组合，复杂度高于收益 | 触发条件：扁平 `BcOp` 循环与调用栈帧优化完成后，若纯算术直链仍占显著热点再评估。
